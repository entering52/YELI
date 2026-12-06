//! A2A（Agent2Agent）服务 — Rust 侧 HTTP 服务端（2026-08-21 上线）
//!
//! 职责: 把夜璃暴露为 A2A 协议的 Remote Agent——
//!   - `GET /.well-known/agent.json` → Agent Card（能力发现，RFC 8615 well-known 位置）
//!   - `POST /` → JSON-RPC 2.0（message/send、tasks/send、tasks/get、tasks/cancel；
//!     message/stream 等流式方法未启用——Agent Card capabilities.streaming = false）
//!   - 消息经 `send_non_stream_completion` 用活动 AI 引擎 + persona 回复；
//!     **不注入任何工具**（tools_curated + 空集），远程 Agent 仅能对话，不能触达
//!     本地 bash/fs 等能力面（安全边界，由 `server::tests` 回归锁钉住）。
//!
//! ★ 鉴权模型（2026-09-24 补；2026-11-02 默认绑定改 loopback）：本服务定位是
//!   「跨应用/远端 Agent 协作」（`wiki/08`），但默认只绑 `127.0.0.1`——单用户桌面
//!   程序，跨设备远端必须是显式选择（`a2a.bind = "lan"`），不该是开箱默认
//!   （OpenClaw 事件教训：默认 0.0.0.0 + 权限过足 = 几分钟内被恶意网页接管）。
//!   此前曾**没有任何鉴权**，等于把用户的 LLM 额度与 persona 开放给整个局域网，
//!   而设置页却展示 `http://localhost`，让人误以为只对本机开放。现在：
//!   - `a2a.token` 存 **keyring/DPAPI**（`TOKEN_ACCOUNT`），**不进** `yeli_rust.json`。
//!     理由：`ConfigSet` 无 key 白名单（`rpc.rs`）、`acl.rs` 放行 5 个窗口，且
//!     `fs:scope` 的 deny 只写在已 allow `$APPDATA/**` 的 capability 里——store 侧
//!     根本挡不住读写。
//!   - **启用 A2A 必须先有令牌**：判据收在 [`preflight`]，由 `A2aService::start` 调用
//!     （不放 command 层，否则开机自启那条路径会绕过——见该函数注释）。
//!   - `POST /` 要求 `Authorization: Bearer <token>`；Agent Card 免鉴权（发现用途、
//!     不含用户数据），并在 `securitySchemes` 里声明这一要求。
//!   - `a2a.bind` 可选 `"lan"` 显式放开到所有网卡（跨设备协作场景），
//!     默认 [`DEFAULT_BIND`] = `"loopback"`（收口账本残余风险 #3）。
//!   - `a2a.max_calls_per_day` 走 `anima_llm_budget`（`BUDGET_SCOPE`）：远端可调用
//!     = 别人花我的额度，必须有闸。
//!
//! 与预留约定的关系（plugins/registry.rs 2026-08-18 预留）：
//!   - 本模块是 A2A **服务端**（别人调用我们）；`PRIORITY_REMOTE = 200` 与
//!     `a2a:connect` 权限位预留给 A2A **客户端**（我们调用别人的远程端点适配器），
//!     该方向暂不接线，预留注释保持不变。
//!
//! 生命周期: ConfigManager 键见下方 `KEY_*`；lib.rs setup 按配置自启动，
//! ordered_shutdown 显式停止（accept loop 退出释放端口）。
//! 状态变化广播 `a2a://status-changed`（payload { running, port, error, bind,
//! listensOn, tokenSet }，camelCase）。

pub mod server;

use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};
use ts_rs::TS;

use crate::config::ConfigManager;
use crate::keyring::KeychainManager;

/// A2A 服务默认端口
pub const DEFAULT_PORT: u16 = 8420;
/// Agent Card 上报的协议实现版本
pub const A2A_IMPL_VERSION: &str = "0.1.0";

