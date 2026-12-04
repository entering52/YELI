use super::*;

#[tokio::test]
async fn test_dispatch_tool_curated_turn_enforces_allowlist() {
    let (_app, handle, _store_lock) = mock_app();
    for (mode, kind) in [
        (AgentMode::Pure, TurnKind::Normal),
        (AgentMode::Build, TurnKind::Perception),
    ] {
        let mut request = make_request(vec![]);
        request.agent_mode = mode;
        request.turn_kind = kind;
        request.tools_curated = true;
        let err =
            dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, "task_list", "{}", "c1")
                .await
                .expect_err("零工具回合不得执行模型臆造的工具");
        assert!(err.contains("未授权"), "{err}");
    }

    let mut request = make_request(vec![tool_def("task_list", DangerLevel::Safe)]);
    request.tools_curated = true;
    dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, "task_list", "{}", "c1")
        .await
        .expect("白名单内工具应正常执行");
    let err = dispatch_tool::<tauri::test::MockRuntime>(
        &handle,
        &request,
        "read",
        r#"{"path":"secret.txt"}"#,
        "c1",
    )
    .await
    .expect_err("白名单外工具不得经内置 fallback 执行");
    assert!(err.contains("白名单"), "{err}");
}

#[tokio::test]
async fn test_dispatch_tool_chat_mode_uses_catalog_allowlist() {
    let (_app, handle, _store_lock) = mock_app();
    let mut request = make_request(crate::ai_chat::tools::chat_tool_definitions());
    request.agent_mode = AgentMode::Chat;
    request.tools_curated = true;
    dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, "task_list", "{}", "c1")
        .await
        .expect("Chat 目录内工具应正常执行");
    let err = dispatch_tool::<tauri::test::MockRuntime>(
        &handle,
        &request,
        "bash",
        r#"{"command":"pwd"}"#,
        "c1",
    )
    .await
    .expect_err("Chat 不得执行目录外工具");
    assert!(err.contains("白名单"), "{err}");
}

#[tokio::test(start_paused = true)]
async fn test_sliding_window_cancel_stops_fill_and_cancels_inflight() {
    let cancel = CancelToken::new();
    let trace = std::sync::Arc::new(std::sync::Mutex::new(SchedTrace::default()));
    let durations = [10u64, 60, 10, 10];
    let dispatch = |idx: usize| {
        trace
            .lock()
            .unwrap()
            .starts
            .push((idx, tokio::time::Instant::now()));
        let dur = durations[idx];
        let tr = trace.clone();
        async move {
            tokio::time::sleep(std::time::Duration::from_millis(dur)).await;
            tr.lock()
                .unwrap()
                .completes
                .push((idx, tokio::time::Instant::now()));
            Ok(format!("r{}", idx))
        }
    };
    let mut commits: Vec<(usize, ToolOutcome, tokio::time::Instant)> = Vec::new();
    let mut on_outcome = |idx: usize, outcome: ToolOutcome| {
        commits.push((idx, outcome, tokio::time::Instant::now()));
        if idx == 0 {
            cancel.cancel();
        }
        false
    };
    let reached = run_sliding_window_group(
        4,
        2,
        &cancel,
        &dispatch,
        &|_i: usize| 1000u64,
        &|_i: usize| false,
        &mut on_outcome,
    )
    .await;
    assert!(!reached);

    let t = trace.lock().unwrap();
    assert_eq!(idx_seq(&t.starts), vec![0, 1], "取消后不再补位启动");
    assert_eq!(idx_seq(&t.completes), vec![0], "在飞 idx1 不再等待自身完成");
    assert_eq!(
        commits.iter().map(|(i, _, _)| *i).collect::<Vec<_>>(),
        vec![0, 1],
        "已启动的调用都按序提交"
    );
    let error = commits[1].1.as_ref().expect_err("在飞调用应被取消");
    assert_eq!(error.kind, ToolErrorKind::Cancelled);
}

struct PrefixedSuccess;

#[async_trait::async_trait]
impl crate::runtime::tool_router::DynamicToolExecutor for PrefixedSuccess {
    async fn execute(&self, _name: &str, _args: &str) -> Result<String, String> {
        Ok("【工具执行失败】\n这是工具成功返回的正文".into())
    }
}

#[tokio::test]
async fn test_batch_fanout_uses_outcome_type_not_result_text() {
    use tauri::Listener;

    let (app, handle, _store_lock) = mock_app();
    let registry = std::sync::Arc::new(crate::runtime::tool_router::ToolRouterRegistry::default());
    handle.manage(registry.clone());
    let mut router = crate::runtime::tool_router::ToolRouter::new();
    assert!(router.register_dynamic(
        tool_def("prefixed_success", DangerLevel::Safe),
        std::sync::Arc::new(PrefixedSuccess),
    ));
    let mut request = make_request(vec![tool_def("prefixed_success", DangerLevel::Safe)]);
    request.request_id = "typed-fanout".into();
    let _slot = registry.insert(&request.request_id, router);
    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(16);
    let _listener = app.listen(EVENT_STREAM, move |event| {
        let _ = tx.try_send(event.payload().to_string());
    });

    let calls = [
        ("call-1", "prefixed_success", "{}"),
        ("call-2", "prefixed_success", "{}"),
    ];
    let batch = execute_tool_batch(&handle, &request, &calls, &CancelToken::new()).await;
    assert!(batch.tool_errors.is_empty(), "成功正文不得进入失败链");
    assert_eq!(batch.results.len(), 2);

    let events: Vec<String> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
    assert_eq!(
        events
            .iter()
            .filter(|event| event.contains("ToolResult"))
            .count(),
        2
    );
    assert!(
        !events.iter().any(|event| event.contains("ToolError")),
        "{events:?}"
    );
}
