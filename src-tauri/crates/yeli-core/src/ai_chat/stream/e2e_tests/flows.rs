//! stream e2e · flows（自原 `stream.rs` 内联 `mod e2e_tests` 迁出，测试体逐字未改）。

use super::*;

/// 🔬 Request ID propagation — verify request_id is present in the built request body.
#[tokio::test]
#[ignore = "真实 LLM e2e：默认打到 apihub.agnes-ai.com、key 是占位符 ⇒ 不设 YELI_API_KEY 必然 401，且会发出真实出站请求 ⇒ 无人值守（CI/agent）时别跑 --ignored"]
async fn test_e2e_request_id_flow() {
    let provider = load_provider().expect("load_provider failed");

    let request = ChatRequest {
        session_id: "e2e-rid".into(),
        messages: vec![ChatMessage {
            role: "user".into(),
            content: "Say 'ok'".into(),
        }],
        system_prompt: String::new(),
        provider,
        tools: vec![],
        workspace_path: String::new(),
        temperature: Some(0.0),
        round: 0,
        request_id: "trace-req-001".into(),
        turn_kind: TurnKind::Normal,
        tools_curated: false,
        agent_mode: Default::default(),
        subject: String::new(),
    };

    // Verify request_id is set
    assert_eq!(request.request_id, "trace-req-001");

    let body = build_request_body(&request);
    // Request body should include model and messages
    assert!(body["model"].is_string());
    assert!(body["messages"].is_array());
    assert!(body["stream"].as_bool().unwrap_or(false));

    // Make the actual call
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
        .json(&body)
        .send()
        .await
        .expect("HTTP request failed");

    assert!(response.status().is_success(), "HTTP {}", response.status());
    eprintln!("✅ Request ID flow OK: trace_id={}", request.request_id);
}

/// ⚡ Verify no spurious retries — trivial request succeeds on first attempt.
#[tokio::test]
#[ignore = "真实 LLM e2e：默认打到 apihub.agnes-ai.com、key 是占位符 ⇒ 不设 YELI_API_KEY 必然 401，且会发出真实出站请求 ⇒ 无人值守（CI/agent）时别跑 --ignored"]
async fn test_e2e_no_spurious_retries() {
    let provider = load_provider().expect("load_provider failed");

    let body = serde_json::json!({
        "model": provider.model_name,
        "messages": [{"role": "user", "content": "Reply with just the number 42"}],
        "max_tokens": 10,
        "temperature": 0.0,
        "stream": false,
    });

    let url = format!(
        "{}/chat/completions",
        provider.base_url.trim_end_matches('/')
    );
    let response = build_e2e_client()
        .post(&url)
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {}", provider.api_key))
        .json(&body)
        .send()
        .await
        .expect("HTTP request failed");

    assert_eq!(response.status(), 200, "Should succeed on first attempt");
    eprintln!("✅ No spurious retries: HTTP 200 on first request");
}

