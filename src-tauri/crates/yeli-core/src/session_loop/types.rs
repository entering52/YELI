// L3 Agent 核心层 — SessionLoop 共享类型（prewire：接口锁定，行为由并行 agent 实现）
// 职责: TurnLimits / TurnInput / TurnOutcome / TurnSource / claim_turn 返回类型
// 规则: R2.7.1（wire 类型 serde 与 ts 成对）, R8.6.4（文件头注释）

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use ts_rs::TS;

use crate::ai_chat::types::{CancelToken, ChatRequest, TurnKind};

/// 回合执行限制（隐藏回合 = Some(3轮 / 60s)；GoalStep = 普通轮数 + 10min + task_wait_exempt）。
/// Phase 1 仅 `max_rounds` 生效（覆盖 `ai.tool.maxRounds` 配置读取）；
/// `max_duration` 的 timeout 包裹由 agent A 实现；`task_wait_exempt` 由 L2 agent 实现。
#[derive(Clone, Debug, PartialEq)]
pub struct TurnLimits {
    /// 最大工具反馈轮数覆盖（None = 走配置 `ai.tool.maxRounds`，默认 500）
    pub max_rounds: Option<u32>,
    /// 回合总时长上限（Phase 1 不做 timeout 包裹，agent A 做）
    pub max_duration: Option<Duration>,
    /// L2 GoalStep：`task action=wait` 等待子代理的时间不计入 max_duration（Phase 1 恒 false）
    pub task_wait_exempt: bool,
}

impl TurnLimits {
    pub fn new(
        max_rounds: Option<u32>,
        max_duration: Option<Duration>,
        task_wait_exempt: bool,
    ) -> Self {
        Self {
            max_rounds,
            max_duration,
            task_wait_exempt,
        }
    }

    /// 根据 TurnKind 创建带默认超时的 TurnLimits。
    /// 如果 max_duration 为 None，自动应用 turn_kind 的默认超时。
    pub fn with_defaults(
        turn_kind: &TurnKind,
        max_rounds: Option<u32>,
        max_duration: Option<Duration>,
        task_wait_exempt: bool,
    ) -> Self {
        let duration =
            max_duration.unwrap_or_else(|| Duration::from_secs(turn_kind.default_timeout_secs()));
        Self {
            max_rounds,
            max_duration: Some(duration),
            task_wait_exempt,
        }
    }
}

/// 回合来源（最小变体枚举，agent B 扩展；事件 payload 中表现为 String）。
#[derive(Clone, Debug, PartialEq)]
pub enum TurnSource {
    /// 委托任务终态汇报（携带 deleg task_id）
    Notification(String),
    /// 前端用户消息（StartChatStream 交接入队）
    UserMessage,
    /// IM 渠道用户消息（1d push_im_message）
    ImMessage,
    /// L2 目标完成/暂停汇报（GoalCompletionReport）
    GoalCompletion,
    /// L2 目标步骤执行（GoalStep 静默回合）
    GoalStep,
    /// 环境感知观察回合（具身阶段 2 · PR2；ProactiveEngine 规则命中触发）
    Perception,
}

impl TurnSource {
    /// 事件 payload 用的字符串表示（`turn://available` / `turn://completed` 的 source 字段）
    pub fn as_wire_str(&self) -> String {
        match self {
            TurnSource::Notification(id) => format!("notification:{id}"),
            TurnSource::UserMessage => "user_message".into(),
            TurnSource::ImMessage => "im_message".into(),
            TurnSource::GoalCompletion => "goal_completion".into(),
            TurnSource::GoalStep => "goal_step".into(),
            TurnSource::Perception => "perception".into(),
        }
    }
}

