//! Shell 环境 — 服务门面
//! 职责: 整合 env_store + background + executor + session，对 bash/shell 工具与 RPC 提供统一入口
//!
//! 两条执行路径（职责分离，安全模型不同）:
//! 1. `run_program`（bash 工具）: 白名单单程序直执行 —— 无 shell 解释器，
//!    白名单 + reject_interpreter_inline 校验在调用方（bash_tools）完成
//! 2. `run_session_line`（shell 工具）: cmd /V:ON 完整 shell 语义（管道/&&/cd 持久），
//!    安全边界 = Confirm 门（LLM 工具级确认，会话 grant 可覆盖）
//!
//! 两条路径共享：会话 env 注入、超时转后台、截断、GBK 解码。

use super::background::BackgroundTasks;
use super::env_store::ShellEnvStore;
use super::executor::{self, ExecOutcome, ExecSpec};
use super::session;

/// bash 工具（白名单路径）前台预算
pub const BASH_TIMEOUT_SECS: u64 = 120;
/// shell 工具（cmd 语义）前台预算
pub const SHELL_TIMEOUT_SECS: u64 = 90;
/// 后台输出查询默认尾部量
pub const BG_QUERY_TAIL_BYTES: usize = 32 * 1024;

pub struct ShellService {
    env_store: ShellEnvStore,
    background: BackgroundTasks,
}

impl ShellService {
    pub fn new() -> Self {
        Self {
            env_store: ShellEnvStore::new(),
            background: BackgroundTasks::new(),
        }
    }

    /// 白名单单程序执行（bash 工具路径）。
    /// session 环境变量自动注入（env_store 显式管理的部分）。
    pub async fn run_program(
        &self,
        program: &str,
        args: &[String],
        cwd: &str,
        session_id: &str,
        timeout_secs: u64,
    ) -> Result<String, String> {
        let env = self.env_store.get_or_init(session_id, cwd);
        // cwd 优先级：显式传入 > 会话持久 cwd
        let effective_cwd = if cwd.is_empty() {
            env.cwd.clone()
        } else {
            cwd.to_string()
        };
        let spec = ExecSpec::new(program, effective_cwd)
            .with_args(args.to_vec())
            .with_envs(env.envs)
            .with_timeout(timeout_secs.max(1));
        let desc = format!("{} {}", program, args.join(" "));
        Ok(match executor::run(&spec, &self.background, &desc).await? {
            ExecOutcome::Completed {
                exit_code,
                stdout,
                stderr,
                truncated,
                total_bytes,
            } => format_completed(exit_code, &stdout, &stderr, truncated, total_bytes),
            ExecOutcome::TimeoutBackgrounded { task_id, note } => {
                format!("已转后台\nbackground_task_id: {}\n{}", task_id, note)
            }
        })
    }

    /// cmd 语义会话执行（shell 工具路径）。
    /// 自动: current_dir 定位到会话 cwd → 环境块注入 envs → 执行 → marker 回收新 cwd。
    /// （env 走环境块而非 `set` 前缀 —— cmd %VAR% 解析期展开陷阱，见 session.rs 注释）
    pub async fn run_session_line(
        &self,
        session_id: &str,
        command: &str,
        workspace: &str,
        timeout_secs: Option<u64>,
    ) -> Result<String, String> {
        let env = self.env_store.get_or_init(session_id, workspace);
        let spec = if cfg!(windows) {
            let line = session::build_windows_command_line(command);
            // cmd /C 尾部必须 raw_arg：MSVCRT \" 转义会破坏内层引号
            ExecSpec::new("cmd", &env.cwd)
                .with_raw_tail_windows(format!("/V:ON /C {}", line))
                .with_envs(env.envs.clone())
                .with_timeout(timeout_secs.unwrap_or(SHELL_TIMEOUT_SECS))
        } else {
            let line = session::build_unix_command_line(command);
            ExecSpec::new("bash", &env.cwd)
                .with_args(vec!["-c".into(), line])
                .with_envs(env.envs.clone())
                .with_timeout(timeout_secs.unwrap_or(SHELL_TIMEOUT_SECS))
        };
        let desc = command.to_string();
        match executor::run(&spec, &self.background, &desc).await? {
            ExecOutcome::Completed {
                exit_code,
                stdout,
                stderr,
                truncated,
                total_bytes,
            } => {
                // 回收 cwd（marker 在 stdout）
                let (cleaned_stdout, new_cwd) = session::extract_cwd_marker(&stdout);
                if let Some(cwd) = new_cwd {
                    self.env_store.set_cwd(session_id, &cwd);
                }
                Ok(format_completed(
                    exit_code,
                    &cleaned_stdout,
                    &stderr,
                    truncated,
                    total_bytes,
                ))
            }
            ExecOutcome::TimeoutBackgrounded { task_id, note } => Ok(format!(
                "已转后台\nbackground_task_id: {}\n{}",
                task_id, note
            )),
        }
    }

