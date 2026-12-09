// src-tauri/src/orchestrator/mod.rs
// 所属层级：L3 Agent 核心层
// 职责：编排/代理线模块声明 — ACP v1 客户端 + Claude CLI 驱动 + 进程管理 + 委托结果模型
// 对应规则：限制.md #73（文件头注释）
pub mod acp;
pub mod agent_registry;
mod briefing;
pub mod claude_cli;
pub(crate) mod cli_spawn;
pub mod commands;
pub mod delegation_client;
pub mod delegation_report;
pub mod isolation;
pub mod open_native;
pub mod process_manager;
pub mod session_store;
/// Phase 2(a) 观测：子代理 mutation 尝试账本（纯观测，不改任何判定）
pub mod subagent_attempts;
pub(crate) mod task_origin;
pub mod task_store;
pub mod transcript;
pub mod worker;
pub mod writer_coordinator;