/// TurnExecutor 输入（SessionLoop actor 内构造，经队列调度）。
#[derive(Clone, Debug)]
pub struct TurnInput {
    /// 回合唯一 ID。用户消息 = `request.request_id`（前端流事件按此过滤）；
    /// 隐藏汇报 = uuid v4。复用为 `turn://available` / `turn://completed` 的 turn_id。
    pub turn_id: String,
    pub session_id: String,
    pub turn_kind: TurnKind,
    pub source: TurnSource,
    pub user_message: Option<String>,
    /// 隐藏汇报模板（Success/Failed/CancelledBySystem/Timeout 四态）；
    /// 经 TurnExecutor 拼入 system 消息前端位（隐藏汇报为操作指令 user 消息）。
    /// （原 delegated IM 收窄用法已于 2026-11-02 随单用户口径移除。）
    pub system_prompt_override: Option<String>,
    pub turn_limits: Option<TurnLimits>,
    /// 用户消息交接携带的完整 ChatRequest（§9.2 StartChatStream 投递）；
    /// 隐藏汇报 / IM 消息为 None，由 TurnExecutor 自行构造。
    pub request: Option<ChatRequest>,
}

/// TurnExecutor 输出（`run_chat_stream` 薄包装的返回汇总）。
#[derive(Clone, Debug, Default)]
pub struct TurnOutcome {
    pub reply_text: String,
    /// 工具调用摘要（Phase 1 可空）
    pub tool_calls: Vec<String>,
    pub cancelled: bool,
    /// L2：回合执行错误（网络/LLM/provider 失败）。None = 正常完成。
    /// GoalStep 成功/失败判定依赖此字段——仅 `reply_text` 无法区分「完成」与「失败」。
    pub error: Option<String>,
    /// 回合级观测警告（Phase 3 a 档，2026-09-19）。
    ///
    /// 目前唯一产出来源：`runtime::verify::unverified_mutation_warning`——
    /// "本回合有文件改动但没跑过任何验证命令"。**只是观测**。
    ///
    /// ⚠️ **无任何判定消费方**（不参与 `error` / `cancelled` 的语义，不进 GoalEngine）。
    /// 唯一读点是 `handle_turn_end` 的 `tracing::warn!`（**不得**改用 `emit_log`——
    /// 那会 `app.emit` 全局广播给前端 Console，不是零行为）。
    /// 是否让它降级 GoalEngine 的步骤成功判定 = **独立产品决策 D6**，未拍板前不得做。
    ///
    /// 本结构**无 `#[ts(export)]`、无 `Serialize`** ⇒ 不跨 IPC，新增字段前端零改动。
    pub warnings: Vec<String>,
}

/// 可暂停计时器（L2 GoalStep `task_wait_exempt`：`task action=wait` 等待子代理的时间不计入
/// `max_duration`）。`pause()` / `resume()` 由 task action=wait 工具在执行期间调用；`is_expired()`
/// 由 tool_loop 在回合边界检查（替换整回合 `tokio::time::timeout` 的语义，wave1 Minor 标注）。
///
/// 单 actor 串行下同一时刻至多一个活跃计时器；经 `TurnTimerRegistry`（app managed state）按
/// request_id 注册/注销，task action=wait 无需深管线传参即可 pause/resume。
#[derive(Clone, Debug)]
pub struct PausableTimer {
    inner: Arc<std::sync::Mutex<TimerInner>>,
}

#[derive(Debug)]
struct TimerInner {
    started: Instant,
    max: Duration,
    paused_total: Duration,
    pause_since: Option<Instant>,
}

impl PausableTimer {
    pub fn new(max: Duration) -> Self {
        Self {
            inner: Arc::new(std::sync::Mutex::new(TimerInner {
                started: Instant::now(),
                max,
                paused_total: Duration::ZERO,
                pause_since: None,
            })),
        }
    }

    /// 暂停计时（task action=wait 等待期间）。幂等。
    pub fn pause(&self) {
        if let Ok(mut inner) = self.inner.lock() {
            if inner.pause_since.is_none() {
                inner.pause_since = Some(Instant::now());
            }
        }
    }

    /// 恢复计时（task action=wait 结束）。幂等。
    pub fn resume(&self) {
        if let Ok(mut inner) = self.inner.lock() {
            if let Some(since) = inner.pause_since.take() {
                inner.paused_total += since.elapsed();
            }
        }
    }

    pub fn is_paused(&self) -> bool {
        self.inner
            .lock()
            .map(|inner| inner.pause_since.is_some())
            .unwrap_or(false)
    }

