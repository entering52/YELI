// CUA GUI 子模块 — 公共出口
// 分层：model（数据）/ provider（trait 抽象）/ refs（ref 表）/ safety（纯函数拒绝面）/
//       step（原子四步 + 急停/接管）/ goal_hook（GoalEngine 桥接）/
//       uia（IUIAutomation 真实实现，唯一使用 windows crate 的文件）/
//       action（SendInput 兜底 + 急停热键，走 windows-sys）/
//       decider（LLM 决策器）/ deps（生产装配）

pub mod action;
pub mod decider;
pub mod deps;
pub mod goal_hook;
pub mod model;
pub mod provider;
pub mod refs;
pub mod safety;
pub mod step;
pub mod uia;

pub use decider::LlmStepDecider;
pub use deps::production_deps;
pub use goal_hook::{drive_goal, CuaStepPlan, DriveOutcome};
pub use model::{
    ActionPath, ActionRecord, GuiAction, GuiActionKind, ReadExpectation, Readback, Rect,
    RefusalReason, Reliability, TargetSpec, UiNode, UiTree,
};
pub use provider::{
    ActionExecutor, AuthorizationProbe, CuaError, CuaRuntimeDeps, Decision, IdleProbe,
    ReadbackSelector, StepDecider,
};
pub use refs::{ElementBinding, RefError, RefTable};
pub use safety::{ActionBudget, GuiPolicy};
pub use step::{run_atomic_step, AtomicStepOutcome, EmergencyStop, StepPhase};
pub use uia::{WinIdleProbe, WindowsActionExecutor, WindowsUiProvider};

/// 配置键（agent 可经 config 工具写入——凭据隔离模式下除敏感凭据外均可配置；
/// 总开关与白名单默认关闭/为空，授权仍由 `embodiment.gui.enabled` 与 allowed_apps 把关）。
pub const CFG_ENABLED: &str = "embodiment.gui.enabled";
pub const CFG_ALLOWED_APPS: &str = "embodiment.gui.allowed_apps";
pub const CFG_BLOCKED_APPS: &str = "embodiment.gui.blocked_apps";
pub const CFG_MAX_ACTIONS: &str = "embodiment.gui.max_actions_per_turn";
pub const CFG_REF_TTL: &str = "embodiment.gui.ref_ttl_secs";
