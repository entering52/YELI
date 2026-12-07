//! 主人配对码 + owner 绑定（移植自前端 `pairing.ts` / `ownerBinding.ts`，阶段四 Commit 1）。
//!
//! 单用户口径（设计前提）：本应用只有一位主人，不存在多用户/多租户。配对码的语义是
//! **确认「正在发消息的这个 IM 身份」就是主人本人**——确认后把该身份绑定到对应渠道的
//! owner 位；它绝不产生任何新用户、新权限。owner 绑定之外的会话一律不进 agent（见 router）。
//!
//! 挑战-应答模型：router 收到未绑定渠道的入站消息 → [`PairingManager::challenge_for`] 发 6 位
//! 数字码（回复到原会话）→ 主人在**本机**设置页输入该码 → 控制面调
//! [`PairingManager::confirm`] → 码对上才绑定 owner。远程方只能拿到码，放行动作必须发生在
//! 本机——这就是「显式放行」。
//!
//! 配对码只在内存，不落盘：重启即失效，无凭据残留。

use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::Mutex;
use rand::rngs::OsRng;
use rand::Rng;
use serde::Serialize;
use serde_json::json;
use tauri::Manager;

use super::types::ImEventSink;
use crate::config::ConfigManager;
use crate::events::EVENT_IM_PAIRING_PENDING;

/// 配对码有效期：10 分钟（扫码场景主人可能不在电脑前）。
pub const CODE_TTL_MS: i64 = 10 * 60_000;
/// 确认尝试上限：防在线穷举 6 位码（配合此上限，爆破面 ≤ 5 次/挑战期）。
pub const MAX_CONFIRM_ATTEMPTS: u32 = 5;

const MSG_EXPIRED: &str = "配对码已过期，请在 IM 上重新发一条消息触发新的配对";
const MSG_TOO_MANY: &str = "尝试次数过多，本次配对已作废，请重新发起";
const MSG_WRONG: &str = "配对码不对";
const MSG_BIND_FAILED: &str = "绑定主人失败，请稍后重试";

// ── owner 绑定（ownerBinding.ts）─────────────────────────────────────────

/// owner 的配置键：既有渠道沿用历史键；新渠道零配置接入默认 `im.<channel>.ownerId`。
pub fn owner_config_key(channel: &str) -> String {
    match channel {
        "qq" => "im.qq.ownerOpenId".to_string(),
        "wechat" => "im.wechat.ownerIlinkUserId".to_string(),
        other => format!("im.{other}.ownerId"),
    }
}

/// owner 持久化出口（router / pairing / manager 共用）。
///
/// 实现约束：`bind` / `unbind` 不得回调 [`PairingManager`]（后者在持锁期间调用 `bind`）。
pub trait OwnerStore: Send + Sync {
    /// 已绑定的 owner 外部 ID；未绑定（含空串）返回 `None`。
    fn bound_owner(&self, channel: &str) -> Option<String>;
    fn bind(&self, channel: &str, external_user_id: &str) -> Result<(), String>;
    fn unbind(&self, channel: &str) -> Result<(), String>;

    fn is_owner(&self, channel: &str, external_user_id: &str) -> bool {
        self.bound_owner(channel).as_deref() == Some(external_user_id)
    }
}

/// 基于 [`ConfigManager`] 的 owner 存储（生产实现）。
///
/// 直读 Rust 配置存储：前端 RPC 读侧对 `im.qq` / `im.wechat` 敏感前缀恒返回 Null 的
/// 读/写不对称只影响前端读路径，Rust 侧不受影响。
pub struct ConfigOwnerStore<R: tauri::Runtime> {
    app: tauri::AppHandle<R>,
}

impl<R: tauri::Runtime> ConfigOwnerStore<R> {
    pub fn new(app: tauri::AppHandle<R>) -> Self {
        Self { app }
    }
}

impl<R: tauri::Runtime> OwnerStore for ConfigOwnerStore<R> {
    fn bound_owner(&self, channel: &str) -> Option<String> {
        let cm = self.app.try_state::<ConfigManager<R>>()?;
        cm.get::<Option<String>>(&owner_config_key(channel))
            .flatten()
            .filter(|s| !s.trim().is_empty())
    }

