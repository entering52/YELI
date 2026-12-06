//! 命令执行运行时 — 门面（ExecRuntime）
//! 职责: 整合 ExecBackend（怎么跑）+ ExecSessionState（持久 cwd）+ executor（解码/截断/转后台）
//! + BackgroundTasks（后台任务表），对 bash / shell / exec_job 工具提供统一入口。
//!
//! 三层结构（见 mod.rs）：后端翻译命令、策略（`ExecPolicy`）决定免不免确认——策略在工具分发门
//! 里先于本门面生效；本门面只负责「已放行的命令怎么执行」。
//!
//! 每条命令是一个独立的 shell 进程：持久的只有 cwd（marker 回收）。同一条命令内可以自由
//! `export` / `$env:`，但跨命令不保留。超时（默认 90s，可由 `timeout_secs` 调整）不 kill，
//! 转后台返回 task_id，用 exec_job 查询/终止。

use crate::orchestrator::commands::validate_cwd;

use super::backend::{backend_for, ExecBackend, ExecBackendKind};
use super::background::{BackgroundStatus, BackgroundTasks};
use super::executor::{self, ExecOutcome};
use super::marker::{extract_cwd_marker, normalize_cwd};
use super::state::ExecSessionState;
use super::truncate::truncate_str_with_marker;

/// 命令前台预算默认值（秒）。两个后端一致；模型可用 `timeout_secs` 覆盖。
pub const DEFAULT_TIMEOUT_SECS: u64 = 90;
/// 后台输出查询默认尾部量（32KB）
pub const BG_QUERY_TAIL_BYTES: usize = 32 * 1024;

pub struct ExecRuntime {
    state: ExecSessionState,
    background: BackgroundTasks,
}

impl ExecRuntime {
    pub fn new() -> Self {
        Self {
            state: ExecSessionState::new(),
            background: BackgroundTasks::new(),
        }
    }

    /// 会话当前 cwd（诊断/测试用；不存在则以 workspace 初始化）。
    pub fn session_cwd(&self, session_id: &str, workspace: &str) -> String {
        self.state.get_or_init(session_id, workspace)
    }

    /// 在持久会话里执行一条命令。`timeout_secs=None` → 默认 90s。
    pub async fn run(
        &self,
        kind: ExecBackendKind,
        session_id: &str,
        command: &str,
        workspace: &str,
        timeout_secs: Option<u64>,
    ) -> Result<String, String> {
        self.run_with(
            backend_for(kind),
            session_id,
            command,
            workspace,
            timeout_secs,
        )
        .await
    }

    /// `run` 的后端注入形态（测试可传固定路径的后端）。
    pub(crate) async fn run_with(
        &self,
        backend: &dyn ExecBackend,
        session_id: &str,
        command: &str,
        workspace: &str,
        timeout_secs: Option<u64>,
    ) -> Result<String, String> {
        let command = command.trim();
        if command.is_empty() {
            return Err("command 不能为空".to_string());
        }
        let (cwd, reset_note) = self.resolve_cwd(session_id, workspace)?;
        let timeout = timeout_secs
            .filter(|t| *t > 0)
            .unwrap_or(DEFAULT_TIMEOUT_SECS);
        let spec = backend.build_spec(command, &cwd, timeout)?;
        match executor::run(&spec, &self.background, command).await? {
            ExecOutcome::Completed {
                exit_code,
                stdout,
                stderr,
                truncated,
                total_bytes,
            } => {
                // 回收 cwd（marker 在 stdout）。回收到的目录必须仍是合法目录才落进会话状态——
                // 否则（如 cd 进了系统目录）下一条命令会卡死在非法 cwd 上。
                let (cleaned_stdout, new_cwd) = extract_cwd_marker(&stdout);
                if let Some(raw) = new_cwd {
                    let next = normalize_cwd(&raw);
                    match validate_cwd(&next) {
                        Ok(()) => self.state.set_cwd(session_id, &next),
                        Err(e) => tracing::warn!("会话 cwd 回收被拒（保持原目录）: {e}"),
                    }
                }
                let mut out =
                    format_completed(exit_code, &cleaned_stdout, &stderr, truncated, total_bytes);
                if let Some(note) = reset_note {
                    out = format!("{note}\n{out}");
                }
                Ok(out)
            }
            ExecOutcome::TimeoutBackgrounded { task_id, note } => {
                Ok(format_backgrounded(&task_id, &note))
            }
        }
    }

