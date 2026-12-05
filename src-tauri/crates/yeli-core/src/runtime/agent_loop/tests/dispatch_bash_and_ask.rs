//! agent_loop 测试 · dispatch_bash_and_ask（自原 `agent_loop.rs` 内联 `mod tests` 迁出，测试体逐字未改）。

use super::*;

// ---------- 用户命令白名单（2026-09-12） ----------

use crate::ai_chat::tools::command_allowlist;

/// 把内容写进本测试实例的 app_data/command_allowlist.txt（isolated_mock_context
/// 已保证每个测试独占一个 app_data 目录）
fn write_command_allowlist(handle: &tauri::AppHandle<tauri::test::MockRuntime>, content: &str) {
    let dir = handle.path().app_data_dir().expect("app_data_dir");
    std::fs::create_dir_all(&dir).expect("create app_data");
    std::fs::write(command_allowlist::allowlist_path(&dir), content).expect("write allowlist");
}

fn read_command_allowlist(handle: &tauri::AppHandle<tauri::test::MockRuntime>) -> String {
    let dir = handle.path().app_data_dir().expect("app_data_dir");
    std::fs::read_to_string(command_allowlist::allowlist_path(&dir)).unwrap_or_default()
}

/// 白名单命中 → 确认模式下也不弹窗（含 `*` 通配匹配）
#[tokio::test]
async fn test_dispatch_bash_allowlist_hit_skips_confirm_gate() {
    use crate::events::EVENT_TOOL_CONFIRM_REQUIRED;
    use tauri::Listener;
    let (app, handle, _store_lock) = mock_app();
    enable_confirm_writes(&handle);
    write_command_allowlist(&handle, "# 探针\nyeli-gate-probe --flag*\n");

    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(16);
    let tx_listener = tx.clone();
    let _l = app.listen(EVENT_TOOL_CONFIRM_REQUIRED, move |ev| {
        let _ = tx_listener.try_send(ev.payload().to_string());
    });

    let tmp = tempfile::tempdir().expect("tempdir");
    let request = make_request(vec![tool_def("bash", DangerLevel::Confirm)]);
    let args = serde_json::json!({
        "command": "yeli-gate-probe --flag one",
        "cwd": tmp.path(),
    })
    .to_string();
    let result =
        dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, "bash", &args, "c1").await;
    // 命中白名单 → 放行。命令本身不存在（spawn 失败可接受），但绝不能是「被用户拒绝」
    if let Err(e) = &result {
        assert!(!e.contains("被用户拒绝"), "命中白名单不应走确认门: {e}");
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(rx.try_recv().is_err(), "命中白名单不应广播确认请求");
}

/// 白名单未命中 + 确认模式 → 弹窗（payload 带 canonicalCommand 供「始终允许此命令」展示）
#[tokio::test]
async fn test_dispatch_bash_allowlist_miss_prompts_with_canonical_command() {
    use crate::events::EVENT_TOOL_CONFIRM_REQUIRED;
    use tauri::Listener;
    let (app, handle, _store_lock) = mock_app();
    enable_confirm_writes(&handle);

    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(16);
    let tx_listener = tx.clone();
    let _l = app.listen(EVENT_TOOL_CONFIRM_REQUIRED, move |ev| {
        let _ = tx_listener.try_send(ev.payload().to_string());
    });

    let tmp = tempfile::tempdir().expect("tempdir");
    let request = make_request(vec![tool_def("bash", DangerLevel::Confirm)]);
    let args = serde_json::json!({
        "command": "yeli-gate-probe   --x",
        "cwd": tmp.path(),
    })
    .to_string();
    let runner = tokio::spawn({
        let handle = handle.clone();
        let args = args.clone();
        async move {
            dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, "bash", &args, "c1").await
        }
    });

    let payload = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("未命中白名单应弹确认窗")
        .expect("channel closed");
    let parsed: Value = serde_json::from_str(&payload).expect("payload 应为 JSON");
    assert_eq!(
        parsed["canonicalCommand"].as_str(),
        Some("yeli-gate-probe --x"),
        "payload 应带规范化命令行供弹窗展示: {payload}"
    );
    let tool_call_id = parsed["toolCallId"]
        .as_str()
        .expect("含 toolCallId")
        .to_string();
    handle
        .state::<crate::ai_chat::types::ToolConfirmationWaiters>()
        .notify(&tool_call_id, false)
        .await;

    let err = runner
        .await
        .expect("dispatch_tool task panicked")
        .expect_err("拒绝后必须 Err");
    assert!(err.contains("被用户拒绝"), "错误文案错误: {err}");
}

