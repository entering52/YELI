// ProcessManager 生命周期测试；原测试模块拆出，保持测试全名不变。
use super::*;
use crate::events::EVENT_TASK_STATUS;

impl ProcessManager {
    pub(crate) async fn seed_running_for_test(&self, task_id: &str, session_id: &str) {
        self.seed_for_test(task_id, session_id, None, "running")
            .await;
    }

    /// 私有测试入口：仍走真实 spawn/白名单/monitor，不改变生产默认策略。
    fn new_rejecting_tools_for_test() -> Self {
        Self {
            tasks: Mutex::new(HashMap::new()),
            reject_tools_for_test: true,
        }
    }

    /// 绕过 spawn 直接注入托管任务；`status` 为 PM 内部态（running/finished/cancelled）。
    pub(crate) async fn seed_for_test(
        &self,
        task_id: &str,
        session_id: &str,
        origin_thread_id: Option<&str>,
        status: &str,
    ) {
        let task = Arc::new(ManagedTask {
            client: Mutex::new(Some(Arc::new(DelegationClient::test_dummy()))),
            adapter_name: "test".into(),
            session_id: session_id.into(),
            origin_thread_id: origin_thread_id.map(str::to_owned),
            objective: format!("objective of {task_id}"),
            workspace_root: ".".into(),
            forbidden_paths: vec![],
            started_at: 0,
            result: Arc::new(Mutex::new(None)),
            status: Arc::new(Mutex::new(status.to_string())),
            cancel_flag: Arc::new(AcpCancellation::default()),
            cancel_source: Arc::new(Mutex::new(None)),
            done: Arc::new(tokio::sync::Notify::new()),
            monitor_handle: Mutex::new(None),
            mutation_log: Arc::new(std::sync::Mutex::new(
                crate::orchestrator::subagent_attempts::AttemptLog::new(),
            )),
            native_session: Arc::new(std::sync::Mutex::new(None)),
            recorder: None,
        });
        self.tasks.lock().await.insert(task_id.to_string(), task);
    }
}

/// 真实 emit_launch_failure → Tauri listener → collect_result；无真实子进程或 LLM。
async fn assert_launch_failure_event(origin: Option<&str>, cancelled: bool) {
    use crate::orchestrator::task_origin;
    use futures_util::FutureExt;
    use tauri::Listener;

    let app = tauri::test::mock_builder()
        .build(crate::test_support::isolated_mock_context())
        .unwrap();
    let pm = ProcessManager::new();
    let task_id = "launch-failure";
    let session_id = "shared-session";
    pm.seed_running_for_test(task_id, session_id).await;
    let task = pm.tasks.lock().await[task_id].clone();
    // 启动失败发生在 client 回填前；移除无进程的 dummy，保持真实 launch 簿记形态。
    *task.client.lock().await = None;
    let origin_thread_id = match origin {
        Some(thread) => {
            task_origin::scope(session_id, thread, async {
                task_origin::current_thread_id(session_id)
            })
            .await
        }
        None => task_origin::current_thread_id(session_id),
    };
    assert_eq!(origin_thread_id.as_deref(), origin);
    if cancelled {
        pm.cancel(task_id).await.unwrap();
    }

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let listener = app.listen(EVENT_TASK_STATUS, move |event| {
        let value: serde_json::Value = serde_json::from_str(event.payload()).unwrap();
        tx.send(value).unwrap();
    });
    let emit_app = app.handle().clone();
    let emit_task = task.clone();
    tokio::task::spawn_blocking(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        // 另一个当前线程不得重绑定已有任务；None 也不得被补成这个线程。
        rt.block_on(task_origin::scope(session_id, "unrelated-thread", async {
            ProcessManager::emit_launch_failure(
                &emit_app,
                task_id,
                "opencode",
                session_id,
                origin_thread_id.as_deref(),
                &emit_task.result,
                &emit_task.status,
                &emit_task.done,
                "synthetic launch failure",
                None,
            )
            .await;
        }));
    })
    .await
    .unwrap();

    // emit 同步分发，join 后直接取；不靠安静超时猜测事件收齐。
    let wire = rx.try_recv().expect("必须实际发出终态事件");
    assert!(rx.try_recv().is_err(), "只发一条终态事件");
    app.unlisten(listener);
    let event: TaskStatusEvent = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(event.task_id, task_id);
    assert_eq!(event.adapter_name, "opencode");
    assert_eq!(event.session_id, session_id);
    assert_eq!(event.origin_thread_id.as_deref(), origin);
    assert_eq!(wire.get("origin_thread_id").is_some(), origin.is_some());
    assert_eq!(event.status, if cancelled { "cancelled" } else { "failed" });
    assert_eq!(event.cancel_source.as_deref(), cancelled.then_some("user"));
    assert_eq!(
        *task.status.lock().await,
        if cancelled { "cancelled" } else { "finished" }
    );
    assert!(
        task.done.notified().now_or_never().is_some(),
        "唤醒结果等待者"
    );
    let result = pm.collect_result(task_id, Some(1)).await.unwrap();
    assert_eq!(
        result.status,
        if cancelled {
            DelegationStatus::Cancelled
        } else {
            DelegationStatus::Failure
        }
    );
    assert_eq!(result.summary, "synthetic launch failure");
    assert_eq!(event.summary.as_deref(), Some(result.summary.as_str()));
    assert_eq!(wire["result"], serde_json::to_value(&result).unwrap());
    assert_eq!(
        wire["result"],
        serde_json::to_value(pm.collect_result(task_id, Some(1)).await.unwrap()).unwrap()
    );
    assert_eq!(pm.cleanup_finished().await, 1);
}