    // ── env 操作（shell 工具 env 子操作 + RPC 共用）──

    pub fn env_snapshot(&self, session_id: &str, workspace: &str) -> super::env_store::SessionEnv {
        self.env_store.get_or_init(session_id, workspace)
    }

    pub fn env_set(
        &self,
        session_id: &str,
        workspace: &str,
        key: &str,
        value: &str,
    ) -> Result<(), String> {
        // 初始化确保会话存在（set_env 内部 or_insert 用 "." 占位 cwd，这里先建正确 cwd）
        let _ = self.env_store.get_or_init(session_id, workspace);
        self.env_store.set_env(session_id, key, value)
    }

    pub fn env_unset(&self, session_id: &str, key: &str) -> Result<(), String> {
        self.env_store.unset_env(session_id, key)
    }

    // ── 后台任务操作（bash_output/bash_kill 工具 + RPC 共用）──

    pub async fn background_list(&self) -> Vec<super::background::BackgroundTask> {
        self.background.list().await
    }

    pub async fn background_output(&self, task_id: &str) -> Result<String, String> {
        match self.background.output(task_id, BG_QUERY_TAIL_BYTES).await {
            Some((text, meta, total)) => Ok(format!(
                "task_id: {}\ncommand: {}\nstatus: {:?}\nexit_code: {:?}\ntotal_bytes: {}\n--- output (tail) ---\n{}",
                meta.task_id, meta.command, meta.status, meta.exit_code, total, text
            )),
            None => Err(format!("后台任务不存在: {}（可用 bash_background_list 查看全部）", task_id)),
        }
    }

    pub async fn background_kill(&self, task_id: &str) -> Result<String, String> {
        self.background.kill(task_id).await?;
        Ok(format!("后台任务 {} 已终止", task_id))
    }

    pub async fn shutdown(&self) {
        self.background.kill_all().await;
    }
}

/// 完成结果格式化（对齐旧 bash 工具输出格式，LLM prompt 兼容）
fn format_completed(
    exit_code: i32,
    stdout: &str,
    stderr: &str,
    truncated: bool,
    total_bytes: usize,
) -> String {
    let mut out = format!(
        "exit_code: {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        exit_code, stdout, stderr
    );
    if truncated {
        out.push_str(&format!("\n[输出已截断，原始总量 {} 字节]", total_bytes));
    }
    out
}

impl Default for ShellService {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn session_line_persists_cwd() {
        let svc = ShellService::new();
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().to_str().unwrap().to_string();
        let sub = tmp.path().join("subdir");
        std::fs::create_dir(&sub).unwrap();
        let sub_str = sub.to_str().unwrap().to_string();

        // 第一条：cd 进子目录
        let r = svc
            .run_session_line("s-cwd", &format!("cd \"{}\"", sub_str), &ws, None)
            .await
            .unwrap();
        assert!(r.contains("exit_code: 0"), "got: {r}");
        // cwd 已回收
        let env = svc.env_snapshot("s-cwd", &ws);
        assert_eq!(env.cwd, sub_str, "cwd 应持久化为子目录");
    }

    #[tokio::test]
    async fn session_env_injection_and_echo() {
        let svc = ShellService::new();
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().to_str().unwrap().to_string();
        svc.env_set("s-env", &ws, "MY_VAR", "hello123").unwrap();
        let r = svc
            .run_session_line("s-env", "echo %MY_VAR%", &ws, None)
            .await
            .unwrap();
        assert!(r.contains("hello123"), "env 应被注入, got: {r}");
    }

    #[tokio::test]
    async fn session_pipe_semantics_work() {
        let svc = ShellService::new();
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().to_str().unwrap().to_string();
        let r = svc
            .run_session_line("s-pipe", "echo abc123 & echo def456", &ws, None)
            .await
            .unwrap();
        assert!(r.contains("abc123") && r.contains("def456"), "got: {r}");
    }

    #[tokio::test]
    async fn run_program_whitelist_path() {
        let svc = ShellService::new();
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().to_str().unwrap().to_string();
        let args: Vec<String> = if cfg!(windows) {
            vec!["/C".into(), "echo direct".into()]
        } else {
            vec!["direct".into()]
        };
        let program = if cfg!(windows) { "cmd" } else { "echo" };
        let r = svc
            .run_program(program, &args, &ws, "s-prog", 30)
            .await
            .unwrap();
        assert!(r.contains("direct"));
        assert!(r.contains("exit_code:"));
    }

    #[test]
    fn env_ops_validate() {
        let svc = ShellService::new();
        assert!(svc.env_set("s", "C:/", "BAD KEY", "v").is_err());
        assert!(svc.env_set("s", "C:/", "GOOD_KEY", "v\"q").is_err());
        assert!(svc.env_set("s", "C:/", "GOOD_KEY", "ok").is_ok());
    }
}