    fn bind(&self, channel: &str, external_user_id: &str) -> Result<(), String> {
        let cm = self
            .app
            .try_state::<ConfigManager<R>>()
            .ok_or_else(|| "配置管理器未就绪".to_string())?;
        cm.set(&owner_config_key(channel), external_user_id)
            .map_err(|e| e.to_string())
    }

    fn unbind(&self, channel: &str) -> Result<(), String> {
        let cm = self
            .app
            .try_state::<ConfigManager<R>>()
            .ok_or_else(|| "配置管理器未就绪".to_string())?;
        cm.set(&owner_config_key(channel), Option::<String>::None)
            .map_err(|e| e.to_string())
    }
}

// ── 配对挑战（pairing.ts）────────────────────────────────────────────────

#[derive(Debug, Clone)]
struct PendingPairing {
    /// 6 位数字配对码
    code: String,
    /// 发起挑战的 IM 身份（确认后绑定到 owner 位的就是它）
    external_user_id: String,
    /// 过期时间（Unix 毫秒）
    expires_at: i64,
    /// 已失败确认次数（达到上限作废本次挑战）
    attempts: u32,
}

/// 确认结果（线格式 camelCase，与 `im://pairing-result` 载荷一致）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingConfirm {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub external_user_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl PairingConfirm {
    fn success(external_user_id: String) -> Self {
        Self {
            ok: true,
            external_user_id: Some(external_user_id),
            error: None,
        }
    }

    fn failure(error: &str) -> Self {
        Self {
            ok: false,
            external_user_id: None,
            error: Some(error.to_string()),
        }
    }
}

/// 6 位数字码（`{:06}` 保证定宽，`"012345"` 也是合法码）。OS CSPRNG，`gen_range` 无取模偏差。
fn random_code() -> String {
    let n: u32 = OsRng.gen_range(0..1_000_000);
    format!("{n:06}")
}

/// 常数时间比较（码长固定 6 位，主要防御是尝试上限；这里顺手去掉比较时序）。
fn ct_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// 每渠道一个挂起挑战（单用户：一个渠道只有一个 owner 位，无需多路挂起）。
pub struct PairingManager {
    pending: Mutex<HashMap<String, PendingPairing>>,
    owners: Arc<dyn OwnerStore>,
    events: Arc<dyn ImEventSink>,
    clock: Clock,
}

impl PairingManager {
    pub fn new(owners: Arc<dyn OwnerStore>, events: Arc<dyn ImEventSink>) -> Self {
        Self::with_clock(owners, events, Arc::new(crate::runtime::history::now_ms))
    }

    /// 注入时钟（测试用）。
    pub fn with_clock(
        owners: Arc<dyn OwnerStore>,
        events: Arc<dyn ImEventSink>,
        clock: Clock,
    ) -> Self {
        Self {
            pending: Mutex::new(HashMap::new()),
            owners,
            events,
            clock,
        }
    }

    /// 对 `channel` 上 `external_user_id` 发起（或复用）配对挑战，返回应在 IM 会话里回复给
    /// 对方的配对码。同一用户在有效期内重复触发复用同一码（免得主人连发几条消息收到一堆
    /// 不同码）；不同用户触发则**替换**挑战——单用户口径下，后来的陌生身份不该保住先前的挑战。
    /// 新建挑战时广播 `im://pairing-pending`（复用时不重复广播）。
    pub fn challenge_for(&self, channel: &str, external_user_id: &str) -> String {
        let now = (self.clock)();
        let entry = {
            let mut pending = self.pending.lock();
            if let Some(existing) = pending.get(channel) {
                if existing.external_user_id == external_user_id && existing.expires_at > now {
                    return existing.code.clone();
                }
            }
            let entry = PendingPairing {
                code: random_code(),
                external_user_id: external_user_id.to_string(),
                expires_at: now + CODE_TTL_MS,
                attempts: 0,
            };
            pending.insert(channel.to_string(), entry.clone());
            entry
        };
        self.events.emit(
            EVENT_IM_PAIRING_PENDING,
            json!({
                "channel": channel,
                "externalUserId": entry.external_user_id,
                "expiresAt": entry.expires_at,
            }),
        );
        entry.code
    }

