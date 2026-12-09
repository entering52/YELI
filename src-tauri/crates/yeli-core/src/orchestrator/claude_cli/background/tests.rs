// Claude 原生后台（--bg）驱动单测：内存假 CLI（实现 --help / agents / --bg / logs / stop），
// 不启动真实 claude。原 Node 测试 delegation-claude-background.test.mjs 的核心断言逐条迁入。
use super::*;
use crate::orchestrator::acp::types::{SessionUpdate, ToolCallStatus};
use crate::orchestrator::acp::ApprovalMode;
use crate::orchestrator::delegation_client::DelegationEvent;
use serde_json::json;
use std::sync::Mutex as StdMutex;

const HELP: &str = "Usage: claude [options]\n  --bg, --background  run in background\nCommands:\n  agents  attach  logs  stop\n";

#[derive(Clone, Copy, PartialEq)]
enum Launch {
    Ok,
    TwoCandidates,
    Untrusted,
    /// 派出后台后挂住，直到超时（timeout）或取消。
    DispatchThenHang,
}

struct FakeState {
    help_code: i32,
    launch: Launch,
    /// 启动后每次 agents 调用依次取用的状态；取完停在最后一个。
    states: Vec<&'static str>,
    state_index: usize,
    /// 启动后第 N 次 agents 起本任务会话从列表消失（None = 不消失）。
    vanish_after: Option<usize>,
    logs: Vec<&'static str>,
    log_index: usize,
    stop_code: i32,
    launched: bool,
    launch_count: usize,
    agents_calls: usize,
    agents_after_launch: usize,
    bg_args: Vec<String>,
    stops: Vec<String>,
}

struct FakeClaude {
    cwd: PathBuf,
    state: StdMutex<FakeState>,
}

impl FakeClaude {
    fn new(cwd: &Path, launch: Launch, states: Vec<&'static str>) -> Arc<Self> {
        Arc::new(Self {
            cwd: cwd.to_path_buf(),
            state: StdMutex::new(FakeState {
                help_code: 0,
                launch,
                states,
                state_index: 0,
                vanish_after: None,
                logs: vec!["hello", "hello world"],
                log_index: 0,
                stop_code: 0,
                launched: false,
                launch_count: 0,
                agents_calls: 0,
                agents_after_launch: 0,
                bg_args: Vec::new(),
                stops: Vec::new(),
            }),
        })
    }

    fn with(self: Arc<Self>, edit: impl FnOnce(&mut FakeState)) -> Arc<Self> {
        edit(&mut self.state.lock().unwrap());
        self
    }

    fn stops(&self) -> Vec<String> {
        self.state.lock().unwrap().stops.clone()
    }

    fn agents(&self) -> Vec<Value> {
        let mut state = self.state.lock().unwrap();
        state.agents_calls += 1;
        let mut list = vec![
            json!({"kind": "background", "id": "other-1", "sessionId": "other-s",
            "name": "someone-else", "cwd": self.cwd.to_string_lossy(), "state": "running"}),
        ];
        if !state.launched {
            return list;
        }
        state.agents_after_launch += 1;
        if state
            .vanish_after
            .is_some_and(|after| state.agents_after_launch > after)
        {
            return list;
        }
        let name = state
            .bg_args
            .iter()
            .position(|arg| arg == "--name")
            .and_then(|index| state.bg_args.get(index + 1).cloned())
            .unwrap_or_default();
        let current = if state.stops.iter().any(|id| id == "bg_1") && state.stop_code == 0 {
            "stopped"
        } else {
            let index = state.state_index.min(state.states.len().saturating_sub(1));
            state.state_index += 1;
            state.states.get(index).copied().unwrap_or("running")
        };
        let own = |id: &str, session: &str| {
            json!({"kind": "background", "id": id, "sessionId": session, "name": name,
                "cwd": self.cwd.to_string_lossy(), "state": current, "waitingFor": "permission prompt"})
        };
        list.push(own("bg_1", "sess_1"));
        if state.launch == Launch::TwoCandidates {
            list.push(own("bg_2", "sess_2"));
        }
        list
    }
}

