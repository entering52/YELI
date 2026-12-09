// Claude Code CLI 交互式（stream-json）驱动单测：内存 duplex 假 CLI，不启动真实 claude。
// 覆盖原 Node runner/对抗测试的核心断言：事件映射、坏行/巨型行、权限 fail-closed、
// control 未知子类型、result 失败、无 result 退出、取消 interrupt。
use super::*;
use std::sync::Mutex as StdMutex;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};

struct FakeCli {
    reader: BufReader<DuplexStream>,
    writer: DuplexStream,
}

impl FakeCli {
    async fn read(&mut self) -> Option<Value> {
        let mut line = String::new();
        let read = self.reader.read_line(&mut line).await.unwrap();
        (read > 0).then(|| serde_json::from_str(line.trim()).unwrap())
    }

    async fn send(&mut self, value: Value) {
        self.raw(&format!("{value}\n")).await;
    }

    async fn raw(&mut self, text: &str) {
        self.writer.write_all(text.as_bytes()).await.unwrap();
    }
}

fn policy(mode: ApprovalMode, workspace: &Path) -> PermissionPolicy {
    PermissionPolicy {
        forbidden_paths: vec![workspace.join("secrets")],
        workspace_root: workspace.to_path_buf(),
        mode,
    }
}

fn make_session(
    mode: ApprovalMode,
    workspace: &Path,
    asker: Option<Arc<dyn PermissionAsker>>,
) -> (ClaudeStreamSession, FakeCli) {
    let (client_stdin, cli_stdin) = tokio::io::duplex(4 * 1024 * 1024);
    let (cli_stdout, client_stdout) = tokio::io::duplex(4 * 1024 * 1024);
    let transport = AcpTransport::from_duplex(client_stdin, client_stdout);
    let session = ClaudeStreamSession::from_transport(transport, policy(mode, workspace), asker);
    (
        session,
        FakeCli {
            reader: BufReader::new(cli_stdin),
            writer: cli_stdout,
        },
    )
}

struct StubAsker(bool);

#[async_trait::async_trait]
impl PermissionAsker for StubAsker {
    async fn ask(&self, _tool_call_id: &str, _title: &str) -> bool {
        self.0
    }
}

type Events = Arc<StdMutex<Vec<DelegationEvent>>>;

async fn run_prompt(
    session: &ClaudeStreamSession,
    cancel: Arc<AcpCancellation>,
) -> (Result<PromptResponse, String>, Events) {
    let events: Events = Arc::default();
    let sink_events = events.clone();
    let mut sink = move |event: DelegationEvent| {
        sink_events.lock().unwrap().push(event);
        Ok(())
    };
    let result = session
        .send_prompt("做任务".into(), &mut sink, cancel)
        .await;
    (result, events)
}

fn texts(events: &Events) -> Vec<String> {
    events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|event| match event {
            DelegationEvent::Update(SessionUpdate::AgentMessageChunk(chunk)) => {
                match &chunk.content {
                    ContentBlock::Text(text) => Some(text.text.clone()),
                    _ => None,
                }
            }
            _ => None,
        })
        .collect()
}

#[test]
fn interactive_argv_is_the_documented_stream_json_contract() {
    let joined = INTERACTIVE_ARGS.join(" ");
    assert!(joined.starts_with(
        "-p --input-format stream-json --output-format stream-json --verbose --permission-prompt-tool=stdio"
    ));
    assert!(
        !joined.contains("--mcp-config"),
        "零下放：不得向子进程传 MCP 配置"
    );
    assert!(!joined.contains("dangerously"), "不得带放权参数");
}

