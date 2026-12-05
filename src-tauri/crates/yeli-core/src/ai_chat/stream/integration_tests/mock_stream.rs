//! stream 集成测试 · mock_stream（自原 `stream.rs` 内联 `mod integration_tests` 迁出，测试体逐字未改）。

use super::*;

#[tokio::test]
async fn test_mock_text_stream() {
    let text_event_1 = r#"data: {"choices":[{"delta":{"content":"Hello"}}]}"#;
    let text_event_2 = r#"data: {"choices":[{"delta":{"content":" world"}}]}"#;
    let usage_event = r#"data: {"usage":{"prompt_tokens":5,"completion_tokens":10}}"#;
    let sse_body = format!("{text_event_1}\n\n{text_event_2}\n\n{usage_event}\n\ndata: [DONE]\n");

    let response = make_response(&sse_body);
    let cancel = CancelToken::new();
    let event_batches = parse_response_stream(response, &cancel, StepStrategy::OpenAI)
        .await
        .unwrap();

    assert!(!event_batches.is_empty(), "should produce event batches");

    let first_batch = &event_batches[0];
    assert!(first_batch
        .iter()
        .any(|e| matches!(e, YeliStreamEvent::TextStart)));

    let second_batch = &event_batches[1];
    assert!(second_batch
        .iter()
        .any(|e| matches!(e, YeliStreamEvent::TextDelta { ref content } if content == " world")));

    let has_usage = event_batches.iter().any(|batch| {
        batch.iter().any(|e| {
            matches!(
                e,
                YeliStreamEvent::Usage {
                    input_tokens: 5,
                    output_tokens: 10,
                    ..
                }
            )
        })
    });
    assert!(has_usage);

    let has_finish = event_batches.iter().any(|batch| {
        batch
            .iter()
            .any(|e| matches!(e, YeliStreamEvent::Finish { .. }))
    });
    assert!(has_finish);
}

#[tokio::test]
async fn test_mock_tool_call_stream() {
    let tc_event_1 = r#"data: {"choices":[{"delta":{"content":null,"tool_calls":[{"index":0,"id":"call_1","function":{"name":"get_weather","arguments":"{\"city\""}}]}}]}"#;
    let tc_event_2 = r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":": \"NYC\"}"}}]}}]}"#;
    let usage_event = r#"data: {"usage":{"prompt_tokens":5,"completion_tokens":10}}"#;
    let sse_body = format!("{tc_event_1}\n\n{tc_event_2}\n\n{usage_event}\n\ndata: [DONE]\n");

    let response = make_response(&sse_body);
    let cancel = CancelToken::new();
    let event_batches = parse_response_stream(response, &cancel, StepStrategy::OpenAI)
        .await
        .unwrap();

    let has_tool_input = event_batches.iter().any(|batch| {
        batch.iter().any(|e| {
            matches!(e, YeliStreamEvent::ToolInputStart { tool_call_id, name, .. }
                if tool_call_id == "call_1" && name == "get_weather")
        })
    });
    assert!(has_tool_input);

    let has_tool_call = event_batches.iter().any(|batch| {
        batch.iter().any(|e| {
            matches!(e, YeliStreamEvent::ToolCall { name, .. }
                if name == "get_weather")
        })
    });
    assert!(has_tool_call);
}

/// A4（L1-1b）max_duration 超时 e2e：本地 TCP listener 只 accept 不响应 →
/// 内层 future 挂住，短时限触发 timeout → 断言 cancel 生效 + 返回可区分 Timeout 错误；不悬挂。
#[tokio::test]
async fn test_max_duration_timeout_cancels_and_returns_timeout() {
    // 串行化 store 文件访问（mock app_data_dir 并行共享，见 config::TEST_STORE_LOCK）
    let _store_lock = crate::config::test_store_lock();

    // 只 accept 不响应的本地服务器：保持连接打开但不发送任何数据 →
    // send_chat_request 永久挂住（内层 future 不结束），timeout 才能可靠触发。
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind local listener");
    let addr = listener.local_addr().expect("local addr");
    let accept_task = tokio::spawn(async move {
        // 只 accept 首个连接并永久挂住（保持 stream 存活不 drop——drop 会让连接
        // 立即关闭 → 客户端快速 EOF 而非挂住）。旧 loop 每分支都 break，clippy
        // ::never_loop 指出其永不循环——语义本就是 accept-once。
        if let Ok((stream, _)) = listener.accept().await {
            let _ = stream;
            std::future::pending::<()>().await;
        }
    });

    let app = tauri::test::mock_builder()
        .plugin(tauri_plugin_store::Builder::new().build())
        .build(crate::test_support::isolated_mock_context())
        .expect("mock app build failed");
    let handle = app.handle();
    handle.manage(
        crate::config::ConfigManager::from_app(handle)
            .expect("ConfigManager::from_app under mock runtime"),
    );
    handle.manage(crate::config::McpToolCache::new());

    let request = ChatRequest {
        session_id: "e2e-timeout".into(),
        messages: vec![ChatMessage {
            role: "user".into(),
            content: "hi".into(),
        }],
        system_prompt: String::new(),
        provider: ProviderConfig {
            id: "p1".into(),
            name: "t".into(),
            provider: String::new(),
            base_url: format!("http://{addr}"),
            model_name: "gpt-4".into(),
            api_key: "sk-x".into(),
            temperature: None,
            thinking_level: None,
            max_tokens: None,
        },
        tools: vec![],
        workspace_path: String::new(),
        temperature: Some(0.0),
        round: 0,
        request_id: "e2e-timeout-001".into(),
        turn_kind: TurnKind::HiddenReport,
        tools_curated: false,
        agent_mode: Default::default(),
        subject: String::new(),
    };

    let cancel = CancelToken::new();
    let started = std::time::Instant::now();
    let result = run_chat_stream::<tauri::test::MockRuntime>(
        handle.clone(),
        request,
        cancel.clone(),
        Some(TurnLimits::new(
            None,
            Some(Duration::from_millis(200)),
            false,
        )),
    )
    .await;
    let elapsed = started.elapsed();

    accept_task.abort();

    let err = result.expect_err("max_duration 超时应返回 Err");
    assert!(
        matches!(&err.code, YeliErrorCode::Timeout),
        "超时应返回可区分的 Timeout 错误（TurnExecutor 据此标部分完成）, got {:?}",
        err.code
    );
    assert!(err.message.contains("max_duration"));
    assert!(
        cancel.is_cancelled(),
        "超时后 CancelToken 必须置位（下游工具/子代理看到取消位）"
    );
    assert!(
        elapsed < Duration::from_secs(10),
        "超时不应悬挂, 实际耗时 {:?}",
        elapsed
    );
}