    /// 已到期（排除暂停时间的有效经过 ≥ max）。
    pub fn is_expired(&self) -> bool {
        self.inner
            .lock()
            .map(|inner| {
                let base = inner.started + inner.max;
                if let Some(since) = inner.pause_since {
                    // 暂停中：计时冻结在 pause_since（进入暂停前的有效经过）
                    since - inner.paused_total >= base
                } else {
                    Instant::now() - inner.paused_total >= base
                }
            })
            .unwrap_or(false)
    }

    /// 剩余有效时长（≤0 视为已到期；暂停中冻结在 pause_since）。
    pub fn remaining(&self) -> Duration {
        self.inner
            .lock()
            .map(|inner| {
                let base = inner.started + inner.max;
                let effective = if let Some(since) = inner.pause_since {
                    since - inner.paused_total
                } else {
                    Instant::now() - inner.paused_total
                };
                base.saturating_duration_since(effective)
            })
            .unwrap_or(Duration::ZERO)
    }
}

/// 运行中回合可暂停计时器注册表（按 request_id/turn_id 键）。多会话并发架构：
/// tool_loop 边界检查 + task action=wait pause/resume 共用。task action=wait 按 session_id 调用
/// pause_for_session/resume_for_session（内部通过 session_to_turn 映射查找对应 turn_id）。
#[derive(Clone, Default)]
pub struct TurnTimerRegistry {
    inner: Arc<std::sync::Mutex<HashMap<String, PausableTimer>>>,
    session_to_turn: Arc<std::sync::Mutex<HashMap<String, String>>>,
}

/// RAII guard for TurnTimerRegistry - 自动注销计时器，防止泄漏。
pub struct TurnTimerGuard {
    registry: TurnTimerRegistry,
    request_id: String,
    session_id: String,
}

impl TurnTimerGuard {
    pub fn new(registry: TurnTimerRegistry, request_id: String, session_id: String) -> Self {
        Self {
            registry,
            request_id,
            session_id,
        }
    }
}

impl Drop for TurnTimerGuard {
    fn drop(&mut self) {
        self.registry
            .unregister_with_session(&self.request_id, &self.session_id);
        tracing::debug!(
            "TurnTimerGuard dropped: auto-unregistered timer for request_id={}, session_id={}",
            self.request_id,
            self.session_id
        );
    }
}

impl TurnTimerRegistry {
    /// 注册计时器并返回 RAII guard（推荐用法，自动注销）。
    pub fn register_with_guard(
        &self,
        request_id: String,
        session_id: String,
        timer: PausableTimer,
    ) -> TurnTimerGuard {
        self.register_with_session(request_id.clone(), session_id.clone(), timer);
        TurnTimerGuard::new(self.clone(), request_id, session_id)
    }

    pub fn register(&self, request_id: String, timer: PausableTimer) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.insert(request_id, timer);
        }
    }

    /// 回合开始：注册计时器并建立 session_id → turn_id 映射（供 task action=wait 使用）。
    pub fn register_with_session(
        &self,
        request_id: String,
        session_id: String,
        timer: PausableTimer,
    ) {
        self.register(request_id.clone(), timer);
        if let Ok(mut mapping) = self.session_to_turn.lock() {
            mapping.insert(session_id, request_id);
        }
    }

    pub fn unregister(&self, request_id: &str) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.remove(request_id);
        }
    }

    /// 回合结束：注销计时器并清除 session_id 映射。
    /// M1 修复：session 映射 compare-and-remove（同 TurnCancelRegistry::unregister）。
    pub fn unregister_with_session(&self, request_id: &str, session_id: &str) {
        self.unregister(request_id);
        if let Ok(mut mapping) = self.session_to_turn.lock() {
            if mapping
                .get(session_id)
                .map(|t| t == request_id)
                .unwrap_or(false)
            {
                mapping.remove(session_id);
            }
        }
    }

    pub fn get(&self, request_id: &str) -> Option<PausableTimer> {
        self.inner
            .lock()
            .ok()
            .and_then(|g| g.get(request_id).cloned())
    }

    pub fn is_expired(&self, request_id: &str) -> bool {
        self.get(request_id)
            .map(|t| t.is_expired())
            .unwrap_or(false)
    }

    /// task action=wait 用：暂停指定 session 的活跃回合计时器（无映射时静默失败）。
    pub fn pause_for_session(&self, session_id: &str) {
        let turn_id = {
            self.session_to_turn
                .lock()
                .ok()
                .and_then(|g| g.get(session_id).cloned())
        };
        if let Some(tid) = turn_id {
            if let Some(timer) = self.get(&tid) {
                timer.pause();
            }
        }
    }

    /// task action=wait 用：恢复指定 session 的活跃回合计时器（无映射时静默失败）。
    pub fn resume_for_session(&self, session_id: &str) {
        let turn_id = {
            self.session_to_turn
                .lock()
                .ok()
                .and_then(|g| g.get(session_id).cloned())
        };
        if let Some(tid) = turn_id {
            if let Some(timer) = self.get(&tid) {
                timer.resume();
            }
        }
    }
}