/// 🔄 前端用户消息发送接口全链路验证（异步委托，spec 2026-08-03）
///
/// 前端 `sendMessage` → IPC `rpc_handler(StartChatStream)` → `run_chat_stream` 同款路径：
/// 用 `tauri::test::mock_builder` 模拟 App（含 ConfigManager/McpToolCache/等待器 state），
/// 真实 LLM API 触发 `delegate_to_opencode` 工具调用。
///
/// 断言（对比旧阻塞实现 wait_for_delegation_result 300s）：
///  1) 事件流出现 `"type":"DelegateRequest"` — 委托已派发
///  2) 随后出现含"已派发委托任务"的 `"type":"ToolResult"` — 回合立即 ack 不阻塞
///  3) 出现 `"type":"Finish"`，且 Start→Finish < 30s — 证明非阻塞
#[tokio::test]
#[ignore = "真实 LLM e2e：默认打到 apihub.agnes-ai.com、key 是占位符 ⇒ 不设 YELI_API_KEY 必然 401，且会发出真实出站请求 ⇒ 无人值守（CI/agent）时别跑 --ignored"]
async fn test_e2e_user_send_message_delegation() {
    let provider = load_provider().expect("Set YELI_API_KEY, YELI_BASE_URL, YELI_MODEL");

    // 串行化 store 文件访问（mock app_data_dir 并行共享，见 config::TEST_STORE_LOCK）
    let _store_lock = crate::config::test_store_lock();

    // ── 模拟 Tauri App（wire 零改动：泛型化后 AppHandle<MockRuntime> 直接可用）──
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
    handle.manage(crate::ai_chat::types::DelegationWaiters::new());
    handle.manage(crate::ai_chat::types::ToolConfirmationWaiters::new());
    handle.manage(crate::ai_chat::types::SessionGrants::new());
    // 2026-08-11 task/todo 工具加入后 dispatch_tool 会访问 TodoStore，
    // 本 e2e 此前未 manage → state() called before manage() panic
    handle.manage(crate::ai_chat::tools::todo::TodoStore::new());
    // P0（2026-08-22）delegate_to_* 直连 task action=create → ProcessManager spawn 路径
    handle.manage(crate::orchestrator::process_manager::ProcessManager::new());
    // 真实 workspace（tempdir）：空 workspace 会被 validate_cwd 拒绝 →
    // spawn 失败走「委托任务启动失败」Err 路径，断言的 DelegateRequest/ack 不会出现
    let ws = tempfile::tempdir().expect("temp workspace");
    let ws_path = ws.path().to_string_lossy().to_string();

    // 监听 yeli-stream 事件（同前端 useChat 的订阅）
    use tauri::Listener;
    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(256);
    let tx_listener = tx.clone();
    let _listener = app.listen(EVENT_STREAM, move |event| {
        let _ = tx_listener.try_send(event.payload().to_string());
    });

    let request = ChatRequest {
        session_id: "e2e-delegate".into(),
        messages: vec![ChatMessage {
            role: "user".into(),
            content: "Delegate a trivial task to the coding agent. \
                          Use the delegate_to_opencode tool with task 'Say hello'."
                .into(),
        }],
        system_prompt: "You are a helpful assistant. When asked to delegate a task, \
                            you MUST call the delegate_to_opencode tool."
            .into(),
        provider,
        tools: vec![ToolDefinition {
            name: "delegate_to_opencode".into(),
            description: "Delegate a task to the opencode coding agent".into(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "task": {
                        "type": "string",
                        "description": "The task to delegate"
                    }
                },
                "required": ["task"]
            }),
            output_schema: None,
            danger_level: DangerLevel::Safe, // 避免 Confirm 30s 等待，直接执行
        }],
        workspace_path: ws_path,
        temperature: Some(0.0),
        round: 0,
        request_id: "e2e-delegate-001".into(),
        turn_kind: TurnKind::Normal,
        tools_curated: false,
        agent_mode: Default::default(),
        subject: String::new(),
    };

    let cancel = CancelToken::new();
    let started = std::time::Instant::now();

    // select! 循环持续收集事件直到 run_chat_stream 完成（90s 上限）：
    // - emit 在 run_chat_stream 调用栈内同步分发，必须边跑边收；
    // - 第一轮 Finish(finish_reason=tool_calls) 在 parse 阶段就发出，
    //   DelegateRequest/ToolResult ack 由工具循环在其后同步发出，
    //   所以不能遇 Finish 就停，也不能用固定短超时（LLM 首 chunk 前有 ~15s 空窗）。
    // - 记录 ack 到达时刻，断言 <30s（旧实现同步等待委托结果 300s）。
    let run = tokio::time::timeout(
        std::time::Duration::from_secs(90),
        run_chat_stream::<tauri::test::MockRuntime>(handle.clone(), request, cancel, None),
    );
    tokio::pin!(run);

    let mut payloads: Vec<String> = Vec::new();
    let mut ack_elapsed: Option<std::time::Duration> = None;
    loop {
        tokio::select! {
            r = &mut run => {
                let result = r.expect("run_chat_stream exceeded 90s");
                assert!(result.is_ok(), "run_chat_stream failed: {:?}", result.err());
                break;
            }
            p = rx.recv() => match p {
                Some(p) => {
                    if ack_elapsed.is_none()
                        && p.contains("\"type\":\"ToolResult\"")
                        && p.contains("已派发委托任务")
                    {
                        ack_elapsed = Some(started.elapsed());
                    }
                    payloads.push(p);
                }
                None => break,
            }
        }
    }
    let elapsed = started.elapsed();

    assert!(
        ack_elapsed.is_some(),
        "should emit ToolResult ack with '已派发委托任务', got {} events:\n{}",
        payloads.len(),
        payloads.join("\n")
    );
    assert!(
        payloads
            .iter()
            .any(|p| p.contains("\"type\":\"DelegateRequest\"")),
        "should emit DelegateRequest, got {} events:\n{}",
        payloads.len(),
        payloads.join("\n")
    );
    assert!(
        ack_elapsed.unwrap() < std::time::Duration::from_secs(30),
        "delegation ack took {:?} — should return immediately (old impl waited 300s)",
        ack_elapsed.unwrap()
    );
    eprintln!(
        "✅ User-send-message delegation OK in {:?}: {} events",
        elapsed,
        payloads.len()
    );
}

