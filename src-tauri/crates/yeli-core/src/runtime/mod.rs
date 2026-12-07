// runtime — agent 循环核心（完全照搬 codex-rs 分层，2026-08-27）
// 对应 codex: core/src/codex_thread.rs（Session/Thread）+ thread_manager.rs（ThreadManager）
// + agent/control.rs（AgentControl 子代理）+ session 模块（submission_loop/run_turn）
// + app-server/src（前端桥层）。
//
// 分层（自底向上）:
//   protocol.rs   — Op / ThreadEvent / ThreadId / InterAgentMessage（进程内契约）
//   history.rs    — RolloutItem / ResponseItem / CompactedItem（持久化数据模型）
//   rollout.rs    — JSONL 记录器 + zstd 收口压缩（对应 codex rollout crate）
//   thread_store.rs — ThreadStore trait + LocalThreadStore（rollout 主真相 + SQLite 索引）
//   context.rs    — ContextManager（内存历史 + token 预算 + auto-compact 触发）
//   meter.rs      — TurnMeter（Per-turn Meter：上下文占用 + 上轮/本窗口消耗 → dynamic_tail 的 `[meter]` 行）
//   compact.rs    — 压缩执行（replacement_history + 压缩后 lookup）
//   turn.rs       — run_turn（单回合循环: 采样→工具→反馈→完成）
//   turn_context.rs — TurnContext（per-turn provider/auth/workspace/persona 回合快照）
//   tool_router.rs — ToolRouter（动态 registry + ToolExposure + model_visible_specs）
//   session.rs    — Session（submission_loop 心跳泵 + Op 分发 + 委托/IM/目标编排）
//   thread.rs     — Thread 包装 + ThreadManager（多线程生命周期 + fork）
//   agent_control.rs — 子代理 child thread 生命周期 + InterAgent 通信
//   app_server.rs — RuntimeState（前端桥: session↔thread 映射 + 命令提交面）
//   migrate.rs    — chat_history DB → rollout 一次性迁移（对应 codex session_importer）
//   agent_loop.rs — Agent Loop（工具循环 + 批执行 + 反馈轮；2026-09-17 从 ai_chat/tool_loop.rs 迁入）
//
// 与既有系统关系（保留不动）: anima 记忆/WorldState、orchestrator 委托、im 网关、
// tts/stt、主题、live2d —— runtime 负责「回合驱动」。
//
// 2026-09-17 边界变更：Agent Loop 原在 `ai_chat/tool_loop.rs`，现与 thread/turn/rollout/
// app_server 同层（循环就是回合驱动的一部分）。ai_chat 保留 provider 协议与 SSE 解析
// （stream.rs）以及 42 项工具实现（tools/）。

pub mod agent_control;
pub mod agent_loop;
pub mod app_server;
pub mod budget;
pub mod cancel_repair;
pub mod compact;
pub mod context;
pub mod cua_goal;
pub mod history;
pub mod hooks;
pub mod mcp_connection;
pub mod meter;
pub mod migrate;
pub mod protocol;
pub mod rollout;
pub mod session;
pub mod thread;
pub mod thread_store;
pub mod tool_router;
pub mod turn;
pub mod turn_begin;
pub mod turn_context;
pub mod verify;