#[tokio::test]
async fn test_emit_launch_failure_preserves_origin_thread_id() {
    assert_launch_failure_event(Some("logical-thread-a"), false).await;
}

#[tokio::test]
async fn test_emit_launch_failure_without_origin_omits_thread_id() {
    assert_launch_failure_event(None, false).await;
}

#[tokio::test]
async fn test_emit_launch_failure_cancel_preserves_origin_thread_id() {
    assert_launch_failure_event(Some("logical-thread-a"), true).await;
    assert_launch_failure_event(None, true).await;
}

/// 实际事件测试不启动 SDK：补源级接线钉，保证入口捕获跨阻塞边界且重试不重绑。
#[test]
fn test_spawn_captures_origin_once_and_wires_all_status_events() {
    let source = include_str!("../process_manager.rs");
    // 只去整行注释和空白，不切割字符串中的 //（例如事件名）。
    let code: String = source
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .flat_map(|line| line.chars().filter(|ch| !ch.is_whitespace()))
        .collect();
    let capture =
        "letorigin_thread_id=super::task_origin::current_thread_id(&briefing.session_id);";
    assert_eq!(code.matches("current_thread_id(").count(), 1);
    assert_eq!(code.matches("letorigin_thread_id=").count(), 1);
    let capture_at = code.find(capture).expect("从宿主 task-local 捕获身份");
    let detection_at = code.find("tokio::task::spawn_blocking(move||").unwrap();
    let boundary_at = code
        .find("letmonitor_handle=tokio::task::spawn_blocking(move||")
        .unwrap();
    let started_at = code.find("TaskStatusEvent{").unwrap();
    assert!(capture_at < detection_at && capture_at < started_at && started_at < boundary_at);
    assert!(code.contains(
        "Self::emit_launch_failure(&t_app,&tid,&a_name,&s_id,origin_thread_id.as_deref(),"
    ));
    assert!(code.contains("Self::monitor_sdk_task(t_app.clone(),tid.clone(),a_name.clone(),s_id.clone(),origin_thread_id.clone(),"));
    let events: Vec<_> = code
        .split("TaskStatusEvent{")
        .skip(1)
        .map(|event| event.split_once("status:").unwrap().0)
        .collect();
    assert_eq!(events.len(), 4, "started / launch 失败 / 取消 / 结束");
    assert_eq!(
        code.matches("notification_drainer::publish_task_status(")
            .count(),
        4
    );
    assert!(!code.contains("EVENT_TASK_STATUS"));
    for (event, identity) in events.iter().zip([
        "origin_thread_id:origin_thread_id.clone(),",
        "origin_thread_id:origin_thread_id.map(str::to_owned),",
        "origin_thread_id,",
        "origin_thread_id,",
    ]) {
        assert!(event.ends_with(identity), "未透传捕获身份: {event}");
    }
}

