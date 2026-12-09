// src-tauri/crates/yeli-core/src/orchestrator/claude_cli/background.rs
// 所属层级：L3 Agent 核心层
// 职责：Claude Code 原生后台委托（auto 模式）——`claude --bg` 启动 + `claude agents` 定位唯一新会话 +
//       `claude logs` 增量跟踪 + `claude stop` 精确清理；`background_id` 上报给 open_native 的 `claude attach`。
//       Rust 原生移植自原 Node runner claude_background.mjs，语义逐条保留：
//   - `--bg` 与 `-p` 互斥，绝不降级 headless/stream；不加任何放权参数（无 --permission-mode / skip-permissions）。
//   - 启动前拍 agents 快照，只接管 name（YELI-<UUID>）+ cwd 匹配的**唯一**新会话；多个候选拒绝接管、不 stop。
//   - blocked（等待原生审批）只发进度提示，宿主不代答；done 只有 logs 文本 → 明示「无结构化成功证明」。
//   - 取消 / 超时 / 异常只 stop 自己的 background_id；stop 失败如实上报「未能确认停止」。
// 对应规则：限制.md #73、#12（禁 unwrap/expect/panic）、#16（长任务可取消）

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::Value;
use yeli_protocol::NativeSessionRef;

use super::super::acp::client::AcpCancellation;
use super::super::acp::types::{PromptResponse, StopReason, ToolCallStatus};
use super::super::acp::PermissionPolicy;
use super::super::cli_spawn::{run_cli, CliOutput, RunLimits};
use super::{cancelled, Emitter, EventSink};

mod rules;
use rules::{build_deny_settings, cap, contains_word, same_path, select_new_own, strip_ansi};
#[cfg(test)]
use rules::{claude_path_pattern, is_safe_background_id};

const MAX_STDOUT: usize = 2 * 1024 * 1024;
const MAX_LOG_STATE: usize = 256 * 1024;
const MAX_LOG_DELTA: usize = 32 * 1024;
const MAX_RESULT_TEXT: usize = 4_000;
pub(crate) const DONE_EVIDENCE_NOTE: &str =
    "[Claude 后台] 回合已结束（state=done），但仅有 logs 文本，无结构化成功/失败证明；请人工核对结果。";
const STATUS_TOOL: &str = "claude-background-status";
const RESULT_TOOL: &str = "claude-background-result";

/// CLI 调用面（生产 = 本机 claude；测试 = 内存假 CLI）。
#[async_trait::async_trait]
pub(crate) trait ClaudeOps: Send + Sync {
    async fn run(
        &self,
        args: Vec<String>,
        limits: RunLimits,
        cancel: Option<&AcpCancellation>,
    ) -> CliOutput;
}

struct RealOps {
    program: PathBuf,
    cwd: PathBuf,
}

#[async_trait::async_trait]
impl ClaudeOps for RealOps {
    async fn run(
        &self,
        args: Vec<String>,
        limits: RunLimits,
        cancel: Option<&AcpCancellation>,
    ) -> CliOutput {
        run_cli(&self.program, &args, &self.cwd, limits, cancel).await
    }
}

#[derive(Clone, Debug)]
pub(crate) struct BackgroundConfig {
    pub help_timeout: Duration,
    pub launch_timeout: Duration,
    pub init_timeout: Duration,
    pub observe_timeout: Duration,
    pub poll: Duration,
    pub recover: Duration,
    pub agents_timeout: Duration,
    pub logs_timeout: Duration,
    pub stop_timeout: Duration,
}

impl Default for BackgroundConfig {
    fn default() -> Self {
        Self {
            help_timeout: Duration::from_secs(15),
            launch_timeout: Duration::from_secs(30),
            init_timeout: Duration::from_secs(30),
            observe_timeout: Duration::from_secs(30 * 60),
            poll: Duration::from_secs(1),
            recover: Duration::from_secs(5),
            agents_timeout: Duration::from_secs(15),
            logs_timeout: Duration::from_secs(15),
            stop_timeout: Duration::from_secs(15),
        }
    }
}

