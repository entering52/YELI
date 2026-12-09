// src-tauri/crates/yeli-core/src/orchestrator/claude_cli.rs
// 所属层级：L3 Agent 核心层
// 职责：Claude Code CLI 的 Rust 原生驱动（替代原 Node runner claude.mjs / claude_background.mjs）。
//   - ask（tools.confirmWrites=true）：`claude -p --input-format stream-json --output-format stream-json
//     --verbose --permission-prompt-tool=stdio` 双向 NDJSON；`control_request(can_use_tool)` 交
//     PermissionPolicy / PermissionAsker 裁决后写回 `control_response`，未知控制子类型一律 error（fail-closed）。
//   - auto：`claude --bg` 后台托管 + `claude agents` / `claude logs` / `claude stop`（见 claude_cli/background.rs），
//     与 open_native.rs 的 `claude attach <background_id>` 对齐。
// 对应规则：限制.md #73（文件头注释）、#12（禁 unwrap/expect/panic）、#16（长任务可取消）
//
// 零下放：不向子进程传任何 MCP 配置（无 --mcp-config），本机 MCP 服务器只服务夜璃宿主自己。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use yeli_protocol::NativeSessionRef;

use super::acp::client::AcpCancellation;
use super::acp::frame::{AcpTransport, FrameError};
use super::acp::types::{
    ContentBlock, ContentChunk, PromptResponse, SessionUpdate, StopReason, TextContent, ToolCall,
    ToolCallStatus, ToolCallUpdate,
};
use super::acp::{ApprovalMode, PermissionAsker, PermissionPolicy};
use super::delegation_client::DelegationEvent;

mod background;
pub use background::ClaudeBackgroundSession;

/// ask 模式 argv（与 claude-agent-sdk 内部 spawn 同款）：prompt 经 stdin 的 user 消息写入，
/// stdin 保持存活直到 result（提前关闭会让 CLI 空跑退出）。
pub(crate) const INTERACTIVE_ARGS: &[&str] = &[
    "-p",
    "--input-format",
    "stream-json",
    "--output-format",
    "stream-json",
    "--verbose",
    "--permission-prompt-tool=stdio",
    "--permission-mode",
    "default",
    "--setting-sources",
    "user,project,local",
];

/// 取消后等待 interrupt 收尾的宽限；超时由 shutdown 强杀进程树。
const INTERRUPT_GRACE: Duration = Duration::from_secs(3);
/// result 之后等待 CLI 自然退出（用于识别「success 后崩溃」）。
const EXIT_WAIT: Duration = Duration::from_secs(10);
const DENY_MESSAGE: &str = "用户或工作区权限策略拒绝了此工具调用";

pub type EventSink<'a> = &'a mut dyn FnMut(DelegationEvent) -> Result<(), String>;

/// Claude Code 委托客户端：按审批模式二选一（ask → 交互式 stream-json，auto → 原生后台）。
pub enum ClaudeCliClient {
    Interactive(Box<ClaudeStreamSession>),
    Background(Box<ClaudeBackgroundSession>),
}

impl ClaudeCliClient {
    pub async fn launch(
        executable: &Path,
        cwd: &Path,
        policy: PermissionPolicy,
        asker: Option<Arc<dyn PermissionAsker>>,
        cancel: &AcpCancellation,
    ) -> Result<Self, String> {
        if cancel.is_cancelled() {
            return Err("Claude 委托启动已取消".into());
        }
        if policy.mode == ApprovalMode::AutoApprove {
            ClaudeBackgroundSession::launch(executable, cwd, &policy, cancel)
                .await
                .map(|session| Self::Background(Box::new(session)))
        } else {
            ClaudeStreamSession::launch(executable, cwd, policy, asker)
                .map(|session| Self::Interactive(Box::new(session)))
        }
    }

    pub async fn send_prompt(
        &self,
        prompt: String,
        sink: EventSink<'_>,
        cancel: Arc<AcpCancellation>,
    ) -> Result<PromptResponse, String> {
        match self {
            Self::Interactive(session) => session.send_prompt(prompt, sink, cancel).await,
            Self::Background(session) => session.send_prompt(prompt, sink, cancel).await,
        }
    }

