// L3 Agent 核心层 — session_loop 模块（2026-08-27 大爆炸重构后的存量子系统集合）
//
// 原单环收敛 actor「SessionLoop（EventBus → PendingQueue → Heartbeat 泵 →
// TurnExecutor → run_chat_stream）」已整体废弃，由 codex 化 runtime 取代：
//   runtime::app_server::RuntimeState（前端桥）
//     → ThreadManager → Thread → Session::submission_loop（Op 通道）
//     → run_turn → Turn Loop（`runtime::agent_loop` 编排回合与工具、`ai_chat::stream` 驱动 LLM 流）
// 事件出口：EVENT_STREAM（agent://stream，request_id = turn_id）；
// 持久化：ThreadStore（JSONL rollout + zstd）。
//
// 本模块仅保留被新 runtime / 前端命令层 / ai_chat 复用的子系统：
//   - commands             前端 tauri 命令（claim_turn/turn_poll/push_im_message/goal_*）
//                          → RuntimeState 适配（Op 提交线程 submission_loop）
//   - goal_engine          L2 目标引擎（GoalEngine/GoalStatus/GoalControlAction，
//                          归属 Session——每线程独立实例）
//   - notification_drainer 委托终态（EVENT_TASK_STATUS）→ 隐藏汇报回合合成
//                          （D8 过滤 + 模板；Op::Pump 唤醒线程 submission_loop）
//   - pending_queue        优先级去重队列（NotificationDrainer 内部复用；
//                          5s 去重 + 上限 50 限流）
//   - types                turn 级共享类型（TurnInput/TurnLimits/TurnSource/
//                          TurnParts/Registries/TurnClaimResult——ai_chat 与
//                          runtime 双侧共用）
//   - world_state          `<world>` 块收集（Anima 记忆/关系/心境 + TodoStore +
//                          GoalEngine 目标行；Session 参数化）
//   - perception           Windows 本地上下文感知与关怀系统（具身智能阶段 3）——
//                          模块子树见 perception/mod.rs；当前含 snapshot（采样与
//                          快照，阶段 2 原 env_perception 原样搬入），后续在此
//                          子树上增量落地事件泵/活动语义/评分/关怀决策/交互门

pub mod commands;
pub mod goal_checkpoint;
pub mod goal_engine;
pub mod notification_drainer;
pub mod pending_queue;
pub mod perception;
pub mod posture;
pub mod types;
pub mod world_state;

/// 兼容别名：阶段 2 的 `session_loop::env_perception` 路径。
///
/// PR-0 纯搬运（`env_perception.rs` → `perception/snapshot.rs`）时保留，使既有
/// 调用点零改动。三个调用方会在各自被触及的 PR 中迁到 `perception::snapshot::`：
/// `<crate>::session_loop::world_state`（PR-11）、`anima::spontaneous`（PR-9）、
/// 壳层 `lib.rs`（PR-13）。全部迁完后删除本别名。
pub use perception::snapshot as env_perception;
