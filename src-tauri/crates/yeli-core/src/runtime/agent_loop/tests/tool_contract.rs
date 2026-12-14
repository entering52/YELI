use super::*;

#[tokio::test]
async fn test_dispatch_tool_curated_turn_enforces_allowlist() {
    let (_app, handle, _store_lock) = mock_app();
    for (mode, kind) in [(AgentMode::Full, TurnKind::Perception)] {
        let mut request = make_request(vec![]);
        request.agent_mode = mode;
        request.turn_kind = kind;
        request.tools_curated = true;
        let err = dispatch_tool::<tauri::test::MockRuntime>(
            &handle,
            &request,
            "todo",
            r#"{"action":"list"}"#,
            "c1",
        )
        .await
        .expect_err("零工具回合不得执行模型臆造的工具");
        assert!(err.contains("未授权"), "{err}");
    }

    let mut request = make_request(vec![tool_def("todo", DangerLevel::Safe)]);
    request.tools_curated = true;
    dispatch_tool::<tauri::test::MockRuntime>(
        &handle,
        &request,
        "todo",
        r#"{"action":"list"}"#,
        "c1",
    )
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
async fn test_dispatch_tool_minimal_mode_uses_catalog_allowlist() {
    use crate::exec_runtime::ExecBackendKind;
    let (_app, handle, _store_lock) = mock_app();
    let mut request = make_request(crate::ai_chat::tools::minimal_tool_definitions(
        ExecBackendKind::GitBash,
    ));
    request.agent_mode = AgentMode::Minimal;
    request.tools_curated = true;
    dispatch_tool::<tauri::test::MockRuntime>(
        &handle,
        &request,
        "todo",
        r#"{"action":"list"}"#,
        "c1",
    )
    .await
    .expect("Minimal 目录内工具应正常执行");
    // 目录外工具：不在日常集（task 不属于日常集）
    let err = dispatch_tool::<tauri::test::MockRuntime>(
        &handle,
        &request,
        "task",
        r#"{"action":"list"}"#,
        "c1",
    )
    .await
    .expect_err("Minimal 不得执行目录外工具");
    assert!(err.contains("白名单"), "{err}");
    // 互斥注入在分发侧也成立：git-bash 后端的回合里没有 shell
    let err = dispatch_tool::<tauri::test::MockRuntime>(
        &handle,
        &request,
        "shell",
        r#"{"command":"pwd"}"#,
        "c1",
    )
    .await
    .expect_err("另一后端的命令行工具不得执行");
    assert!(err.contains("白名单"), "{err}");
    // 即使前端工具表里多声明了目录外工具，Minimal 也以目录为准
    request.tools.push(tool_def("config", DangerLevel::Confirm));
    let err = dispatch_tool::<tauri::test::MockRuntime>(
        &handle,
        &request,
        "config",
        r#"{"action":"get","key":"theme"}"#,
        "c1",
    )
    .await
    .expect_err("表内但不在日常集的工具不得执行");
    assert!(err.contains("白名单"), "{err}");
}

/// IM（QQ/微信）远程回合：工具表不含 bash/shell，分发侧也拒绝——哪怕模型臆造调用。
#[tokio::test]
async fn test_dispatch_tool_im_minimal_turn_rejects_command_line_tools() {
    let (_app, handle, _store_lock) = mock_app();
    let mut request = make_request(crate::ai_chat::tools::remote_minimal_tool_definitions());
    request.agent_mode = AgentMode::Minimal;
    request.tools_curated = true;
    for name in ["bash", "shell"] {
        let err = dispatch_tool::<tauri::test::MockRuntime>(
            &handle,
            &request,
            name,
            r#"{"command":"echo hi"}"#,
            "c1",
        )
        .await
        .expect_err("IM 回合不得执行命令行工具");
        assert!(err.contains("白名单"), "{name}: {err}");
    }
}

/// 日常模式放行本机委派工具（delegate_to_*）：需要在本回合工具表里才放行。
#[tokio::test]
async fn test_dispatch_tool_minimal_mode_allows_declared_delegate_tools() {
    use crate::exec_runtime::ExecBackendKind;
    let (_app, handle, _store_lock) = mock_app();
    let front = vec![tool_def("delegate_to_opencode", DangerLevel::Safe)];
    let mut request = make_request(crate::ai_chat::tools::local_minimal_tools(
        &front,
        ExecBackendKind::GitBash,
    ));
    request.agent_mode = AgentMode::Minimal;
    request.tools_curated = true;
    // 放行过工具表门：后续可能因 spawn 前置校验失败（空 workspace），但绝不能是「白名单」拒绝
    let result = dispatch_tool::<tauri::test::MockRuntime>(
        &handle,
        &request,
        "delegate_to_opencode",
        r#"{"goal":"x"}"#,
        "c1",
    )
    .await;
    if let Err(e) = &result {
        assert!(!e.contains("白名单"), "委派工具在日常模式下应被放行: {e}");
    }
    // 未声明的委派工具（不在表里）仍被拒绝
    let err = dispatch_tool::<tauri::test::MockRuntime>(
        &handle,
        &request,
        "delegate_to_codex",
        r#"{"goal":"x"}"#,
        "c1",
    )
    .await
    .expect_err("未声明的委派工具不得执行");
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
