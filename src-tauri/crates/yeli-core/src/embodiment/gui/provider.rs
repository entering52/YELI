// CUA trait 抽象层 — 把 Win32/UIA 调用全部藏在 trait 后面（测试用假实现，
// 不碰 COM；设计 §10「测试范式」：纯函数/假实现可 CI 跑，真机只做集成验证）。

use super::model::{
    ActionPath, GuiAction, ReadExpectation, Readback, RefusalReason, TargetSpec, UiTree,
};
use super::refs::ElementBinding;

/// CUA 统一错误（结构化，不 unwrap——R2.2.1）。
#[derive(Debug, thiserror::Error)]
pub enum CuaError {
    #[error("UIA 调用失败: {0}")]
    Uia(String),
    #[error("COM 初始化失败: {0}")]
    Com(String),
    #[error("目标窗口未找到: {0:?}")]
    TargetNotFound(TargetSpec),
    #[error("键鼠注入失败: {0}")]
    Injection(String),
    #[error("回读失败: {0}")]
    Readback(String),
}

/// 决策结果（StepDecider 的输出）。
#[derive(Clone, Debug)]
pub enum Decision {
    /// 执行一个动作（随后走门→执行→回读）
    Act(GuiAction),
    /// 任务/步骤完成（由独立回读校验支撑，不信任模型自述——设计 §6.3）
    Done { summary: String },
    /// 放弃（明确失败原因）
    GiveUp { reason: String },
    /// 主动请求用户接管（模型置信度低 / 遇到强制接管场景）
    Takeover { reason: String },
}

/// 感知通道：取控件树 + 回读（唯一合法的"看见"入口）。
pub trait UiProvider: Send + Sync {
    /// 取目标窗口控件树（UIA 主路）。max_nodes 超限截断并置 truncated。
    fn capture_tree(&self, target: &TargetSpec, max_nodes: usize) -> Result<UiTree, CuaError>;

    /// 回读：重新观察目标窗口，按选择器定位元素并读取状态。
    /// selector 用生成时的 (包围盒, 名称) 匹配——ref_id 是本地方编号，
    /// 跨两次取树不稳定（设计 §5.1：先 SetValue 再读回）。
    fn read_back(
        &self,
        target: &TargetSpec,
        selector: &ReadbackSelector,
        expectation: &ReadExpectation,
    ) -> Result<Readback, CuaError>;
}

/// 回读定位器（跨取树的稳定匹配键：rect + name）。
#[derive(Clone, Debug)]
pub struct ReadbackSelector {
    pub rect: super::model::Rect,
    pub name: String,
}

/// 决策通道（Phase 0：规则/测试假实现；Phase 1 接 LLM）。
pub trait StepDecider: Send + Sync {
    /// 输入当前控件树 + 动作历史，输出下一步决策。
    /// 注意每轮都会拿到**新取的树**（设计 §6.1 纪律：不依赖历史截图存活）。
    fn decide(&self, tree: &UiTree, history: &[super::model::ActionRecord]) -> Decision;
}

/// 执行通道（UIA Pattern 优先 / SendInput 兜底）。
pub trait ActionExecutor: Send + Sync {
    /// 执行动作。返回实际路径（UiaPattern=高可靠 / CoordinateFallback=低可靠）。
    /// binding = ref 三重校验通过的元素绑定（坐标兜底的落点基准）。
    fn execute(
        &self,
        action: &GuiAction,
        target: &UiTree,
        binding: Option<&ElementBinding>,
    ) -> Result<ActionPath, CuaError>;
}

/// 用户输入空闲探测（急停/接管门共用；真实实现走 GetLastInputInfo）。
pub trait IdleProbe: Send + Sync {
    /// 距用户最后一次真实鼠标/键盘输入的秒数
    fn idle_secs(&self) -> f64;
}

/// 授权状态探测（"随时可撤销"的运行时表达：每个动作周期都会重新读取）。
pub trait AuthorizationProbe: Send + Sync {
    fn is_authorized(&self) -> bool;
}

/// Phase 0 运行时依赖束（生产装配见 uia.rs / goal_hook.rs；
/// 测试装配用本文件 tests 模块的假实现）。
pub struct CuaRuntimeDeps {
    pub provider: Box<dyn UiProvider>,
    pub decider: Box<dyn StepDecider>,
    pub executor: Box<dyn ActionExecutor>,
    pub idle: Box<dyn IdleProbe>,
    pub auth: Box<dyn AuthorizationProbe>,
    pub policy: super::safety::GuiPolicy,
}

/// 恒拒绝授权探测（默认状态：未启用）。
pub struct DisabledAuthorization;

impl AuthorizationProbe for DisabledAuthorization {
    fn is_authorized(&self) -> bool {
        false
    }
}

/// 拒绝原因转 CuaError 的桥（Refused 语义走 step.rs 的显式分支，不走 Err——
/// 拒绝是**正常业务结果**不是故障）。
pub fn refusal_to_string(r: &RefusalReason) -> String {
    r.message()
}