    pub async fn shutdown(&self) -> Result<(), String> {
        match self {
            Self::Interactive(session) => {
                session.transport.kill_and_close().await;
                Ok(())
            }
            Self::Background(session) => session.shutdown().await,
        }
    }

    /// 交互式进程「非主动杀」的死亡 = 崩溃；后台模式无常驻子进程，恒 false。
    pub async fn died_unexpectedly(&self) -> bool {
        match self {
            Self::Interactive(session) => session.transport.child_died_unexpectedly().await,
            Self::Background(_) => false,
        }
    }

    #[cfg(test)]
    pub(crate) async fn test_child_state(&self) -> (Option<u32>, Option<std::process::ExitStatus>) {
        match self {
            Self::Interactive(session) => session.transport.test_child_state().await,
            Self::Background(_) => (None, None),
        }
    }
}

fn cancelled() -> PromptResponse {
    PromptResponse {
        stopReason: StopReason::Cancelled,
    }
}

// ─── 事件发射（工具 id 去重：首次 ToolCall，之后 ToolCallUpdate）──────────

pub(crate) struct Emitter<'a> {
    sink: EventSink<'a>,
    seen_tools: HashSet<String>,
    pub(crate) emitted_text: bool,
}

impl<'a> Emitter<'a> {
    pub(crate) fn new(sink: EventSink<'a>) -> Self {
        Self {
            sink,
            seen_tools: HashSet::new(),
            emitted_text: false,
        }
    }

    fn chunk(text: &str) -> ContentChunk {
        ContentChunk {
            content: ContentBlock::Text(TextContent {
                text: text.to_string(),
            }),
            messageId: None,
        }
    }

    pub(crate) fn text(&mut self, text: &str) -> Result<(), String> {
        if text.is_empty() {
            return Ok(());
        }
        self.emitted_text = true;
        (self.sink)(DelegationEvent::Update(SessionUpdate::AgentMessageChunk(
            Self::chunk(text),
        )))
    }

    pub(crate) fn thought(&mut self, text: &str) -> Result<(), String> {
        if text.is_empty() {
            return Ok(());
        }
        (self.sink)(DelegationEvent::Update(SessionUpdate::AgentThoughtChunk(
            Self::chunk(text),
        )))
    }

    pub(crate) fn session(&mut self, native: NativeSessionRef) -> Result<(), String> {
        (self.sink)(DelegationEvent::Session(native))
    }

    pub(crate) fn tool(
        &mut self,
        id: &str,
        title: &str,
        status: ToolCallStatus,
        input: Option<Value>,
        output: Option<Value>,
    ) -> Result<(), String> {
        let update = if self.seen_tools.insert(id.to_string()) {
            SessionUpdate::ToolCall(ToolCall {
                toolCallId: id.to_string(),
                title: title.to_string(),
                kind: None,
                status: Some(status),
                content: vec![],
                locations: vec![],
                rawInput: input,
                rawOutput: output,
            })
        } else {
            SessionUpdate::ToolCallUpdate(ToolCallUpdate {
                toolCallId: id.to_string(),
                kind: None,
                status: Some(status),
                title: (!title.is_empty()).then(|| title.to_string()),
                content: None,
                locations: None,
                rawInput: input,
                rawOutput: output,
            })
        };
        (self.sink)(DelegationEvent::Update(update))
    }
}

// ─── 交互式 stream-json 会话 ─────────────────────────────────────────

pub struct ClaudeStreamSession {
    transport: AcpTransport,
    policy: PermissionPolicy,
    asker: Option<Arc<dyn PermissionAsker>>,
    cwd: PathBuf,
}

impl ClaudeStreamSession {
    fn launch(
        executable: &Path,
        cwd: &Path,
        policy: PermissionPolicy,
        asker: Option<Arc<dyn PermissionAsker>>,
    ) -> Result<Self, String> {
        let mut command = super::cli_spawn::command(executable, INTERACTIVE_ARGS, cwd);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let child = command
            .spawn()
            .map_err(|e| format!("启动 Claude Code CLI 失败（{}）: {e}", executable.display()))?;
        let transport =
            AcpTransport::new(child).map_err(|e| format!("创建 Claude CLI 管道失败: {e}"))?;
        Ok(Self {
            transport,
            policy,
            asker,
            cwd: cwd.to_path_buf(),
        })
    }