// ── 配置键（单一真相源）──
//
// 原先 `a2a.enabled` / `a2a.port` 是散落在 `mod.rs` 与 `src/lib.rs` 自启动路径里的
// 字面量副本：改一处只会让设置页生效，开机自启读另一处（静默分叉）。
/// 是否启用（bool，默认 false）
pub const KEY_ENABLED: &str = "a2a.enabled";
/// 监听端口（u16，默认 [`DEFAULT_PORT`]）
pub const KEY_PORT: &str = "a2a.port";
/// 监听模式（str，[`BIND_LAN`] | [`BIND_LOOPBACK`]，默认 [`DEFAULT_BIND`]）
pub const KEY_BIND: &str = "a2a.bind";
/// 每日调用**次数**上限（i64，默认 [`DEFAULT_MAX_CALLS_PER_DAY`]；0 = 紧急刹车）
pub const KEY_MAX_CALLS_PER_DAY: &str = "a2a.max_calls_per_day";
/// 预算 scope（`anima_llm_budget.scope` 列的值；与其它后台功能分账）
pub const BUDGET_SCOPE: &str = "a2a";
/// 访问令牌在 keyring 里的账号名（`KeychainManager` 按任意字符串键，与 provider 同层）
pub const TOKEN_ACCOUNT: &str = "a2a";
/// 令牌最短长度：低于此长度的随机 Bearer 可在局域网内被暴力枚举
pub const TOKEN_MIN_LEN: usize = 16;

/// 监听模式：所有网卡（跨应用/远端 Agent 场景，需显式选择）
pub const BIND_LAN: &str = "lan";
/// 监听模式：仅 127.0.0.1
pub const BIND_LOOPBACK: &str = "loopback";
/// 默认模式。2026-11-02 IM 接入安全加固起为 `loopback`：单用户桌面程序默认只对
/// 本机监听，跨设备远端（`lan`）是用户的显式选择而非开箱默认——OpenClaw 被接管
/// 事件的教训之一就是"默认 0.0.0.0 + 安全配置缺失"。收口账本残余风险 #3。
/// 兼容性：已有配置里存了 `a2a.bind = "lan"` 的用户不受影响（显式值优先于默认值）。
pub const DEFAULT_BIND: &str = BIND_LOOPBACK;
/// 桌面单机场景下 A2A 属低频用法：200 次/天足够宽松，又能兜住脚本刷屏
pub const DEFAULT_MAX_CALLS_PER_DAY: i64 = 200;

/// 监听模式 → 绑定地址（纯函数）。未知值一律按 `lan` 处理：绑窄地址必须是显式选择，
/// 拼错配置不该让服务悄悄换个网卡绑定。
pub fn bind_host(bind: &str) -> &'static str {
    match bind {
        BIND_LOOPBACK => "127.0.0.1",
        _ => "0.0.0.0",
    }
}

/// 监听模式 → 给人看的说明（纯函数）。★ 这条文案的存在理由：旧设置页写死
/// `http://localhost:{port}`，用户据此以为只对本机开放，而服务其实绑在 0.0.0.0。
pub fn listen_note(bind: &str) -> &'static str {
    match bind {
        BIND_LOOPBACK => "仅本机可访问（127.0.0.1）",
        _ => "绑定所有网卡（0.0.0.0）——同一网络内的其他设备可访问；本机用 localhost，其他设备用本机的局域网地址",
    }
}

/// 归一化并校验监听模式（纯函数）。返回 `None` = 非法值，调用方拒绝写入。
pub fn normalize_bind(raw: &str) -> Option<&'static str> {
    match raw.trim() {
        BIND_LAN => Some(BIND_LAN),
        BIND_LOOPBACK => Some(BIND_LOOPBACK),
        _ => None,
    }
}

/// ★ 启动前置校验（纯函数）：启用即要求已有访问令牌。
///
/// 为什么放在 `A2aService::start` 内部而不是各个 command：`src/lib.rs` 的开机自启
/// 路径是第三条调用方，而它失败时既不回滚配置也不 `emit_status`（与
/// `a2a_set_enabled` 的行为不一致，`wiki/08`「启动失败自动回滚配置」只对用户切换
/// 成立）。把闸门收在 start 里，三条路径才共享同一判据，也不会出现"设置页开了、
/// 重启后变成一个无令牌的服务"。
pub fn preflight(enabled: bool, token: Option<&str>) -> Result<(), String> {
    if !enabled {
        return Ok(());
    }
    match token.map(str::trim) {
        Some(t) if !t.is_empty() => Ok(()),
        _ => Err(
            "A2A 需要先设置访问令牌才能启用：令牌只存系统钥匙串、不会回显，丢失后只能重设"
                .to_string(),
        ),
    }
}