#[derive(Default)]
struct BgState {
    run_started: bool,
    background_id: Option<String>,
    cleanup_pending: bool,
    stopped_ok_for: Option<String>,
    last_logs: String,
    waiting_open: bool,
    last_waiting: String,
}

enum Found {
    One(Value),
    Ambiguous(String),
    Missing(String),
}

struct Recovery {
    found: Found,
    stopped: Option<Result<(), String>>,
}

pub struct ClaudeBackgroundSession {
    ops: Box<dyn ClaudeOps>,
    cwd: PathBuf,
    name: String,
    settings: String,
    config: BackgroundConfig,
    state: Mutex<BgState>,
}

impl ClaudeBackgroundSession {
    pub(crate) async fn launch(
        executable: &Path,
        cwd: &Path,
        policy: &PermissionPolicy,
        cancel: &AcpCancellation,
    ) -> Result<Self, String> {
        let ops = Box::new(RealOps {
            program: executable.to_path_buf(),
            cwd: cwd.to_path_buf(),
        });
        let session = Self::with_ops(ops, cwd, policy, BackgroundConfig::default());
        session.ensure_capability(cancel).await?;
        Ok(session)
    }

    pub(crate) fn with_ops(
        ops: Box<dyn ClaudeOps>,
        cwd: &Path,
        policy: &PermissionPolicy,
        config: BackgroundConfig,
    ) -> Self {
        Self {
            ops,
            cwd: cwd.to_path_buf(),
            name: format!("YELI-{}", uuid::Uuid::new_v4().to_string().to_uppercase()),
            settings: build_deny_settings(&policy.forbidden_paths, cwd).to_string(),
            config,
            state: Mutex::new(BgState::default()),
        }
    }

    fn state(&self) -> MutexGuard<'_, BgState> {
        match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn limits(timeout: Duration, max_bytes: usize, keep_tail: bool) -> RunLimits {
        RunLimits {
            timeout,
            max_bytes,
            keep_tail,
        }
    }

    /// 只读 `claude --help` 判定 `--bg` + agents/attach/logs/stop 是否齐备。
    pub(crate) async fn ensure_capability(&self, cancel: &AcpCancellation) -> Result<(), String> {
        let help = self
            .ops
            .run(
                vec!["--help".into()],
                Self::limits(self.config.help_timeout, 512 * 1024, false),
                Some(cancel),
            )
            .await;
        let reason = if let Some(error) = &help.error {
            format!("claude --help 失败：{}", cap(error, 300, false))
        } else if help.code != Some(0) {
            format!("claude --help 退出 {}", code_text(&help))
        } else {
            let text = format!("{}\n{}", help.stdout, help.stderr);
            let mut missing = Vec::new();
            if !text.contains("--bg, --background") {
                missing.push("--bg");
            }
            for word in ["agents", "attach", "logs", "stop"] {
                if !contains_word(&text, word) {
                    missing.push(word);
                }
            }
            if missing.is_empty() {
                return Ok(());
            }
            format!("当前 CLI help 缺少：{}", missing.join(", "))
        };
        Err(format!("Claude 原生后台委托不可用：{reason}"))
    }

    pub async fn send_prompt(
        &self,
        prompt: String,
        sink: EventSink<'_>,
        cancel: Arc<AcpCancellation>,
    ) -> Result<PromptResponse, String> {
        {
            let mut state = self.state();
            if state.run_started {
                return Err("Claude 后台会话只能执行一次；不自动重启任务".into());
            }
            state.run_started = true;
        }
        if cancel.is_cancelled() {
            return Ok(cancelled());
        }
        let mut emit = Emitter::new(sink);
        let result = self.run(prompt, &mut emit, &cancel).await;
        if let Err(e) = self.clear_waiting(&mut emit, "已结束观察") {
            eprintln!("[yeli][claude-bg] 收尾事件发送失败: {e}");
        }
        result
    }

    /// 宿主收尾：本任务后台会话仍待清理（取消/超时/异常中断）时精确 stop 自己的 ID；幂等。
    pub async fn shutdown(&self) -> Result<(), String> {
        let pending = {
            let state = self.state();
            state
                .cleanup_pending
                .then(|| state.background_id.clone())
                .flatten()
        };
        match pending {
            Some(id) => self.stop_id(&id).await.map_err(|e| {
                format!("未能确认停止 Claude 后台会话 {id}：{e}；可能仍在运行，请人工处理")
            }),
            None => Ok(()),
        }
    }