#[async_trait::async_trait]
impl ClaudeOps for Arc<FakeClaude> {
    async fn run(
        &self,
        args: Vec<String>,
        limits: RunLimits,
        cancel: Option<&AcpCancellation>,
    ) -> CliOutput {
        let ok = |stdout: String| CliOutput {
            code: Some(0),
            stdout,
            ..CliOutput::default()
        };
        match args.first().map(String::as_str) {
            Some("--help") => {
                let code = self.state.lock().unwrap().help_code;
                CliOutput {
                    code: Some(code),
                    stdout: HELP.into(),
                    ..CliOutput::default()
                }
            }
            Some("agents") => ok(Value::Array(self.agents()).to_string()),
            Some("logs") => {
                let mut state = self.state.lock().unwrap();
                let index = state.log_index.min(state.logs.len() - 1);
                state.log_index += 1;
                ok(state.logs[index].to_string())
            }
            Some("stop") => {
                let mut state = self.state.lock().unwrap();
                state.stops.push(args[1].clone());
                CliOutput {
                    code: Some(state.stop_code),
                    ..CliOutput::default()
                }
            }
            Some("--bg") => {
                let launch = {
                    let mut state = self.state.lock().unwrap();
                    state.launch_count += 1;
                    state.bg_args = args.clone();
                    state.launch
                };
                match launch {
                    Launch::Untrusted => CliOutput {
                        code: Some(1),
                        stderr: "Error: Workspace not trusted".into(),
                        ..CliOutput::default()
                    },
                    Launch::DispatchThenHang => {
                        self.state.lock().unwrap().launched = true;
                        let never = AcpCancellation::default();
                        tokio::select! {
                            _ = cancel.unwrap_or(&never).cancelled() => CliOutput {
                                cancelled: true,
                                error: Some("已取消".into()),
                                ..CliOutput::default()
                            },
                            _ = tokio::time::sleep(limits.timeout) => CliOutput {
                                timed_out: true,
                                error: Some("timeout".into()),
                                ..CliOutput::default()
                            },
                        }
                    }
                    Launch::Ok | Launch::TwoCandidates => {
                        self.state.lock().unwrap().launched = true;
                        ok(String::new())
                    }
                }
            }
            _ => CliOutput {
                code: Some(2),
                ..CliOutput::default()
            },
        }
    }
}

fn fast_config() -> BackgroundConfig {
    BackgroundConfig {
        help_timeout: Duration::from_secs(2),
        launch_timeout: Duration::from_millis(300),
        init_timeout: Duration::from_millis(500),
        observe_timeout: Duration::from_secs(10),
        poll: Duration::from_millis(5),
        recover: Duration::from_millis(300),
        agents_timeout: Duration::from_secs(2),
        logs_timeout: Duration::from_secs(2),
        stop_timeout: Duration::from_secs(2),
    }
}

fn bg_session(fake: &Arc<FakeClaude>, cwd: &Path) -> ClaudeBackgroundSession {
    let policy = PermissionPolicy {
        forbidden_paths: vec![cwd.join("forbidden")],
        workspace_root: cwd.to_path_buf(),
        mode: ApprovalMode::AutoApprove,
    };
    ClaudeBackgroundSession::with_ops(Box::new(fake.clone()), cwd, &policy, fast_config())
}

type Events = Arc<StdMutex<Vec<DelegationEvent>>>;

async fn drive(
    session: &ClaudeBackgroundSession,
    cancel: Arc<AcpCancellation>,
) -> (Result<PromptResponse, String>, Events) {
    let events: Events = Arc::default();
    let sink_events = events.clone();
    let mut sink = move |event: DelegationEvent| {
        sink_events.lock().unwrap().push(event);
        Ok(())
    };
    let result = session
        .send_prompt("多行\n任务".into(), &mut sink, cancel)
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
                    crate::orchestrator::acp::ContentBlock::Text(text) => Some(text.text.clone()),
                    _ => None,
                }
            }
            _ => None,
        })
        .collect()
}

fn natives(events: &Events) -> Vec<NativeSessionRef> {
    events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|event| match event {
            DelegationEvent::Session(native) => Some(native.clone()),
            _ => None,
        })
        .collect()
}