#[tokio::test]
async fn stream_json_events_map_to_session_updates_and_end_turn() {
    let workspace = tempfile::tempdir().unwrap();
    let (session, mut cli) = make_session(ApprovalMode::AutoApprove, workspace.path(), None);
    let script = async {
        let first = cli.read().await.unwrap();
        assert_eq!(first["type"], "user");
        assert_eq!(first["message"]["content"][0]["text"], "做任务");
        cli.send(json!({"type": "system", "subtype": "init", "session_id": "sess-1"}))
            .await;
        cli.send(
            json!({"type": "assistant", "session_id": "sess-1", "message": {"content": [
                {"type": "thinking", "thinking": "想一想"},
                {"type": "text", "text": "你好"},
                {"type": "tool_use", "id": "tu1", "name": "Read", "input": {"file_path": "a.txt"}},
            ]}}),
        )
        .await;
        cli.send(json!({"type": "user", "message": {"content": [
            {"type": "tool_result", "tool_use_id": "tu1", "content": [{"type": "text", "text": "内容"}]},
        ]}}))
        .await;
        cli.send(json!({"type": "result", "subtype": "success", "result": "完成"}))
            .await;
        assert!(cli.read().await.is_none(), "result 之后必须关闭 stdin");
    };
    let ((result, events), ()) = tokio::join!(
        run_prompt(&session, Arc::new(AcpCancellation::default())),
        script
    );
    assert_eq!(result.unwrap().stopReason, StopReason::EndTurn);
    assert_eq!(
        texts(&events),
        ["你好"],
        "已有流式文本时不重复发 result 文本"
    );
    let events = events.lock().unwrap();
    let sessions: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            DelegationEvent::Session(native) => Some(native.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(sessions.len(), 1, "会话只上报一次");
    assert_eq!(sessions[0].native_session_id.as_deref(), Some("sess-1"));
    assert!(sessions[0]
        .log_path
        .as_deref()
        .is_some_and(|path| path.contains(".claude") && path.ends_with("sess-1.jsonl")));
    assert!(events.iter().any(|event| matches!(
        event,
        DelegationEvent::Update(SessionUpdate::AgentThoughtChunk(_))
    )));
    assert!(events.iter().any(|event| matches!(
        event,
        DelegationEvent::Update(SessionUpdate::ToolCall(call)) if call.toolCallId == "tu1" && call.title == "Read"
    )));
    assert!(events.iter().any(|event| matches!(
        event,
        DelegationEvent::Update(SessionUpdate::ToolCallUpdate(update))
            if update.toolCallId == "tu1"
                && update.status == Some(ToolCallStatus::Completed)
                && update.rawOutput == Some(json!("内容"))
    )));
}

#[tokio::test]
async fn banners_broken_json_unknown_events_and_huge_lines_do_not_break_the_turn() {
    let workspace = tempfile::tempdir().unwrap();
    let (session, mut cli) = make_session(ApprovalMode::AutoApprove, workspace.path(), None);
    let big = "A".repeat(1_500_000);
    let script = async {
        cli.read().await.unwrap();
        cli.raw("启动横幅（非 JSON）\n{ 这不是合法 JSON\n进度条 42%\r\n")
            .await;
        cli.send(json!({"type": "unknown_future_event", "payload": {"nested": 1}}))
            .await;
        cli.send(
            json!({"type": "assistant", "message": {"content": [{"type": "text", "text": big}]}}),
        )
        .await;
        cli.send(json!({"type": "result", "subtype": "success"}))
            .await;
    };
    let ((result, events), ()) = tokio::join!(
        run_prompt(&session, Arc::new(AcpCancellation::default())),
        script
    );
    assert_eq!(result.unwrap().stopReason, StopReason::EndTurn);
    assert_eq!(
        texts(&events)[0].len(),
        1_500_000,
        "巨型单行必须完整解析（截断在落盘侧）"
    );
}

#[tokio::test]
async fn result_text_is_used_when_no_text_was_streamed() {
    let workspace = tempfile::tempdir().unwrap();
    let (session, mut cli) = make_session(ApprovalMode::AutoApprove, workspace.path(), None);
    let script = async {
        cli.read().await.unwrap();
        cli.send(json!({"type": "result", "subtype": "success", "result": "最终答复"}))
            .await;
    };
    let ((result, events), ()) = tokio::join!(
        run_prompt(&session, Arc::new(AcpCancellation::default())),
        script
    );
    assert!(result.is_ok());
    assert_eq!(texts(&events), ["最终答复"]);
}

/// 驱动一次 can_use_tool，返回 CLI 收到的 control_response。
async fn permission_round(
    mode: ApprovalMode,
    asker: Option<Arc<dyn PermissionAsker>>,
    request: Value,
) -> Value {
    let workspace = tempfile::tempdir().unwrap();
    let (session, mut cli) = make_session(mode, workspace.path(), asker);
    let inside = workspace
        .path()
        .join("ok.txt")
        .to_string_lossy()
        .into_owned();
    let request = serde_json::from_str::<Value>(
        &request
            .to_string()
            .replace("{INSIDE}", &inside.replace('\\', "\\\\")),
    )
    .unwrap();
    let script = async {
        cli.read().await.unwrap();
        cli.send(json!({"type": "control_request", "request_id": "req-1", "request": request}))
            .await;
        let response = cli.read().await.unwrap();
        cli.send(json!({"type": "result", "subtype": "success", "result": "ok"}))
            .await;
        response
    };
    let ((result, _), response) = tokio::join!(
        run_prompt(&session, Arc::new(AcpCancellation::default())),
        script
    );
    assert!(result.is_ok(), "{result:?}");
    assert_eq!(response["type"], "control_response");
    assert_eq!(response["response"]["request_id"], "req-1");
    response
}

fn behavior(response: &Value) -> &str {
    response["response"]["response"]["behavior"]
        .as_str()
        .unwrap_or("")
}

#[tokio::test]
async fn can_use_tool_follows_policy_and_asker_fail_closed() {
    let write_inside = json!({"subtype": "can_use_tool", "tool_name": "Write", "tool_use_id": "t1",
        "input": {"file_path": "{INSIDE}", "content": "x"}});
    let allowed = permission_round(ApprovalMode::AutoApprove, None, write_inside.clone()).await;
    assert_eq!(behavior(&allowed), "allow");
    assert_eq!(
        allowed["response"]["response"]["updatedInput"]["content"],
        "x"
    );

    let outside = json!({"subtype": "can_use_tool", "tool_name": "Read",
        "input": {"file_path": "../outside.txt"}});
    assert_eq!(
        behavior(&permission_round(ApprovalMode::AutoApprove, None, outside).await),
        "deny"
    );

    let forbidden = json!({"subtype": "can_use_tool", "tool_name": "Edit",
        "input": {"file_path": "secrets/key.pem"}});
    assert_eq!(
        behavior(&permission_round(ApprovalMode::AutoApprove, None, forbidden).await),
        "deny"
    );

    let yes: Arc<dyn PermissionAsker> = Arc::new(StubAsker(true));
    let no: Arc<dyn PermissionAsker> = Arc::new(StubAsker(false));
    assert_eq!(
        behavior(&permission_round(ApprovalMode::AskUser, Some(yes), write_inside.clone()).await),
        "allow"
    );
    assert_eq!(
        behavior(&permission_round(ApprovalMode::AskUser, Some(no), write_inside.clone()).await),
        "deny"
    );
    assert_eq!(
        behavior(&permission_round(ApprovalMode::AskUser, None, write_inside.clone()).await),
        "deny",
        "AskUser 无裁决器必须 fail-closed"
    );
    assert_eq!(
        behavior(&permission_round(ApprovalMode::RejectAll, None, write_inside).await),
        "deny"
    );
}

#[tokio::test]
async fn unknown_control_subtype_is_answered_with_error() {
    let response = permission_round(
        ApprovalMode::AutoApprove,
        None,
        json!({"subtype": "set_model", "model": "x"}),
    )
    .await;
    assert_eq!(response["response"]["subtype"], "error");
    assert!(response["response"]["error"]
        .as_str()
        .unwrap()
        .contains("set_model"));
}

#[tokio::test]
async fn failed_result_and_missing_result_are_errors_not_success() {
    let workspace = tempfile::tempdir().unwrap();
    let (session, mut cli) = make_session(ApprovalMode::AutoApprove, workspace.path(), None);
    let script = async {
        cli.read().await.unwrap();
        cli.send(
            json!({"type": "result", "subtype": "error_max_turns", "is_error": true,
            "errors": ["达到最大轮数"]}),
        )
        .await;
    };
    let ((result, _), ()) = tokio::join!(
        run_prompt(&session, Arc::new(AcpCancellation::default())),
        script
    );
    let error = result.unwrap_err();
    assert!(
        error.contains("error_max_turns") && error.contains("达到最大轮数"),
        "{error}"
    );

    let (session, mut cli) = make_session(ApprovalMode::AutoApprove, workspace.path(), None);
    let script = async {
        cli.read().await.unwrap();
        cli.send(json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "半截"}]}}))
            .await;
        drop(cli);
    };
    let ((result, _), ()) = tokio::join!(
        run_prompt(&session, Arc::new(AcpCancellation::default())),
        script
    );
    assert!(result.unwrap_err().contains("未返回 result"));
}