/// 回合取消令牌注册表（按 turn_id 键；app managed state）。双 lane 抢占（2026-08-25）：
/// 用户消息到达时 SessionLoop 对运行中 GoalStep 回合调 `cancel.cancel()`——
/// tool_loop 批边界 / LLM 轮间可感知，但 `task action=wait` 等待循环（最长 240s）不持
/// cancel 引用也无 request_id，无法深管线传参。
///
/// 按 turn_id 键（镜像 `ToolCallRegistry` / `TurnPartsRegistry` 的 `read_clear(&turn_id)` 模式）：
/// TurnExecutor / Session 回合开始 `register(turn_id, token)`、结束 `unregister(&turn_id)`；
/// task action=wait 500ms 轮询 `is_cancelled_for_session(session_id)`，抢占到达即中止等待（**必须**先
/// `resume_for_session(session_id)` 再返回，否则回合计时器永久暂停泄漏）。
///
/// 多会话并发：各 session 的回合按 turn_id 独立键，互不干扰。未 manage 时 try_state None →
/// task action=wait 不检查取消（安全降级 = 旧行为）。
#[derive(Clone, Default)]
pub struct TurnCancelRegistry {
    tokens: Arc<std::sync::Mutex<HashMap<String, CancelToken>>>,
    session_to_turn: Arc<std::sync::Mutex<HashMap<String, String>>>,
}

/// RAII guard for TurnCancelRegistry - 自动注销取消令牌，防止泄漏。
pub struct TurnCancelGuard {
    registry: TurnCancelRegistry,
    turn_id: String,
    session_id: String,
}

impl TurnCancelGuard {
    pub fn new(registry: TurnCancelRegistry, turn_id: String, session_id: String) -> Self {
        Self {
            registry,
            turn_id,
            session_id,
        }
    }
}

impl Drop for TurnCancelGuard {
    fn drop(&mut self) {
        self.registry.unregister(&self.turn_id, &self.session_id);
        tracing::debug!(
            "TurnCancelGuard dropped: auto-unregistered token for turn_id={}, session_id={}",
            self.turn_id,
            self.session_id
        );
    }
}

impl TurnCancelRegistry {
    /// 注册取消令牌并返回 RAII guard（推荐用法，自动注销）。
    pub fn register_with_guard(
        &self,
        turn_id: String,
        session_id: String,
        token: CancelToken,
    ) -> TurnCancelGuard {
        self.register(turn_id.clone(), session_id.clone(), token);
        TurnCancelGuard::new(self.clone(), turn_id, session_id)
    }

    /// 回合开始：登记取消令牌（按 turn_id 键）。
    pub fn register(&self, turn_id: String, session_id: String, token: CancelToken) {
        if let Ok(mut tokens) = self.tokens.lock() {
            tokens.insert(turn_id.clone(), token);
        }
        if let Ok(mut mapping) = self.session_to_turn.lock() {
            mapping.insert(session_id, turn_id);
        }
    }

    /// 回合结束：清除该 turn_id 的令牌和 session_id 映射。
    /// M1 修复：session 映射 compare-and-remove——仅当仍指向本回合时才删，
    /// 防止旧回合迟到注销删掉新回合刚建立的映射。
    pub fn unregister(&self, turn_id: &str, session_id: &str) {
        if let Ok(mut tokens) = self.tokens.lock() {
            tokens.remove(turn_id);
        }
        if let Ok(mut mapping) = self.session_to_turn.lock() {
            if mapping
                .get(session_id)
                .map(|t| t == turn_id)
                .unwrap_or(false)
            {
                mapping.remove(session_id);
            }
        }
    }