/// A2A 服务配置 + 运行状态（设置页回显与 command 返回的单一 wire 结构）
#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", default)]
#[ts(export, rename_all = "camelCase")]
pub struct A2aConfig {
    /// a2a.enabled（配置持久值）
    pub enabled: bool,
    /// a2a.port（配置持久值）
    pub port: u16,
    /// 服务当前是否真实监听中
    pub running: bool,
    /// Agent Card 地址（运行中时可从本机访问的地址；远端设备需换成本机局域网地址）
    pub card_url: String,
    /// 最近一次启动错误（空 = 无）
    pub error: String,
    /// a2a.bind（"lan" | "loopback"）
    pub bind: String,
    /// 实际绑定地址（"0.0.0.0" | "127.0.0.1"）——UI 说真话的字段
    pub listens_on: String,
    /// 是否已设置访问令牌。★ 只回布尔，**绝不回传令牌本身**
    pub token_set: bool,
    /// 可达性说明（[`listen_note`] 的产物，直接展示）
    pub listen_note: String,
    /// a2a.max_calls_per_day（每日调用次数上限）
    pub max_calls_per_day: i64,
}

/// A2A 服务句柄（managed state：`Arc<A2aService>`）
///
/// 锁策略: std::sync::Mutex 短临界区（仅取放 ServerHandle），绝不跨 .await 持有。
pub struct A2aService {
    handle: Mutex<Option<server::ServerHandle>>,
}

impl A2aService {
    pub fn new() -> Self {
        Self {
            handle: Mutex::new(None),
        }
    }

    /// 启动服务（先停旧实例再绑定新端口；绑定失败立即返回 Err，不留半开状态）
    ///
    /// 令牌与监听模式在**这里**读取（而非由调用方传入）：三条调用路径
    /// （设置页开关 / 改端口改绑 / 开机自启）因此不可能各自遗漏一项校验。
    pub async fn start<R: tauri::Runtime>(
        &self,
        app: &AppHandle<R>,
        port: u16,
    ) -> Result<(), String> {
        let bind = read_bind(app);
        let token = read_token();
        preflight(true, token.as_deref())?;
        let host = bind_host(&bind);

        self.stop().await;
        let handle = server::spawn(app.clone(), port, host, token.unwrap_or_default()).await?;
        *self.handle.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
        crate::emit_log(
            app,
            "info",
            "A2A",
            &format!("服务已启动（{host}:{port}，bind={bind}，Bearer 鉴权已启用）"),
        );
        emit_status(app, true, port, "", &bind, true);
        Ok(())
    }

    /// 停止服务。返回是否确有实例被停止。
    pub async fn stop(&self) -> bool {
        let taken = self.handle.lock().unwrap_or_else(|e| e.into_inner()).take();
        match taken {
            Some(h) => {
                h.shutdown().await;
                true
            }
            None => false,
        }
    }

    /// 服务是否真实监听中（读 ServerHandle 的 running 原子标志，
    /// accept loop 意外退出时会自行翻转，inner 残留旧句柄不影响判定）
    pub fn is_running(&self) -> bool {
        self.handle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|h| h.is_running())
            .unwrap_or(false)
    }

    /// 当前监听端口（未运行返回 None）
    fn running_port(&self) -> Option<u16> {
        self.handle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .filter(|h| h.is_running())
            .map(|h| h.port())
    }
}

impl Default for A2aService {
    fn default() -> Self {
        Self::new()
    }
}

// ── 配置 / 令牌读取（集中在本模块，供 read_config 与 start 共用）──

fn cfg_ref<'a, R: tauri::Runtime>(
    app: &'a AppHandle<R>,
) -> Option<tauri::State<'a, ConfigManager<R>>> {
    app.try_state::<ConfigManager<R>>()
}

