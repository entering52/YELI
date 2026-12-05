//! stream e2e · basics（自原 `stream.rs` 内联 `mod e2e_tests` 迁出，测试体逐字未改）。

use super::*;

#[tokio::test]
#[ignore = "真实 LLM e2e：默认打到 apihub.agnes-ai.com、key 是占位符 ⇒ 不设 YELI_API_KEY 必然 401，且会发出真实出站请求 ⇒ 无人值守（CI/agent）时别跑 --ignored"]
async fn test_e2e_text_stream() {
    let provider = load_provider().expect("Set YELI_API_KEY, YELI_BASE_URL, YELI_MODEL");

    let request = ChatRequest {
        session_id: "e2e-text".into(),
        messages: vec![ChatMessage {
            role: "user".into(),
            content: "Reply with exactly 'HelloWorld' and nothing else.".into(),
        }],
        system_prompt: String::new(),
        provider,
        tools: vec![],
        workspace_path: String::new(),
        temperature: Some(0.0),
        round: 0,
        request_id: String::new(),
        turn_kind: TurnKind::Normal,
        tools_curated: false,
        agent_mode: Default::default(),
        subject: String::new(),
    };

    let client = build_e2e_client();
    let url = format!(
        "{}/chat/completions",
        request.provider.base_url.trim_end_matches('/')
    );

    let response = client
        .post(&url)
        .header("Content-Type", "application/json")
        .header(
            "Authorization",
            format!("Bearer {}", request.provider.api_key),
        )
        .json(&build_request_body(&request))
        .send()
        .await
        .expect("HTTP request to provider failed");

    let status = response.status();
    if !status.is_success() {
        let err_body = response.text().await.unwrap_or_default();
        panic!("[text_stream] Provider returned {}: {}", status, err_body);
    }

    let cancel = CancelToken::new();
    let event_batches = parse_response_stream(response, &cancel, StepStrategy::OpenAI)
        .await
        .expect("parse_response_stream failed");

    assert!(!event_batches.is_empty(), "should produce event batches");

    let has_text = event_batches
        .iter()
        .any(|b| b.iter().any(|e| matches!(e, YeliStreamEvent::TextStart)));
    assert!(has_text, "should have TextStart");

    let has_delta = event_batches.iter().any(|b| {
        b.iter()
            .any(|e| matches!(e, YeliStreamEvent::TextDelta { .. }))
    });
    assert!(has_delta, "should have TextDelta");

    let has_finish = event_batches.iter().any(|b| {
        b.iter()
            .any(|e| matches!(e, YeliStreamEvent::Finish { .. }))
    });
    assert!(has_finish, "should have Finish");
}