/// SDK 权限模式**跟随全局写确认开关**（2026-09-18 用户决策）——不新增配置键：
/// `tools.confirmWrites=false`（auto，默认）→ `AutoApprove`（与历史行为一致，不弹窗）；
/// `true`（或 ConfigManager 降级态——`tools::resolve_confirm_writes` 已归一为 true，
/// fail-closed）→ `AskUser`（弹窗问用户，30s 超时按拒绝）。
#[test]
fn test_resolve_sdk_approval_mode_follows_confirm_writes() {
    assert_eq!(
        resolve_sdk_approval_mode(false),
        ApprovalMode::AutoApprove,
        "auto（默认）不应弹窗"
    );
    assert_eq!(
        resolve_sdk_approval_mode(true),
        ApprovalMode::AskUser,
        "确认模式应弹窗问用户"
    );
}

/// Opt-in real PM lifecycle test. No probe/ping, no provider/config changes.
#[cfg(windows)]
#[tokio::test]
#[ignore = "real OpenCode request; explicit authorization and existing CLI login required"]
async fn real_opencode_pm_execution_cancel_reject_all() {
    use std::sync::atomic::Ordering;
    use std::time::Instant;
    use tauri::Listener;

    let tmp = tempfile::tempdir().unwrap();
    assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
    assert!(std::path::Path::new(REAL_OPENCODE_TEST_EXE).is_file());
    // 隔离 app_data 目录：monitor 终结路径会调 `skill_evolution::record_harvest`
    // （写 app_data/evolution_harvest.json）与 `git_history::record_if_committed`，
    // 裸 mock_context（identifier 空串 → app_data_dir = Roaming 根）会把它们写进用户 profile。
    let app = tauri::test::mock_builder()
        .build(crate::test_support::isolated_mock_context())
        .unwrap();
    let pm = ProcessManager::new_rejecting_tools_for_test();
    let task_id = format!("real-cancel-{}", uuid::Uuid::new_v4());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let progress_id = task_id.clone();
    let progress_listener = app.listen(EVENT_TASK_PROGRESS, move |event| {
        let value: serde_json::Value = serde_json::from_str(event.payload()).unwrap();
        if value["task_id"] == progress_id {
            let _ = tx.send(
                value["update_kind"]
                    .as_str()
                    .unwrap_or("unknown")
                    .to_string(),
            );
        }
    });
    let terminal_events = Arc::new(std::sync::Mutex::new(Vec::new()));
    let events = terminal_events.clone();
    let status_id = task_id.clone();
    let status_listener = app.listen(EVENT_TASK_STATUS, move |event| {
        let value: serde_json::Value = serde_json::from_str(event.payload()).unwrap();
        if value["task_id"] == status_id {
            events.lock().unwrap().push(value);
        }
    });
    let started = Instant::now();
    let run: Result<(), String> = async {
        pm.spawn(app.handle().clone(), "opencode".into(), TaskBriefing {
            task_id: task_id.clone(), session_id: "real-cancel-test".into(),
            objective: "This is a text-only streaming cancellation test in an empty directory. Do not read, write, inspect files, run commands, browse, or call ANY tools. No artifacts or paths are needed. Immediately begin a plain-text explanation of how rain forms, in 80 short numbered sentences. Produce text only; the client will interrupt the response.".into(),
            context_excerpt: String::new(), workspace_root: tmp.path().into(),
            forbidden_paths: vec![], timeout_secs: 90, adapter_cmd: None, read_only: false,
        }).await?;
        let task = pm.tasks.lock().await[&task_id].clone();
        let evidence = tokio::time::timeout(StdDuration::from_secs(150), async {
            loop {
                tokio::select! {
                    kind = rx.recv() => {
                        let kind = kind.ok_or("progress stream closed")?;
                        if matches!(kind.as_str(), "agent_message_chunk" | "agent_thought_chunk") {
                            return Ok::<_, String>(kind);
                        }
                    }
                    _ = task.done.notified() => return Err("terminal before execution evidence".into()),
                }
            }
        }).await.map_err(|_| "no real execution evidence before deadline")??;
        let execution_ms = started.elapsed().as_millis();
        let client = task.client.lock().await.clone().ok_or("missing real client")?;
        let (pid, exit_before) = client.test_child_state().await;
        let pid = pid.ok_or("real child already exited before cancel")?;
        if exit_before.is_some() { return Err("child not running before cancel".into()); }
        let cancelled_at = Instant::now();
        pm.cancel(&task_id).await?;
        let cancel_call_ms = cancelled_at.elapsed().as_millis();
        let collected = pm.collect_result(&task_id, Some(15)).await?;
        let result_ms = cancelled_at.elapsed().as_millis();
        // Await the actual monitor JoinHandle without removing it: cleanup must see is_finished.
        {
            let mut slot = task.monitor_handle.lock().await;
            let monitor = slot.as_mut().ok_or("monitor missing")?;
            tokio::time::timeout(StdDuration::from_secs(15), monitor).await
                .map_err(|_| "monitor did not finish")?.map_err(|_| "monitor join failed")?;
        }
        let monitor_ms = cancelled_at.elapsed().as_millis();
        let again = pm.collect_result(&task_id, Some(1)).await?;
        let (_, exit_after) = client.test_child_state().await;
        let cancel_sent = task.cancel_flag.test_cancel_sent.load(Ordering::SeqCst);
        let grace_timed_out = task.cancel_flag.test_grace_timed_out.load(Ordering::SeqCst);
        let grace_stop = task.cancel_flag.test_grace_stop_reason.lock().unwrap().clone();
        let statuses = terminal_events.lock().unwrap().clone();
        let terminals: Vec<_> = statuses.iter().filter(|v| v["status"] != "started").collect();
        let result_json = serde_json::to_value(&collected).unwrap();
        let consistent = terminals.len() == 1 && terminals[0]["status"] == "cancelled"
            && terminals[0]["cancel_source"] == "user"
            && terminals[0]["result"] == result_json
            && serde_json::to_value(&again).unwrap() == result_json;
        let cleaned = pm.cleanup_finished().await;
        let tasks_empty = pm.tasks.lock().await.is_empty();
        let empty = tasks_empty && pm.list_active().await.is_empty();
        let clean_again = pm.cleanup_finished().await;
        let workspace_empty = std::fs::read_dir(tmp.path()).map_err(|_| "inspect temp directory failed")?.count() == 0;
        eprintln!("REAL_PM evidence={evidence} execution_ms={execution_ms} pid={pid} cancel_call_ms={cancel_call_ms} result_ms={result_ms} monitor_ms={monitor_ms} total_ms={}", started.elapsed().as_millis());
        eprintln!("REAL_PM cancel_sent={cancel_sent} grace_timed_out={grace_timed_out} grace_stop={grace_stop:?} terminal_count={} consistent={consistent} child_exit={exit_after:?} cleanup={cleaned} cleanup_again={clean_again} tasks_empty={empty} workspace_empty={workspace_empty}", terminals.len());
        if collected.status != DelegationStatus::Cancelled || !consistent {
            return Err("cancelled result/event/repeated collection mismatch".into());
        }
        if !cancel_sent || exit_after.is_none() || cleaned != 1 || clean_again != 0 || !empty || !workspace_empty {
            return Err("real cancellation/exit/cleanup evidence incomplete".into());
        }
        Ok(())
    }.await;
    // Always close this PM on errors before dropping the temporary workspace.
    pm.shutdown().await;
    app.unlisten(progress_listener);
    app.unlisten(status_listener);
    assert!(
        run.is_ok(),
        "real PM test failed: {}",
        crate::sanitize_log_message(&run.unwrap_err())
    );
}