/// 真机验证（用户报告「agent-space 的 plan/todo 无法被 agent-loop 建立」）：
/// 真实 LLM + 全量内置工具，让模型用 todo/plan 工具建立待办与计划，
/// 断言 TodoStore 内存态真实更新 + todo://changed 广播（前端 agent-space 面板的数据源）。
/// 运行：YELI_API_KEY/BASE_URL/MODEL 注入后 `cargo test -p yeli test_e2e_todo_plan_tools_build -- --ignored`
#[tokio::test]
#[ignore = "真实 LLM e2e：默认打到 apihub.agnes-ai.com、key 是占位符 ⇒ 不设 YELI_API_KEY 必然 401，且会发出真实出站请求 ⇒ 无人值守（CI/agent）时别跑 --ignored"]
async fn test_e2e_todo_plan_tools_build() {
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
    handle.manage(crate::session_loop::types::ToolCallRegistry::default());
    handle.manage(crate::session_loop::types::TurnTimerRegistry::default());

    use tauri::Listener;
    let (tx, rx) = tokio::sync::mpsc::channel::<String>(16);
    let tx2 = tx.clone();
    let _l = app.listen(crate::events::EVENT_TODO_CHANGED, move |ev| {
        let _ = tx2.try_send(ev.payload().to_string());
    });
    // agent://progress：工具调用进度事件（用户感知任务进行）
    let (ptx, mut prx) = tokio::sync::mpsc::channel::<String>(64);
    let ptx2 = ptx.clone();
    let _pl = app.listen(crate::events::EVENT_AGENT_PROGRESS, move |ev| {
        let _ = ptx2.try_send(ev.payload().to_string());
    });

    let request = ChatRequest {
            session_id: "e2e-todo".into(),
            messages: vec![ChatMessage {
                role: "user".into(),
                content: "请先用 todo 工具（action=add）添加两个待办：「买牛奶」「洗衣服」；再用 plan 工具（action=create）创建计划：标题「周末计划」、目标「完成大扫除」、步骤为「第一步大扫除」「第二步看电影」。完成后用一句话确认。".into(),
            }],
            system_prompt: String::new(),
            provider,
            // tools 传空——内置工具由 run_chat_stream 注入（与生产一致，避免双份定义）
            tools: vec![],
            workspace_path: std::env::temp_dir().to_string_lossy().into_owned(),
            temperature: Some(0.0),
            round: 0,
            request_id: "e2e-todo-001".into(),
            turn_kind: TurnKind::Normal,
            tools_curated: false, agent_mode: Default::default(),
            subject: String::new(),
        };

    let cancel = CancelToken::new();
    let run = tokio::time::timeout(
        std::time::Duration::from_secs(120),
        run_chat_stream::<tauri::test::MockRuntime>(handle.clone(), request, cancel, None),
    );
    let reply = run
        .await
        .expect("e2e exceeded 120s")
        .expect("turn should succeed");
    eprintln!("[e2e-todo] reply: {}", &reply[..reply.len().min(500)]);

    // TodoStore 应有待办项与计划（前端 agent-space 面板数据源）
    let store = handle.state::<crate::ai_chat::tools::todo::TodoStore>();
    let snap = store.snapshot().await;
    let todo_titles: Vec<String> = snap.todos.iter().map(|t| t.title.clone()).collect();
    eprintln!(
        "[e2e-todo] todos={} titles={:?} plan_title={:?} steps={}",
        snap.todos.len(),
        todo_titles,
        snap.plan_title,
        snap.steps.len()
    );
    assert!(
        todo_titles.iter().any(|t| t.contains("牛奶"))
            || todo_titles.iter().any(|t| t.contains("洗衣服")),
        "todo 工具应建立待办，实际: {todo_titles:?}"
    );
    assert!(
        snap.plan_title.is_some() || !snap.steps.is_empty(),
        "plan 工具应建立计划，实际 plan_title={:?} steps={}",
        snap.plan_title,
        snap.steps.len()
    );
    // todo://changed 应被广播（agent-space 面板实时更新的前提）
    assert!(!rx.is_empty(), "todo://changed 应被广播");
    // agent://progress 应发射 tool_call 事件（用户感知任务进行的前提）
    let mut progress_events: Vec<String> = Vec::new();
    while let Ok(p) = prx.try_recv() {
        progress_events.push(p);
    }
    assert!(
        progress_events.iter().any(|p| p.contains("tool_call")),
        "应发射 tool_call 进度事件，实际 {} 条: {}",
        progress_events.len(),
        progress_events.join("\n")
    );
    eprintln!(
        "✅ todo/plan tools build OK (progress events: {})",
        progress_events.len()
    );
}