fn tool_outputs(events: &Events) -> Vec<(Option<ToolCallStatus>, String)> {
    events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|event| match event {
            DelegationEvent::Update(SessionUpdate::ToolCall(call)) => {
                Some((call.status.clone(), call.rawOutput.clone()))
            }
            DelegationEvent::Update(SessionUpdate::ToolCallUpdate(update)) => {
                Some((update.status.clone(), update.rawOutput.clone()))
            }
            _ => None,
        })
        .map(|(status, output)| {
            (
                status,
                output
                    .and_then(|o| o.as_str().map(str::to_owned))
                    .unwrap_or_default(),
            )
        })
        .collect()
}

#[tokio::test]
async fn capability_reads_help_only_and_reports_exit_code() {
    let cwd = tempfile::tempdir().unwrap();
    let fake = FakeClaude::new(cwd.path(), Launch::Ok, vec!["done"]);
    let session = bg_session(&fake, cwd.path());
    session
        .ensure_capability(&AcpCancellation::default())
        .await
        .unwrap();
    assert_eq!(
        fake.state.lock().unwrap().launch_count,
        0,
        "探测不得启动任务"
    );
    let bad = FakeClaude::new(cwd.path(), Launch::Ok, vec![]).with(|s| s.help_code = 1);
    let error = bg_session(&bad, cwd.path())
        .ensure_capability(&AcpCancellation::default())
        .await
        .unwrap_err();
    assert!(error.contains("退出") && error.contains('1'), "{error}");
}

#[tokio::test]
async fn normal_run_binds_unique_session_streams_log_deltas_and_flags_done_evidence() {
    let cwd = tempfile::tempdir().unwrap();
    let fake = FakeClaude::new(cwd.path(), Launch::Ok, vec!["running", "done"]);
    let session = bg_session(&fake, cwd.path());
    let (result, events) = drive(&session, Arc::new(AcpCancellation::default())).await;
    assert_eq!(result.unwrap().stopReason, StopReason::EndTurn);
    let natives = natives(&events);
    assert_eq!(natives.len(), 1);
    assert_eq!(natives[0].background_id.as_deref(), Some("bg_1"));
    assert_eq!(natives[0].native_session_id.as_deref(), Some("sess_1"));
    let texts = texts(&events);
    assert_eq!(texts.first().map(String::as_str), Some("hello"));
    assert!(
        texts.contains(&" world".to_string()),
        "logs 只发增量: {texts:?}"
    );
    assert_eq!(texts.last().map(String::as_str), Some(DONE_EVIDENCE_NOTE));
    let terminal = tool_outputs(&events).pop().unwrap();
    assert!(terminal.1.contains("无结构化"), "{terminal:?}");
    assert!(fake.stops().is_empty(), "正常结束不 stop");
    session.shutdown().await.unwrap();
    assert!(fake.stops().is_empty(), "已终态不再清理");

    let args = fake.state.lock().unwrap().bg_args.clone();
    for forbidden in [
        "-p",
        "--print",
        "--permission-mode",
        "--resume",
        "--continue",
    ] {
        assert!(
            !args.iter().any(|arg| arg == forbidden),
            "{forbidden} 不得出现: {args:?}"
        );
    }
    assert!(!args.iter().any(|arg| arg.contains("dangerously")));
    assert_eq!(args.first().map(String::as_str), Some("--bg"));
    let dash = args.iter().position(|arg| arg == "--").unwrap();
    assert_eq!(
        args[dash + 1],
        "多行\n任务",
        "prompt 原样作为 -- 之后的参数"
    );
    let name = &args[args.iter().position(|arg| arg == "--name").unwrap() + 1];
    assert!(
        name.starts_with("YELI-") && name[5..].chars().all(|c| c.is_ascii_hexdigit() || c == '-')
    );
    let settings = &args[args.iter().position(|arg| arg == "--settings").unwrap() + 1];
    assert!(
        settings.contains("Read(//")
            && settings.contains("forbidden/**)")
            && settings.contains("Edit(//"),
        "{settings}"
    );
}