/// 诊断（2026-08-22）：spawn_blocking + current-thread runtime + block_on(timeout(...))
/// 的 timer 是否正常触发。生产事故：launch/session/new 与 monitor/300s 两条超时路径
/// 均未触发（timer 疑似失效），此测试锚定机制本身。
#[tokio::test]
async fn timer_probe_spawn_blocking_current_thread() {
    let start = std::time::Instant::now();
    let handle = tokio::task::spawn_blocking(|| {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");
        rt.block_on(async {
            // 模拟 launch：内层 future 永远 Pending（30s sleep），timeout 1s 应先触发
            tokio::time::timeout(StdDuration::from_secs(1), async {
                tokio::time::sleep(StdDuration::from_secs(30)).await;
            })
            .await
            .is_err()
        })
    });
    let timed_out = handle.await.expect("join");
    assert!(timed_out, "timeout 应在 1s 触发");
    assert!(
        start.elapsed() < StdDuration::from_secs(10),
        "实际耗时 {:?}，timer 未按时触发",
        start.elapsed()
    );
}

#[tokio::test]
async fn test_cancel_nonexistent() {
    let pm = ProcessManager::new();
    let result = pm.cancel("no-such-task").await;
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("不存在"));
}

/// B5：cancel() 记录 cancel_source="user"（D8 过滤依赖）。构造 ManagedTask 用 test_dummy client
/// （该路径不触碰 transport），验证取消来源写入 + 状态置 cancelled。
#[tokio::test]
async fn test_cancel_records_user_source() {
    use std::path::PathBuf;

    let pm = ProcessManager::new();
    let task = Arc::new(ManagedTask {
        client: Mutex::new(Some(Arc::new(DelegationClient::test_dummy()))),
        adapter_name: "opencode".into(),
        session_id: "s1".into(),
        origin_thread_id: None,
        objective: String::new(),
        workspace_root: ".".into(),
        forbidden_paths: vec![PathBuf::from("secrets")],
        started_at: 0,
        result: Arc::new(Mutex::new(None)),
        status: Arc::new(Mutex::new("running".to_string())),
        cancel_flag: Arc::new(AcpCancellation::default()),
        cancel_source: Arc::new(Mutex::new(None)),
        done: Arc::new(Notify::new()),
        monitor_handle: Mutex::new(None),
        mutation_log: Arc::new(std::sync::Mutex::new(
            crate::orchestrator::subagent_attempts::AttemptLog::new(),
        )),
        native_session: Arc::new(std::sync::Mutex::new(None)),
        recorder: None,
    });
    pm.tasks.lock().await.insert("T1".into(), task.clone());

    pm.cancel("T1").await.expect("cancel 应成功");

    // 状态置 cancelled + 来源 = "user"
    assert_eq!(*task.status.lock().await, "cancelling");
    assert_eq!(
        task.cancel_source.lock().await.as_deref(),
        Some("user"),
        "用户取消记录来源 user"
    );
    assert!(task.cancel_flag.is_cancelled(), "cancel_flag 置位");
}