    async fn run(
        &self,
        prompt: String,
        emit: &mut Emitter<'_>,
        cancel: &AcpCancellation,
    ) -> Result<PromptResponse, String> {
        let baseline = self.read_agents().await.map_err(|e| {
            format!("启动前无法读取 claude agents 快照；为避免误接管，未启动任务：{e}")
        })?;
        if cancel.is_cancelled() {
            return Ok(cancelled());
        }
        let baseline_ids: HashSet<String> = baseline
            .iter()
            .flat_map(|item| ["id", "sessionId"].map(|key| item.get(key).and_then(Value::as_str)))
            .flatten()
            .map(str::to_owned)
            .collect();
        let args = vec![
            "--bg".to_string(),
            "--name".to_string(),
            self.name.clone(),
            "--settings".to_string(),
            self.settings.clone(),
            "--".to_string(),
            prompt,
        ];
        let launched = self
            .ops
            .run(
                args,
                Self::limits(self.config.launch_timeout, 512 * 1024, false),
                Some(cancel),
            )
            .await;
        if launched.cancelled || !launched.succeeded() {
            let recovery = self.recover_own(&baseline_ids).await;
            let cleanup = cleanup_text(&recovery);
            if launched.cancelled || cancel.is_cancelled() {
                return match recovery.stopped {
                    Some(Ok(())) => Ok(cancelled()),
                    _ => Err(format!("启动取消后{cleanup}")),
                };
            }
            if launched.timed_out {
                return Err(format!(
                    "claude --bg 启动超时（{}ms）；{cleanup}；未自动重试",
                    self.config.launch_timeout.as_millis()
                ));
            }
            let text = cap(
                &format!("{}\n{}", launched.stderr, launched.stdout),
                4_000,
                false,
            );
            let base = if text.to_ascii_lowercase().contains("workspace not trusted") {
                format!(
                    "Workspace not trusted：Claude 需要先在 {} 的人工终端接受 workspace trust；YELI 不会自动接受 trust，也不会降级 -p。",
                    self.cwd.display()
                )
            } else {
                format!(
                    "claude --bg 启动失败（{}）：{}",
                    code_text(&launched),
                    text.trim()
                )
            };
            return Err(format!("{base}；{cleanup}"));
        }
        let entry = match self
            .find_new_own(&baseline_ids, self.config.init_timeout, Some(cancel))
            .await
        {
            Found::One(entry) => entry,
            Found::Ambiguous(error) => return Err(error),
            Found::Missing(error) => {
                let recovery = self.recover_own(&baseline_ids).await;
                let cleanup = cleanup_text(&recovery);
                if cancel.is_cancelled() {
                    return match recovery.stopped {
                        Some(Ok(())) => Ok(cancelled()),
                        _ => Err(format!("取消后{cleanup}")),
                    };
                }
                return Err(format!("{error}；{cleanup}"));
            }
        };
        let id = entry
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let session_id = entry
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::to_owned);
        {
            let mut state = self.state();
            state.background_id = Some(id.clone());
            state.cleanup_pending = true;
        }
        emit.session(NativeSessionRef {
            native_session_id: session_id,
            background_id: Some(id),
            log_path: None,
            live_url: None,
        })?;
        if cancel.is_cancelled() {
            return self.cancel_result(emit).await;
        }
        self.observe(emit, cancel).await
    }

    async fn observe(
        &self,
        emit: &mut Emitter<'_>,
        cancel: &AcpCancellation,
    ) -> Result<PromptResponse, String> {
        let deadline = Instant::now() + self.config.observe_timeout;
        let id = self.state().background_id.clone().unwrap_or_default();
        let mut missing = 0u32;
        let mut last_error = String::new();
        loop {
            if cancel.is_cancelled() {
                return self.cancel_result(emit).await;
            }
            if Instant::now() >= deadline {
                let cleanup = match self.stop_id(&id).await {
                    Ok(()) => "已停止本任务后台会话".to_string(),
                    Err(e) => format!("未能确认停止（{e}）；后台会话可能仍在运行，请人工处理"),
                };
                self.emit_terminal(emit, false, &format!("观察超时，{cleanup}；这不是成功结果"))?;
                let suffix = if last_error.is_empty() {
                    String::new()
                } else {
                    format!("；{last_error}")
                };
                return Err(format!(
                    "Claude 后台观察超时（{}ms），{cleanup}{suffix}",
                    self.config.observe_timeout.as_millis()
                ));
            }
            let sessions = match self.read_agents().await {
                Ok(sessions) => sessions,
                Err(e) => {
                    last_error = e;
                    self.pause(cancel).await;
                    continue;
                }
            };
            let Some(entry) = sessions
                .into_iter()
                .find(|item| item.get("id").and_then(Value::as_str) == Some(id.as_str()))
            else {
                missing += 1;
                if missing >= 3 {
                    return Err(format!("Claude 后台会话 {id} 已从 agents 中消失"));
                }
                self.pause(cancel).await;
                continue;
            };
            missing = 0;
            let name_ok = entry.get("name").and_then(Value::as_str) == Some(self.name.as_str());
            let cwd_ok = entry
                .get("cwd")
                .and_then(Value::as_str)
                .is_some_and(|cwd| same_path(cwd, &self.cwd));
            if !name_ok || !cwd_ok {
                return Err(
                    "agents 中本任务会话的 name/cwd 不匹配；停止观察，未接管其他会话".into(),
                );
            }
            let state = entry.get("state").and_then(Value::as_str).unwrap_or("");
            if state == "blocked" {
                let waiting = entry
                    .get("waitingFor")
                    .and_then(Value::as_str)
                    .unwrap_or("需要原生界面处理");
                self.emit_waiting(emit, waiting, &id)?;
            } else {
                self.clear_waiting(emit, "原生界面已处理等待")?;
            }
            match self.read_logs(&id).await {
                Ok(text) => self.emit_logs(emit, &text)?,
                Err(e) => last_error = e,
            }
            if matches!(state, "done" | "failed" | "stopped") {
                self.state().cleanup_pending = false;
                if let Ok(text) = self.read_logs(&id).await {
                    self.emit_logs(emit, &text)?;
                }
                self.clear_waiting(emit, "后台会话已结束")?;
                return match state {
                    "done" => {
                        emit.text(DONE_EVIDENCE_NOTE)?;
                        self.emit_terminal(
                            emit,
                            true,
                            "state=done；仅有 claude logs 文本，无结构化成功/失败证明；请人工核对结果",
                        )?;
                        Ok(PromptResponse {
                            stopReason: StopReason::EndTurn,
                        })
                    }
                    "failed" => {
                        self.emit_terminal(emit, false, "state=failed；logs 不是成功证明")?;
                        let logs = cap(&self.state().last_logs, MAX_RESULT_TEXT, true);
                        Err(if logs.trim().is_empty() {
                            "Claude 后台状态 failed".into()
                        } else {
                            logs
                        })
                    }
                    _ if cancel.is_cancelled() => self.cancel_result(emit).await,
                    _ => {
                        self.emit_terminal(
                            emit,
                            false,
                            "state=stopped（外部停止）；这不是成功结果",
                        )?;
                        Err("Claude 后台会话被外部停止（非本任务取消）".into())
                    }
                };
            }
            last_error.clear();
            self.pause(cancel).await;
        }
    }

    async fn pause(&self, cancel: &AcpCancellation) {
        tokio::select! {
            _ = cancel.cancelled() => {},
            _ = tokio::time::sleep(self.config.poll) => {},
        }
    }

    async fn cancel_result(&self, emit: &mut Emitter<'_>) -> Result<PromptResponse, String> {
        let id = self.state().background_id.clone().unwrap_or_default();
        let stopped = self.stop_id(&id).await;
        if let Ok(text) = self.read_logs(&id).await {
            self.emit_logs(emit, &text)?;
        }
        match stopped {
            Ok(()) => {
                self.emit_terminal(emit, false, "已取消并 stop 本任务后台会话；这不是成功结果")?;
                Ok(cancelled())
            }
            Err(e) => {
                let message =
                    format!("取消后未能确认停止（{e}）；后台会话可能仍在运行，请人工处理");
                self.emit_terminal(emit, false, &message)?;
                Err(message)
            }
        }
    }

    async fn find_new_own(
        &self,
        baseline: &HashSet<String>,
        timeout: Duration,
        cancel: Option<&AcpCancellation>,
    ) -> Found {
        let deadline = Instant::now() + timeout;
        let mut last_error = String::new();
        while Instant::now() < deadline {
            match self.read_agents().await {
                Ok(sessions) => {
                    let mut matches = select_new_own(sessions, &self.name, &self.cwd, baseline);
                    if matches.len() == 1 {
                        return Found::One(matches.remove(0));
                    }
                    if matches.len() > 1 {
                        return Found::Ambiguous(format!(
                            "找到 {} 个 name/cwd 匹配的新后台会话，拒绝接管；未停止任何会话，需人工处理",
                            matches.len()
                        ));
                    }
                }
                Err(e) => last_error = e,
            }
            match cancel {
                Some(cancel) if cancel.is_cancelled() => break,
                Some(cancel) => self.pause(cancel).await,
                None => tokio::time::sleep(self.config.poll).await,
            }
        }
        Found::Missing(if last_error.is_empty() {
            format!(
                "未在 claude agents 中找到本任务唯一新后台会话（{}）",
                self.name
            )
        } else {
            last_error
        })
    }

    /// 启动失败/超时/取消后的核查：按 name/cwd 找到本任务唯一新会话就精确 stop，找不到不动任何会话。
    async fn recover_own(&self, baseline: &HashSet<String>) -> Recovery {
        let found = self.find_new_own(baseline, self.config.recover, None).await;
        let stopped = match &found {
            Found::One(entry) => {
                let id = entry
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                {
                    let mut state = self.state();
                    state.background_id = Some(id.clone());
                    state.cleanup_pending = true;
                }
                Some(self.stop_id(&id).await)
            }
            _ => None,
        };
        Recovery { found, stopped }
    }

    async fn read_agents(&self) -> Result<Vec<Value>, String> {
        let args = vec!["agents".to_string(), "--json".into(), "--all".into()];
        let output = self
            .ops
            .run(
                args,
                Self::limits(self.config.agents_timeout, MAX_STDOUT, false),
                None,
            )
            .await;
        if let Some(error) = &output.error {
            return Err(format!("claude agents 失败：{}", cap(error, 300, false)));
        }
        if output.code != Some(0) {
            let detail = if output.stderr.trim().is_empty() {
                &output.stdout
            } else {
                &output.stderr
            };
            return Err(format!(
                "claude agents 退出 {}：{}",
                code_text(&output),
                cap(detail, 500, false)
            ));
        }
        match serde_json::from_str::<Value>(output.stdout.trim()) {
            Ok(Value::Array(sessions)) => Ok(sessions),
            _ => Err("claude agents --json 输出不是 JSON 数组".into()),
        }
    }

    async fn read_logs(&self, id: &str) -> Result<String, String> {
        if id.is_empty() {
            return Ok(String::new());
        }
        let output = self
            .ops
            .run(
                vec!["logs".into(), id.to_string()],
                Self::limits(self.config.logs_timeout, MAX_LOG_STATE, true),
                None,
            )
            .await;
        if let Some(error) = &output.error {
            return Err(format!("claude logs 失败：{}", cap(error, 300, false)));
        }
        if output.code != Some(0) {
            return Err(format!(
                "claude logs 退出 {}：{}",
                code_text(&output),
                cap(&strip_ansi(&output.stderr), 500, false)
            ));
        }
        // logs 是 TTY 渲染文本：此处统一清洗，last_logs 与 emit.text 只见纯文本。
        Ok(strip_ansi(&output.stdout))
    }

    /// 精确停止指定后台会话；同一 ID 已确认停止则不重复执行（shutdown 幂等）。
    async fn stop_id(&self, id: &str) -> Result<(), String> {
        if id.is_empty() {
            return Err("后台 ID 尚未确定，未停止任何会话".into());
        }
        if self.state().stopped_ok_for.as_deref() == Some(id) {
            return Ok(());
        }
        let output = self
            .ops
            .run(
                vec!["stop".into(), id.to_string()],
                Self::limits(self.config.stop_timeout, 8 * 1024, false),
                None,
            )
            .await;
        let mut state = self.state();
        if output.succeeded() {
            state.stopped_ok_for = Some(id.to_string());
            state.cleanup_pending = false;
            Ok(())
        } else {
            state.cleanup_pending = true;
            Err(output
                .error
                .clone()
                .unwrap_or_else(|| format!("claude stop 退出 {}", code_text(&output))))
        }
    }

    /// logs 是整窗快照：只发增量；窗口滚动（前缀不再一致）时从分叉点续发并标注。
    fn emit_logs(&self, emit: &mut Emitter<'_>, text: &str) -> Result<(), String> {
        if text.is_empty() {
            return Ok(());
        }
        let delta = {
            let mut state = self.state();
            let previous = std::mem::take(&mut state.last_logs);
            let delta = if previous.is_empty() {
                text.to_string()
            } else if let Some(rest) = text.strip_prefix(previous.as_str()) {
                rest.to_string()
            } else {
                let shared = previous
                    .char_indices()
                    .zip(text.chars())
                    .take_while(|((_, a), b)| a == b)
                    .last()
                    .map(|((index, c), _)| index + c.len_utf8())
                    .unwrap_or(0);
                let marker = if shared == 0 {
                    "[claude logs 窗口更新]\n"
                } else {
                    ""
                };
                format!("{marker}{}", &text[shared..])
            };
            state.last_logs = cap(text, MAX_LOG_STATE, true);
            cap(&delta, MAX_LOG_DELTA, true)
        };
        emit.text(&delta)
    }

    fn emit_waiting(&self, emit: &mut Emitter<'_>, waiting: &str, id: &str) -> Result<(), String> {
        {
            let mut state = self.state();
            if state.waiting_open && state.last_waiting == waiting {
                return Ok(());
            }
            state.waiting_open = true;
            state.last_waiting = waiting.to_string();
        }
        emit.tool(
            STATUS_TOOL,
            "Claude 后台等待原生界面处理",
            ToolCallStatus::InProgress,
            None,
            Some(Value::String(format!(
                "等待：{waiting}。请用 claude attach {id} 或 agent view 审批；YELI 不会代答。"
            ))),
        )
    }

    fn clear_waiting(&self, emit: &mut Emitter<'_>, note: &str) -> Result<(), String> {
        {
            let mut state = self.state();
            if !state.waiting_open {
                return Ok(());
            }
            state.waiting_open = false;
            state.last_waiting.clear();
        }
        emit.tool(
            STATUS_TOOL,
            "Claude 后台等待已结束",
            ToolCallStatus::Completed,
            None,
            Some(Value::String(note.to_string())),
        )
    }

    fn emit_terminal(
        &self,
        emit: &mut Emitter<'_>,
        done: bool,
        output: &str,
    ) -> Result<(), String> {
        emit.tool(
            RESULT_TOOL,
            "Claude 后台终态证据",
            if done {
                ToolCallStatus::Completed
            } else {
                ToolCallStatus::Failed
            },
            None,
            Some(Value::String(output.to_string())),
        )
    }
}

fn cleanup_text(recovery: &Recovery) -> String {
    match (&recovery.found, &recovery.stopped) {
        (Found::One(entry), Some(Ok(()))) => format!(
            "已精确停止本任务会话 {}",
            entry.get("id").and_then(Value::as_str).unwrap_or_default()
        ),
        (_, Some(Err(e))) => format!("找到本任务会话但未能确认停止（{e}）"),
        (Found::Ambiguous(_), _) => "发现多个本任务候选，未停止任何会话，需人工处理".into(),
        _ => "未发现本任务会话，未停止任何会话".into(),
    }
}

fn code_text(output: &CliOutput) -> String {
    match (output.code, &output.error) {
        (Some(code), _) => format!("exit {code}"),
        (None, Some(error)) => error.clone(),
        (None, None) => "exit 未知".into(),
    }
}

#[cfg(test)]
mod tests;