/// 「始终允许此命令」端到端：落盘精确命令行 → 同命令再次执行不再弹窗
#[tokio::test]
async fn test_dispatch_bash_remember_command_persists_and_suppresses_next_prompt() {
    use crate::events::EVENT_TOOL_CONFIRM_REQUIRED;
    use tauri::Listener;
    let (app, handle, _store_lock) = mock_app();
    enable_confirm_writes(&handle);

    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(16);
    let tx_listener = tx.clone();
    let _l = app.listen(EVENT_TOOL_CONFIRM_REQUIRED, move |ev| {
        let _ = tx_listener.try_send(ev.payload().to_string());
    });

    let tmp = tempfile::tempdir().expect("tempdir");
    let request = make_request(vec![tool_def("bash", DangerLevel::Confirm)]);
    let args = serde_json::json!({
        "command": "yeli-gate-probe  --persist",
        "cwd": tmp.path(),
    })
    .to_string();

    // 第一次：弹窗 → 「始终允许此命令」
    let runner = tokio::spawn({
        let handle = handle.clone();
        let args = args.clone();
        let request = request.clone();
        async move {
            dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, "bash", &args, "c1").await
        }
    });
    let payload = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("应弹确认窗")
        .expect("channel closed");
    let parsed: Value = serde_json::from_str(&payload).expect("payload 应为 JSON");
    let tool_call_id = parsed["toolCallId"]
        .as_str()
        .expect("含 toolCallId")
        .to_string();
    handle
        .state::<crate::ai_chat::types::ToolConfirmationWaiters>()
        .notify_with_remember(&tool_call_id, true, true)
        .await;
    let first = runner.await.expect("dispatch_tool task panicked");
    if let Err(e) = &first {
        assert!(!e.contains("被用户拒绝"), "批准后不应报拒绝: {e}");
    }

    let file = read_command_allowlist(&handle);
    assert!(
        file.contains("\nyeli-gate-probe --persist\n"),
        "应落盘规范化后的精确命令行, got: {file}"
    );

    // 第二次：同命令直接放行，不再弹窗
    let second =
        dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, "bash", &args, "c1").await;
    if let Err(e) = &second {
        assert!(!e.contains("被用户拒绝"), "白名单命中不应再拒绝: {e}");
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(rx.try_recv().is_err(), "白名单命中后不应再次广播确认请求");
}

/// 手改白名单立即生效（无内存缓存，决策 1）：「允许一次」后手改文件 → 不再弹窗
#[tokio::test]
async fn test_dispatch_bash_allowlist_hand_edit_applies_immediately() {
    use crate::events::EVENT_TOOL_CONFIRM_REQUIRED;
    use tauri::Listener;
    let (app, handle, _store_lock) = mock_app();
    enable_confirm_writes(&handle);

    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(16);
    let tx_listener = tx.clone();
    let _l = app.listen(EVENT_TOOL_CONFIRM_REQUIRED, move |ev| {
        let _ = tx_listener.try_send(ev.payload().to_string());
    });

    let tmp = tempfile::tempdir().expect("tempdir");
    let request = make_request(vec![tool_def("bash", DangerLevel::Confirm)]);
    let args = serde_json::json!({
        "command": "yeli-gate-probe --edit",
        "cwd": tmp.path(),
    })
    .to_string();

    // 第一次：仅「允许一次」（不落盘）
    let runner = tokio::spawn({
        let handle = handle.clone();
        let args = args.clone();
        let request = request.clone();
        async move {
            dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, "bash", &args, "c1").await
        }
    });
    let payload = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("应弹确认窗")
        .expect("channel closed");
    let parsed: Value = serde_json::from_str(&payload).expect("payload 应为 JSON");
    let tool_call_id = parsed["toolCallId"]
        .as_str()
        .expect("含 toolCallId")
        .to_string();
    handle
        .state::<crate::ai_chat::types::ToolConfirmationWaiters>()
        .notify(&tool_call_id, true)
        .await;
    let _ = runner.await.expect("dispatch_tool task panicked");
    assert!(
        !read_command_allowlist(&handle).contains("yeli-gate-probe --edit"),
        "「允许一次」不得落盘"
    );

    // 手工编辑白名单 → 立即生效
    write_command_allowlist(&handle, "yeli-gate-probe --edit\n");
    let second =
        dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, "bash", &args, "c1").await;
    if let Err(e) = &second {
        assert!(!e.contains("被用户拒绝"), "手改后应命中白名单: {e}");
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(rx.try_recv().is_err(), "手改白名单应立即生效（不再弹窗）");
}