    /// 校验本机提交的配对码；码对上 → 把挑战发起者绑定为本渠道 owner。
    /// 过期 / 无挂起 → 同一条「已过期」文案；错误码超限 → 作废（错误文案不区分更多原因，防探测）。
    pub fn confirm(&self, channel: &str, code: &str) -> PairingConfirm {
        let now = (self.clock)();
        let mut pending = self.pending.lock();
        let Some(entry) = pending.get_mut(channel) else {
            return PairingConfirm::failure(MSG_EXPIRED);
        };
        if entry.expires_at <= now {
            pending.remove(channel);
            return PairingConfirm::failure(MSG_EXPIRED);
        }
        if entry.attempts >= MAX_CONFIRM_ATTEMPTS {
            pending.remove(channel);
            return PairingConfirm::failure(MSG_TOO_MANY);
        }
        if !ct_eq(code.trim(), &entry.code) {
            entry.attempts += 1;
            if entry.attempts >= MAX_CONFIRM_ATTEMPTS {
                pending.remove(channel);
            }
            return PairingConfirm::failure(MSG_WRONG);
        }
        // 码对上：绑定 owner（这就是唯一的「放行」动作）。持锁期间绑定，杜绝并发重放。
        let user = entry.external_user_id.clone();
        match self.owners.bind(channel, &user) {
            Ok(()) => {
                pending.remove(channel);
                PairingConfirm::success(user)
            }
            Err(e) => {
                // 绑定写失败：保留挑战（主人可重试），原因落日志、不回显给 IM 侧
                tracing::warn!("配对确认写 owner 失败: {e}");
                PairingConfirm::failure(MSG_BIND_FAILED)
            }
        }
    }

    /// 作废 `channel` 的挂起挑战（owner 经其它路径绑定时调用，如扫码自动绑定）。
    pub fn invalidate(&self, channel: &str) {
        self.pending.lock().remove(channel);
    }

    /// 清空全部挂起状态（停机/测试）。
    pub fn clear(&self) {
        self.pending.lock().clear();
    }

    /// 当前是否有未过期的挂起挑战（诊断用，不暴露码）。
    pub fn has_pending(&self, channel: &str) -> bool {
        let now = (self.clock)();
        self.pending
            .lock()
            .get(channel)
            .is_some_and(|p| p.expires_at > now)
    }
}

#[cfg(test)]
pub(crate) mod test_doubles {
    use super::*;
    use serde_json::Value;
    use std::sync::atomic::{AtomicI64, Ordering};

    /// 内存 owner 存储。
    #[derive(Default)]
    pub struct MemOwners {
        pub map: Mutex<HashMap<String, String>>,
        pub fail_bind: Mutex<bool>,
        pub bind_calls: Mutex<Vec<(String, String)>>,
    }

    impl OwnerStore for MemOwners {
        fn bound_owner(&self, channel: &str) -> Option<String> {
            self.map.lock().get(channel).cloned()
        }
        fn bind(&self, channel: &str, id: &str) -> Result<(), String> {
            self.bind_calls.lock().push((channel.into(), id.into()));
            if *self.fail_bind.lock() {
                return Err("disk full".into());
            }
            self.map.lock().insert(channel.into(), id.into());
            Ok(())
        }
        fn unbind(&self, channel: &str) -> Result<(), String> {
            self.map.lock().remove(channel);
            Ok(())
        }
    }

    /// 记录型事件出口。
    #[derive(Default)]
    pub struct RecEvents {
        pub events: Mutex<Vec<(String, Value)>>,
    }

    impl ImEventSink for RecEvents {
        fn emit(&self, event: &str, payload: Value) {
            self.events.lock().push((event.to_string(), payload));
        }
    }

    impl RecEvents {
        pub fn count(&self, event: &str) -> usize {
            self.events
                .lock()
                .iter()
                .filter(|(e, _)| e == event)
                .count()
        }
    }

    /// 可拨动时钟。
    pub fn fake_clock(start: i64) -> (Arc<AtomicI64>, Clock) {
        let t = Arc::new(AtomicI64::new(start));
        let t2 = t.clone();
        (t, Arc::new(move || t2.load(Ordering::SeqCst)))
    }
}

#[cfg(test)]
mod tests {
    use super::test_doubles::*;
    use super::*;
    use std::sync::atomic::Ordering;

    fn setup() -> (
        PairingManager,
        Arc<MemOwners>,
        Arc<RecEvents>,
        Arc<std::sync::atomic::AtomicI64>,
    ) {
        let owners = Arc::new(MemOwners::default());
        let events = Arc::new(RecEvents::default());
        let (t, clock) = fake_clock(1_000_000);
        let pm = PairingManager::with_clock(owners.clone(), events.clone(), clock);
        (pm, owners, events, t)
    }