#[tokio::test]
async fn test_list_active_empty() {
    let pm = ProcessManager::new();
    let active = pm.list_active().await;
    assert!(active.is_empty());
}

#[tokio::test]
async fn cancel_request_is_not_cleanup_terminal() {
    let pm = ProcessManager::new();
    pm.seed_running_for_test("pending-cancel", "s1").await;
    pm.cancel("pending-cancel").await.unwrap();
    assert_eq!(
        pm.cleanup_finished().await,
        0,
        "cancel request is not a completed task"
    );
    assert_eq!(pm.list_active().await.len(), 1);
    let task = pm.tasks.lock().await["pending-cancel"].clone();
    assert!(task.result.lock().await.is_none());
    assert_eq!(*task.status.lock().await, "cancelling");
}

#[tokio::test]
async fn cleanup_waits_for_monitor_exit() {
    let pm = ProcessManager::new();
    pm.seed_running_for_test("finishing", "s").await;
    let task = pm.tasks.lock().await["finishing"].clone();
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    *task.monitor_handle.lock().await = Some(tokio::spawn(async {
        let _ = rx.await;
    }));
    ProcessManager::commit_terminal(
        &task.result,
        &task.status,
        DelegationResult::success("done", vec![]),
    )
    .await;
    assert_eq!(pm.cleanup_finished().await, 0);
    tx.send(()).unwrap();
    task.monitor_handle
        .lock()
        .await
        .take()
        .unwrap()
        .await
        .unwrap();
    assert_eq!(pm.cleanup_finished().await, 1);
}