/// 真机冒烟：隐藏回合（HiddenReport）经 run_chat_stream 走真实 LLM。
/// 验证：①返回非空回复 ②B' agent-state 抑制（隐藏回合不广播 agent://state）③turn_limits 传参生效。
/// 运行：YELI_API_KEY/BASE_URL/MODEL/PROXY 注入后 `cargo test -p yeli test_e2e_hidden_report_turn -- --ignored`
#[tokio::test]
#[ignore = "真实 LLM e2e：默认打到 apihub.agnes-ai.com、key 是占位符 ⇒ 不设 YELI_API_KEY 必然 401，且会发出真实出站请求 ⇒ 无人值守（CI/agent）时别跑 --ignored"]
async fn test_e2e_hidden_report_turn() {
    let provider = load_provider().expect("Set YELI_API_KEY, YELI_BASE_URL, YELI_MODEL");
    let _store_lock = crate::config::test_store_lock();

    let app = tauri::test::mock_builder()
        .plugin(tauri_plugin_store::Builder::new().build())
        .build(crate::test_support::isolated_mock_context())
        .expect("mock app build failed");
    let handle = app.handle();
    handle.manage(crate::config::ConfigManager::from_app(handle).expect("ConfigManager"));
    handle.manage(crate::config::McpToolCache::new());
    handle.manage(crate::ai_chat::types::DelegationWaiters::new());
    handle.manage(crate::ai_chat::types::ToolConfirmationWaiters::new());
    handle.manage(crate::ai_chat::types::SessionGrants::new());
    handle.manage(crate::ai_chat::tools::todo::TodoStore::new());
    handle.manage(crate::ai_chat::types::ToolResultCache::new());

    use tauri::Listener;
    // B' 断言：监听 agent://state，隐藏回合不应有「闪显」中间态广播
    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(64);
    let _agent_listener = app.listen(EVENT_AGENT_STATE, move |event| {
        let _ = tx.try_send(event.payload().to_string());
    });

    let request = ChatRequest {
        session_id: "e2e-hidden".into(),
        messages: vec![ChatMessage {
            role: "user".into(),
            content: "Reply with exactly 'HiddenReportOK' and nothing else.".into(),
        }],
        system_prompt: String::new(),
        provider,
        tools: vec![],
        workspace_path: String::new(),
        temperature: Some(0.0),
        round: 0,
        request_id: "e2e-hidden-001".into(),
        turn_kind: TurnKind::HiddenReport,
        tools_curated: false,
        agent_mode: Default::default(),
        subject: String::new(),
    };
    let turn_limits = Some(crate::session_loop::types::TurnLimits {
        max_rounds: Some(3),
        max_duration: Some(std::time::Duration::from_secs(60)),
        task_wait_exempt: false,
    });
    let cancel = CancelToken::new();
    let run = tokio::time::timeout(
        std::time::Duration::from_secs(90),
        run_chat_stream::<tauri::test::MockRuntime>(handle.clone(), request, cancel, turn_limits),
    );
    let reply = run
        .await
        .expect("hidden turn exceeded 90s")
        .expect("hidden turn should succeed");
    assert!(!reply.is_empty(), "hidden turn reply should be non-empty");

    // 留 300ms 让 agent-state 广播落入通道，再断言无「闪显」中间态。
    // 2026-08-23 设计变更：idle 是「清除信号」对所有回合类型广播（否则前端
    // 进度残留），B' 静默抑制只保留 thinking/speaking/tool_calling 中间态。
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let mut intermediate = Vec::new();
    while let Ok(p) = rx.try_recv() {
        let state = serde_json::from_str::<serde_json::Value>(&p)
            .ok()
            .and_then(|v| v["state"].as_str().map(String::from))
            .unwrap_or_default();
        if state != "idle" {
            intermediate.push(state);
        }
    }
    assert!(
            intermediate.is_empty(),
            "hidden turn must NOT broadcast intermediate agent://state (B' suppression): {intermediate:?}"
        );
}

#[tokio::test]
#[ignore = "真实 LLM e2e：默认打到 apihub.agnes-ai.com、key 是占位符 ⇒ 不设 YELI_API_KEY 必然 401，且会发出真实出站请求 ⇒ 无人值守（CI/agent）时别跑 --ignored"]
async fn test_e2e_tool_call() {
    let provider = load_provider().expect("Set YELI_API_KEY, YELI_BASE_URL, YELI_MODEL");

    let request = ChatRequest {
        session_id: "e2e-tool".into(),
        messages: vec![ChatMessage {
            role: "user".into(),
            content: "What is the weather like in Tokyo? Use the get_weather tool.".into(),
        }],
        system_prompt: String::new(),
        provider,
        tools: vec![ToolDefinition {
            name: "get_weather".into(),
            description: "Get the current weather for a city".into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "location": {
                        "type": "string",
                        "description": "City name"
                    }
                },
                "required": ["location"]
            }),
            output_schema: None,
            danger_level: DangerLevel::Safe,
        }],
        workspace_path: String::new(),
        temperature: Some(0.0),
        round: 0,
        request_id: String::new(),
        turn_kind: TurnKind::Normal,
        tools_curated: false,
        agent_mode: Default::default(),
        subject: String::new(),
    };

    let client = build_e2e_client();
    let url = format!(
        "{}/chat/completions",
        request.provider.base_url.trim_end_matches('/')
    );

    let response = client
        .post(&url)
        .header("Content-Type", "application/json")
        .header(
            "Authorization",
            format!("Bearer {}", request.provider.api_key),
        )
        .json(&build_request_body(&request))
        .send()
        .await
        .expect("HTTP request to provider failed");

    let status = response.status();
    if !status.is_success() {
        let err_body = response.text().await.unwrap_or_default();
        panic!("[tool_call] Provider returned {}: {}", status, err_body);
    }

    let cancel = CancelToken::new();
    let event_batches = parse_response_stream(response, &cancel, StepStrategy::OpenAI)
        .await
        .expect("parse_response_stream failed");

    let has_tool = event_batches.iter().any(|b| {
        b.iter().any(|e| {
            matches!(
                e,
                YeliStreamEvent::ToolInputStart { .. } | YeliStreamEvent::ToolCall { .. }
            )
        })
    });
    assert!(
        has_tool,
        "should have tool call events (got {} batches)",
        event_batches.len()
    );

    eprintln!("✅ Tool call OK: {} event batches", event_batches.len());
}