#[tokio::test]
async fn cancel_sends_interrupt_and_reports_cancelled_within_grace() {
    let workspace = tempfile::tempdir().unwrap();
    let (session, mut cli) = make_session(ApprovalMode::AutoApprove, workspace.path(), None);
    let cancel = Arc::new(AcpCancellation::default());
    let trigger = cancel.clone();
    let script = async {
        cli.read().await.unwrap();
        cli.send(json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "working"}]}}))
            .await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        trigger.cancel();
        let interrupt = cli.read().await.unwrap();
        assert_eq!(interrupt["type"], "control_request");
        assert_eq!(interrupt["request"]["subtype"], "interrupt");
        cli
    };
    let started = std::time::Instant::now();
    let ((result, _), _cli) = tokio::join!(run_prompt(&session, cancel.clone()), script);
    assert_eq!(result.unwrap().stopReason, StopReason::Cancelled);
    assert!(cancel
        .test_cancel_sent
        .load(std::sync::atomic::Ordering::SeqCst));
    assert!(started.elapsed() < INTERRUPT_GRACE + Duration::from_secs(2));
}

#[test]
fn tool_input_paths_and_write_tools() {
    let input = json!({"file_path": "a", "notebook_path": "b", "paths": ["c", "a"],
        "old_file_path": "d", "command": "rm -rf /", "pathological": "x"});
    let mut paths = paths_from_input(&input, Some("blocked"));
    paths.sort();
    assert_eq!(paths, ["a", "b", "blocked", "c", "d"]);
    assert!(is_write_tool("multiedit") && is_write_tool("NotebookEdit"));
    assert!(!is_write_tool("Bash") && !is_write_tool("Read"));
}

#[test]
fn claude_log_path_slugs_the_cwd() {
    let path = claude_log_path(Path::new("D:/work space/yeli"), "abc").unwrap();
    assert!(path.contains("D--work-space-yeli"), "{path}");
    assert!(path.ends_with("abc.jsonl"));
}