#[tokio::test]
async fn cancel_and_complete_have_one_consistent_terminal() {
    for cancel_first in [true, false] {
        let pm = ProcessManager::new();
        pm.seed_running_for_test("race", "s").await;
        let task = pm.tasks.lock().await["race"].clone();
        let complete = ProcessManager::commit_terminal(
            &task.result,
            &task.status,
            DelegationResult::success("done", vec![]),
        );
        if cancel_first {
            let (cancelled, result) = tokio::join!(pm.cancel("race"), complete);
            cancelled.unwrap();
            assert_eq!(result.status, DelegationStatus::Cancelled);
        } else {
            let (result, cancelled) = tokio::join!(complete, pm.cancel("race"));
            assert_eq!(result.status, DelegationStatus::Success);
            assert!(cancelled.is_err());
        }
        assert_eq!(pm.cleanup_finished().await, 1);
    }
}

/// 崩溃重启退避（2026-11-02 看护三件套）：首轮 5s、后续 15s——恒定短间隔的
/// 反复拉起等于重启风暴（Jan 教训），超上限档位恒为最大档。
#[test]
fn test_crash_restart_backoff_grows() {
    assert_eq!(crash_restart_backoff(1), StdDuration::from_secs(5));
    assert_eq!(crash_restart_backoff(2), StdDuration::from_secs(15));
    assert_eq!(
        crash_restart_backoff(3),
        StdDuration::from_secs(15),
        "超上限档位恒为 15s"
    );
}

/// 完成门注入（completionRequirement）：prompt_text 组装路径含结构化完成约束。
/// 直接断言常量内容 + 组装语义（组装逻辑在 spawn 内联，此处锚定约束文本本身）。
#[test]
fn test_completion_gate_prompt_constraints() {
    assert!(
        COMPLETION_GATE_PROMPT.contains("最终汇报"),
        "完成门应要求最终汇报: {COMPLETION_GATE_PROMPT}"
    );
    assert!(
        COMPLETION_GATE_PROMPT.contains("没有执行的检查不得写成通过"),
        "完成门不能用执行结束冒充验收: {COMPLETION_GATE_PROMPT}"
    );
}

fn sample_briefing(read_only: bool) -> TaskBriefing {
    TaskBriefing {
        task_id: "t".into(),
        session_id: "s".into(),
        objective: "唯一任务目标".into(),
        context_excerpt: "唯一任务目标".into(),
        workspace_root: PathBuf::from("D:/project"),
        forbidden_paths: vec![
            PathBuf::from(".git"),
            PathBuf::from("node_modules"),
            PathBuf::from("dist"),
        ],
        timeout_secs: 60,
        adapter_cmd: None,
        read_only,
    }
}

/// 工程写改模板：完整边界 + 禁改列表 + COMPLETION_GATE_PROMPT 原样。
#[test]
fn briefing_prompt_has_scope_verification_and_no_duplicate_goal() {
    let mut briefing = sample_briefing(false);
    let prompt = build_delegation_prompt(&briefing);
    assert_eq!(prompt.matches("唯一任务目标").count(), 1);
    assert!(prompt.contains("不扮演夜璃") && prompt.contains("不代替夜璃对用户作承诺"));
    assert!(prompt.contains("不授予额外权限"));
    assert!(prompt.contains("并行任务可能正在其它文件上工作"));
    assert!(prompt.contains("不得修改以下路径"));
    for path in [".git", "node_modules", "dist"] {
        assert!(prompt.contains(&format!("- {path}")), "{path}: {prompt}");
    }
    assert!(
        prompt.ends_with(COMPLETION_GATE_PROMPT),
        "写改任务以完整完成门结尾: {prompt}"
    );
    assert!(!prompt.contains(READ_ONLY_COMPLETION_PROMPT));
    briefing.context_excerpt = "补充：保持 API 不变，跑单测".into();
    let prompt = build_delegation_prompt(&briefing);
    assert!(prompt.contains("## 任务说明与验收要求\n补充：保持 API 不变，跑单测"));
}

