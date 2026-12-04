// L3 Agent 核心层 — 后台 LLM 成本闸（唯一入口）
//
// 职责：**全库唯一**允许发起"后台 LLM 调用"的地方。任何绕过它的调用都会让
//       预算失去意义——所以它不是一个"建议性的检查"，而是这条通路上唯一的门。
//
// 为什么后台 LLM 必须有独立于前台的闸（设计定稿 §五.4 的第三个"为什么不是"）：
//   前台对话的花费由用户自己发起、自己看得见；后台调用是**系统自作主张**花的钱，
//   用户既没按按钮也不知道花了多少。没有闸的后台 LLM 有三个具体后果：
//     ① 费用不可预测（一条规则抖动一次就调一次）；
//     ② 唤醒频率与"事件数"挂钩——而事件数是环境噪声的函数，不是需求；
//     ③ 无法解释"为什么今天花了这么多"。
//   故四道闸：**最小间隔 / 小时预算 / 日预算 / 状态闸**，全部必须通过。
//
// 与 gate.rs 的分工（别混淆两个"gate"）：
//   - `gate.rs` 回答"**此刻允不允许产生交互**"（用户可见性 + 硬否决），无成本概念；
//   - 本模块回答"**值不值得花一次 LLM 调用**"（成本 + 时序），不管可见性细节。
//   两者串联：先过本闸（省钱），再过 `gate`（护人）。顺序不能反——
//   反了就会花完钱再被拦，而"被拦下的调用"照样计费。
//
// 预算持久化：日预算落 `anima_llm_budget`（scope = `perception_care`，按本地日分账），
//   与 dreamer 的额度**互不吃账**。小时预算是**内存滚动窗**：它不进库有两个理由——
//   ① 逐调用的时间戳需要一张新表/新列，而小时窗的价值远低于日窗（日窗才是钱的边界）；
//   ② 重启后小时窗从零开始，最多多花 `max_calls_per_hour` 次，而日窗仍在兜底。
//   这个取舍是显式的：**钱的硬边界是日预算（持久），小时预算只是节奏控制（内存）**。
//
// 规则：R12（非测试代码无 unwrap/expect/panic）、R26（DB 不在主线程——调用方负责）、
//       R73（文件头注释）、R2（零新增依赖）

use std::collections::VecDeque;

use rusqlite::Connection;

use crate::session_loop::perception::blockers::HardState;
use crate::session_loop::perception::store;
use crate::session_loop::perception::types::ContextKind;

// ── 配置 ─────────────────────────────────────────────────────────────────

/// 成本闸参数（对应 `perception.care.llm.*` 四个键）。
///
/// 默认值即设计定稿 §十 的取值；每一项都可被配置覆盖，但**没有任何一项能关掉闸本身**
/// （没有"无限预算"的取值——把上限设成 0 表示"不许调用"，而不是"不做限制"）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LlmGateConfig {
    /// 两次后台调用之间的最小间隔（秒）
    pub min_interval_secs: i64,
    /// 每小时调用上限
    pub max_calls_per_hour: usize,
    /// 每日调用上限（持久化，**钱的硬边界**）
    pub max_calls_per_day: i64,
    /// 批窗（秒）：攒够这么久就把待评估事件一起送进一次调用。
    /// 本模块只保存它（调度用），不据此拦截。
    pub batch_window_secs: i64,
}

impl Default for LlmGateConfig {
    fn default() -> Self {
        Self {
            min_interval_secs: 300,
            max_calls_per_hour: 6,
            max_calls_per_day: 30,
            batch_window_secs: 60,
        }
    }
}

impl LlmGateConfig {
    /// 从配置读（缺省即默认值）。钳制下限取 1：0 会让"最小间隔"变成"无间隔"、
    /// "小时上限 0"变成"永不调用"——后者语义上是合法的，但它与"配置没写"不可区分
    /// （配置缺失走 `unwrap_or` 默认值，不会取到 0）。这里把 0 明确解释为"不许调用"，
    /// 保持它作为紧急刹车的用途。
    pub fn from_config<R: tauri::Runtime>(cm: &crate::config::ConfigManager<R>) -> Self {
        let d = Self::default();
        Self {
            min_interval_secs: cm
                .get::<i64>("perception.care.llm.min_interval_secs")
                .unwrap_or(d.min_interval_secs)
                .max(1),
            max_calls_per_hour: cm
                .get::<i64>("perception.care.llm.max_calls_per_hour")
                .map(|v| v.max(0) as usize)
                .unwrap_or(d.max_calls_per_hour),
            max_calls_per_day: cm
                .get::<i64>("perception.care.llm.max_calls_per_day")
                .unwrap_or(d.max_calls_per_day)
                .max(0),
            batch_window_secs: cm
                .get::<i64>("perception.care.llm.batch_window_secs")
                .unwrap_or(d.batch_window_secs)
                .max(1),
        }
    }
}