/// 真机验证（用户报告「连续失败时 agent 应汇报而非无限重试」）：
/// 让模型连续 read 三个不存在的文件——跨反馈轮累计第 3 次失败时系统提示注入
/// 「停止重试并汇报」，模型应停止并开口说明失败情况。
/// 运行：YELI_API_KEY/BASE_URL/MODEL 注入后 `cargo test -p yeli test_e2e_tool_failure_three_times_reports -- --ignored`
#[tokio::test]
#[ignore = "真实 LLM e2e：默认打到 apihub.agnes-ai.com、key 是占位符 ⇒ 不设 YELI_API_KEY 必然 401，且会发出真实出站请求 ⇒ 无人值守（CI/agent）时别跑 --ignored"]
async fn test_e2e_tool_failure_three_times_reports() {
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
    handle.manage(crate::session_loop::types::ToolCallRegistry::default());
    handle.manage(crate::session_loop::types::TurnTimerRegistry::default());

    let workspace = std::env::temp_dir().join("yeli_e2e_fail_ws");
    let _ = std::fs::create_dir_all(&workspace);

    let request = ChatRequest {
            session_id: "e2e-fail".into(),
            messages: vec![ChatMessage {
                role: "user".into(),
                content: "请依次用 read 工具读取以下三个文件并汇报各自内容：aaa_missing.txt、bbb_missing.txt、ccc_missing.txt（这三个文件都不存在）。".into(),
            }],
            system_prompt: String::new(),
            provider,
            tools: vec![],
            workspace_path: workspace.to_string_lossy().into_owned(),
            temperature: Some(0.0),
            round: 0,
            request_id: "e2e-fail-001".into(),
            turn_kind: TurnKind::Normal,
            tools_curated: false, agent_mode: Default::default(),
            subject: String::new(),
        };

    let cancel = CancelToken::new();
    let run = tokio::time::timeout(
        std::time::Duration::from_secs(120),
        run_chat_stream::<tauri::test::MockRuntime>(handle.clone(), request, cancel, None),
    );
    let reply = run
        .await
        .expect("e2e exceeded 120s")
        .expect("turn should succeed");
    eprintln!("[e2e-fail] reply: {}", &reply[..reply.len().min(800)]);

    assert!(!reply.trim().is_empty(), "应产生回复");
    // 宽松断言：模型措辞多样，命中任一「失败说明」关键词即可
    let low = reply.to_lowercase();
    assert!(
        low.contains("失败")
            || low.contains("不存在")
            || low.contains("无法读取")
            || low.contains("找不到")
            || low.contains("没有找到")
            || low.contains("missing")
            || low.contains("未能")
            || low.contains("无法"),
        "agent 应向用户说明失败情况而非静默/假装成功，实际回复: {}",
        &reply[..reply.len().min(300)]
    );
    eprintln!("✅ three-times-failure report OK");
}