    /// 按 turn_id 查询取消状态（内部/测试用）。
    pub fn is_cancelled(&self, turn_id: &str) -> bool {
        self.tokens
            .lock()
            .ok()
            .and_then(|g| g.get(turn_id).map(|t| t.is_cancelled()))
            .unwrap_or(false)
    }

    /// task action=wait 用：按 session_id 查询当前活跃回合是否已取消（无映射 / 无令牌 = 未取消）。
    pub fn is_cancelled_for_session(&self, session_id: &str) -> bool {
        let turn_id = {
            self.session_to_turn
                .lock()
                .ok()
                .and_then(|g| g.get(session_id).cloned())
        };
        if let Some(tid) = turn_id {
            self.is_cancelled(&tid)
        } else {
            false
        }
    }
}

/// 回合内实际调用的工具名序列注册表（按 request_id 键；I1 stationarity 采集）。
/// 工具循环每次执行一个工具时 `add(request_id, name)`；TurnExecutor 在回合结束
/// `read_clear(request_id)` 填充 `TurnOutcome.tool_calls`，供 GoalEngine `record_tool_sequence`
/// 计算工具序列指纹（goal 级 stationarity：4 停 / 8 提醒 / 16 硬停）。
/// 单 actor 串行，同一时刻至多一个活跃回合；未 manage 时 try_state None → 不采集（安全降级）。
#[derive(Clone, Default)]
pub struct ToolCallRegistry {
    inner: Arc<std::sync::Mutex<HashMap<String, Vec<String>>>>,
}

impl ToolCallRegistry {
    pub fn add(&self, request_id: &str, name: String) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.entry(request_id.to_string()).or_default().push(name);
        }
    }

    /// 读取并清空（回合结束一次性取用；幂等——二次调用返回空）。
    pub fn read_clear(&self, request_id: &str) -> Vec<String> {
        self.inner
            .lock()
            .ok()
            .and_then(|mut inner| inner.remove(request_id))
            .unwrap_or_default()
    }
}

// ── 回合 parts 素材收集（2026-08-15 架构修正：回合结束写 chat_history 移回 Rust 侧，
//    R3.1.3「回合结束：写入消息表」——落库不再依赖前端认领结果）──
// 收集时机 = emit 层（`ai_chat::stream::model_step` —— 初始采样用主路径参数组、反馈轮用
//   反馈参数组各跑一次；2026-09-19 刀 3 之前是 `stream_response_with_emit` +
//   `consume_feedback_stream` 两份手抄实现，已合并）：
//   TextDelta 到达 → add_text（维护累计文本长度）
//   ReasoningStart 到达 → start_reasoning；ReasoningDelta 到达 → add_reasoning
//   ToolCall 发射 → mark_tool（offset = 当前累计文本长度，即该工具在最终文本中的位置）
//   ToolResult/ToolError 发射 → finish_tool（status/detail）
// 回合完成时 read_clear → 落库模块重建 ChatPart[]（text 段按 offset 切分 + tool 段 + reasoning）。

/// 回合 parts 素材（按 request_id 键）
#[derive(Clone, Default)]
pub struct TurnParts {
    /// 已发射文本总长度（初始流 + 反馈轮累计，emit 层维护）
    pub text_len: usize,
    /// 工具调用标记（顺序 = 调用顺序；offset = 调用时累计文本长度）
    pub marks: Vec<ToolMark>,
    /// 按发生顺序收集的思考段（连续 ReasoningDelta 只在同一段内累积）
    pub reasoning: Vec<ReasoningMark>,
}

/// 思考段标记（正文位置相同时，以此前工具数量区分工具前后）。
#[derive(Clone)]
pub struct ReasoningMark {
    pub text: String,
    /// 思考开始时已发射文本的字节长度
    pub offset: usize,
    /// 思考开始时已登记的工具数量（包含 running 工具）
    pub tools_before: usize,
}