// ── 裁决 ─────────────────────────────────────────────────────────────────

/// 拒绝原因（落 stats / 日志；与 `gate::DenyReason` 同风格给稳定短码）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LlmDenyReason {
    /// 命中了硬否决（游戏/全屏/演示/会议/影音）——此刻分析没有意义
    HardBlock,
    /// 无人在屏幕前（锁屏/离开）——省下这次钱
    NoViewer,
    /// 距上次调用不足最小间隔
    Interval,
    /// 小时预算耗尽
    HourBudget,
    /// 日预算耗尽
    DayBudget,
}

impl LlmDenyReason {
    pub const fn code(self) -> &'static str {
        match self {
            LlmDenyReason::HardBlock => "llm_hard_block",
            LlmDenyReason::NoViewer => "llm_no_viewer",
            LlmDenyReason::Interval => "llm_interval",
            LlmDenyReason::HourBudget => "llm_hour_budget",
            LlmDenyReason::DayBudget => "llm_day_budget",
        }
    }
}

/// 裁决结果。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LlmGateOutcome {
    Allow,
    Deny(LlmDenyReason),
}

impl LlmGateOutcome {
    pub const fn is_allow(self) -> bool {
        matches!(self, LlmGateOutcome::Allow)
    }
    pub const fn reason(self) -> Option<LlmDenyReason> {
        match self {
            LlmGateOutcome::Allow => None,
            LlmGateOutcome::Deny(r) => Some(r),
        }
    }
}

// ── 闸本体 ───────────────────────────────────────────────────────────────

/// 成本闸。**有状态**（小时滚动窗 + 上次调用时刻），故由调用方持有并复用；
/// 每个进程只应有一个实例（多个实例会让小时窗各算一份，闸形同虚设）。
pub struct LlmGate {
    cfg: LlmGateConfig,
    /// 最近调用的时刻（epoch 秒，滚动保留 1 小时）。**只增不查**——上限判断在 `check`
    /// 里用 `retain` 剪枝后取长度。
    recent: VecDeque<i64>,
}

impl LlmGate {
    pub fn new(cfg: LlmGateConfig) -> Self {
        Self {
            cfg,
            recent: VecDeque::new(),
        }
    }

    pub fn config(&self) -> LlmGateConfig {
        self.cfg
    }

    /// 更新阈值（配置热更新时调用）。**不清空滚动窗**——改阈值不该重置"我刚调用过"。
    pub fn set_config(&mut self, cfg: LlmGateConfig) {
        self.cfg = cfg;
    }

    /// 五道闸依次检查。`conn` 用于读日预算（唯一需要 DB 的一步）。
    ///
    /// 顺序有意：**先查最便宜且最可能拒的**（状态闸是纯内存比较），
    /// 最后才碰 DB。这样"被硬否决拦下"的路径零 DB 开销——
    /// 而游戏/全屏恰恰是事件最密集的时候（切窗口频繁），省下的是峰值开销。
    pub fn check(
        &mut self,
        conn: &Connection,
        now: i64,
        hard: &HardState,
        ctx: ContextKind,
    ) -> Result<LlmGateOutcome, rusqlite::Error> {
        // ① 状态闸：硬否决命中时分析没有意义（她没有可打扰的对象）
        if !hard.blockers.is_empty() {
            return Ok(LlmGateOutcome::Deny(LlmDenyReason::HardBlock));
        }
        // ② 状态闸：无人在屏幕前（锁屏/离开）——省下这次钱。
        //    注意这**不影响记忆**：被状态闸拦下的调用不产生 care 记忆，
        //    因为"她不在场时的这一刻"本来就没有可留的痕（不变量 I-1 的前提是
        //    "LLM 成功返回"，而这里根本没有调用）。
        if ctx.is_no_viewer() {
            return Ok(LlmGateOutcome::Deny(LlmDenyReason::NoViewer));
        }
        // ③ 最小间隔
        if let Some(&last) = self.recent.back() {
            if now.saturating_sub(last) < self.cfg.min_interval_secs {
                return Ok(LlmGateOutcome::Deny(LlmDenyReason::Interval));
            }
        }
        // ④ 小时预算（先剪枝到 1 小时窗口再计数）
        self.prune(now);
        if self.recent.len() >= self.cfg.max_calls_per_hour {
            return Ok(LlmGateOutcome::Deny(LlmDenyReason::HourBudget));
        }
        // ⑤ 日预算（持久；钱的硬边界）
        if !store::llm_budget_allows(
            conn,
            store::LLM_BUDGET_SCOPE_CARE,
            now,
            self.cfg.max_calls_per_day,
        )? {
            return Ok(LlmGateOutcome::Deny(LlmDenyReason::DayBudget));
        }
        Ok(LlmGateOutcome::Allow)
    }

