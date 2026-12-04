//! L3 Agent 核心 — 插件系统（deepseek-harness capability seam 结构）
//!
//! 模块图（数据流）:
//! ```text
//! stream.rs ──list_tools──▶ ┌─────────────┐ ◀──register── lib.rs 装配
//! （注入工具定义）          │ ToolRegistry │                ├─ BuiltinProvider（内置工具）
//!                           │ (registry)  │                └─ PluginProvider（插件聚合）
//! tool_loop.rs ──resolve──▶ └─────────────┘
//! （分发执行）                    ▲ list/claims（实时）
//!                                │
//! PluginManager（manager）── LoadedPlugin{tools, host, hooks}
//!   ├─ PluginHost（host）── NDJSON JSON-RPC over stdio ──▶ 插件后端进程
//!   ├─ manifest（发现/校验） + permission（审批/授权）
//!   └─ hook 总线: tool.pre_execute(deny) / tool.post_execute(改写)
//! ```
//!
//! 装配（lib.rs setup）: ToolRegistry.manage + register(builtin/plugin) +
//! Arc<PluginManager>.manage + load_all(启动加载已启用插件)。
//! 规则: R3.3.1（注册表统一管理）, R3.3.2（权限 fail-closed）, R8.6.4

pub mod builtin;
pub mod host;
pub mod manager;
pub mod manifest;
pub mod permission;
pub mod protocol;
pub mod registry;
pub mod types;

pub use manager::{PluginInfo, PluginManager, PluginProvider};
pub use manifest::PluginManifest;
pub use registry::{ToolRegistry, PRIORITY_BUILTIN, PRIORITY_PLUGIN};
pub use types::{ToolExecCtx, ToolProvider};