/// 工具调用标记（落库时重建 tool part）
#[derive(Clone)]
pub struct ToolMark {
    pub id: String,
    pub name: String,
    pub args: String,
    /// 调用时已发射文本长度（在最终 reply_text 中的位置）
    pub offset: usize,
    /// "done" | "failed"
    pub status: String,
    pub detail: String,
}

/// 回合 parts 素材注册表（按 request_id 键；单 actor 串行，同一时刻至多一个活跃回合；
/// 未 manage 时 try_state None → 不收集，落库退化为纯文本（安全降级））。
#[derive(Clone, Default)]
pub struct TurnPartsRegistry {
    inner: Arc<std::sync::Mutex<HashMap<String, TurnParts>>>,
}

impl TurnPartsRegistry {
    pub fn add_text(&self, request_id: &str, delta: &str) {
        if let Ok(mut inner) = self.inner.lock() {
            if let Some(p) = inner.get_mut(request_id) {
                p.text_len += delta.len();
            } else {
                inner.insert(
                    request_id.to_string(),
                    TurnParts {
                        text_len: delta.len(),
                        ..Default::default()
                    },
                );
            }
        }
    }

    /// 显式 Start 总是新建段，即使前一段与它位于相同正文/工具位置。
    pub fn start_reasoning(&self, request_id: &str) {
        if let Ok(mut inner) = self.inner.lock() {
            let p = inner.entry(request_id.to_string()).or_default();
            p.reasoning.push(ReasoningMark {
                text: String::new(),
                offset: p.text_len,
                tools_before: p.marks.len(),
            });
        }
    }

    pub fn add_reasoning(&self, request_id: &str, delta: &str) {
        if let Ok(mut inner) = self.inner.lock() {
            let p = inner.entry(request_id.to_string()).or_default();
            if let Some(last) = p.reasoning.last_mut() {
                if last.offset == p.text_len && last.tools_before == p.marks.len() {
                    last.text.push_str(delta);
                    return;
                }
            }
            p.reasoning.push(ReasoningMark {
                text: delta.to_string(),
                offset: p.text_len,
                tools_before: p.marks.len(),
            });
        }
    }

    /// 工具调用发射：记录调用时的累计文本长度（= 该工具在最终文本中的位置）
    pub fn mark_tool(&self, request_id: &str, id: &str, name: &str, args: &str) {
        if let Ok(mut inner) = self.inner.lock() {
            let p = inner.entry(request_id.to_string()).or_default();
            p.marks.push(ToolMark {
                id: id.to_string(),
                name: name.to_string(),
                args: args.to_string(),
                offset: p.text_len,
                status: "running".into(),
                detail: String::new(),
            });
        }
    }

    pub fn finish_tool(&self, request_id: &str, id: &str, status: &str, detail: &str) {
        if let Ok(mut inner) = self.inner.lock() {
            if let Some(p) = inner.get_mut(request_id) {
                if let Some(m) = p.marks.iter_mut().find(|m| m.id == id) {
                    m.status = status.to_string();
                    m.detail = detail.to_string();
                }
            }
        }
    }

    /// 读取并清空（回合结束一次性取用；幂等——二次调用返回 None）。
    pub fn read_clear(&self, request_id: &str) -> Option<TurnParts> {
        self.inner
            .lock()
            .ok()
            .and_then(|mut inner| inner.remove(request_id))
    }
}

/// `claim_turn` 返回（1c 渲染交接协议；wire camelCase，agent C 消费）。
///
/// 拒绝语义契约（与 commands.rs 文件头注释一致，agent B 实现时遵守）：
/// - 预期拒绝（turn 不存在 / 已认领【先到先得】/ 已过期）→ `accepted: false, reason: Some(原因), mode: ""`
/// - 成功 → `accepted: true, mode: "live" | "retrofill"`，live 带 partial_text、retrofill 带 full_text + context
/// - 硬错误不经过本结构——命令直接返回 `Err(String)`。
#[derive(Clone, serde::Serialize, serde::Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct TurnClaimResult {
    pub accepted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "string | null")]
    pub reason: Option<String>,
    /// "live" | "retrofill"
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "string | null")]
    pub partial_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "string | null")]
    pub full_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "string | null")]
    pub context: Option<String>,
}