fn read_bind<R: tauri::Runtime>(app: &AppHandle<R>) -> String {
    cfg_ref(app)
        .and_then(|cm| cm.get::<String>(KEY_BIND))
        .unwrap_or_else(|| DEFAULT_BIND.to_string())
}

fn read_max_calls<R: tauri::Runtime>(app: &AppHandle<R>) -> i64 {
    cfg_ref(app)
        .and_then(|cm| cm.get::<i64>(KEY_MAX_CALLS_PER_DAY))
        .unwrap_or(DEFAULT_MAX_CALLS_PER_DAY)
}

/// 读取访问令牌。keyring 不可用（无桌面会话/远程服务场景）返回 `None` ⇒ 等价于
/// "没有令牌" ⇒ [`preflight`] 会拒绝启用。宁可开不起来，也不无鉴权地对外服务。
fn read_token() -> Option<String> {
    KeychainManager::get_api_key(TOKEN_ACCOUNT)
        .ok()
        .flatten()
        .filter(|t| !t.trim().is_empty())
}

/// 广播服务状态（设置页 A2aSettings 监听刷新；payload 镜像前端接口 camelCase）
///
/// `token_set` 供 UI 在令牌被别的窗口清掉后即时禁用开关；**不回传令牌值**。
fn emit_status<R: tauri::Runtime>(
    app: &AppHandle<R>,
    running: bool,
    port: u16,
    error: &str,
    bind: &str,
    token_set: bool,
) {
    let _ = app.emit(
        crate::events::EVENT_A2A_STATUS_CHANGED,
        serde_json::json!({
            "running": running,
            "port": port,
            "error": error,
            "bind": bind,
            "listensOn": bind_host(bind),
            "tokenSet": token_set,
        }),
    );
}

/// 读取配置 + 运行状态快照
fn read_config<R: tauri::Runtime>(app: &AppHandle<R>, service: &A2aService) -> A2aConfig {
    let (enabled, port) = match cfg_ref(app) {
        Some(cm) => (
            cm.get::<bool>(KEY_ENABLED).unwrap_or(false),
            cm.get::<u16>(KEY_PORT).unwrap_or(DEFAULT_PORT),
        ),
        None => (false, DEFAULT_PORT),
    };
    let bind = read_bind(app);
    let running = service.is_running();
    let effective_port = service.running_port().unwrap_or(port);
    // 令牌值只在这里读一次，且立刻折叠成布尔
    let token_set = read_token().is_some();
    A2aConfig {
        enabled,
        port,
        running,
        card_url: if running {
            format!("http://localhost:{effective_port}/.well-known/agent.json")
        } else {
            String::new()
        },
        error: String::new(),
        listens_on: bind_host(&bind).to_string(),
        listen_note: listen_note(&bind).to_string(),
        token_set,
        max_calls_per_day: read_max_calls(app),
        bind,
    }
}

// ── Tauri commands（设置页直连；返回最新快照便于 UI 单次刷新）──

#[tauri::command]
pub async fn a2a_get_config<R: tauri::Runtime>(
    app: AppHandle<R>,
    service: tauri::State<'_, std::sync::Arc<A2aService>>,
) -> Result<A2aConfig, String> {
    Ok(read_config(&app, service.inner()))
}