/// 白名单落盘失败（这里把文件路径占成目录）→ 命令仍执行，只留 warn
#[tokio::test]
async fn test_dispatch_bash_remember_write_failure_still_executes() {
    use crate::events::EVENT_TOOL_CONFIRM_REQUIRED;
    use tauri::Listener;
    let (app, handle, _store_lock) = mock_app();
    enable_confirm_writes(&handle);
    let dir = handle.path().app_data_dir().expect("app_data_dir");
    std::fs::create_dir_all(&dir).expect("create app_data");
    // 白名单路径被占成目录 → 读取判 Unreadable（未命中）+ 追加必失败
    std::fs::create_dir_all(command_allowlist::allowlist_path(&dir)).expect("占位目录");

    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(16);
    let tx_listener = tx.clone();
    let _l = app.listen(EVENT_TOOL_CONFIRM_REQUIRED, move |ev| {
        let _ = tx_listener.try_send(ev.payload().to_string());
    });

    let tmp = tempfile::tempdir().expect("tempdir");
    let request = make_request(vec![tool_def("bash", DangerLevel::Confirm)]);
    let args = serde_json::json!({
        "command": "yeli-gate-probe --failwrite",
        "cwd": tmp.path(),
    })
    .to_string();
    let runner = tokio::spawn({
        let handle = handle.clone();
        let args = args.clone();
        async move {
            dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, "bash", &args, "c1").await
        }
    });
    let payload = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("白名单不可读应回落到确认门")
        .expect("channel closed");
    let parsed: Value = serde_json::from_str(&payload).expect("payload 应为 JSON");
    let tool_call_id = parsed["toolCallId"]
        .as_str()
        .expect("含 toolCallId")
        .to_string();
    handle
        .state::<crate::ai_chat::types::ToolConfirmationWaiters>()
        .notify_with_remember(&tool_call_id, true, true)
        .await;

    let result = runner.await.expect("dispatch_tool task panicked");
    if let Err(e) = &result {
        assert!(!e.contains("被用户拒绝"), "写盘失败不得回滚执行: {e}");
    }
    assert!(
        command_allowlist::allowlist_path(&dir).is_dir(),
        "占位目录应保持原样（未被覆盖成文件）"
    );
}

/// auto 模式（confirmWrites=false）+ 非内置程序 + 未入白名单：
/// **不弹窗、直执行 + info 留痕**（用户 2026-09-12 决策，取代原 B10「auto 也弹」语义）
#[tokio::test]
async fn test_dispatch_bash_auto_mode_non_whitelisted_has_trace_log_no_prompt() {
    use crate::events::{EVENT_BROADCAST_LOG, EVENT_TOOL_CONFIRM_REQUIRED};
    use tauri::Listener;
    let (app, handle, _store_lock) = mock_app();
    // 不调用 enable_confirm_writes → auto 模式

    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(16);
    let tx_listener = tx.clone();
    let _l = app.listen(EVENT_TOOL_CONFIRM_REQUIRED, move |ev| {
        let _ = tx_listener.try_send(ev.payload().to_string());
    });
    let (log_tx, mut log_rx) = tokio::sync::mpsc::channel::<String>(16);
    let _l_log = app.listen(EVENT_BROADCAST_LOG, move |ev| {
        let _ = log_tx.try_send(ev.payload().to_string());
    });

    let tmp = tempfile::tempdir().expect("tempdir");
    let request = make_request(vec![tool_def("bash", DangerLevel::Confirm)]);
    let args = serde_json::json!({
        "command": "yeli-gate-probe --trace",
        "cwd": tmp.path(),
    })
    .to_string();
    let result =
        dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, "bash", &args, "c1").await;
    if let Err(e) = &result {
        assert!(!e.contains("被用户拒绝"), "auto 模式不应走确认门: {e}");
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(rx.try_recv().is_err(), "auto 模式不应弹确认窗");

    let mut saw_trace = false;
    while let Ok(log) = log_rx.try_recv() {
        if log.contains("未入白名单命令（auto 模式直执行）") && log.contains("yeli-gate-probe")
        {
            saw_trace = true;
        }
    }
    assert!(
        saw_trace,
        "auto 模式未命中白名单必须留痕（便于事后补白名单）"
    );
}