#[tokio::test]
async fn blocked_state_emits_native_approval_progress_without_answering() {
    let cwd = tempfile::tempdir().unwrap();
    let fake = FakeClaude::new(
        cwd.path(),
        Launch::Ok,
        vec!["blocked", "blocked", "running", "done"],
    );
    let session = bg_session(&fake, cwd.path());
    let (result, events) = drive(&session, Arc::new(AcpCancellation::default())).await;
    assert!(result.is_ok());
    let tools = tool_outputs(&events);
    let waiting: Vec<_> = tools
        .iter()
        .filter(|(status, output)| {
            *status == Some(ToolCallStatus::InProgress) && output.contains("permission prompt")
        })
        .collect();
    assert_eq!(waiting.len(), 1, "同一等待只提示一次: {tools:?}");
    assert!(waiting[0].1.contains("claude attach bg_1"));
    assert!(tools
        .iter()
        .any(|(status, _)| *status == Some(ToolCallStatus::Completed)));
    assert!(fake.stops().is_empty());
}

#[tokio::test]
async fn vanished_session_is_not_success_and_shutdown_stops_own_id() {
    let cwd = tempfile::tempdir().unwrap();
    let fake =
        FakeClaude::new(cwd.path(), Launch::Ok, vec!["running"]).with(|s| s.vanish_after = Some(1));
    let session = bg_session(&fake, cwd.path());
    let (result, _) = drive(&session, Arc::new(AcpCancellation::default())).await;
    assert!(result.unwrap_err().contains("消失"));
    session.shutdown().await.unwrap();
    session.shutdown().await.unwrap();
    assert_eq!(fake.stops(), ["bg_1"], "只精确清理自己，且幂等");
}

#[tokio::test]
async fn ambiguous_candidates_are_refused_without_stopping_anything() {
    let cwd = tempfile::tempdir().unwrap();
    let fake = FakeClaude::new(cwd.path(), Launch::TwoCandidates, vec!["running"]);
    let session = bg_session(&fake, cwd.path());
    let (result, events) = drive(&session, Arc::new(AcpCancellation::default())).await;
    assert!(result.unwrap_err().contains("拒绝接管"));
    assert!(natives(&events).is_empty());
    session.shutdown().await.unwrap();
    assert!(fake.stops().is_empty());
}

#[tokio::test]
async fn cancel_stops_only_own_id_and_is_idempotent() {
    let cwd = tempfile::tempdir().unwrap();
    let fake = FakeClaude::new(cwd.path(), Launch::Ok, vec!["running"]);
    let session = bg_session(&fake, cwd.path());
    let cancel = Arc::new(AcpCancellation::default());
    let trigger = cancel.clone();
    let (outcome, ()) = tokio::join!(drive(&session, cancel), async {
        tokio::time::sleep(Duration::from_millis(60)).await;
        trigger.cancel();
    });
    assert_eq!(outcome.0.unwrap().stopReason, StopReason::Cancelled);
    session.shutdown().await.unwrap();
    assert_eq!(fake.stops(), ["bg_1"]);
}

#[tokio::test]
async fn untrusted_workspace_is_reported_without_retry_or_fallback() {
    let cwd = tempfile::tempdir().unwrap();
    let fake = FakeClaude::new(cwd.path(), Launch::Untrusted, vec![]);
    let session = bg_session(&fake, cwd.path());
    let (result, events) = drive(&session, Arc::new(AcpCancellation::default())).await;
    assert!(result.unwrap_err().contains("Workspace not trusted"));
    let state = fake.state.lock().unwrap();
    assert_eq!(state.launch_count, 1, "不自动重试");
    assert!(state.agents_calls >= 1, "启动前必须拍快照");
    assert!(state.stops.is_empty());
    assert!(natives(&events).is_empty());
}