    #[cfg(test)]
    pub(crate) fn from_transport(
        transport: AcpTransport,
        policy: PermissionPolicy,
        asker: Option<Arc<dyn PermissionAsker>>,
    ) -> Self {
        Self {
            transport,
            policy,
            asker,
            cwd: PathBuf::from("D:/work space"),
        }
    }

    pub async fn send_prompt(
        &self,
        prompt: String,
        sink: EventSink<'_>,
        cancel: Arc<AcpCancellation>,
    ) -> Result<PromptResponse, String> {
        if cancel.is_cancelled() {
            return Ok(cancelled());
        }
        let run = self.run(prompt, sink);
        tokio::pin!(run);
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {},
            result = &mut run => return result,
        }
        // 取消：先发 interrupt 控制请求让 CLI 收尾当前回合，宽限内等它结束；
        // 之后无论结果如何都按取消上报，残余进程由 shutdown 的 taskkill /T 兜底。
        let grace = async {
            if let Err(e) = self.transport.write_message(&interrupt_request()).await {
                eprintln!("[yeli][claude] 发送 interrupt 失败: {e}");
            }
            #[cfg(test)]
            cancel
                .test_cancel_sent
                .store(true, std::sync::atomic::Ordering::SeqCst);
            (&mut run).await
        };
        if tokio::time::timeout(INTERRUPT_GRACE, grace).await.is_err() {
            eprintln!("[yeli][claude] interrupt 宽限内未收尾，交由 shutdown 强杀进程树");
        }
        Ok(cancelled())
    }

    async fn run(&self, prompt: String, sink: EventSink<'_>) -> Result<PromptResponse, String> {
        let mut emit = Emitter::new(sink);
        self.write(&json!({
            "type": "user",
            "session_id": "",
            "message": {"role": "user", "content": [{"type": "text", "text": prompt}]},
            "parent_tool_use_id": null,
        }))
        .await?;
        let mut reported = false;
        loop {
            let message = match self.transport.read_value().await {
                Ok(message) => message,
                Err(FrameError::Eof) => return Err(self.exited_without_result().await),
                Err(e) => return Err(format!("读取 Claude CLI 输出失败: {e}")),
            };
            if !reported {
                if let Some(id) = message
                    .get("session_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                {
                    reported = true;
                    emit.session(NativeSessionRef {
                        native_session_id: Some(id.to_string()),
                        background_id: None,
                        log_path: claude_log_path(&self.cwd, id),
                        live_url: None,
                    })?;
                }
            }
            match message.get("type").and_then(Value::as_str) {
                Some("control_request") => self.handle_control(&message).await?,
                Some("assistant") => map_assistant(&message, &mut emit)?,
                Some("user") => map_tool_results(&message, &mut emit)?,
                Some("result") => return self.finish(&message, &mut emit).await,
                _ => {}
            }
        }
    }

    async fn write(&self, message: &Value) -> Result<(), String> {
        self.transport
            .write_message(message)
            .await
            .map_err(|e| format!("写入 Claude CLI stdin 失败: {e}"))
    }

    async fn finish(
        &self,
        message: &Value,
        emit: &mut Emitter<'_>,
    ) -> Result<PromptResponse, String> {
        let subtype = message.get("subtype").and_then(Value::as_str).unwrap_or("");
        let is_error = message
            .get("is_error")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let result_text = message.get("result").and_then(Value::as_str).unwrap_or("");
        // result 已到手：结束 stdin 让 CLI 正常退出（stream-json 输入模式默认等待后续输入）。
        self.transport.close_stdin().await;
        if subtype == "success" && !is_error {
            if !emit.emitted_text {
                emit.text(result_text)?;
            }
            // success 后仍可能非 0 退出（收尾崩溃）：不得虚报成功。
            if let Some(status) = self.transport.wait_for_exit(EXIT_WAIT).await {
                if !status.success() {
                    return Err(format!(
                        "Claude 已返回 result success 但进程异常退出（{status}）：{}",
                        self.stderr_excerpt()
                    ));
                }
            }
            return Ok(PromptResponse {
                stopReason: StopReason::EndTurn,
            });
        }
        let errors: Vec<&str> = message
            .get("errors")
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let detail = if !errors.is_empty() {
            errors.join("\n")
        } else if !result_text.is_empty() {
            result_text.to_string()
        } else {
            "unknown".to_string()
        };
        Err(format!("Claude 回合失败（{subtype}）：{detail}"))
    }

    async fn exited_without_result(&self) -> String {
        let status = self
            .transport
            .wait_for_exit(Duration::from_secs(2))
            .await
            .map(|status| status.to_string())
            .unwrap_or_else(|| "退出状态未知".into());
        format!(
            "Claude CLI 未返回 result 即退出（{status}）：{}",
            self.stderr_excerpt()
        )
    }

    fn stderr_excerpt(&self) -> String {
        let tail = self.transport.stderr_tail();
        if tail.trim().is_empty() {
            return "无 stderr 输出".into();
        }
        let start = tail
            .char_indices()
            .rev()
            .nth(2000)
            .map(|(index, _)| index)
            .unwrap_or(0);
        crate::sanitize_log_message(tail[start..].trim())
    }

    /// `control_request`：只认 can_use_tool；其它子类型回 error（fail-closed，绝不默认放权）。
    async fn handle_control(&self, message: &Value) -> Result<(), String> {
        let request_id = message.get("request_id").cloned().unwrap_or(Value::Null);
        let empty = json!({});
        let request = message.get("request").unwrap_or(&empty);
        let subtype = request.get("subtype").and_then(Value::as_str).unwrap_or("");
        if subtype != "can_use_tool" {
            return self
                .write(&json!({
                    "type": "control_response",
                    "response": {
                        "subtype": "error",
                        "request_id": request_id,
                        "error": format!("不支持的控制请求子类型: {subtype}"),
                    },
                }))
                .await;
        }
        let tool = request
            .get("tool_name")
            .and_then(Value::as_str)
            .unwrap_or("工具");
        let blocked = request.get("blocked_path").and_then(Value::as_str);
        let input = request.get("input").cloned().unwrap_or_else(|| json!({}));
        let id = request
            .get("tool_use_id")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| match &request_id {
                Value::String(id) => id.clone(),
                other => other.to_string(),
            });
        let title = request
            .get("title")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| {
                let reason = request
                    .get("decision_reason")
                    .and_then(Value::as_str)
                    .unwrap_or("请求工具权限");
                format!("{tool}: {reason}")
            });
        let paths = paths_from_input(&input, blocked);
        let write = is_write_tool(tool) || blocked.is_some();
        let approved = decide_permission(
            &self.policy,
            self.asker.as_ref(),
            &id,
            &title,
            &paths,
            write,
        )
        .await;
        let response = if approved {
            json!({"behavior": "allow", "updatedInput": input})
        } else {
            json!({"behavior": "deny", "message": DENY_MESSAGE})
        };
        self.write(&json!({
            "type": "control_response",
            "response": {"subtype": "success", "request_id": request_id, "response": response},
        }))
        .await
    }
}