/// 安全修复回归锚：ConfigManager 降级态 → 确认门必须仍然生效（fail-closed）
/// （修复前 `.and_then(...).unwrap_or(false)` 会让整个写确认门静默消失）
#[tokio::test]
async fn test_dispatch_confirm_writes_degraded_fails_closed() {
    use crate::events::{EVENT_BROADCAST_LOG, EVENT_TOOL_CONFIRM_REQUIRED};
    use tauri::Listener;

    // 同 mock_app()，但不 manage ConfigManager —— 模拟 B4 降级态
    let app = tauri::test::mock_builder()
        .plugin(tauri_plugin_store::Builder::new().build())
        .build(crate::test_support::isolated_mock_context())
        .expect("mock app build failed");
    let handle = app.handle().clone();
    handle.manage(crate::ai_chat::types::ToolConfirmationWaiters::new());
    handle.manage(crate::ai_chat::types::SessionGrants::new());

    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(16);
    let tx_listener = tx.clone();
    let _l = app.listen(EVENT_TOOL_CONFIRM_REQUIRED, move |ev| {
        let _ = tx_listener.try_send(ev.payload().to_string());
    });
    let (log_tx, mut log_rx) = tokio::sync::mpsc::channel::<String>(16);
    let _l_log = app.listen(EVENT_BROADCAST_LOG, move |ev| {
        let _ = log_tx.try_send(ev.payload().to_string());
    });

    let request = make_request(vec![tool_def("risky_tool", DangerLevel::Confirm)]);
    let runner = tokio::spawn({
        let handle = handle.clone();
        async move {
            dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, "risky_tool", "{}", "c1")
                .await
        }
    });

    let payload = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("降级态必须弹确认窗（fail-closed），不得静默放行")
        .expect("channel closed");
    let parsed: Value = serde_json::from_str(&payload).expect("payload 应为 JSON");
    let tool_call_id = parsed["toolCallId"]
        .as_str()
        .expect("含 toolCallId")
        .to_string();
    handle
        .state::<crate::ai_chat::types::ToolConfirmationWaiters>()
        .notify(&tool_call_id, false)
        .await;
    let err = runner
        .await
        .expect("dispatch_tool task panicked")
        .expect_err("拒绝后必须 Err");
    assert!(err.contains("被用户拒绝"), "错误文案错误: {err}");

    // 降级必须留痕（warn 广播）
    let mut saw_warn = false;
    while let Ok(log) = log_rx.try_recv() {
        if log.contains("tools.confirmWrites") && log.contains("fail-closed") {
            saw_warn = true;
        }
    }
    assert!(saw_warn, "降级态应广播 warn 日志说明按开启处理");
}

/// 真网络 e2e：dispatch websearch 两次，第二次应命中 ToolResultCache
/// （字节一致 + hits 计数增加）。依赖外网 Exa（mcp.exa.ai）；离线环境跑不了。
/// 有网时验证：`cargo test -p yeli web_cache -- --ignored`
#[tokio::test]
#[ignore = "真网络 e2e：依赖外网 Exa（mcp.exa.ai），离线环境跑不了；有网时用 `cargo test -p yeli web_cache -- --ignored`"]
async fn test_dispatch_websearch_cache_hit_real_network() {
    let (_app, handle, _store_lock) = mock_app();
    let request = make_request(vec![tool_def("websearch", DangerLevel::Safe)]);
    let args = r#"{"query":"rust programming language","numResults":3}"#;

    let first =
        dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, "websearch", args, "c1")
            .await
            .expect("首次 websearch 应成功（真网络 Exa）");
    assert!(!first.is_empty(), "首次结果不应为空");

    let hits_before = handle
        .state::<crate::ai_chat::types::ToolResultCache>()
        .hits();
    let second =
        dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, "websearch", args, "c1")
            .await
            .expect("二次 websearch 应成功（命中缓存）");
    assert_eq!(first, second, "缓存结果必须字节一致");
    let hits_after = handle
        .state::<crate::ai_chat::types::ToolResultCache>()
        .hits();
    assert!(
        hits_after > hits_before,
        "命中计数必须增加 (before={hits_before} after={hits_after})"
    );
}

