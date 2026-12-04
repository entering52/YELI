// runtime 协议层 — 完全照搬 codex-rs 协议骨架（2026-08-27 大爆炸重构）
// 对应 codex: protocol/src/protocol.rs（Op / EventMsg）、protocol/src/turn_input.rs。
// 职责: ThreadId/SessionId 标识、Op（任务提交操作）、ThreadEvent（EventMsg 等价物）、
//       TurnInputRequest/TurnInputMode（start_or_steer 语义）、InterAgentCommunication。
// 设计: 本模块为纯数据层——无 Tauri 依赖、无业务逻辑，可独立单测。

use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use ts_rs::TS;

use crate::ai_chat::types::{ChatRequest, TurnKind};
use crate::session_loop::types::{TurnLimits, TurnSource};

/// 线程标识（对应 codex ThreadId = conversation id）。字符串形式，前端可见。
pub type ThreadId = String;

/// 会话（= rollout 持久化会话）标识。yeli 中 session_id 即前端会话名。
pub type SessionId = String;

/// 回合标识 = 请求 id（前端 agent://stream 事件按此过滤）。
pub type TurnId = String;

/// 任务提交操作（对应 codex Op）。submission_loop 逐个串行消费。
#[derive(Debug)]
pub enum Op {
    /// 提交一个回合输入（start_or_steer 语义）。reply 返回提交结果。
    TurnInput {
        request: Box<TurnInputRequest>,
        reply: oneshot::Sender<Result<TurnInputSubmission, String>>,
    },
    /// 中断指定回合（或当前活动回合，turn_id=None）。
    Interrupt { turn_id: Option<String> },
    /// 线程间通信（子代理结果回收 / 父线程指令注入）。
    InterAgentCommunication { message: InterAgentMessage },
    /// 手动触发压缩。
    Compact,
    /// 回滚最近 N 个回合。
    ThreadRollback { num_turns: u32 },
    /// yeli 保留系统：GoalEngine 生命周期事件（confirm/cancel/pause/resume/control/分解结果/泵）。
    Goal(GoalOp),
    /// yeli 保留系统：心跳泵（目标推进 / 通知排水）。
    Pump,
    /// 关闭线程（submission_loop 退出 + rollout 落盘 + zstd）。
    Shutdown,
}

/// GoalEngine 事件载荷（原 session_loop::Event 的 goal 变体迁移）。
#[derive(Debug, Clone)]
pub enum GoalOp {
    Confirm {
        goal_id: String,
        goal: String,
        session_id: String,
    },
    ConfirmSteps {
        goal_id: String,
        steps: Option<Vec<crate::ai_chat::tools::todo::TodoItem>>,
        auto_start: bool,
    },
    Cancel {
        goal_id: String,
    },
    Pause {
        goal_id: String,
    },
    Resume {
        goal_id: String,
    },
    Control {
        action: crate::session_loop::goal_engine::GoalControlAction,
        goal_id: String,
        step_id: Option<String>,
        reason: Option<String>,
    },
    DecompositionReady {
        goal_id: String,
        steps: Vec<crate::ai_chat::tools::todo::TodoItem>,
    },
    DecompositionFailed {
        goal_id: String,
        error: String,
    },
    /// 直建目标（desktop_task 工具专用，Phase 1 第二批）：跳过 LLM 拆解——
    /// 步骤由调用方显式给定，confirm_goal + confirm_steps(auto_start=true)
    /// 一次完成。调用方须在提交本 Op 前完成 CUA 计划注册（register_cua_plan），
    /// 提交失败须撤销登记——首个 goal 状态事件的消费者会立即回读登记状态。
    ConfirmWithSteps {
        goal_id: String,
        goal: String,
        session_id: String,
        steps: Vec<crate::ai_chat::tools::todo::TodoItem>,
    },
}

/// 回合输入请求（对应 codex TurnInputRequest）。
/// 用户/IM 走 UserInput；隐藏汇报/GoalStep 走 synthesized 变体。
#[derive(Debug, Clone)]
pub enum TurnInputPayload {
    /// 前端完整 ChatRequest（用户消息；messages 仅取末条 user 消息，历史由 ContextManager 拥有）。
    ChatRequest(Box<ChatRequest>),
    /// 合成回合：IM 消息（单用户口径：仅机主本人能到达此处，
    /// `delegated` 收窄参数已于 2026-11-02 随委托路径移除）。
    ImMessage { user_id: String, content: String },
    /// 合成回合：模板指令（隐藏汇报 / 目标步骤 / 目标完成汇报）。
    Instruction {
        user_message: Option<String>,
        system_prompt_override: Option<String>,
    },
}

/// 回合输入请求。
#[derive(Debug, Clone)]
pub struct TurnInputRequest {
    pub turn_id: TurnId,
    pub session_id: SessionId,
    pub thread_id: Option<ThreadId>,
    pub turn_kind: TurnKind,
    pub source: TurnSource,
    pub payload: TurnInputPayload,
    pub limits: Option<TurnLimits>,
    /// 提交时序（rollout ordinal 用）。
    pub created_at_ms: i64,
}