/// 只读轻量模板：保留安全底线，省略并行告警、禁改列表与五段式汇报。
#[test]
fn read_only_briefing_uses_lightweight_template() {
    let mut briefing = sample_briefing(true);
    let prompt = build_delegation_prompt(&briefing);
    assert_eq!(prompt.matches("唯一任务目标").count(), 1);
    assert!(
        prompt.contains("D:/project"),
        "工作目录由宿主注入: {prompt}"
    );
    assert!(prompt.contains("不扮演夜璃") && prompt.contains("不代替夜璃对用户作承诺"));
    assert!(prompt.contains("不授予额外权限"));
    assert!(prompt.contains("不创建、修改或删除任何文件"));
    assert!(!prompt.contains("并行任务"), "{prompt}");
    assert!(!prompt.contains("不得修改以下路径"), "{prompt}");
    for path in ["node_modules", "- .git", "- dist"] {
        assert!(
            !prompt.contains(path),
            "只读模板不列禁改路径 {path}: {prompt}"
        );
    }
    assert!(!prompt.contains(COMPLETION_GATE_PROMPT));
    assert!(!prompt.contains("实际完成的工作与产物路径"));
    assert!(prompt.ends_with(READ_ONLY_COMPLETION_PROMPT), "{prompt}");
    assert!(READ_ONLY_COMPLETION_PROMPT.contains("禁止修改任何文件"));
    assert!(READ_ONLY_COMPLETION_PROMPT.contains("不要以空文本结束"));
    assert!(
        prompt.chars().count()
            < build_delegation_prompt(&sample_briefing(false))
                .chars()
                .count(),
        "只读模板必须更短"
    );
    briefing.context_excerpt = "只统计顶层目录".into();
    assert!(build_delegation_prompt(&briefing).contains("## 补充要求\n只统计顶层目录"));
}

#[tokio::test]
async fn test_cleanup_finished_empty() {
    let pm = ProcessManager::new();
    let cleaned = pm.cleanup_finished().await;
    assert_eq!(cleaned, 0);
}

#[test]
fn test_validate_all_agents_and_override() {
    for name in ["opencode", "claude", "deepseek", "command_code"] {
        let entry = validate_agent(name, None).unwrap();
        assert_eq!(entry.name, name);
        assert!(entry.cli.is_some());
        assert!(!entry.install_hint.is_empty());
    }
    assert_eq!(
        validate_agent("anything", Some("deepseek")).unwrap().name,
        "deepseek"
    );
}

#[test]
fn test_validate_rejects_path_separator() {
    let err = validate_agent("C:\\tools\\opencode", None).unwrap_err();
    assert!(err.contains("路径分隔符"));
    let err = validate_agent("opencode/evil", None).unwrap_err();
    assert!(err.contains("路径分隔符"));
}

#[test]
fn test_validate_rejects_not_in_whitelist() {
    let err = validate_agent("evil-agent", None).unwrap_err();
    assert!(err.contains("不在白名单"));
}

/// list_agents 只读注册表 + 本机 CLI 探测：4 项、协议与启动参数来自 transport，
/// available 与执行路径同源（resolved_executable），不再涉及 Node / 桥接脚本。
#[test]
fn test_list_agents_follows_registry_transport_and_probe() {
    let agents = list_agents();
    let names: Vec<_> = agents.iter().map(|agent| agent.name.as_str()).collect();
    assert_eq!(names, ["opencode", "claude", "deepseek", "command_code"]);
    for agent in &agents {
        let entry = validate_agent(&agent.name, None).unwrap();
        let resolved = super::super::agent_registry::resolved_executable(entry);
        assert_eq!(agent.available, resolved.is_ok(), "{}", agent.name);
        assert_eq!(agent.kind, entry.transport.kind());
        assert!(agent.default_args.iter().all(|arg| !arg.ends_with(".mjs")));
        if agent.available {
            assert!(agent.install_hint.is_empty());
        } else {
            assert!(!agent.install_hint.is_empty());
        }
    }
    let claude = agents.iter().find(|a| a.name == "claude").unwrap();
    assert_eq!(claude.kind, "claude_cli");
    assert!(claude
        .default_args
        .contains(&"--permission-prompt-tool=stdio".to_string()));
    let deepseek = agents.iter().find(|a| a.name == "deepseek").unwrap();
    assert_eq!(
        (deepseek.kind.as_str(), deepseek.default_args.as_slice()),
        ("acp", &["--profile".to_string(), "acp".to_string()][..])
    );
}