/// ask 无条件门：confirmWrites=false（auto 模式）也必须走 tool://confirm-required；
/// 用户拒绝 → Err("被用户拒绝")（LLM 得知用户说不）
#[tokio::test]
async fn test_dispatch_ask_unconditional_gate_rejected() {
    use crate::events::EVENT_TOOL_CONFIRM_REQUIRED;
    use tauri::Listener;
    let (app, handle, _store_lock) = mock_app();
    // 刻意不 enable_confirm_writes —— ask 不依赖该开关

    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(16);
    let tx_listener = tx.clone();
    let _l = app.listen(EVENT_TOOL_CONFIRM_REQUIRED, move |ev| {
        let _ = tx_listener.try_send(ev.payload().to_string());
    });

    let request = make_request(vec![tool_def("ask", DangerLevel::Confirm)]);
    let runner = tokio::spawn({
        let handle = handle.clone();
        async move {
            dispatch_tool::<tauri::test::MockRuntime>(
                &handle,
                &request,
                "ask",
                r#"{"question":"可以继续吗？"}"#,
                "c1",
            )
            .await
        }
    });

    let payload = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("应收到 ToolConfirmRequired 事件")
        .expect("channel closed");
    let parsed: Value = serde_json::from_str(&payload).expect("payload 应为 JSON");
    let tool_call_id = parsed["toolCallId"]
        .as_str()
        .expect("应含 tool_call_id")
        .to_string();
    handle
        .state::<crate::ai_chat::types::ToolConfirmationWaiters>()
        .notify(&tool_call_id, false)
        .await;

    let result = runner.await.expect("dispatch_tool task panicked");
    let err = result.expect_err("ask 被拒绝后必须返回 Err");
    assert!(err.contains("被用户拒绝"), "错误文案错误: {err}");
}

/// ask 无条件门：用户批准 → 返回 Ok("用户已确认（肯定回答）")（走到内置 ask 执行器）
#[tokio::test]
async fn test_dispatch_ask_approved_returns_confirmed() {
    use crate::events::EVENT_TOOL_CONFIRM_REQUIRED;
    use tauri::Listener;
    let (app, handle, _store_lock) = mock_app();

    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(16);
    let tx_listener = tx.clone();
    let _l = app.listen(EVENT_TOOL_CONFIRM_REQUIRED, move |ev| {
        let _ = tx_listener.try_send(ev.payload().to_string());
    });

    let request = make_request(vec![tool_def("ask", DangerLevel::Confirm)]);
    let runner = tokio::spawn({
        let handle = handle.clone();
        async move {
            dispatch_tool::<tauri::test::MockRuntime>(
                &handle,
                &request,
                "ask",
                r#"{"question":"可以继续吗？"}"#,
                "c1",
            )
            .await
        }
    });

    let payload = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("应收到 ToolConfirmRequired 事件")
        .expect("channel closed");
    let parsed: Value = serde_json::from_str(&payload).expect("payload 应为 JSON");
    let tool_call_id = parsed["toolCallId"]
        .as_str()
        .expect("应含 tool_call_id")
        .to_string();
    handle
        .state::<crate::ai_chat::types::ToolConfirmationWaiters>()
        .notify(&tool_call_id, true)
        .await;

    let result = runner.await.expect("dispatch_tool task panicked");
    let out = result.expect("ask 批准后应成功");
    assert!(out.contains("用户已确认"), "out={out}");
}