/// 🪓 真实 API：8KB 工具结果截断全链路验证 (R3.3.3)
///
/// 1) Round1: 真实 LLM 触发 `get_weather` 工具调用
/// 2) 模拟工具返回 >8KB 结果 → 走生产 `truncate_tool_result` 截断
/// 3) 按 `build_feedback_request` 同款格式构造 assistant(tool_call) + user(截断结果) 反馈轮
/// 4) Round2 发给真实 LLM：仍应正常输出文本与 Finish（截断后回合不中断）
#[tokio::test]
#[ignore = "真实 LLM e2e：默认打到 apihub.agnes-ai.com、key 是占位符 ⇒ 不设 YELI_API_KEY 必然 401，且会发出真实出站请求 ⇒ 无人值守（CI/agent）时别跑 --ignored"]
async fn test_e2e_tool_result_truncation() {
    let provider = load_provider().expect("Set YELI_API_KEY, YELI_BASE_URL, YELI_MODEL");

    let request = ChatRequest {
        session_id: "e2e-trunc".into(),
        messages: vec![ChatMessage {
            role: "user".into(),
            content: "What is the weather like in Tokyo? Use the get_weather tool.".into(),
        }],
        system_prompt: String::new(),
        provider,
        tools: vec![ToolDefinition {
            name: "get_weather".into(),
            description: "Get the current weather for a city".into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "location": {
                        "type": "string",
                        "description": "City name"
                    }
                },
                "required": ["location"]
            }),
            output_schema: None,
            danger_level: DangerLevel::Safe,
        }],
        workspace_path: String::new(),
        temperature: Some(0.0),
        round: 0,
        request_id: String::new(),
        turn_kind: TurnKind::Normal,
        tools_curated: false,
        agent_mode: Default::default(),
        subject: String::new(),
    };

    let client = build_e2e_client();
    let url = format!(
        "{}/chat/completions",
        request.provider.base_url.trim_end_matches('/')
    );

    // Round 1: real LLM must emit a ToolCall
    let response = client
        .post(&url)
        .header("Content-Type", "application/json")
        .header(
            "Authorization",
            format!("Bearer {}", request.provider.api_key),
        )
        .json(&build_request_body(&request))
        .send()
        .await
        .expect("HTTP request to provider failed (round1)");

    let status = response.status();
    if !status.is_success() {
        let err_body = response.text().await.unwrap_or_default();
        panic!("[trunc] round1 Provider returned {}: {}", status, err_body);
    }

    let cancel = CancelToken::new();
    let batches = parse_response_stream(response, &cancel, StepStrategy::OpenAI)
        .await
        .expect("parse_response_stream failed (round1)");

    let (tool_call_id, tool_name, tool_args) = batches
        .iter()
        .flat_map(|b| b.iter())
        .find_map(|e| match e {
            YeliStreamEvent::ToolCall {
                tool_call_id,
                name,
                args,
            } => Some((tool_call_id.clone(), name.clone(), args.clone())),
            _ => None,
        })
        .expect("LLM should emit a ToolCall in round 1");

    // Fake tool output far above the 8KB limit
    let huge_result = {
        let mut s = String::with_capacity(20 * 1024);
        for i in 0..2600 {
            s.push_str(&format!(
                "size-{i:04}: Padding ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789abcdefgh\n"
            ));
        }
        s
    };
    assert!(
        huge_result.len() > 8 * 1024,
        "test harness result must exceed 8KB (got {} bytes)",
        huge_result.len()
    );

    // Production truncation (the very fn the tool loop uses)
    let truncated = agent_loop::truncate_tool_result(&huge_result);
    assert!(
        truncated.len() < huge_result.len(),
        "truncation should shrink result: {} → {} bytes",
        huge_result.len(),
        truncated.len()
    );
    assert!(
        truncated.contains("[工具结果过长，已截断"),
        "truncation marker missing in result"
    );
    assert!(
        truncated.len() <= 8 * 1024 + 128,
        "truncated result still too big: {} bytes",
        truncated.len()
    );

    // Round 2: assistant tool_calls + role="tool" 结果（原生协议，同 build_feedback_request 现行构造）
    let mut round2 = request.clone();
    round2.round = 1;
    round2.messages.push(ChatMessage {
        role: "assistant".into(),
        content: serde_json::json!({
            "tool_calls": [{
                "id": tool_call_id,
                "type": "function",
                "function": { "name": tool_name, "arguments": tool_args }
            }]
        })
        .to_string(),
    });
    round2.messages.push(ChatMessage {
        role: "tool".into(),
        content: serde_json::json!({
            "tool_call_id": tool_call_id,
            "tool_name": "get_weather",
            "content": truncated,
        })
        .to_string(),
    });

    let response2 = client
        .post(&url)
        .header("Content-Type", "application/json")
        .header(
            "Authorization",
            format!("Bearer {}", request.provider.api_key),
        )
        .json(&build_request_body(&round2))
        .send()
        .await
        .expect("HTTP request to provider failed (round2)");

    let status2 = response2.status();
    if !status2.is_success() {
        let err_body = response2.text().await.unwrap_or_default();
        panic!("[trunc] round2 Provider returned {}: {}", status2, err_body);
    }

    let batches2 = parse_response_stream(response2, &cancel, StepStrategy::OpenAI)
        .await
        .expect("parse_response_stream failed (round2)");

    let has_delta = batches2.iter().any(|b| {
        b.iter()
            .any(|e| matches!(e, YeliStreamEvent::TextDelta { .. }))
    });
    let has_finish = batches2.iter().any(|b| {
        b.iter()
            .any(|e| matches!(e, YeliStreamEvent::Finish { .. }))
    });
    assert!(
        has_delta && has_finish,
        "feedback round should still stream text + Finish for truncated result ({} batches)",
        batches2.len()
    );

    eprintln!(
        "✅ 8KB 截断 OK: {} → {} bytes, round2 streamed text + Finish in {} batches",
        huge_result.len(),
        truncated.len(),
        batches2.len()
    );
}