fn interrupt_request() -> Value {
    json!({
        "type": "control_request",
        "request_id": format!("yeli-interrupt-{}", uuid::Uuid::new_v4()),
        "request": {"subtype": "interrupt"},
    })
}

/// Claude Code 原生记录：`~/.claude/projects/<cwd 非字母数字→'-'>/<session_id>.jsonl`。
pub(crate) fn claude_log_path(cwd: &Path, session_id: &str) -> Option<String> {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))?;
    let slug: String = cwd
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let path = PathBuf::from(home)
        .join(".claude")
        .join("projects")
        .join(slug)
        .join(format!("{session_id}.jsonl"));
    Some(path.to_string_lossy().into_owned())
}

fn map_assistant(message: &Value, emit: &mut Emitter<'_>) -> Result<(), String> {
    let Some(blocks) = message
        .pointer("/message/content")
        .and_then(Value::as_array)
    else {
        return Ok(());
    };
    for block in blocks {
        match block.get("type").and_then(Value::as_str) {
            Some("text") => emit.text(block.get("text").and_then(Value::as_str).unwrap_or(""))?,
            Some("thinking") => {
                emit.thought(block.get("thinking").and_then(Value::as_str).unwrap_or(""))?
            }
            Some("tool_use") => {
                let id = block
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("claude-tool");
                let name = block.get("name").and_then(Value::as_str).unwrap_or("工具");
                emit.tool(
                    id,
                    name,
                    ToolCallStatus::InProgress,
                    block.get("input").cloned(),
                    None,
                )?;
            }
            _ => {}
        }
    }
    Ok(())
}