/// ask 结构化提问（2026-09-13）：questions[] → payload 带归一化 askForm；
/// 用户作答（notify_full 带 answers）→ 回传「用户已回答提问」格式化文本。
#[tokio::test]
async fn test_dispatch_ask_form_answers_formatted() {
    use crate::events::EVENT_TOOL_CONFIRM_REQUIRED;
    use tauri::Listener;
    let (app, handle, _store_lock) = mock_app();

    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(16);
    let tx_listener = tx.clone();
    let _l = app.listen(EVENT_TOOL_CONFIRM_REQUIRED, move |ev| {
        let _ = tx_listener.try_send(ev.payload().to_string());
    });

    let args = r#"{"questions":[{"question":"界面布局选哪种？","options":[{"label":"左右分栏"},{"label":"上下堆叠"}]}]}"#;
    let request = make_request(vec![tool_def("ask", DangerLevel::Confirm)]);
    let runner = tokio::spawn({
        let handle = handle.clone();
        async move {
            dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, "ask", args, "c1").await
        }
    });

    let payload = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("应收到 ToolConfirmRequired 事件")
        .expect("channel closed");
    let parsed: Value = serde_json::from_str(&payload).expect("payload 应为 JSON");
    // 表单随 payload 下发且已归一化（header 缺省截问题首段）
    let form = &parsed["askForm"];
    assert_eq!(
        form["questions"][0]["question"], "界面布局选哪种？",
        "{parsed}"
    );
    assert_eq!(
        form["questions"][0]["header"], "界面布局选哪种？",
        "{parsed}"
    );
    assert_eq!(
        form["questions"][0]["options"][0]["label"], "左右分栏",
        "{parsed}"
    );
    let tool_call_id = parsed["toolCallId"].as_str().unwrap().to_string();

    let answers = r#"{"answers":[{"question":"界面布局选哪种？","selected":["左右分栏"]}],"notes":"先做布局"}"#;
    handle
        .state::<crate::ai_chat::types::ToolConfirmationWaiters>()
        .notify_full(&tool_call_id, true, false, Some(answers.to_string()))
        .await;

    let result = runner.await.expect("dispatch_tool task panicked");
    let out = result.expect("ask 表单作答后应成功");
    assert!(out.contains("用户已回答提问"), "out={out}");
    assert!(out.contains("左右分栏"), "out={out}");
    assert!(out.contains("备注：先做布局"), "out={out}");
}

/// ask 结构化提问：questions 结构非法 → 直接 Err 回传 LLM（**不弹窗**）
#[tokio::test]
async fn test_dispatch_ask_form_invalid_args_no_popup() {
    use crate::events::EVENT_TOOL_CONFIRM_REQUIRED;
    use tauri::Listener;
    let (app, handle, _store_lock) = mock_app();

    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(16);
    let tx_listener = tx.clone();
    let _l = app.listen(EVENT_TOOL_CONFIRM_REQUIRED, move |ev| {
        let _ = tx_listener.try_send(ev.payload().to_string());
    });

    // 选项不足 2 个 → 校验失败
    let args = r#"{"questions":[{"question":"q","options":[{"label":"唯一选项"}]}]}"#;
    let request = make_request(vec![tool_def("ask", DangerLevel::Confirm)]);
    let result =
        dispatch_tool::<tauri::test::MockRuntime>(&handle, &request, "ask", args, "c1").await;
    let err = result.expect_err("非法 questions 必须报错");
    assert!(err.contains("至少需要 2 个选项"), "err={err}");
    // 不弹窗：100ms 内不应收到 confirm-required
    assert!(
        tokio::time::timeout(Duration::from_millis(100), rx.recv())
            .await
            .is_err(),
        "非法参数不应弹确认窗"
    );
}

/// im_send 无条件确认门：auto 模式（confirmWrites=false）也必须弹确认，
/// 用户拒绝 → Err（以 owner 名义发 IM 消息绝不允许静默放行）
#[tokio::test]
async fn test_dispatch_im_send_unconditional_gate_rejected() {
    use crate::events::EVENT_TOOL_CONFIRM_REQUIRED;
    use tauri::Listener;
    let (app, handle, _store_lock) = mock_app();
    // 刻意不 enable_confirm_writes —— im_send 不依赖该开关（ask 族）

    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(16);
    let tx_listener = tx.clone();
    let _l = app.listen(EVENT_TOOL_CONFIRM_REQUIRED, move |ev| {
        let _ = tx_listener.try_send(ev.payload().to_string());
    });

    let request = make_request(vec![tool_def("im_send", DangerLevel::Confirm)]);
    let runner = tokio::spawn({
        let handle = handle.clone();
        async move {
            dispatch_tool::<tauri::test::MockRuntime>(
                &handle,
                &request,
                "im_send",
                r#"{"channel":"qq","text":"你好"}"#,
                "c1",
            )
            .await
        }
    });

    let payload = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("auto 模式下 im_send 仍应触发确认门")
        .expect("channel closed");
    let parsed: Value = serde_json::from_str(&payload).expect("payload 应为 JSON");
    assert_eq!(parsed["name"].as_str(), Some("im_send"));
    let tool_call_id = parsed["toolCallId"]
        .as_str()
        .expect("应含 tool_call_id")
        .to_string();
    handle
        .state::<crate::ai_chat::types::ToolConfirmationWaiters>()
        .notify(&tool_call_id, false)
        .await;

    let result = runner.await.expect("dispatch_tool task panicked");
    let err = result.expect_err("im_send 被拒绝后必须返回 Err");
    assert!(err.contains("被用户拒绝"), "错误文案错误: {err}");
}