    #[test]
    fn owner_keys_follow_legacy_and_default_convention() {
        assert_eq!(owner_config_key("qq"), "im.qq.ownerOpenId");
        assert_eq!(owner_config_key("wechat"), "im.wechat.ownerIlinkUserId");
        assert_eq!(owner_config_key("telegram"), "im.telegram.ownerId");
    }

    #[test]
    fn challenge_returns_six_digit_code_and_broadcasts_pending() {
        let (pm, _o, ev, _t) = setup();
        let code = pm.challenge_for("qq", "stranger-1");
        assert_eq!(code.len(), 6);
        assert!(code.chars().all(|c| c.is_ascii_digit()), "{code}");
        let events = ev.events.lock();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].0, EVENT_IM_PAIRING_PENDING);
        assert_eq!(events[0].1["channel"], "qq");
        assert_eq!(events[0].1["externalUserId"], "stranger-1");
        assert_eq!(events[0].1["expiresAt"], 1_000_000 + CODE_TTL_MS);
    }

    #[test]
    fn same_user_within_ttl_reuses_code_without_rebroadcast() {
        let (pm, _o, ev, _t) = setup();
        let first = pm.challenge_for("qq", "stranger-1");
        let second = pm.challenge_for("qq", "stranger-1");
        assert_eq!(first, second);
        assert_eq!(ev.count(EVENT_IM_PAIRING_PENDING), 1);
    }

    #[test]
    fn different_user_replaces_challenge() {
        let (pm, owners, ev, _t) = setup();
        let a = pm.challenge_for("qq", "user-a");
        let _b = pm.challenge_for("qq", "user-b");
        assert_eq!(ev.count(EVENT_IM_PAIRING_PENDING), 2);
        // 旧挑战的码（即便碰巧与新码不同）不能把 user-a 绑成 owner：确认只会绑当前挂起者
        let res = pm.confirm("qq", &a);
        if res.ok {
            // 6 位码极小概率相撞：此时绑定对象必须是后来者 user-b
            assert_eq!(res.external_user_id.as_deref(), Some("user-b"));
        }
        assert_ne!(
            owners.map.lock().get("qq").map(String::as_str),
            Some("user-a")
        );
    }

    #[test]
    fn code_expiry_issues_a_new_code_for_same_user() {
        let (pm, _o, ev, t) = setup();
        let _first = pm.challenge_for("qq", "stranger-1");
        t.fetch_add(CODE_TTL_MS + 1, Ordering::SeqCst);
        let _second = pm.challenge_for("qq", "stranger-1");
        assert_eq!(
            ev.count(EVENT_IM_PAIRING_PENDING),
            2,
            "过期后重新签发并广播"
        );
    }

    #[test]
    fn confirm_with_right_code_binds_owner_and_clears_pending() {
        let (pm, owners, _ev, _t) = setup();
        let code = pm.challenge_for("qq", "future-owner");
        let res = pm.confirm("qq", &code);
        assert_eq!(res, PairingConfirm::success("future-owner".into()));
        assert_eq!(
            owners.bind_calls.lock().as_slice(),
            &[("qq".to_string(), "future-owner".to_string())]
        );
        assert!(owners.is_owner("qq", "future-owner"));
        // 挂起已清：再次 confirm 同码 → 失败（不可重放）
        let replay = pm.confirm("qq", &code);
        assert!(!replay.ok);
        assert_eq!(owners.bind_calls.lock().len(), 1);
    }

    #[test]
    fn confirm_trims_whitespace_around_code() {
        let (pm, owners, _ev, _t) = setup();
        let code = pm.challenge_for("wechat", "u1");
        assert!(pm.confirm("wechat", &format!("  {code}\n")).ok);
        assert!(owners.is_owner("wechat", "u1"));
    }

    #[test]
    fn confirm_without_pending_or_with_wrong_code_is_rejected_without_binding() {
        let (pm, owners, _ev, _t) = setup();
        let none = pm.confirm("qq", "000000");
        assert!(!none.ok);
        assert!(none.error.is_some());
        assert!(owners.bind_calls.lock().is_empty());

        let code = pm.challenge_for("qq", "user-a");
        let wrong = if code == "999999" { "000000" } else { "999999" };
        let res = pm.confirm("qq", wrong);
        assert!(!res.ok);
        assert!(owners.bind_calls.lock().is_empty());
    }

    #[test]
    fn five_wrong_attempts_void_the_challenge_even_for_the_right_code() {
        let (pm, owners, _ev, _t) = setup();
        let code = pm.challenge_for("qq", "user-a");
        let wrong = if code == "000000" { "111111" } else { "000000" };
        for _ in 0..MAX_CONFIRM_ATTEMPTS {
            assert!(!pm.confirm("qq", wrong).ok);
        }
        // 第 5 次错误后挑战已作废——正确码也不再生效
        assert!(!pm.confirm("qq", &code).ok);
        assert!(owners.bind_calls.lock().is_empty());
        assert!(!pm.has_pending("qq"));
    }

    #[test]
    fn four_wrong_attempts_still_allow_the_right_code() {
        let (pm, owners, _ev, _t) = setup();
        let code = pm.challenge_for("qq", "user-a");
        let wrong = if code == "000000" { "111111" } else { "000000" };
        for _ in 0..MAX_CONFIRM_ATTEMPTS - 1 {
            assert!(!pm.confirm("qq", wrong).ok);
        }
        assert!(pm.confirm("qq", &code).ok);
        assert!(owners.is_owner("qq", "user-a"));
    }

    #[test]
    fn expired_code_is_rejected() {
        let (pm, owners, _ev, t) = setup();
        let code = pm.challenge_for("qq", "user-a");
        t.fetch_add(CODE_TTL_MS + 1, Ordering::SeqCst);
        let res = pm.confirm("qq", &code);
        assert!(!res.ok);
        assert!(owners.bind_calls.lock().is_empty());
    }

    #[test]
    fn invalidate_voids_pending_challenge() {
        let (pm, owners, _ev, _t) = setup();
        let code = pm.challenge_for("qq", "user-a");
        pm.invalidate("qq");
        assert!(!pm.confirm("qq", &code).ok);
        assert!(owners.bind_calls.lock().is_empty());
    }

    #[test]
    fn challenges_are_scoped_per_channel() {
        let (pm, owners, _ev, _t) = setup();
        let qq = pm.challenge_for("qq", "u-q");
        let _wx = pm.challenge_for("wechat", "u-w");
        assert!(pm.confirm("qq", &qq).ok);
        assert!(owners.is_owner("qq", "u-q"));
        assert!(!owners.is_owner("wechat", "u-w"), "确认 qq 不得放行 wechat");
        assert!(pm.has_pending("wechat"));
    }

    #[test]
    fn bind_failure_keeps_challenge_and_reports_generic_error() {
        let (pm, owners, _ev, _t) = setup();
        let code = pm.challenge_for("qq", "user-a");
        *owners.fail_bind.lock() = true;
        let res = pm.confirm("qq", &code);
        assert!(!res.ok);
        assert_eq!(res.error.as_deref(), Some(MSG_BIND_FAILED));
        assert!(
            !res.error.unwrap_or_default().contains("disk full"),
            "内部原因不回显"
        );
        // 恢复后同一挑战仍可确认
        *owners.fail_bind.lock() = false;
        assert!(pm.confirm("qq", &code).ok);
    }

    #[test]
    fn pairing_confirm_wire_is_camel_case_and_omits_none() {
        let ok = serde_json::to_value(PairingConfirm::success("u".into())).unwrap_or_default();
        assert_eq!(ok, serde_json::json!({ "ok": true, "externalUserId": "u" }));
        let bad = serde_json::to_value(PairingConfirm::failure("x")).unwrap_or_default();
        assert_eq!(bad, serde_json::json!({ "ok": false, "error": "x" }));
    }

    #[test]
    fn random_codes_are_fixed_width_and_vary() {
        let codes: Vec<String> = (0..64).map(|_| random_code()).collect();
        assert!(codes
            .iter()
            .all(|c| c.len() == 6 && c.chars().all(|ch| ch.is_ascii_digit())));
        let distinct: std::collections::HashSet<_> = codes.iter().collect();
        assert!(
            distinct.len() > 32,
            "64 个码里至少一半不同（碰撞概率可忽略）"
        );
    }

    #[test]
    fn ct_eq_matches_plain_equality() {
        assert!(ct_eq("123456", "123456"));
        assert!(!ct_eq("123456", "123457"));
        assert!(!ct_eq("123456", "12345"));
        assert!(ct_eq("", ""));
    }
}