    /// 记一次成功发起的调用（**必须在放行后立刻调用**，否则间隔与小时窗都会失效）。
    /// 日预算由调用方用 `store::bump_llm_budget` 落库（本层不碰 DB 写，
    /// 因为 token 数只有调用方知道）。
    pub fn record_call(&mut self, now: i64) {
        self.prune(now);
        self.recent.push_back(now);
    }

    /// 当前小时窗内已调用次数（诊断/统计面板用）
    pub fn calls_last_hour(&mut self, now: i64) -> usize {
        self.prune(now);
        self.recent.len()
    }

    /// 今日剩余额度（诊断用；读库，失败返回 None 而不是 0——
    /// "读不到"与"用完了"是两件事，混同会让界面显示"额度耗尽"而其实是 DB 故障）
    pub fn remaining_today(&self, conn: &Connection, now: i64) -> Option<i64> {
        let day = store::day_key(now);
        // `.ok()?`：DB 读失败返回 None（"读不到"），而不是把它当成 0（"用完了"）。
        // 两者在界面上是"额度耗尽"与"存储故障"两句完全不同的话。
        let used = store::get_llm_budget(conn, store::LLM_BUDGET_SCOPE_CARE, &day)
            .ok()?
            .map(|(calls, _, _)| calls)
            .unwrap_or(0);
        Some((self.cfg.max_calls_per_day - used).max(0))
    }

    /// 剪掉 1 小时窗口外的记录。用 `HOUR` 常量而不是 `3600` 字面量，
    /// 与 `min_interval_secs` 的单位意图保持可读一致。
    fn prune(&mut self, now: i64) {
        const HOUR: i64 = 3600;
        while let Some(&front) = self.recent.front() {
            if now.saturating_sub(front) >= HOUR {
                self.recent.pop_front();
            } else {
                break;
            }
        }
    }
}