/// 提交模式（对应 codex TurnInputMode）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnInputMode {
    /// 有活动回合则注入其输入队列（steer），否则开新回合（start）。
    StartOrSteer,
    /// 仅空闲时开新回合，否则排队等待。
    StartIfIdle,
}

/// 提交结果（对应 codex TurnInputSubmission）。
#[derive(Debug, Clone)]
pub enum TurnInputSubmission {
    /// 新回合已启动（steer_input 失败 → NoActiveTurn 路径）。
    Started { turn_id: TurnId },
    /// 注入运行中回合的输入队列（steer 成功）。
    Steered { turn_id: TurnId },
    /// 排队（StartIfIdle 遇到活动回合）。
    Queued,
}

/// 线程间通信（对应 codex InterAgentCommunication，裁剪加密/多方字段）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct InterAgentMessage {
    /// 发送方线程。
    pub from_thread: ThreadId,
    /// 接收方线程。
    pub to_thread: ThreadId,
    /// Result = 子代理结果回收；Instruction = 父线程指令。
    pub kind: InterAgentKind,
    pub content: String,
    /// true = 触发接收方新回合（父线程被唤醒继续推理）。
    pub trigger_turn: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InterAgentKind {
    /// 子代理结果回收（completion watcher 投递）。
    Result,
    /// 指令注入。
    Instruction,
}

/// 线程状态（对应 codex ThreadStatus）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, rename_all = "snake_case")]
pub enum ThreadStatus {
    Idle,
    Running,
    ShuttingDown,
    Closed,
}

/// 活动回合快照（codex app-server thread_state.active_turn_snapshot 的 yeli 裁剪）。
/// 粗粒度 ThreadStatus 之外的进行中回合细节（观测面: 运行中回合是谁、何时开始、
/// 什么类型——崩溃恢复 / 中断诊断 / 状态面板数据源）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct ActiveTurnSnapshot {
    pub turn_id: TurnId,
    pub session_id: SessionId,
    pub turn_kind: TurnKind,
    /// 回合来源 wire 形式（TurnSource 无 serde，存 as_wire_str 投影）。
    pub source: String,
    /// ms 时间戳（wire 为 JSON number——ts(type) 覆盖 ts-rs 的 i64→bigint 默认）。
    #[ts(type = "number")]
    pub started_at_ms: i64,
}

/// 线程状态快照（粗粒度状态 + 活动回合 + 恢复线索的单次观测）。
/// 对应 codex app-server thread_state 的观测聚合（status + active_turn_snapshot）。
/// wire camelCase（rpc.rs ThreadStatusSnapshot 响应; 仅 RPC 出口，无持久化消费方）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct ThreadStatusSnapshot {
    pub thread_id: ThreadId,
    pub status: ThreadStatus,
    /// 进行中回合（None = 空闲）。
    pub active_turn: Option<ActiveTurnSnapshot>,
    /// resume 载入的 rollout 历史中止在回合中途（崩溃/中断恢复线索；
    /// codex snapshot_turn_state.ends_mid_turn 语义）。
    pub ends_mid_turn: bool,
}

/// 线程事件（对应 codex EventMsg；映射到前端通知的单一来源）。
/// app_server 桥据此翻译为 yeli 前端事件（turn://available 等）。
#[derive(Debug, Clone)]
pub enum ThreadEvent {
    /// 线程已配置就绪（对应 SessionConfigured；首个事件契约）。
    ThreadStarted { thread_id: ThreadId },
    TurnStarted {
        thread_id: ThreadId,
        turn_id: TurnId,
        session_id: SessionId,
        source: TurnSource,
    },
    TurnComplete {
        thread_id: ThreadId,
        turn_id: TurnId,
        session_id: SessionId,
        reply_text: String,
        source: TurnSource,
        cancelled: bool,
    },
    TurnAborted {
        thread_id: ThreadId,
        turn_id: TurnId,
        reason: String,
    },
    /// 压缩完成（历史替换 + 替换历史归档）。
    ContextCompacted {
        thread_id: ThreadId,
        summary_chars: usize,
        replaced_items: usize,
    },
    /// token 用量更新（auto-compact 驱动数据源）。
    TokenCount {
        thread_id: ThreadId,
        input_tokens: u64,
        output_tokens: u64,
    },
    /// 线程关闭完成。
    ThreadClosed { thread_id: ThreadId },
    /// 事件错误（非回合级）。
    Error {
        thread_id: ThreadId,
        message: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inter_agent_message_roundtrip() {
        let msg = InterAgentMessage {
            from_thread: "t-parent".into(),
            to_thread: "t-child".into(),
            kind: InterAgentKind::Result,
            content: "完成".into(),
            trigger_turn: false,
        };
        let json = serde_json::to_string(&msg).unwrap();
        let back: InterAgentMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(back.kind, InterAgentKind::Result);
        assert_eq!(back.from_thread, "t-parent");
        assert!(!back.trigger_turn);
    }
}