#[tokio::test]
async fn stop_failure_on_cancel_is_reported_as_unconfirmed() {
    let cwd = tempfile::tempdir().unwrap();
    let fake = FakeClaude::new(cwd.path(), Launch::Ok, vec!["running"]).with(|s| s.stop_code = 1);
    let session = bg_session(&fake, cwd.path());
    let cancel = Arc::new(AcpCancellation::default());
    let trigger = cancel.clone();
    let (outcome, ()) = tokio::join!(drive(&session, cancel), async {
        tokio::time::sleep(Duration::from_millis(60)).await;
        trigger.cancel();
    });
    assert!(outcome.0.unwrap_err().contains("未能确认停止"));
    assert!(
        session.shutdown().await.is_err(),
        "清理仍未确认 ⇒ shutdown 如实报错"
    );
    assert!(fake.stops().iter().all(|id| id == "bg_1"));
}

#[tokio::test]
async fn launch_timeout_after_dispatch_recovers_and_stops_own_session() {
    let cwd = tempfile::tempdir().unwrap();
    let fake = FakeClaude::new(cwd.path(), Launch::DispatchThenHang, vec!["running"]);
    let session = bg_session(&fake, cwd.path());
    let (result, _) = drive(&session, Arc::new(AcpCancellation::default())).await;
    let error = result.unwrap_err();
    assert!(
        error.contains("启动超时") && error.contains("已精确停止"),
        "{error}"
    );
    assert_eq!(fake.stops(), ["bg_1"]);
}

#[tokio::test]
async fn cancel_during_launch_recovers_and_stops_own_session() {
    let cwd = tempfile::tempdir().unwrap();
    let fake = FakeClaude::new(cwd.path(), Launch::DispatchThenHang, vec!["running"]);
    let session = bg_session(&fake, cwd.path());
    let cancel = Arc::new(AcpCancellation::default());
    let trigger = cancel.clone();
    let (outcome, ()) = tokio::join!(drive(&session, cancel), async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        trigger.cancel();
    });
    assert_eq!(outcome.0.unwrap().stopReason, StopReason::Cancelled);
    assert_eq!(fake.stops(), ["bg_1"]);
}

#[tokio::test]
async fn second_run_is_refused() {
    let cwd = tempfile::tempdir().unwrap();
    let fake = FakeClaude::new(cwd.path(), Launch::Ok, vec!["done"]);
    let session = bg_session(&fake, cwd.path());
    assert!(drive(&session, Arc::new(AcpCancellation::default()))
        .await
        .0
        .is_ok());
    assert!(drive(&session, Arc::new(AcpCancellation::default()))
        .await
        .0
        .unwrap_err()
        .contains("只能执行一次"));
}

#[test]
fn deny_rules_use_claude_posix_paths() {
    let cwd = Path::new("C:/work");
    assert_eq!(
        claude_path_pattern(Path::new("C:\\work\\.git\\"), cwd),
        "//c/work/.git"
    );
    let settings = build_deny_settings(
        &[
            PathBuf::from("C:/work/secret"),
            PathBuf::from("C:/work/secret"),
        ],
        cwd,
    );
    let deny = settings["permissions"]["deny"].as_array().unwrap();
    assert_eq!(deny.len(), 4, "去重：{deny:?}");
    assert_eq!(deny[0], "Read(//c/work/secret)");
    assert_eq!(deny[3], "Edit(//c/work/secret/**)");
}

#[test]
fn background_ids_and_paths_are_matched_strictly() {
    assert!(is_safe_background_id("bg_1.a-b"));
    for bad in ["", "-x", "a..b", "a/b", "a;b", "a b"] {
        assert!(!is_safe_background_id(bad), "{bad}");
    }
    assert!(same_path("C:\\work\\", Path::new("C:/work")));
    assert!(contains_word("x agents y", "agents") && !contains_word("subagents", "agents"));
    assert_eq!(cap("一二三四", 2, true), "三四");
    assert_eq!(cap("一二三四", 2, false), "一二");
}