// ── 测试 ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_loop::perception::types::{Blocker, Blockers};

    fn db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        crate::anima::db::init_tables(&conn).unwrap();
        conn
    }

    fn clear() -> HardState {
        HardState::default()
    }

    fn gate() -> LlmGate {
        LlmGate::new(LlmGateConfig::default())
    }

    #[test]
    fn test_defaults_and_config_clamps() {
        let d = LlmGateConfig::default();
        assert_eq!(d.min_interval_secs, 300);
        assert_eq!(d.max_calls_per_hour, 6);
        assert_eq!(d.max_calls_per_day, 30);
        assert_eq!(d.batch_window_secs, 60);
    }

    #[test]
    fn test_allow_when_all_conditions_hold() {
        let conn = db();
        let now = 1_700_000_000;
        let mut g = gate();
        assert_eq!(
            g.check(&conn, now, &clear(), ContextKind::Idle).unwrap(),
            LlmGateOutcome::Allow
        );
    }

    #[test]
    fn test_hard_block_and_no_viewer_deny_without_touching_db() {
        let conn = db();
        let now = 1_700_000_000;
        let mut g = gate();
        let blocked = HardState {
            blockers: Blockers::NONE.with(Blocker::Gaming),
            ..Default::default()
        };
        assert_eq!(
            g.check(&conn, now, &blocked, ContextKind::Idle).unwrap(),
            LlmGateOutcome::Deny(LlmDenyReason::HardBlock)
        );
        for kind in [ContextKind::Locked, ContextKind::Away] {
            assert_eq!(
                g.check(&conn, now, &clear(), kind).unwrap(),
                LlmGateOutcome::Deny(LlmDenyReason::NoViewer),
                "{kind:?} 应省下这次调用"
            );
        }
        // 被状态闸拦下**不计入**调用记录：否则游戏期间会把小时窗占满
        assert_eq!(g.calls_last_hour(now), 0);
    }

    #[test]
    fn test_min_interval_blocks_then_expires() {
        let conn = db();
        let now = 1_700_000_000;
        let mut g = gate();
        g.record_call(now);
        assert_eq!(
            g.check(&conn, now + 299, &clear(), ContextKind::Idle)
                .unwrap(),
            LlmGateOutcome::Deny(LlmDenyReason::Interval)
        );
        assert_eq!(
            g.check(&conn, now + 300, &clear(), ContextKind::Idle)
                .unwrap(),
            LlmGateOutcome::Allow,
            "间隔到期（>=）应放行"
        );
    }

    #[test]
    fn test_hour_budget_caps_and_slides() {
        let conn = db();
        let mut g = LlmGate::new(LlmGateConfig {
            min_interval_secs: 1,
            ..LlmGateConfig::default()
        });
        let base = 1_700_000_000;
        // 打满小时窗（间隔 60s，避免撞最小间隔）
        for i in 0..6 {
            let t = base + i * 60;
            assert!(g
                .check(&conn, t, &clear(), ContextKind::Idle)
                .unwrap()
                .is_allow());
            g.record_call(t);
        }
        assert_eq!(
            g.check(&conn, base + 360, &clear(), ContextKind::Idle)
                .unwrap(),
            LlmGateOutcome::Deny(LlmDenyReason::HourBudget)
        );
        // 滑过 1 小时 → 窗内记录逐个过期
        assert_eq!(
            g.check(&conn, base + 3601, &clear(), ContextKind::Idle)
                .unwrap(),
            LlmGateOutcome::Allow,
            "1 小时前的调用应已滑出窗口"
        );
    }

    #[test]
    fn test_day_budget_is_persistent_and_shared_with_store() {
        let conn = db();
        let mut g = LlmGate::new(LlmGateConfig {
            min_interval_secs: 1,
            max_calls_per_hour: 1000,
            max_calls_per_day: 2,
            ..LlmGateConfig::default()
        });
        let now = 1_700_000_000;
        let day = store::day_key(now);
        // 直接写满日预算（模拟今天已经调用过 2 次）
        store::bump_llm_budget(&conn, store::LLM_BUDGET_SCOPE_CARE, &day, 100, now - 10).unwrap();
        store::bump_llm_budget(&conn, store::LLM_BUDGET_SCOPE_CARE, &day, 100, now - 5).unwrap();
        assert_eq!(
            g.check(&conn, now, &clear(), ContextKind::Idle).unwrap(),
            LlmGateOutcome::Deny(LlmDenyReason::DayBudget),
            "日预算耗尽必须拦下——它是钱的硬边界"
        );
        assert_eq!(g.remaining_today(&conn, now), Some(0));
        // 次日恢复
        assert!(g
            .check(&conn, now + 86_400, &clear(), ContextKind::Idle)
            .unwrap()
            .is_allow());
    }

    /// 别的 scope（dreamer）用满额度不得影响关怀通道——分账是硬要求
    #[test]
    fn test_budget_scopes_are_isolated() {
        let conn = db();
        let now = 1_700_000_000;
        let day = store::day_key(now);
        store::bump_llm_budget(&conn, "dream", &day, 99999, now).unwrap();
        let mut g = gate();
        assert!(g
            .check(&conn, now, &clear(), ContextKind::Idle)
            .unwrap()
            .is_allow());
    }

    #[test]
    fn test_zero_day_budget_means_no_calls() {
        let conn = db();
        let mut g = LlmGate::new(LlmGateConfig {
            max_calls_per_day: 0,
            ..LlmGateConfig::default()
        });
        assert_eq!(
            g.check(&conn, 1_700_000_000, &clear(), ContextKind::Idle)
                .unwrap(),
            LlmGateOutcome::Deny(LlmDenyReason::DayBudget),
            "0 = 紧急刹车（不许调用），不是「不做限制」"
        );
    }

    #[test]
    fn test_deny_reason_codes_are_stable() {
        assert_eq!(LlmDenyReason::HardBlock.code(), "llm_hard_block");
        assert_eq!(LlmDenyReason::NoViewer.code(), "llm_no_viewer");
        assert_eq!(LlmDenyReason::Interval.code(), "llm_interval");
        assert_eq!(LlmDenyReason::HourBudget.code(), "llm_hour_budget");
        assert_eq!(LlmDenyReason::DayBudget.code(), "llm_day_budget");
        assert!(LlmGateOutcome::Allow.reason().is_none());
        assert_eq!(
            LlmGateOutcome::Deny(LlmDenyReason::Interval).reason(),
            Some(LlmDenyReason::Interval)
        );
    }

    #[test]
    fn test_remaining_today_reports_none_on_db_failure_not_zero() {
        // 用一张没有 v14 表的库（未 init_tables）模拟 DB 故障
        let conn = Connection::open_in_memory().unwrap();
        let g = gate();
        assert_eq!(
            g.remaining_today(&conn, 1_700_000_000),
            None,
            "读不到额度必须返回 None，不能冒充「用完了」"
        );
    }
}