/// 开关 A2A 服务：写配置 → 启动/停止。
/// 启动失败时回滚 enabled=false 并返回 Err（防「下次启动自启一个必然失败的服务」）。
#[tauri::command]
pub async fn a2a_set_enabled<R: tauri::Runtime>(
    app: AppHandle<R>,
    service: tauri::State<'_, std::sync::Arc<A2aService>>,
    enabled: bool,
) -> Result<A2aConfig, String> {
    let cm = app
        .try_state::<ConfigManager<R>>()
        .ok_or_else(|| "配置存储不可用".to_string())?;
    if enabled {
        let port = cm.get::<u16>(KEY_PORT).unwrap_or(DEFAULT_PORT);
        cm.set(KEY_ENABLED, true)
            .map_err(|e| e.to_payload().message)?;
        if let Err(e) = service.inner().start(&app, port).await {
            cm.set(KEY_ENABLED, false)
                .map_err(|e| e.to_payload().message)?;
            emit_status(
                &app,
                false,
                port,
                &e,
                &read_bind(&app),
                read_token().is_some(),
            );
            return Err(e);
        }
    } else {
        cm.set(KEY_ENABLED, false)
            .map_err(|e| e.to_payload().message)?;
        let port = service.inner().running_port().unwrap_or(DEFAULT_PORT);
        service.inner().stop().await;
        emit_status(
            &app,
            false,
            port,
            "",
            &read_bind(&app),
            read_token().is_some(),
        );
    }
    Ok(read_config(&app, service.inner()))
}

/// 修改端口：写配置；运行中则在新端口重启（失败回滚旧端口配置并返回 Err）。
#[tauri::command]
pub async fn a2a_set_port<R: tauri::Runtime>(
    app: AppHandle<R>,
    service: tauri::State<'_, std::sync::Arc<A2aService>>,
    port: u16,
) -> Result<A2aConfig, String> {
    if port == 0 {
        return Err("端口必须为 1-65535".to_string());
    }
    let cm = app
        .try_state::<ConfigManager<R>>()
        .ok_or_else(|| "配置存储不可用".to_string())?;
    let old_port = cm.get::<u16>(KEY_PORT).unwrap_or(DEFAULT_PORT);
    let was_running = service.inner().is_running();
    cm.set(KEY_PORT, port).map_err(|e| e.to_payload().message)?;
    if was_running {
        if let Err(e) = service.inner().start(&app, port).await {
            // 回滚端口配置 + 旧端口恢复服务（尽力而为）
            cm.set(KEY_PORT, old_port)
                .map_err(|e| e.to_payload().message)?;
            let _ = service.inner().start(&app, old_port).await;
            emit_status(
                &app,
                service.inner().is_running(),
                old_port,
                &e,
                &read_bind(&app),
                read_token().is_some(),
            );
            return Err(e);
        }
    }
    Ok(read_config(&app, service.inner()))
}

/// 撤销令牌之后要说的那两句话，**由 `Revocation` 决定**（评审批次 91 的 m 项：消费方原先
/// 没有守卫 —— 把插值换回硬编码「已清除」不会让任何一条用例变红）。
///
/// - 第一条 = `Some` 表示有一层当前问不到 ⇒ 单独播一条 warn（说成"没删掉"是反向缺陷，
///   什么都不说就是把谎报成功留在原地）。
/// - 第二条 = 服务仍在运行时的那句说明；`Verified` 时它含「已清除」，`Unverified` 时含
///   `cleared_wording` 给的那句存疑话术。
///
/// **级别也一起返回**（评审批次 94+95 的 m-2）：把 `"warn"` 留在调用点 ⇒ 改成都不会有用例变红，
/// 而 warn/error 的分级正是这两条消息的语义（"有一层问不到" ≠ "确认还有残留"）。
///
/// 拆成纯函数的唯一理由：`emit_log` 需要 `AppHandle`，在单测里拿不到 ⇒ 文案与级别留在能测的
/// 地方，投递留在能投的地方。**投不投、在什么条件下投**（`is_running()` 那一层）今天没有判据，
/// 只有读代码能验 —— 别把这句当"已覆盖"。
fn revoke_notes(
    revoked: &crate::keyring::Revocation,
) -> (Option<(&'static str, String)>, (&'static str, String)) {
    let doubt = match revoked {
        crate::keyring::Revocation::Unverified(note) => {
            Some(("warn", format!("令牌撤销未完全证实：{note}")))
        }
        crate::keyring::Revocation::Verified => None,
    };
    let running = (
        "warn",
        format!(
            "令牌{}，但服务仍在运行（沿用启动时的旧令牌）；停用后需重设令牌才能再启用",
            crate::keyring::cleared_wording(revoked)
        ),
    );
    (doubt, running)
}