#[test]
fn strip_ansi_removes_csi_osc_and_escape_pairs() {
    // CSI 颜色 / 粗体 / 复位
    assert_eq!(
        strip_ansi("\u{1b}[1;32m✓ done\u{1b}[0m \u{1b}[38;5;208mwarn\u{1b}[m"),
        "✓ done warn"
    );
    // 光标移动 / 清行 / 私有模式（?25l 隐藏光标）
    assert_eq!(
        strip_ansi("\u{1b}[?25l\u{1b}[2K\u{1b}[1Gline\u{1b}[3A\u{1b}[10;20H!\u{1b}[?25h"),
        "line!"
    );
    // OSC 标题（BEL 终结）与 OSC 8 超链接（ST 终结）
    assert_eq!(
        strip_ansi("\u{1b}]0;claude\u{7}a \u{1b}]8;;https://x.y\u{1b}\\link\u{1b}]8;;\u{1b}\\ b"),
        "a link b"
    );
    // ESC 双字节与字符集指定；8 位 CSI；BEL / 退格丢弃
    assert_eq!(
        strip_ansi("\u{1b}=\u{1b}>\u{1b}7x\u{1b}8\u{1b}(By\u{9b}31mz\u{7}\u{8}"),
        "xyz"
    );
    // 换行规范：CRLF 与孤立 CR → LF；制表符保留
    assert_eq!(strip_ansi("a\r\nb\rc\n\td"), "a\nb\nc\n\td");
    // 末尾半个序列丢弃；畸形 CSI 不吞中文正文；未终结 OSC 不跨行
    assert_eq!(strip_ansi("tail\u{1b}[38;5"), "tail");
    assert_eq!(strip_ansi("\u{1b}[中文"), "中文");
    assert_eq!(strip_ansi("\u{1b}]0;broken\nnext"), "\nnext");
    // 纯文本原样
    assert_eq!(strip_ansi("普通文本 [1] = ok"), "普通文本 [1] = ok");
}

#[test]
fn strip_ansi_keeps_snapshot_prefix_stable_for_incremental_dedup() {
    let first = strip_ansi("\u{1b}[32mhello\u{1b}[0m\r");
    let second = strip_ansi("\u{1b}[32mhello\u{1b}[0m\r\u{1b}[2Kworld\r\n");
    assert_eq!(first, "hello\n");
    assert_eq!(second.strip_prefix(first.as_str()), Some("world\n"));
}

#[tokio::test]
async fn ansi_in_logs_never_reaches_emitted_text_and_dedup_still_works() {
    let cwd = tempfile::tempdir().unwrap();
    let fake = FakeClaude::new(cwd.path(), Launch::Ok, vec!["running", "done"]).with(|state| {
        state.logs = vec![
            "\u{1b}]0;✳ Claude\u{7}\u{1b}[1;36mhello\u{1b}[0m",
            "\u{1b}]0;✳ Claude\u{7}\u{1b}[1;36mhello\u{1b}[0m\r\n\u{1b}[2K\u{1b}[1G\u{1b}[33mworld\u{1b}[39m",
        ];
    });
    let session = bg_session(&fake, cwd.path());
    let (result, events) = drive(&session, Arc::new(AcpCancellation::default())).await;
    assert_eq!(result.unwrap().stopReason, StopReason::EndTurn);
    let texts = texts(&events);
    for text in &texts {
        assert!(
            !text.contains('\u{1b}') && !text.contains('\u{7}') && !text.contains('\r'),
            "控制字符泄漏: {text:?}"
        );
    }
    assert_eq!(texts.first().map(String::as_str), Some("hello"));
    assert!(
        texts.contains(&"\nworld".to_string()),
        "清洗后仍只发增量: {texts:?}"
    );
    assert!(
        !texts.iter().any(|text| text.contains("窗口更新")),
        "前缀应稳定，不应触发窗口滚动分支: {texts:?}"
    );
    assert_eq!(
        session.state().last_logs,
        "hello\nworld",
        "last_logs 存纯文本"
    );
}

#[tokio::test]
async fn failed_state_error_text_is_ansi_free() {
    let cwd = tempfile::tempdir().unwrap();
    let fake = FakeClaude::new(cwd.path(), Launch::Ok, vec!["running", "failed"]).with(|state| {
        state.logs = vec!["\u{1b}[31mError:\u{1b}[0m boom\u{1b}[K"];
    });
    let session = bg_session(&fake, cwd.path());
    let (result, _events) = drive(&session, Arc::new(AcpCancellation::default())).await;
    assert_eq!(result.unwrap_err(), "Error: boom");
}
