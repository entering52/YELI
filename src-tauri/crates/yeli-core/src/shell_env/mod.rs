//! L2 基础服务层 — Shell 环境
//! 职责: 会话化 shell 执行（持久 cwd/env）+ 一次性执行器（截断/超时转后台）+ PTY 终端
//! 规则: R2.9, R4.4.4, R8.6.4
//!
//! 架构（参考 grok-build executor/session 分离 + opencode PTY 会话模型）:
//!
//! ```text
//! ┌─────────────────────────── ShellService ───────────────────────────┐
//! │ env_store      按 session_id 持久 cwd + 显式 env（K-V，注入式）      │
//! │ background     超时转后台任务表（滚动缓冲/查询/终止）                 │
//! │ executor       一次性执行：UTF-8→GBK 回退解码 + 头尾保留截断 + 超时转后台│
//! │ session        cmd /V:ON 包装：cd 注入 + cwd marker 回收             │
//! └────────────────────────────────────────────────────────────────────┘
//! PtyService（独立 managed state）: portable-pty 终端会话 → 前端事件流
//! ```
//!
//! 拓展点（防"想加什么都要改核心"）:
//! - 执行策略：`ExecSpec` 是纯数据，未来 sandbox/日志包装只改 `executor::run` 一处
//! - 会话状态：`SessionEnv` 为 K-V 抽象，未来挂 shell functions/aliases 不改调用方
//! - PTY shell 检测：`pty::detect_shell` 级联 + 配置覆盖，新 shell 加一行
//! - 后台任务：`BackgroundTasks` 与 ProcessManager（委托子代理）解耦，语义不同不合并

pub mod background;
pub mod env_store;
pub mod executor;
pub mod pty;
pub mod service;
pub mod session;
pub mod truncate;

pub use background::{BackgroundStatus, BackgroundTask, BackgroundTasks};
pub use env_store::{SessionEnv, ShellEnvStore};
pub use executor::{decode_output, truncate_keep_ends, ExecOutcome, ExecSpec};
pub use pty::PtyService;
pub use service::ShellService;