/// 设置访问令牌（存 keyring/DPAPI，不进 store ⇒ 前端无法经 config action=get 读出）。
///
/// - 传空串 = **删除**令牌：正在运行的服务不受影响（它已持有启动时的令牌），
///   但下次启用会被 [`preflight`] 拒绝。这是有意的——"撤销一次授权"不该把
///   正在进行的远端会话掐断，而"以后别让人随便连"必须立刻生效。
/// - 服务运行中改令牌 ⇒ 就地重启使新令牌生效（否则用户会以为旧令牌已失效）。
#[tauri::command]
pub async fn a2a_set_token<R: tauri::Runtime>(
    app: AppHandle<R>,
    service: tauri::State<'_, std::sync::Arc<A2aService>>,
    token: String,
) -> Result<A2aConfig, String> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        let revoked = KeychainManager::delete_api_key(TOKEN_ACCOUNT).map_err(|e| e.to_string())?;
        // 两句话同源于 `Revocation`（与 A2A 的"服务仍在运行"那条同渠道，用户在应用日志里看得到）。
        let (doubt, (run_level, still_running)) = revoke_notes(&revoked);
        if let Some((level, msg)) = doubt {
            crate::emit_log(&app, level, "A2A", &msg);
        }
        if service.inner().is_running() {
            crate::emit_log(&app, run_level, "A2A", &still_running);
        }
    } else {
        if trimmed.chars().count() < TOKEN_MIN_LEN {
            return Err(format!(
                "令牌至少需要 {TOKEN_MIN_LEN} 个字符：Bearer 令牌可在局域网内被暴力枚举"
            ));
        }
        KeychainManager::set_api_key(TOKEN_ACCOUNT, trimmed).map_err(|e| e.to_string())?;
        if service.inner().is_running() {
            let port = service.inner().running_port().unwrap_or(DEFAULT_PORT);
            service.inner().start(&app, port).await?;
        }
    }
    Ok(read_config(&app, service.inner()))
}

/// 修改监听模式（"lan" | "loopback"）；运行中则重启以重新绑定地址。
#[tauri::command]
pub async fn a2a_set_bind<R: tauri::Runtime>(
    app: AppHandle<R>,
    service: tauri::State<'_, std::sync::Arc<A2aService>>,
    bind: String,
) -> Result<A2aConfig, String> {
    let normalized = normalize_bind(&bind)
        .ok_or_else(|| format!("无效监听模式: {bind}（允许 lan/loopback）"))?;
    let cm = app
        .try_state::<ConfigManager<R>>()
        .ok_or_else(|| "配置存储不可用".to_string())?;
    cm.set(KEY_BIND, normalized)
        .map_err(|e| e.to_payload().message)?;
    if service.inner().is_running() {
        let port = service.inner().running_port().unwrap_or(DEFAULT_PORT);
        service.inner().start(&app, port).await?;
    }
    Ok(read_config(&app, service.inner()))
}