/// switch_mode 无条件确认门（2026-09-19 补缺——此前全库无此测试）。
///
/// `confirm_gate_policy` 把 `switch_mode` 归入 `unconditional: true, session_grantable: false`
/// 组（与 `ask` / `im_send` 同族）；理由写在 `tools/switch_mode.rs` 模块头——模式切换每次的
/// 方向和理由都不同，会话级放行等于让夜璃在用户不知情时反复改自己的**权限边界**。
///
/// 本测试锁三件事：
/// ① auto 模式（`confirmWrites=false`）**不绕过**该门；
/// ② payload 声明 `sessionGrantable: false`（弹窗不渲染「会话始终允许」按钮）；
/// ③ **即便会话里已存在覆盖 `switch_mode` 的 grant，仍必须弹窗**——这是
///    「不进 `SessionGrants` 读取点」这条注释的直接行为证据。缺了 ③，
///    将来给 `confirm_gate_policy` 添一条 grant 通路就会静默放行模式切换，
///    而没有任何测试会红（`ask` / `im_send` 同理，见
///    `test_dispatch_bash_session_grant_does_not_bypass_confirm_gate` 的同类形态）。
#[tokio::test]
async fn test_dispatch_switch_mode_unconditional_gate_rejected() {
    use crate::events::EVENT_TOOL_CONFIRM_REQUIRED;
    use tauri::Listener;
    let (app, handle, _store_lock) = mock_app();
    // 刻意不 enable_confirm_writes —— switch_mode 不依赖该开关（unconditional 族）
    // 刻意预置一条覆盖 switch_mode 的会话级 grant —— 它必须**无效**
    handle
        .state::<crate::ai_chat::types::SessionGrants>()
        .add_grant("s-1", "switch_mode")
        .await;

    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(16);
    let tx_listener = tx.clone();
    let _l = app.listen(EVENT_TOOL_CONFIRM_REQUIRED, move |ev| {
        let _ = tx_listener.try_send(ev.payload().to_string());
    });

    let request = make_request(vec![tool_def("switch_mode", DangerLevel::Confirm)]);
    let runner = tokio::spawn({
        let handle = handle.clone();
        async move {
            dispatch_tool::<tauri::test::MockRuntime>(
                &handle,
                &request,
                "switch_mode",
                r#"{"mode":"build","reason":"需要读写文件"}"#,
                "c1",
            )
            .await
        }
    });

    let payload = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("auto 模式 + 已有会话 grant 时 switch_mode 仍应弹确认门")
        .expect("channel closed");
    let parsed: Value = serde_json::from_str(&payload).expect("payload 应为 JSON");
    assert_eq!(parsed["name"].as_str(), Some("switch_mode"));
    assert_eq!(
        parsed["sessionGrantable"].as_bool(),
        Some(false),
        "switch_mode 不得声明可会话级 grant（弹窗也不渲染该按钮）: {payload}"
    );
    let tool_call_id = parsed["toolCallId"]
        .as_str()
        .expect("应含 tool_call_id")
        .to_string();
    handle
        .state::<crate::ai_chat::types::ToolConfirmationWaiters>()
        .notify(&tool_call_id, false)
        .await;

    let result = runner.await.expect("dispatch_tool task panicked");
    let err = result.expect_err("switch_mode 被拒绝后必须返回 Err");
    assert!(err.contains("被用户拒绝"), "错误文案错误: {err}");
}
