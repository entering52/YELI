//! L2 基础服务层 — 命令执行运行时（ExecRuntime）
//! 职责: 会话化命令行执行（持久 cwd）+ 一次性执行器（截断/超时转后台）+ 后台任务表 + PTY 终端
//! 规则: R2.9, R4.4.4, R8.6.4
//!
//! 三层结构（**不再有 cmd**）:
//!
//! ```text
//! ┌──────────────────────────── ExecRuntime ────────────────────────────┐
//! │ ExecBackend   backend.rs  怎么跑: GitBashBackend(默认) / PowerShellBackend │
//! │               把命令包成「命令 + cwd marker」，产出 ExecSpec            │
//! │ ExecPolicy    policy.rs   免不免确认: 单程序白名单快路径 + 始终允许落盘校验 │
//! │ ExecSession-  state.rs    会话状态: 按 session 持久 cwd（marker.rs 回收） │
//! │ State                                                                │
//! │ executor      一次性执行: UTF-8→GBK 回退解码 + 30KB 头尾截断 + 超时转后台 │
//! │ background    转后台任务表（滚动缓冲/查询/终止，exec_job 消费）          │
//! └──────────────────────────────────────────────────────────────────────┘
//! PtyService（独立 managed state）: portable-pty 终端会话 → 前端事件流（用户交互终端）
//! ```
//!
//! 后端由配置键 `exec.backend`（`git-bash` 默认 | `powershell`）选择，工具层据此互斥注入
//! `bash` 或 `shell`。拓展点:
//! - 新后端: 实现 `ExecBackend` + `ExecBackendKind` 加一支，工具层互斥注入自动适配
//! - 执行策略: `ExecSpec` 是纯数据，未来 sandbox/日志包装只改 `executor::run` 一处
//! - 后台任务: `BackgroundTasks` 与 ProcessManager（委托子代理）解耦，语义不同不合并

pub mod backend;
pub mod background;
pub mod executor;
pub mod marker;
pub mod policy;
pub mod pty;
pub mod runtime;
pub mod state;
pub mod truncate;

pub use backend::{
    backend_for, detect_git_bash, resolve_backend_kind, ExecBackend, ExecBackendKind,
    GitBashBackend, PowerShellBackend,
};
pub use background::{BackgroundStatus, BackgroundTask, BackgroundTasks};
pub use executor::{decode_output, truncate_keep_ends, ExecOutcome, ExecSpec};
pub use policy::ExecPolicy;
pub use pty::PtyService;
pub use runtime::ExecRuntime;
pub use state::ExecSessionState;