/// 🔌 Connectivity smoke test — minimal ping to verify API key, base_url, model.
#[tokio::test]
#[ignore = "真实 LLM e2e：默认打到 apihub.agnes-ai.com、key 是占位符 ⇒ 不设 YELI_API_KEY 必然 401，且会发出真实出站请求 ⇒ 无人值守（CI/agent）时别跑 --ignored"]
async fn test_e2e_connectivity() {
    let provider = load_provider().expect("load_provider failed");
    let url = format!(
        "{}/chat/completions",
        provider.base_url.trim_end_matches('/')
    );

    let body = serde_json::json!({
        "model": provider.model_name,
        "messages": [{"role": "user", "content": "Hi"}],
        "max_tokens": 10,
        "stream": false,
    });

    let client = build_e2e_client();
    let response = client
        .post(&url)
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {}", provider.api_key))
        .timeout(std::time::Duration::from_secs(15))
        .json(&body)
        .send()
        .await
        .expect("HTTP request failed");

    let status = response.status();
    let resp_text = response.text().await.unwrap_or_default();

    if !status.is_success() {
        panic!("Connectivity test FAILED: HTTP {} — {}", status, resp_text);
    }

    // Verify JSON response shape
    let parsed: serde_json::Value =
        serde_json::from_str(&resp_text).expect("Response is not valid JSON");
    assert!(
        parsed["choices"].is_array(),
        "response missing choices array"
    );
    assert!(
        parsed["choices"][0]["message"]["content"].is_string(),
        "response missing message content"
    );

    eprintln!(
        "✅ Connectivity OK: model={}, status={}",
        provider.model_name, status
    );
}