/// 修改每日调用次数上限（0 = 紧急刹车，拒绝所有远端调用）。
#[tauri::command]
pub async fn a2a_set_max_calls<R: tauri::Runtime>(
    app: AppHandle<R>,
    service: tauri::State<'_, std::sync::Arc<A2aService>>,
    max_calls_per_day: i64,
) -> Result<A2aConfig, String> {
    if !(0..=100_000).contains(&max_calls_per_day) {
        return Err("每日调用上限需在 0-100000 之间（0 = 禁止调用）".to_string());
    }
    let cm = app
        .try_state::<ConfigManager<R>>()
        .ok_or_else(|| "配置存储不可用".to_string())?;
    cm.set(KEY_MAX_CALLS_PER_DAY, max_calls_per_day)
        .map_err(|e| e.to_payload().message)?;
    Ok(read_config(&app, service.inner()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// app 壳（`src-tauri/`）下的文件绝对路径。本 crate 在 `src-tauri/crates/yeli-core`，
    /// 所以要上跳两级——写成 `../` 会指到 `src-tauri/crates/` 而静默找不到文件。
    fn shell_file(rel: &str) -> String {
        format!("{}/../../{}", env!("CARGO_MANIFEST_DIR"), rel)
    }

    /// 撤销令牌那两句的措辞必须**取** `Revocation` 给的值（评审批次 91 的 m 项：这一格原先
    /// 没有守卫，把插值换回硬编码「已清除」不会让任何用例变红）。
    ///
    /// 两条判据各钉一半，互不复述：**措辞的值**由 `keyring` 那两条全等用例钉，这条只钉
    /// "消费方用的是那个值 + 用的是那个级别" ⇒ 合法改文案不必动这里。夹具 note 刻意不含那句
    /// 存疑话术里的任何片段，否则又变成批 91 那种"断言被夹具自己喂饱"。
    /// 级别在这里也被钉住（评审批次 94+95 的 m-2）：它留在调用点时改成都不会红。
    #[test]
    fn revoke_notes_takes_its_wording_from_the_revocation() {
        use crate::keyring::Revocation;
        let verified = Revocation::Verified;
        let (doubt, (run_level, running)) = revoke_notes(&verified);
        assert!(
            doubt.is_none(),
            "Verified 时不许再播一条『未完全证实』，实得：{doubt:?}"
        );
        assert_eq!(
            run_level, "warn",
            "服务仍在运行那条是提醒，不是故障 ⇒ 不许升到 error"
        );
        assert!(
            running.contains(crate::keyring::cleared_wording(&verified)),
            "Verified 那句必须含 cleared_wording 给的值，实得：{running}"
        );

        let unaskable = Revocation::Unverified(
            "carrier `media-gen.bin.tmp`: 拒绝访问 (os error 5)".to_string(),
        );
        let (doubt, (run_level, running)) = revoke_notes(&unaskable);
        let (level, doubt) =
            doubt.expect("有一层问不到时必须播一条——什么都不说＝把谎报成功留在原位");
        assert_eq!(
            level, "warn",
            "『有一层问不到』是未证实，不是确认残留 ⇒ 不许改成 error"
        );
        assert_eq!(
            run_level, "warn",
            "两句必须同级，否则同一事件在日志里被分派到两种严重度"
        );
        assert!(
            doubt.contains("media-gen.bin.tmp"),
            "存疑那条要说清问不到的是哪一层，实得：{doubt}"
        );
        assert!(
            running.contains(crate::keyring::cleared_wording(&unaskable)),
            "服务仍在运行那句不许替用户宣布已清除（评审批次 89 的 B89-1 自相矛盾），实得：{running}"
        );
    }

    #[test]
    fn default_config_wires_camel_case() {
        let json = serde_json::to_value(A2aConfig::default()).unwrap();
        assert!(json.get("enabled").is_some());
        assert!(json.get("cardUrl").is_some(), "camelCase wire: {json}");
        assert!(json.get("running").is_some());
        assert!(json.get("listensOn").is_some());
        assert!(json.get("tokenSet").is_some());
        assert!(
            json.get("token").is_none(),
            "A2aConfig 绝不携带令牌值: {json}"
        );
    }

    #[test]
    fn service_initial_state() {
        let svc = A2aService::new();
        assert!(!svc.is_running());
        assert!(svc.running_port().is_none());
    }

    // ── 配置键单一真相源 ──

    /// 键名不得以字面量形式散落在 start/command 里——`src-tauri/src/lib.rs` 的开机
    /// 自启路径也必须引用同一组常量，否则改一处只会让设置页生效。
    #[test]
    fn config_keys_are_single_source_across_crates() {
        let shell = std::fs::read_to_string(shell_file("src/lib.rs"))
            .expect("src-tauri/src/lib.rs 必须存在");
        for lit in ["\"a2a.enabled\"", "\"a2a.port\""] {
            assert!(
                !shell.contains(lit),
                "lib.rs 仍硬编码字面量 {lit}，应改用 crate::a2a::KEY_*"
            );
        }
        assert!(
            shell.contains("a2a::KEY_ENABLED") && shell.contains("a2a::KEY_PORT"),
            "lib.rs 自启动路径应引用 a2a::KEY_* 常量"
        );
    }

    // ── bind_host / listen_note / normalize_bind ──

    #[test]
    fn bind_host_maps_both_modes() {
        assert_eq!(bind_host(BIND_LOOPBACK), "127.0.0.1");
        assert_eq!(bind_host(BIND_LAN), "0.0.0.0");
        // 未知值按 lan：绑窄地址必须是显式选择
        assert_eq!(bind_host("loop-back"), "0.0.0.0");
        assert_eq!(bind_host(""), "0.0.0.0");
    }

    #[test]
    fn listen_note_states_the_real_exposure() {
        assert!(
            listen_note(BIND_LAN).contains("其他设备"),
            "lan 模式的文案必须明说对外可达"
        );
        assert!(listen_note(BIND_LOOPBACK).contains("仅本机"));
    }

    #[test]
    fn normalize_bind_rejects_unknown() {
        assert_eq!(normalize_bind("lan"), Some(BIND_LAN));
        assert_eq!(normalize_bind("  loopback "), Some(BIND_LOOPBACK));
        assert_eq!(normalize_bind("Loopback"), None, "大小写不容错：拼错即拒写");
        assert_eq!(normalize_bind("0.0.0.0"), None);
    }

    // ── preflight：启用必须有令牌 ──

    #[test]
    fn preflight_requires_token_when_enabled() {
        assert!(preflight(false, None).is_ok(), "未启用不该检查令牌");
        assert!(preflight(true, None).is_err(), "无令牌启用必须被拒");
        assert!(preflight(true, Some("")).is_err());
        assert!(preflight(true, Some("   \n ")).is_err(), "全空白不算有令牌");
        assert!(preflight(true, Some("a-real-token")).is_ok());
    }

    #[test]
    fn preflight_error_tells_the_user_what_to_do() {
        let msg = preflight(true, None).unwrap_err();
        assert!(msg.contains("令牌"), "错误文案要能落到行动上: {msg}");
        assert!(
            msg.contains("钥匙串") || msg.contains("keyring"),
            "要说明令牌存在哪里（回显不可用的原因）: {msg}"
        );
    }

    /// 闸门必须在 `A2aService::start` 内，而不是只在 command 层——
    /// 否则 `src/lib.rs` 的开机自启路径会绕过它（该路径失败时既不回滚也不广播）。
    #[test]
    fn start_gates_via_preflight_not_commands_only() {
        let src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/a2a/mod.rs"))
            .expect("a2a/mod.rs");
        let body = src
            .split("pub async fn start<R: tauri::Runtime>")
            .nth(1)
            .and_then(|rest| rest.split("pub async fn stop").next())
            .expect("start 函数体");
        assert!(
            body.contains("preflight("),
            "A2aService::start 必须自己调 preflight，否则开机自启会绕过鉴权"
        );
    }

    // ── 命令面注册一致性（三处必须同步，漏一处就是静默不可用）──

    #[test]
    fn new_a2a_commands_registered_everywhere() {
        let lib = std::fs::read_to_string(shell_file("src/lib.rs")).expect("src/lib.rs");
        let build = std::fs::read_to_string(shell_file("build.rs")).expect("build.rs");
        let cap = std::fs::read_to_string(shell_file("capabilities/settings.json"))
            .expect("capabilities/settings.json");
        for cmd in ["a2a_set_token", "a2a_set_bind", "a2a_set_max_calls"] {
            assert!(
                lib.contains(&format!("crate::a2a::{cmd},")),
                "{cmd} 未进 generate_handler! —— 前端调用会直接报 command not found"
            );
            assert!(
                build.contains(&format!("\"{cmd}\"")),
                "{cmd} 未进 build.rs 的 AppManifest::commands —— per-command 权限不会生成"
            );
            // tauri-build 生成的权限名是 **kebab-case**（`a2a_set_token` →
            // `allow-a2a-set-token`），拿命令原名去 capability 里找会永远找不到。
            let perm = format!("allow-{}", cmd.replace('_', "-"));
            assert!(
                cap.contains(&perm),
                "{cmd} 未在 settings capability 放行（找的是 {perm}）—— 命令注册了但窗口调不动"
            );
        }
    }
}
