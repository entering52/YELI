// src-tauri/src/orchestrator/acp/mod.rs
// 所属层级：L3 Agent 核心层
// 职责：ACP v1 客户端核心模块入口 — 模块声明 + 对外 re-export 关键类型（阶段 C 直接消费）
// 对应规则：规则.md R8.6.4；限制.md #73（文件头注释）

pub mod client;
pub mod frame;
pub mod permission_asker;
pub mod permissions;
#[cfg(test)]
pub mod smoke;
pub mod types; // 阶段 E：真实 opencode 互通验证（默认 #[ignore]，手动运行）

// ─── 对外 re-export（阶段 C 按此消费）────────────────────────────
pub use client::AcpClient;
pub use frame::{AcpTransport, FrameError};
pub use permission_asker::ConfirmPopupPermissionAsker;
pub use permissions::{ApprovalMode, PermissionAsker, PermissionPolicy};
pub use types::{
    ContentBlock, ContentChunk, EnvVariable, McpServerConfig, PermissionOption,
    PermissionOptionKind, Plan, PromptResponse, RawMessage, ReadTextFileRequest, RequestId,
    RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse,
    SessionNotification, SessionUpdate, StopReason, ToolCall, ToolCallUpdate, WriteTextFileRequest,
};