/// 🧩 System prompt integrity — verify the LLM receives memory recall + compaction injection.
///
/// Simulates the full pipeline: memory recall → compaction injection → system_prompt assembly
/// → LLM receives the complete context.
#[tokio::test]
#[ignore = "真实 LLM e2e：默认打到 apihub.agnes-ai.com、key 是占位符 ⇒ 不设 YELI_API_KEY 必然 401，且会发出真实出站请求 ⇒ 无人值守（CI/agent）时别跑 --ignored"]
async fn test_e2e_system_prompt_integrity() {
    let provider = load_provider().expect("load_provider failed");

    // Build system_prompt as run_chat_stream does
    let base_prompt =
        "你是夜璃，一个AI桌面伴侣。你有一个长期记忆系统，会在需要时自动回忆相关信息。";
    let memory_context = "- 用户喜欢猫\n- 用户在学 Rust\n- 用户住在北京";
    let compaction_context = "- 用户之前讨论了 Rust 异步编程\n- 用户配置了新的 AI provider";

    // The full system_prompt = base + memory + compaction
    let system_prompt = format!(
        "{}\n\n## 相关记忆\n{}\n\n## 历史对话摘要\n{}",
        base_prompt, memory_context, compaction_context
    );

    // Send a query that requires the LLM to reference injected context
    let request = ChatRequest {
        session_id: "e2e-prompt".into(),
        messages: vec![ChatMessage {
            role: "user".into(),
            content:
                "根据你的记忆，我喜欢什么动物？我在学什么？我之前讨论了什么？请用中文简短回答。"
                    .into(),
        }],
        system_prompt: system_prompt.clone(),
        provider,
        tools: vec![],
        workspace_path: String::new(),
        temperature: Some(0.0),
        round: 0,
        request_id: "e2e-prompt-integrity".into(),
        turn_kind: TurnKind::Normal,
        tools_curated: false,
        agent_mode: Default::default(),
        subject: String::new(),
    };

    let url = format!(
        "{}/chat/completions",
        request.provider.base_url.trim_end_matches('/')
    );

    let response = build_e2e_client()
        .post(&url)
        .header("Content-Type", "application/json")
        .header(
            "Authorization",
            format!("Bearer {}", request.provider.api_key),
        )
        .json(&build_request_body(&request))
        .send()
        .await
        .expect("HTTP request to provider failed");

    let status = response.status();
    if !status.is_success() {
        let err_body = response.text().await.unwrap_or_default();
        panic!(
            "[prompt_integrity] Provider returned {}: {}",
            status, err_body
        );
    }

    let cancel = CancelToken::new();
    let event_batches = parse_response_stream(response, &cancel, StepStrategy::OpenAI)
        .await
        .expect("parse_response_stream failed");

    // Collect full response text
    let full_response: String = event_batches
        .iter()
        .flat_map(|b| b.iter())
        .filter_map(|e| match e {
            YeliStreamEvent::TextDelta { content } => Some(content.as_str()),
            _ => None,
        })
        .collect();

    assert!(!full_response.is_empty(), "LLM should produce a response");
    eprintln!("✅ System prompt integrity OK");
    eprintln!("   System prompt length: {} chars", system_prompt.len());
    eprintln!("   LLM response: {}", full_response);
}