/// `turn_poll` 返回（该 session 未认领 turns，D3/D13：retrofill 不播 TTS）。
#[derive(Clone, serde::Serialize, serde::Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct UnclaimedTurn {
    pub turn_id: String,
    pub session_id: String,
    pub full_text: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pausable_timer_pause_exempts_time() {
        let timer = PausableTimer::new(Duration::from_millis(60));
        // 暂停期间流逝的时间不计入
        timer.pause();
        std::thread::sleep(Duration::from_millis(100));
        assert!(!timer.is_expired(), "暂停期间不应到期");
        assert!(timer.is_paused());
        timer.resume();
        // 恢复后 60ms 到期
        std::thread::sleep(Duration::from_millis(120));
        assert!(timer.is_expired(), "恢复后应在预算内到期");
        assert!(!timer.is_paused());
    }

    #[test]
    fn test_pausable_timer_remaining_after_pause() {
        let timer = PausableTimer::new(Duration::from_secs(1));
        timer.pause();
        std::thread::sleep(Duration::from_millis(200));
        let remaining = timer.remaining();
        assert!(
            remaining > Duration::from_millis(900),
            "暂停 200ms 后剩余应接近 1s，实际 {remaining:?}"
        );
        timer.resume();
    }

    #[test]
    fn test_pausable_timer_pause_resume_idempotent() {
        let timer = PausableTimer::new(Duration::from_secs(1));
        timer.pause();
        timer.pause(); // 幂等
        assert!(timer.is_paused());
        timer.resume();
        timer.resume(); // 幂等
        assert!(!timer.is_paused());
    }

    #[test]
    fn test_timer_registry_register_unregister() {
        let reg = TurnTimerRegistry::default();
        let timer = PausableTimer::new(Duration::from_secs(1));
        reg.register("req-1".into(), timer);
        assert!(reg.get("req-1").is_some());
        assert!(!reg.is_expired("req-1"));
        reg.unregister("req-1");
        assert!(reg.get("req-1").is_none());
    }

    #[test]
    fn test_timer_registry_pause_resume_for_session() {
        let reg = TurnTimerRegistry::default();
        let timer = PausableTimer::new(Duration::from_millis(50));
        reg.register_with_session("req-1".into(), "sess-1".into(), timer);
        reg.pause_for_session("sess-1");
        std::thread::sleep(Duration::from_millis(100));
        assert!(!reg.is_expired("req-1"), "pause_for_session 后不应到期");
        reg.resume_for_session("sess-1");
        std::thread::sleep(Duration::from_millis(120));
        assert!(reg.is_expired("req-1"), "resume_for_session 后应到期");
    }

    // ── TurnCancelRegistry（双 lane 抢占：task action=wait 感知回合取消）──

    #[test]
    fn test_turn_cancel_registry_lifecycle() {
        let reg = TurnCancelRegistry::default();
        assert!(!reg.is_cancelled_for_session("sess-1"), "无令牌 = 未取消");
        let token = CancelToken::new();
        reg.register("turn-1".into(), "sess-1".into(), token.clone());
        assert!(!reg.is_cancelled_for_session("sess-1"));
        token.cancel();
        assert!(reg.is_cancelled_for_session("sess-1"), "令牌取消后应感知");
        reg.unregister("turn-1", "sess-1");
        assert!(
            !reg.is_cancelled_for_session("sess-1"),
            "清除后不得误判下一回合"
        );
    }

    // ── ToolCallRegistry（I1 stationarity 采集）──

    #[test]
    fn test_tool_call_registry_add_read_clear() {
        let reg = ToolCallRegistry::default();
        reg.add("req-1", "read".into());
        reg.add("req-1", "bash".into());
        assert_eq!(reg.read_clear("req-1"), vec!["read", "bash"]);
        // 幂等：二次读取返回空
        assert!(reg.read_clear("req-1").is_empty());
        // 不同 request_id 隔离
        reg.add("req-2", "grep".into());
        assert_eq!(reg.read_clear("req-2"), vec!["grep"]);
    }
}