/// 真机验收（2026-11-14）：真实 OpenCode 委托 → 原生会话 id + transcript 落盘 + 原生界面推导。
/// 非 mock：经 ProcessManager.spawn → Rust 原生 ACP（opencode acp）→ 真实模型（只读短答，不调用工具）。
#[cfg(windows)]
#[tokio::test]
#[ignore = "real OpenCode request; writes delegation record into isolated app_data"]
async fn real_opencode_pm_records_native_session_transcript_and_open_hint() {
    use tauri::Manager;

    let tmp = tempfile::tempdir().unwrap();
    let app = tauri::test::mock_builder()
        .build(crate::test_support::isolated_mock_context())
        .unwrap();
    let pm = ProcessManager::new();
    let task_id = format!("real-record-{}", uuid::Uuid::new_v4());
    pm.spawn(
        app.handle().clone(),
        "opencode".into(),
        TaskBriefing {
            task_id: task_id.clone(),
            session_id: "real-record-test".into(),
            objective: "只读任务：用一句中文回答“你好”。不要调用任何工具，不要读写文件。".into(),
            context_excerpt: String::new(),
            workspace_root: tmp.path().into(),
            forbidden_paths: vec![],
            timeout_secs: 120,
            adapter_cmd: None,
            read_only: true,
        },
    )
    .await
    .expect("spawn 必须受理");
    let result = pm
        .collect_result(&task_id, Some(180))
        .await
        .expect("真实委托必须返回结果");
    assert_eq!(
        result.status,
        DelegationStatus::Success,
        "真实委托应成功: {}",
        result.summary
    );

    // 终态档案落盘在 notify 之后，轮询消除竞态（不以 started 冒充完成）。
    let deadline = std::time::Instant::now() + StdDuration::from_secs(10);
    let record = loop {
        let snapshot = pm.session_record(&task_id).await.expect("内存档案必须存在");
        if snapshot.status == "completed" || std::time::Instant::now() > deadline {
            break snapshot;
        }
        tokio::time::sleep(StdDuration::from_millis(100)).await;
    };
    assert_eq!(record.status, "completed");
    let native_id = record
        .native_session_id
        .clone()
        .expect("必须上报 opencode 原生会话 id");
    assert!(
        !native_id.trim().is_empty(),
        "原生 id 形态异常: {native_id}"
    );

    let hint = pm.open_native(&task_id).await.expect("必须能推导原生界面");
    assert_eq!(hint.kind, "terminal");
    assert!(hint
        .program
        .as_deref()
        .is_some_and(|program| std::path::Path::new(program).is_file()));
    assert!(
        hint.args.contains(&native_id),
        "续接命令必须携带同一原生会话 id"
    );
    assert!(hint.url.is_none(), "原任务结束后不能再打开已关闭的私有服务");

    let disk_dir = app.path().app_data_dir().unwrap().join("delegations").join(
        crate::orchestrator::session_store::sanitize_task_segment(&task_id),
    );
    let disk = std::fs::read_to_string(disk_dir.join("record.json")).unwrap();
    assert!(disk.contains(&native_id), "record.json 必须包含原生会话 id");
    assert!(!disk.contains("live_url"), "一次性回环凭据绝不落盘");
    let transcript = std::fs::read_to_string(disk_dir.join("transcript.jsonl")).unwrap();
    assert!(
        transcript.contains("session"),
        "transcript 必须含原生会话绑定事件"
    );
    assert!(transcript.contains("text"), "transcript 必须含文本事件");
    pm.shutdown().await;
}