fn map_tool_results(message: &Value, emit: &mut Emitter<'_>) -> Result<(), String> {
    let Some(blocks) = message
        .pointer("/message/content")
        .and_then(Value::as_array)
    else {
        return Ok(());
    };
    for block in blocks {
        if block.get("type").and_then(Value::as_str) != Some("tool_result") {
            continue;
        }
        let id = block
            .get("tool_use_id")
            .and_then(Value::as_str)
            .unwrap_or("claude-tool");
        let output = match block.get("content") {
            Some(Value::String(text)) => text.clone(),
            Some(Value::Array(parts)) => parts
                .iter()
                .filter_map(|part| part.get("text").and_then(Value::as_str))
                .collect::<String>(),
            _ => String::new(),
        };
        let failed = block
            .get("is_error")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let status = if failed {
            ToolCallStatus::Failed
        } else {
            ToolCallStatus::Completed
        };
        emit.tool(id, "", status, None, Some(Value::String(output)))?;
    }
    Ok(())
}

/// 工具入参里的路径字段（file_path / path / notebook_path / paths / files 及 `*_path` 等）。
pub(crate) fn paths_from_input(input: &Value, blocked_path: Option<&str>) -> Vec<String> {
    const KEYS: &[&str] = &[
        "file_path",
        "filepath",
        "path",
        "notebook_path",
        "paths",
        "files",
    ];
    let mut paths: Vec<String> = Vec::new();
    let mut push = |value: &str| {
        if !paths.iter().any(|existing| existing == value) {
            paths.push(value.to_string());
        }
    };
    if let Some(blocked) = blocked_path {
        push(blocked);
    }
    if let Some(fields) = input.as_object() {
        for (key, value) in fields {
            let lower = key.to_ascii_lowercase();
            let matches = KEYS
                .iter()
                .any(|k| lower == *k || lower.ends_with(&format!("_{k}")));
            if !matches {
                continue;
            }
            match value {
                Value::String(item) => push(item),
                Value::Array(items) => items.iter().filter_map(Value::as_str).for_each(&mut push),
                _ => {}
            }
        }
    }
    paths
}

pub(crate) fn is_write_tool(name: &str) -> bool {
    ["Write", "Edit", "MultiEdit", "NotebookEdit"]
        .iter()
        .any(|tool| tool.eq_ignore_ascii_case(name))
}

/// 路径边界（读：工作区内且非禁路径；写：同上且可写）先行，再按审批模式裁决。
pub(crate) async fn decide_permission(
    policy: &PermissionPolicy,
    asker: Option<&Arc<dyn PermissionAsker>>,
    id: &str,
    title: &str,
    paths: &[String],
    write: bool,
) -> bool {
    for path in paths {
        let checked = if write {
            policy.check_write_path(path)
        } else {
            policy.check_read_path(path)
        };
        if let Err(error) = checked {
            eprintln!(
                "{}",
                crate::sanitize_log_message(&format!("[yeli][claude] 权限路径拒绝: {error}"))
            );
            return false;
        }
    }
    match policy.mode {
        ApprovalMode::AutoApprove => true,
        ApprovalMode::AskUser => match asker {
            Some(asker) => asker.ask(id, title).await,
            None => false,
        },
        #[cfg(test)]
        ApprovalMode::RejectAll => false,
    }
}

#[cfg(test)]
mod tests;
