use super::*;
use crate::events::EVENT_TODO_CHANGED;
use tauri::Listener;

pub(super) fn mock_app_with_todo() -> (
    tauri::App<tauri::test::MockRuntime>,
    tauri::AppHandle<tauri::test::MockRuntime>,
    crate::config::TestStoreGuard,
) {
    let _store_lock = crate::config::test_store_lock();
    let app = tauri::test::mock_builder()
        .build(crate::test_support::isolated_mock_context())
        .expect("mock app build failed");
    let handle = app.handle().clone();
    handle.manage(TodoStore::new());
    handle.manage(ProcessManager::new());
    (app, handle, _store_lock)
}

/// 创建 task action=create(exec=false) 的 TodoItem，返回其 task_id
async fn create_pending_task(
    handle: &tauri::AppHandle<tauri::test::MockRuntime>,
    title: &str,
) -> String {
    let out = execute_task_action::<tauri::test::MockRuntime>(
        handle,
        "create",
        &format!(r#"{{"title":"{}","exec":false}}"#, title),
        "s-1",
        "",
    )
    .await
    .unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
    parsed["task_id"].as_str().unwrap().to_string()
}

#[test]
fn task_schema_only_advertises_available_local_agents() {
    let mut def = crate::ai_chat::tools::builtin_tool_definitions()
        .into_iter()
        .find(|d| d.name == "task")
        .unwrap();
    let agents = [
        crate::orchestrator::process_manager::AgentDescriptor {
            name: "claude".into(),
            command: "claude.exe".into(),
            default_args: vec![],
            available: true,
            kind: "cli".into(),
            install_hint: String::new(),
        },
        crate::orchestrator::process_manager::AgentDescriptor {
            name: "codex".into(),
            command: "codex".into(),
            default_args: vec![],
            available: false,
            kind: "cli".into(),
            install_hint: "未安装".into(),
        },
    ];
    annotate_available_agents(&mut def, &agents);
    assert_eq!(
        def.input_schema["properties"]["adapter"]["enum"],
        serde_json::json!(["claude"])
    );
    assert_eq!(
        def.input_schema["properties"]["adapter"]["default"],
        "claude"
    );
    assert!(!def.description.contains("codex"));
}

/// create 的 schema 告诉主模型：宿主自动注入目标/工作目录/边界，goal 只写补充；只读任务走 read_only。
#[test]
fn create_schema_discourages_restating_host_injected_context() {
    let def = tool_definition();
    let props = &def.input_schema["properties"];
    assert_eq!(props["read_only"]["type"], "boolean");
    let goal = props["goal"]["description"].as_str().unwrap();
    for needle in ["不要重复复述", "工作目录", "默认禁改路径", "1–3 句"] {
        assert!(goal.contains(needle), "goal 描述缺少「{needle}」: {goal}");
    }
    assert!(def.description.contains("read_only=true"));
    assert!(def.description.contains("宿主会自动向子代理注入"));
}

#[tokio::test]
async fn task_get_reads_the_same_transcript_as_agent_space() {
    let (_app, handle, _store_lock) = mock_app_with_todo();
    let id = create_pending_task(&handle, "核对资料").await;
    handle
        .state::<TodoStore>()
        .apply(&handle, |state| {
            let item = state.todos.iter_mut().find(|item| item.id == id).unwrap();
            item.status = "in_progress".into();
            item.exec_task_id = Some(id.clone());
        })
        .await;
    let store = crate::orchestrator::session_store::SessionStore::new(
        handle.path().app_data_dir().unwrap().join("delegations"),
    );
    let recorder = store
        .start(yeli_protocol::DelegationSessionRecord {
            task_id: id.clone(),
            session_id: "s-1".into(),
            origin_thread_id: None,
            adapter_name: "claude".into(),
            objective: "核对资料".into(),
            workspace_root: "".into(),
            status: "running".into(),
            started_at: 1,
            finished_at: None,
            native_session_id: None,
            native_background_id: None,
            native_log_path: None,
            summary: None,
            transcript_path: None,
            errors: vec![],
            diagnostic: None,
            failure_stage: None,
        })
        .unwrap();
    recorder.append_transcript(&crate::events::TaskTranscriptEvent {
        task_id: id.clone(),
        session_id: "s-1".into(),
        seq: 1,
        kind: "tool_call".into(),
        text: None,
        tool_call_id: Some("read-1".into()),
        title: Some("正在核对第三份资料".into()),
        status: Some("running".into()),
        input: None,
        output: None,
    });
    let out = execute_task_action(
        &handle,
        "get",
        &serde_json::json!({"task_id": id}).to_string(),
        "s-1",
        "",
    )
    .await
    .unwrap();
    assert!(out.contains("正在核对第三份资料") && out.contains("与 Agent 空间同源"));
    let record =
        crate::orchestrator::commands::orchestrator_get_record(handle.clone(), handle.state(), id)
            .await
            .unwrap();
    assert_eq!(record.status, "failed");
    assert!(record.summary.unwrap().contains("无法确认旧进程状态"));
}

// ---------- 参数校验 ----------

#[tokio::test]
async fn test_task_create_missing_title() {
    let (_app, handle, _store_lock) = mock_app_with_todo();
    let err = execute_task_action::<tauri::test::MockRuntime>(
        &handle,
        "create",
        r#"{"exec":false}"#,
        "s-1",
        "",
    )
    .await
    .unwrap_err();
    assert!(err.contains("title"), "err={err}");
}

#[tokio::test]
async fn test_task_get_missing_task_id() {
    let (_app, handle, _store_lock) = mock_app_with_todo();
    let err = execute_task_action::<tauri::test::MockRuntime>(&handle, "get", "{}", "s-1", "")
        .await
        .unwrap_err();
    assert!(err.contains("task_id"), "err={err}");
}

#[tokio::test]
async fn test_task_get_nonexistent() {
    let (_app, handle, _store_lock) = mock_app_with_todo();
    let err = execute_task_action::<tauri::test::MockRuntime>(
        &handle,
        "get",
        r#"{"task_id":"nope"}"#,
        "s-1",
        "",
    )
    .await
    .unwrap_err();
    assert!(err.contains("任务不存在"), "err={err}");
}

// ---------- task action=create(exec=false) 全链路 ----------

#[tokio::test]
async fn test_task_create_no_exec_creates_and_emits_changed() {
    let (app, handle, _store_lock) = mock_app_with_todo();
    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(16);
    let tx2 = tx.clone();
    let _l = app.listen(EVENT_TODO_CHANGED, move |ev| {
        let _ = tx2.try_send(ev.payload().to_string());
    });

    let res = execute_task_action::<tauri::test::MockRuntime>(
        &handle,
        "create",
        r#"{"title":"写代码","exec":false}"#,
        "s-1",
        "",
    )
    .await;
    assert!(res.is_ok(), "task action=create 应成功: {:?}", res.err());
    let out = res.unwrap();
    assert!(out.contains("task_id"), "out={out}");
    assert!(out.contains("pending"), "out={out}");

    // TodoState 计数 + 字段
    let snap = handle.state::<TodoStore>().snapshot().await;
    assert_eq!(snap.todos.len(), 1);
    assert_eq!(snap.todos[0].title, "写代码");
    assert_eq!(snap.todos[0].status, "pending");
    assert_eq!(snap.todos[0].exec_task_id, None);

    // todo://changed 触发
    let payload = rx.try_recv().expect("应收到 todo://changed 事件");
    assert!(payload.contains("写代码"), "payload={payload}");
}

// ---------- task action=list/update/stop ----------

#[tokio::test]
async fn test_task_list_contains_items() {
    let (_app, handle, _store_lock) = mock_app_with_todo();
    create_pending_task(&handle, "列表测试").await;
    let out = execute_task_action::<tauri::test::MockRuntime>(&handle, "list", "{}", "s-1", "")
        .await
        .unwrap();
    assert!(out.contains("列表测试"), "out={out}");
}

#[tokio::test]
async fn test_task_update_changes_status_and_title() {
    let (_app, handle, _store_lock) = mock_app_with_todo();
    let id = create_pending_task(&handle, "更新测试").await;

    let res = execute_task_action::<tauri::test::MockRuntime>(
        &handle,
        "update",
        &format!(
            r#"{{"task_id":"{}","title":"更新后","status":"completed"}}"#,
            id
        ),
        "s-1",
        "",
    )
    .await;
    assert!(res.is_ok(), "task action=update 应成功: {:?}", res.err());

    let snap = handle.state::<TodoStore>().snapshot().await;
    assert_eq!(snap.todos[0].title, "更新后");
    assert_eq!(snap.todos[0].status, "completed");
}

#[tokio::test]
async fn test_task_update_invalid_status_rejected() {
    let (_app, handle, _store_lock) = mock_app_with_todo();
    let id = create_pending_task(&handle, "更新测试").await;
    let err = execute_task_action::<tauri::test::MockRuntime>(
        &handle,
        "update",
        &format!(r#"{{"task_id":"{}","status":"bogus"}}"#, id),
        "s-1",
        "",
    )
    .await
    .unwrap_err();
    assert!(err.contains("无效状态"), "err={err}");
    // 状态未被污染
    let snap = handle.state::<TodoStore>().snapshot().await;
    assert_eq!(snap.todos[0].status, "pending");
}

/// P0-1 ①：task action=update 查找范围扩展 todos + steps——GoalStep 回合内 agent 用
/// task action=update 标记计划步骤 completed/failed（引擎判定步骤成败的反向信号通道）。
#[tokio::test]
async fn test_task_update_updates_plan_step() {
    let (_app, handle, _store_lock) = mock_app_with_todo();
    {
        let store = handle.state::<TodoStore>();
        store
            .apply(&handle, |s| {
                s.plan_title = Some("计划".into());
                s.steps.push(crate::ai_chat::tools::todo::test_todo_item(
                    "step-1".into(),
                    "写代码".into(),
                    0,
                ));
            })
            .await;
    }
    let out = execute_task_action::<tauri::test::MockRuntime>(
        &handle,
        "update",
        r#"{"task_id":"step-1","status":"failed"}"#,
        "s-1",
        "",
    )
    .await
    .unwrap();
    assert!(out.contains("任务已更新"), "out={out}");
    let snap = handle.state::<TodoStore>().snapshot().await;
    assert_eq!(
        snap.steps[0].status, "failed",
        "计划步骤应可被 task action=update 更新"
    );
}

// ---------- failed 终态 ----------

/// status_from_result 纯函数映射：DelegationStatus → TodoItem.status 终态
#[test]
fn test_status_from_result_mapping() {
    assert_eq!(status_from_result(&DelegationStatus::Success), "completed");
    assert_eq!(status_from_result(&DelegationStatus::Failure), "failed");
    assert_eq!(status_from_result(&DelegationStatus::Timeout), "failed");
    assert_eq!(
        status_from_result(&DelegationStatus::Cancelled),
        "cancelled"
    );
}

/// ★ 回归锁：写给模型看的「状态:」行必须是**模型能写回来**的值。
///
/// 此前的 `status_str` 把 `Timeout` 显示成 `"timeout"`，而该词不在
/// `todo::TODO_STATUSES` 里 —— 模型读到自己刚被报告的"timeout"状态、再照抄去
/// `task action=update`，会得到一句由我们自己制造的「无效状态」。超时信息不该丢，
/// 所以它挪到「原因:」行（原因不受状态白名单约束）。
#[test]
fn test_output_status_word_is_always_a_legal_todo_status() {
    let cases = [
        DelegationResult::success("改完了", vec![]),
        DelegationResult::failure("编译失败", vec!["e1".into()]),
        DelegationResult::timeout("跑了 600s"),
        DelegationResult {
            status: DelegationStatus::Cancelled,
            ..DelegationResult::success("用户中途叫停", vec![])
        },
    ];
    for r in cases {
        let out = summarize_result(&r);
        let first = out.lines().next().unwrap_or_default();
        let word = first
            .strip_prefix("状态: ")
            .unwrap_or_else(|| panic!("首行应为「状态: X」，实得: {first:?}"));
        crate::ai_chat::tools::todo::validate_todo_status(word)
            .unwrap_or_else(|e| panic!("模型会照抄的 {word:?} 被自己的白名单拒绝: {e}"));
    }
    // 超时语义仍然可见（既在状态词上归并为 failed，也在原因行里说明）
    let t = summarize_result(&DelegationResult::timeout("600s 未回"));
    assert!(t.contains("原因: 超时"), "超时信息不能丢: {t}");
    assert!(
        !t.contains("状态: timeout"),
        "不得再产出白名单外的状态词: {t}"
    );
    // 非超时不该多出一行原因
    let s = summarize_result(&DelegationResult::success("ok", vec![]));
    assert!(!s.contains("原因:"), "success 不该有原因行: {s}");
}

fn item_in_progress() -> TodoItem {
    // 委托 todo 模块的测试构造辅助（本文件顶在行数棘轮上），差异字段就地改
    let mut t = crate::ai_chat::tools::todo::test_todo_item("t1".into(), "任务".into(), 0);
    t.status = "in_progress".into();
    t.exec_task_id = Some("pm-1".into());
    t
}

/// 双回填点共用 apply_backfilled_result：mock DelegationResult（Success/Failure/Timeout/Cancelled）
/// → TodoItem.status 终态断言 + output 回填 + in_progress 守卫（不覆盖手动 completed）
#[test]
fn test_apply_backfilled_result_maps_terminal_state() {
    // Success → completed
    let mut item = item_in_progress();
    apply_backfilled_result(&mut item, "摘要A", &DelegationResult::success("ok", vec![]));
    assert_eq!(item.status, "completed");
    assert_eq!(item.output.as_deref(), Some("摘要A"));
    // Failure → failed
    let mut item = item_in_progress();
    apply_backfilled_result(
        &mut item,
        "摘要B",
        &DelegationResult::failure("bad", vec!["err".into()]),
    );
    assert_eq!(item.status, "failed");
    // Timeout → failed
    let mut item = item_in_progress();
    apply_backfilled_result(&mut item, "摘要C", &DelegationResult::timeout("timed out"));
    assert_eq!(item.status, "failed");
    // Cancelled → cancelled
    let mut item = item_in_progress();
    let cancelled = DelegationResult {
        status: DelegationStatus::Cancelled,
        summary: "取消".into(),
        file_changes: vec![],
        errors: vec![],
        raw_log_path: None,
        boundary_violations: vec![],
        stop_reason: Some("cancelled".into()),
        diagnostic: None,
    };
    apply_backfilled_result(&mut item, "摘要D", &cancelled);
    assert_eq!(item.status, "cancelled");
    // 守卫：手动 completed 不被失败结果覆盖（仅 in_progress 时映射终态）
    let mut item = item_in_progress();
    item.status = "completed".to_string();
    apply_backfilled_result(
        &mut item,
        "摘要E",
        &DelegationResult::failure("bad", vec![]),
    );
    assert_eq!(item.status, "completed");
    assert_eq!(
        item.output.as_deref(),
        Some("摘要E"),
        "output 回填不受守卫限制"
    );
}

/// task action=create spawn 失败：exec=true + adapter 不在白名单 → acp_validate 拦截
/// （不起真实进程），TodoItem.status=failed + output 回填错误文案 + 返回 JSON 带 failed
#[tokio::test]
async fn test_task_create_spawn_failure_marks_failed() {
    let (_app, handle, _store_lock) = mock_app_with_todo();
    let out = execute_task_action::<tauri::test::MockRuntime>(
        &handle,
        "create",
        r#"{"title":"坏代理","adapter":"not-a-real-agent"}"#,
        "s-1",
        "",
    )
    .await
    .unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(parsed["status"], "failed", "out={out}");
    let snap = handle.state::<TodoStore>().snapshot().await;
    assert_eq!(snap.todos[0].status, "failed");
    assert!(
        snap.todos[0]
            .output
            .as_deref()
            .unwrap_or("")
            .contains("子代理启动失败"),
        "output 应回填错误文案"
    );
}

/// 真实 TodoChanged 首帧必须已绑定 PM 入参 id；白名单早期拒绝不启动进程或 LLM。
#[tokio::test]
async fn test_task_create_prebinds_exec_id_before_spawn_and_clears_on_rejection() {
    let (app, handle, _store_lock) = mock_app_with_todo();
    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(16);
    let listener = app.listen(EVENT_TODO_CHANGED, move |ev| {
        let _ = tx.try_send(ev.payload().to_string());
    });

    let out = execute_task_action::<tauri::test::MockRuntime>(
        &handle,
        "create",
        r#"{"title":"预绑定回归","adapter":"not-a-real-agent","exec":true}"#,
        "s-1",
        "",
    )
    .await
    .unwrap();
    app.unlisten(listener);
    let ack: serde_json::Value = serde_json::from_str(&out).unwrap();
    let id = ack["task_id"].as_str().unwrap();
    assert_eq!(ack["status"], "failed");
    let error = "agent 不在白名单: not-a-real-agent";
    assert_eq!(ack["error"], error);

    // emit 同步入队，按发布顺序检查首帧，不能只读 spawn 返回后的最终 store。
    let first: crate::events::TodoChangedPayload =
        serde_json::from_str(&rx.try_recv().expect("应收到首个 TodoChanged")).unwrap();
    assert_eq!(first.state.todos.len(), 1);
    let item = &first.state.todos[0];
    assert_eq!(item.id, id);
    assert_eq!(item.status, "in_progress");
    assert_eq!(item.exec_task_id.as_deref(), Some(id));
    assert_eq!(item.output, None);

    let failed: crate::events::TodoChangedPayload =
        serde_json::from_str(&rx.try_recv().expect("应收到失败 TodoChanged")).unwrap();
    assert_eq!(failed.state.todos.len(), 1);
    let item = &failed.state.todos[0];
    assert_eq!(item.id, id);
    assert_eq!(item.status, "failed");
    assert_eq!(item.exec_task_id, None);
    let expected_output = format!("子代理启动失败: {error}");
    assert_eq!(item.output.as_deref(), Some(expected_output.as_str()));
    assert!(rx.try_recv().is_err(), "拒绝路径只应发布创建与失败两帧");

    let snap = handle.state::<TodoStore>().snapshot().await;
    assert_eq!(snap.todos.len(), 1);
    assert_eq!(snap.todos[0].id, id);
    assert_eq!(snap.todos[0].status, "failed");
    assert_eq!(snap.todos[0].exec_task_id, None);
    assert_eq!(
        snap.todos[0].output.as_deref(),
        Some(expected_output.as_str())
    );
    assert!(handle
        .state::<ProcessManager>()
        .list_active()
        .await
        .is_empty());
    assert!(handle
        .state::<ProcessManager>()
        .collect_result(id, Some(1))
        .await
        .is_err());
}

#[tokio::test]
async fn test_task_update_failed_status_allowed() {
    let (_app, handle, _store_lock) = mock_app_with_todo();
    let id = create_pending_task(&handle, "failed 更新").await;
    let res = execute_task_action::<tauri::test::MockRuntime>(
        &handle,
        "update",
        &format!(r#"{{"task_id":"{}","status":"failed"}}"#, id),
        "s-1",
        "",
    )
    .await;
    assert!(res.is_ok(), "failed 应在白名单内: {:?}", res.err());
    let snap = handle.state::<TodoStore>().snapshot().await;
    assert_eq!(snap.todos[0].status, "failed");
}

/// 回填路径：exec_task_id 指向不存在的 exec_id → collect_result Err 分支，
/// status 不被覆盖（保持 in_progress），不 panic
#[tokio::test]
async fn test_task_output_nonexistent_exec_id_keeps_status() {
    let (_app, handle, _store_lock) = mock_app_with_todo();
    let id = create_pending_task(&handle, "回填路径").await;
    handle
        .state::<TodoStore>()
        .apply(&handle, |s| {
            if let Some(t) = s.todos.iter_mut().find(|t| t.id == id) {
                t.status = "in_progress".to_string();
                t.exec_task_id = Some("nonexistent-exec-123".to_string());
            }
        })
        .await;
    let out = execute_task_action::<tauri::test::MockRuntime>(
        &handle,
        "output",
        &format!(r#"{{"task_id":"{}"}}"#, id),
        "s-1",
        "",
    )
    .await
    .unwrap();
    assert!(out.contains("未能取得任务结果"), "out={out}");
    assert!(out.contains("不能据此认定任务已完成"), "out={out}");
    let snap = handle.state::<TodoStore>().snapshot().await;
    assert_eq!(snap.todos[0].status, "in_progress");
}

#[tokio::test]
async fn test_task_stop_marks_cancelled() {
    let (_app, handle, _store_lock) = mock_app_with_todo();
    let id = create_pending_task(&handle, "停止测试").await;

    let res = execute_task_action::<tauri::test::MockRuntime>(
        &handle,
        "stop",
        &format!(r#"{{"task_id":"{}"}}"#, id),
        "s-1",
        "",
    )
    .await;
    assert!(res.is_ok(), "task action=stop 应成功: {:?}", res.err());

    let snap = handle.state::<TodoStore>().snapshot().await;
    assert_eq!(snap.todos[0].status, "cancelled");
}

#[tokio::test]
async fn test_task_get_returns_summary() {
    let (_app, handle, _store_lock) = mock_app_with_todo();
    let id = create_pending_task(&handle, "查询测试").await;
    let out = execute_task_action::<tauri::test::MockRuntime>(
        &handle,
        "get",
        &format!(r#"{{"task_id":"{}"}}"#, id),
        "s-1",
        "",
    )
    .await
    .unwrap();
    assert!(out.contains("查询测试"), "out={out}");
    assert!(out.contains("pending"), "out={out}");
}

// ---------- task action=wait ----------

#[tokio::test]
async fn test_task_wait_pending_returns_immediately() {
    let (_app, handle, _store_lock) = mock_app_with_todo();
    let id = create_pending_task(&handle, "等待测试").await;
    let started = std::time::Instant::now();
    let out = execute_task_action::<tauri::test::MockRuntime>(
        &handle,
        "wait",
        &format!(r#"{{"task_ids":["{}"]}}"#, id),
        "s-1",
        "",
    )
    .await
    .unwrap();
    assert!(out.contains("pending"), "out={out}");
    assert!(out.contains(id.as_str()), "out={out}");
    // exec=false 无 exec_task_id → 立即终态，不走轮询，不阻塞
    assert!(started.elapsed().as_secs() < 5, "task action=wait 不应阻塞");
}

#[tokio::test]
async fn test_task_wait_mode_any_all_fast() {
    let (_app, handle, _store_lock) = mock_app_with_todo();
    let id1 = create_pending_task(&handle, "等待A").await;
    let id2 = create_pending_task(&handle, "等待B").await;
    for mode in ["any", "all"] {
        let started = std::time::Instant::now();
        let out = execute_task_action::<tauri::test::MockRuntime>(
            &handle,
            "wait",
            &format!(r#"{{"task_ids":["{}","{}"],"mode":"{}"}}"#, id1, id2, mode),
            "s-1",
            "",
        )
        .await
        .unwrap();
        assert!(out.contains("pending"), "mode={mode} out={out}");
        assert!(out.contains(id1.as_str()), "out={out}");
        assert!(out.contains(id2.as_str()), "out={out}");
        // exec=false 任务都立即终态，mode=any/all 都应快速返回
        assert!(started.elapsed().as_secs() < 5, "mode={mode} 不应阻塞");
    }
}

#[test]
fn test_clamp_timeout_secs() {
    assert_eq!(clamp_timeout_secs(None), 30);
    assert_eq!(clamp_timeout_secs(Some(0)), 1);
    assert_eq!(clamp_timeout_secs(Some(999)), 240);
    assert_eq!(clamp_timeout_secs(Some(15)), 15);
}

#[tokio::test]
async fn test_task_wait_timeout_999_no_panic() {
    let (_app, handle, _store_lock) = mock_app_with_todo();
    let id = create_pending_task(&handle, "钳制测试").await;
    let started = std::time::Instant::now();
    let out = execute_task_action::<tauri::test::MockRuntime>(
        &handle,
        "wait",
        &format!(r#"{{"task_ids":["{}"],"timeout_secs":999}}"#, id),
        "s-1",
        "",
    )
    .await
    .unwrap();
    assert!(out.contains("pending"), "out={out}");
    // 999 被钳制到 ≤60 且任务立即终态，不应 panic 或阻塞
    assert!(started.elapsed().as_secs() < 5, "999 应被钳制且不阻塞");
}

/// 双 lane 抢占（2026-08-25）：回合取消令牌已取消 → task action=wait 立即中止（Err），
/// 不等满 240s；回合计时器 pause_for_session 必须已恢复（无暂停泄漏）。
#[tokio::test]
async fn test_task_wait_aborts_on_turn_cancel() {
    let (_app, handle, _store_lock) = mock_app_with_todo();
    handle.manage(crate::session_loop::types::TurnCancelRegistry::default());
    handle.manage(crate::session_loop::types::TurnTimerRegistry::default());

    // 登记已取消的回合令牌（模拟用户消息抢占 GoalStep 回合）
    let token = crate::ai_chat::types::CancelToken::new();
    token.cancel();
    handle
        .state::<crate::session_loop::types::TurnCancelRegistry>()
        .register("turn-1".into(), "s-1".into(), token);

    // 计时器注册表 + 活跃计时器（验证中止路径 resume_for_session 无泄漏）
    let timer_reg = handle.state::<crate::session_loop::types::TurnTimerRegistry>();
    timer_reg.register_with_session(
        "req-1".into(),
        "s-1".into(),
        crate::session_loop::types::PausableTimer::new(Duration::from_secs(3600)),
    );

    // 永不完成的委托任务：TodoItem 绑定 running 状态子代理（exec=false 待办在
    // wait_task_state 中视为立即终态，测不到等待循环）
    let id = create_pending_task(&handle, "永不完成的任务").await;
    handle
        .state::<ProcessManager>()
        .seed_running_for_test("T-runs", "s-1")
        .await;
    let id_for_patch = id.clone();
    handle
        .state::<TodoStore>()
        .apply(&handle, move |s| {
            if let Some(item) = s.todos.iter_mut().find(|t| t.id == id_for_patch) {
                item.exec_task_id = Some("T-runs".into());
            }
        })
        .await;

    let started = std::time::Instant::now();
    let err = execute_task_action::<tauri::test::MockRuntime>(
        &handle,
        "wait",
        &format!(r#"{{"task_ids":["{}"],"timeout_secs":240}}"#, id),
        "s-1",
        "",
    )
    .await
    .unwrap_err();
    assert!(err.contains("中止"), "err={err}");
    assert!(
        started.elapsed().as_secs() < 5,
        "取消后应立即中止而非等满 240s（实际 {:?}）",
        started.elapsed()
    );
    assert!(
        !timer_reg.get("req-1").unwrap().is_paused(),
        "中止路径必须 resume_for_session（计时器暂停泄漏）"
    );
}

#[tokio::test]
async fn test_task_wait_missing_args() {
    let (_app, handle, _store_lock) = mock_app_with_todo();
    // 缺 task_ids
    let err = execute_task_action::<tauri::test::MockRuntime>(&handle, "wait", "{}", "s-1", "")
        .await
        .unwrap_err();
    assert!(err.contains("task_ids"), "err={err}");
    // task_ids 空数组
    let err = execute_task_action::<tauri::test::MockRuntime>(
        &handle,
        "wait",
        r#"{"task_ids":[]}"#,
        "s-1",
        "",
    )
    .await
    .unwrap_err();
    assert!(err.contains("task_ids"), "err={err}");
    // mode 非法
    let err = execute_task_action::<tauri::test::MockRuntime>(
        &handle,
        "wait",
        r#"{"task_ids":["x"],"mode":"bogus"}"#,
        "s-1",
        "",
    )
    .await
    .unwrap_err();
    assert!(err.contains("mode"), "err={err}");
}

#[tokio::test]
async fn test_task_wait_nonexistent_continues() {
    let (_app, handle, _store_lock) = mock_app_with_todo();
    let id = create_pending_task(&handle, "存在任务").await;
    let out = execute_task_action::<tauri::test::MockRuntime>(
        &handle,
        "wait",
        &format!(r#"{{"task_ids":["{}","nope"]}}"#, id),
        "s-1",
        "",
    )
    .await
    .unwrap();
    assert!(out.contains("任务不存在"), "out={out}");
    assert!(out.contains(id.as_str()), "out={out}");
    assert!(out.contains("pending"), "out={out}");
}
