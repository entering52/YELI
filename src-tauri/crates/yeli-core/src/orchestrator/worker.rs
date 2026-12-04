// yeli-core 编排层契约 re-export
// 委托协议契约类型已上移 yeli-protocol crate（2026-08-24 骨架对齐：
// 零 tauri 依赖的纯契约层，可被 A2A / headless 测试等任意 host 消费）。
// 此处保持 `crate::orchestrator::worker::X` 路径兼容——core 内部
// （process_manager / task_tools / session_loop 等）与 app 层的既有引用不变。

pub use yeli_protocol::{
    ChangeType, DelegationResult, DelegationSessionRecord, DelegationStatus, ExternalTaskHandle,
    FileChange, NativeSessionRef, OpenNativeHint, TaskBriefing, TaskStatusEvent,
};