    /// 取本次执行的起始 cwd：会话持久值；若它已不可用（目录被删 / 落在系统目录）回到工作目录并
    /// 附一条说明——不让会话永久卡死在坏目录上。
    fn resolve_cwd(
        &self,
        session_id: &str,
        workspace: &str,
    ) -> Result<(String, Option<String>), String> {
        let cwd = self.state.get_or_init(session_id, workspace);
        let Err(why) = validate_cwd(&cwd) else {
            return Ok((cwd, None));
        };
        validate_cwd(workspace).map_err(|e| format!("命令无法执行：工作目录不可用（{e}）"))?;
        self.state.set_cwd(session_id, workspace);
        Ok((
            workspace.to_string(),
            Some(format!(
                "[会话目录 {cwd} 已不可用（{why}），已回到工作目录 {workspace}]"
            )),
        ))
    }

    // ── 后台任务操作（exec_job 工具共用）──

    /// action=list：全部后台任务（按启动时间倒序）。
    pub async fn job_list(&self) -> String {
        let tasks = self.background.list().await;
        if tasks.is_empty() {
            return "当前无后台任务".to_string();
        }
        tasks
            .iter()
            .map(|t| {
                format!(
                    "{}  {:?}  exit={:?}  started={}  {}",
                    t.task_id,
                    t.status,
                    t.exit_code,
                    t.started_at.format("%H:%M:%S"),
                    truncate_str_with_marker(&t.command, 80)
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// action=output：尾部 32KB 输出 + 状态。
    pub async fn job_output(&self, task_id: &str) -> Result<String, String> {
        match self.background.output(task_id, BG_QUERY_TAIL_BYTES).await {
            Some((text, meta, total)) => Ok(format!(
                "task_id: {}\ncommand: {}\nstatus: {:?}\nexit_code: {:?}\ntotal_bytes: {}\n--- output (tail) ---\n{}",
                meta.task_id, meta.command, meta.status, meta.exit_code, total, text
            )),
            None => Err(job_not_found(task_id)),
        }
    }

    /// action=kill：终止后台任务（Windows 连进程树）。
    pub async fn job_kill(&self, task_id: &str) -> Result<String, String> {
        self.background
            .kill(task_id)
            .await
            .map_err(|_| job_not_found(task_id))?;
        Ok(format!("后台任务 {task_id} 已终止"))
    }

    /// 后台任务中仍在运行的数量（诊断/测试用）。
    pub async fn running_jobs(&self) -> usize {
        self.background
            .list()
            .await
            .iter()
            .filter(|t| t.status == BackgroundStatus::Running)
            .count()
    }

    pub async fn shutdown(&self) {
        self.background.kill_all().await;
    }
}

fn job_not_found(task_id: &str) -> String {
    format!("后台任务不存在: {task_id}（可用 exec_job action=list 查看全部）")
}

/// 前台完成结果格式化（LLM prompt 契约：exit_code / stdout / stderr 三段）。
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

/// 转后台信封。首两行（`已转后台` + `background_task_id:`）是跨工具的统一读法：
/// 媒体生成工具沿用同一形状，`ENVELOPE_BACKGROUNDED_PREFIX` 与 agent_loop 输出契约校验同源。
fn format_backgrounded(task_id: &str, note: &str) -> String {
    format!("已转后台\nbackground_task_id: {task_id}\n{note}")
}

impl Default for ExecRuntime {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec_runtime::backend::{detect_git_bash, GitBashBackend, PowerShellBackend};

    /// Windows 上 Git Bash 是默认后端的前置依赖：探测不到就让测试红（并指向安装/切换提示），
    /// 而不是静默跳过——否则默认后端坏了没人知道。非 Windows 宿主返回 None（该组用例不适用）。
    fn git_bash_backend() -> Option<GitBashBackend> {
        if !cfg!(windows) {
            return None;
        }
        let bash = detect_git_bash()
            .unwrap_or_else(|e| panic!("本机未探测到 Git Bash，默认后端不可用: {e}"));
        Some(GitBashBackend {
            bash_override: Some(bash),
        })
    }

    fn norm(p: &str) -> String {
        p.replace('\\', "/").to_lowercase()
    }

    #[tokio::test]
    async fn empty_command_is_rejected_before_spawn() {
        let rt = ExecRuntime::new();
        let err = rt
            .run(ExecBackendKind::GitBash, "s", "   ", "C:/", None)
            .await
            .unwrap_err();
        assert!(err.contains("不能为空"), "{err}");
    }

    #[tokio::test]
    async fn invalid_workspace_is_a_clear_error() {
        let rt = ExecRuntime::new();
        let err = rt
            .run_with(&PowerShellBackend, "s", "echo hi", "", None)
            .await
            .unwrap_err();
        assert!(err.contains("工作目录不可用"), "{err}");
    }

    #[tokio::test]
    async fn git_bash_runs_pipes_redirects_and_preserves_exit_code() {
        let Some(bash) = git_bash_backend() else {
            return;
        };
        let rt = ExecRuntime::new();
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().to_str().unwrap().to_string();

        // 管道 + && + 重定向 + 常用 POSIX 工具（cmd 时代做不到的）
        let r = rt
            .run_with(
                &bash,
                "s-bash",
                "echo abc123 | tr a-z A-Z && echo done > out.txt && cat out.txt",
                &ws,
                Some(60),
            )
            .await
            .unwrap();
        assert!(r.contains("exit_code: 0"), "{r}");
        assert!(r.contains("ABC123") && r.contains("done"), "{r}");
        assert!(tmp.path().join("out.txt").exists(), "重定向应落盘");

        // heredoc
        let r = rt
            .run_with(
                &bash,
                "s-bash",
                "cat <<'EOF'\nline1\nline2\nEOF",
                &ws,
                Some(60),
            )
            .await
            .unwrap();
        assert!(r.contains("line1") && r.contains("line2"), "{r}");

        // 退出码透传（marker 之后仍以用户命令的退出码退出）
        let r = rt
            .run_with(&bash, "s-bash", "echo bye; false", &ws, Some(60))
            .await
            .unwrap();
        assert!(r.contains("exit_code: 1"), "{r}");
        let r = rt
            .run_with(&bash, "s-bash", "(exit 7)", &ws, Some(60))
            .await
            .unwrap();
        assert!(r.contains("exit_code: 7"), "{r}");
        // marker 行不得泄漏进输出
        assert!(!r.contains("__YELI_CWD"), "{r}");
    }

    #[tokio::test]
    async fn git_bash_cd_persists_across_calls() {
        let Some(bash) = git_bash_backend() else {
            return;
        };
        let rt = ExecRuntime::new();
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().to_str().unwrap().to_string();
        std::fs::create_dir(tmp.path().join("subdir")).unwrap();

        let r = rt
            .run_with(&bash, "s-cd", "cd subdir", &ws, Some(60))
            .await
            .unwrap();
        assert!(r.contains("exit_code: 0"), "{r}");
        assert!(
            norm(&rt.session_cwd("s-cd", &ws)).ends_with("/subdir"),
            "cwd 应持久到子目录: {}",
            rt.session_cwd("s-cd", &ws)
        );
        // 后续命令沿用新目录
        std::fs::write(tmp.path().join("subdir").join("marker.txt"), "x").unwrap();
        let r = rt
            .run_with(&bash, "s-cd", "ls", &ws, Some(60))
            .await
            .unwrap();
        assert!(r.contains("marker.txt"), "{r}");
        // 另一个会话不受影响
        assert_eq!(norm(&rt.session_cwd("s-other", &ws)), norm(&ws));
    }

    #[tokio::test]
    async fn git_bash_timeout_moves_to_background_and_exec_job_manages_it() {
        let Some(bash) = git_bash_backend() else {
            return;
        };
        let rt = ExecRuntime::new();
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().to_str().unwrap().to_string();

        let r = rt
            .run_with(&bash, "s-bg", "echo started; sleep 30", &ws, Some(2))
            .await
            .unwrap();
        assert!(
            r.starts_with("已转后台\nbackground_task_id: "),
            "转后台信封首两行是跨工具统一读法: {r}"
        );
        assert!(r.contains("exec_job"), "引导文案应指向 exec_job: {r}");
        let task_id = r
            .lines()
            .nth(1)
            .and_then(|l| l.strip_prefix("background_task_id: "))
            .unwrap()
            .to_string();

        assert!(rt.job_list().await.contains(&task_id));
        let out = rt.job_output(&task_id).await.unwrap();
        assert!(out.contains("status: Running"), "{out}");
        assert!(rt.job_kill(&task_id).await.unwrap().contains("已终止"));
        assert!(rt.job_output(&task_id).await.unwrap().contains("Killed"));
        rt.shutdown().await;
    }

    #[tokio::test]
    async fn powershell_runs_pipeline_and_persists_cwd() {
        if !cfg!(windows) {
            return;
        }
        let rt = ExecRuntime::new();
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().to_str().unwrap().to_string();
        std::fs::create_dir(tmp.path().join("psdir")).unwrap();

        let r = rt
            .run_with(
                &PowerShellBackend,
                "s-ps",
                "'abc' | ForEach-Object { $_.ToUpper() }",
                &ws,
                Some(60),
            )
            .await
            .unwrap();
        assert!(r.contains("exit_code: 0") && r.contains("ABC"), "{r}");

        rt.run_with(
            &PowerShellBackend,
            "s-ps",
            "Set-Location psdir",
            &ws,
            Some(60),
        )
        .await
        .unwrap();
        assert!(
            norm(&rt.session_cwd("s-ps", &ws)).ends_with("/psdir"),
            "{}",
            rt.session_cwd("s-ps", &ws)
        );
        let r = rt
            .run_with(
                &PowerShellBackend,
                "s-ps",
                "(Get-Location).Path",
                &ws,
                Some(60),
            )
            .await
            .unwrap();
        assert!(norm(&r).contains("/psdir"), "后续命令沿用新目录: {r}");
    }

    #[tokio::test]
    async fn powershell_exit_codes_and_utf8_output() {
        if !cfg!(windows) {
            return;
        }
        let rt = ExecRuntime::new();
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().to_str().unwrap().to_string();

        let r = rt
            .run_with(
                &PowerShellBackend,
                "s-ps2",
                "Write-Output '你好，世界'",
                &ws,
                Some(60),
            )
            .await
            .unwrap();
        assert!(r.contains("你好，世界"), "UTF-8 输出不应乱码: {r}");

        let r = rt
            .run_with(
                &PowerShellBackend,
                "s-ps2",
                "Get-Item C:\\__yeli_no_such__ -ErrorAction Stop",
                &ws,
                Some(60),
            )
            .await
            .unwrap();
        assert!(r.contains("exit_code: 1"), "失败语句 → 非零退出码: {r}");

        let r = rt
            .run_with(&PowerShellBackend, "s-ps2", "exit 5", &ws, Some(60))
            .await
            .unwrap();
        assert!(r.contains("exit_code: 5"), "{r}");
        assert!(!r.contains("__YELI_CWD"), "{r}");
    }

    #[tokio::test]
    async fn broken_session_cwd_falls_back_to_workspace_with_note() {
        if !cfg!(windows) {
            return;
        }
        let rt = ExecRuntime::new();
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().to_str().unwrap().to_string();
        let gone = tmp.path().join("gone");
        std::fs::create_dir(&gone).unwrap();
        rt.state.set_cwd("s-gone", gone.to_str().unwrap());
        std::fs::remove_dir(&gone).unwrap();

        let r = rt
            .run_with(&PowerShellBackend, "s-gone", "'ok'", &ws, Some(60))
            .await
            .unwrap();
        assert!(r.starts_with("[会话目录"), "应附说明: {r}");
        assert!(r.contains("已回到工作目录"), "{r}");
        assert_eq!(norm(&rt.session_cwd("s-gone", &ws)), norm(&ws));
    }

    #[tokio::test]
    async fn job_ops_on_unknown_task_give_actionable_errors() {
        let rt = ExecRuntime::new();
        assert_eq!(rt.job_list().await, "当前无后台任务");
        for err in [
            rt.job_output("nope").await.unwrap_err(),
            rt.job_kill("nope").await.unwrap_err(),
        ] {
            assert!(err.contains("nope") && err.contains("exec_job"), "{err}");
        }
    }

    #[test]
    fn backgrounded_envelope_matches_cross_tool_prefix() {
        let s = format_backgrounded("abc", "note");
        assert!(s.starts_with(crate::ai_chat::tools::media_tools::ENVELOPE_BACKGROUNDED_PREFIX));
    }
}
