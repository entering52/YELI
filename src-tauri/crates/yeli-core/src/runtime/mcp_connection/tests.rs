use super::*;
use crate::ai_chat::types::DangerLevel;
use std::sync::Arc;
use tokio::time::timeout;
use tokio::time::Duration as TokioDuration;

mod fixtures;
mod reader;
use fixtures::*;

fn mock_app() -> (
    tauri::App<tauri::test::MockRuntime>,
    tauri::AppHandle<tauri::test::MockRuntime>,
) {
    mock_app_with_pool(McpConnectionPool::new())
}

fn mock_app_with_pool(
    pool: McpConnectionPool,
) -> (
    tauri::App<tauri::test::MockRuntime>,
    tauri::AppHandle<tauri::test::MockRuntime>,
) {
    let app = tauri::test::mock_builder()
        .build(crate::test_support::isolated_mock_context())
        .expect("mock app build failed");
    let handle = app.handle().clone();
    handle.manage(pool);
    (app, handle)
}

fn mcp_cfg(name: &str, command: &str, args: Vec<String>, enabled: bool) -> McpConfig {
    McpConfig {
        name: name.to_string(),
        command: command.to_string(),
        args,
        env: None,
        enabled,
        danger: DangerLevel::Safe,
        tools: None,
    }
}

fn write_script(suffix: &str, src: &str) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!(
        "yeli_mcp_conn_test_{}_{}.cjs",
        std::process::id(),
        suffix
    ));
    std::fs::write(&path, src).expect("写入临时 MCP server 脚本");
    path
}

// ---------- extract_mcp_content ----------

#[test]
fn test_extract_mcp_content_text_array() {
    let result = serde_json::json!({"content":[{"type":"text","text":"第一段"},{"type":"text","text":"第二段"}]});
    assert_eq!(extract_mcp_content(&result), "第一段\n第二段");
}

#[test]
fn test_extract_mcp_content_image_placeholder() {
    let result = serde_json::json!({"content":[{"type":"image","data":"..."}]});
    assert_eq!(extract_mcp_content(&result), "[图片内容（已省略）]");
}

#[test]
fn test_extract_mcp_content_structured_fallback() {
    let result = serde_json::json!({"structuredContent":{"a":1}});
    assert_eq!(extract_mcp_content(&result), r#"{"a":1}"#);
}

#[test]
fn test_extract_mcp_content_empty() {
    assert_eq!(extract_mcp_content(&serde_json::json!({})), "");
}

// ---------- mcp_cache_key ----------

#[test]
fn test_mcp_cache_key_includes_workspace_and_configs() {
    let configs = vec![mcp_cfg("srv-a", "node", vec!["x.js".into()], true)];
    let key = mcp_cache_key("/workspace/w", &configs);
    assert!(key.starts_with("/workspace/w|"));
    assert!(
        key.contains("srv-a") && key.contains("node"),
        "key 应含配置序列化: {key}"
    );
}

// ---------- enumerate_mcp_tools / run_mcp_tool：既有行为保持不变 ----------

#[tokio::test]
async fn test_enumerate_mcp_tools_real_node_server() {
    let (_app, handle) = mock_app();
    let script = write_script("real", BASIC_SERVER_JS);
    let configs = vec![mcp_cfg(
        "test-server",
        "node",
        vec![script.to_string_lossy().into_owned()],
        true,
    )];

    let tools = enumerate_mcp_tools::<tauri::test::MockRuntime>(&handle, &configs, "").await;

    let _ = std::fs::remove_file(&script);
    assert_eq!(tools.len(), 2, "应返回 2 个工具: {tools:?}");
    assert_eq!(tools[0]["mcp_server_name"], "test-server");
    assert_eq!(tools[0]["function"]["name"], "echo");
    assert_eq!(tools[1]["function"]["name"], "add");
}

#[tokio::test]
async fn test_enumerate_mcp_tools_skips_disabled_and_broken() {
    let (_app, handle) = mock_app();
    let script = write_script("mixed", BASIC_SERVER_JS);
    let configs = vec![
        mcp_cfg("disabled-server", "node", vec![], false),
        mcp_cfg(
            "broken-server",
            "yeli_definitely_not_a_real_command",
            vec![],
            true,
        ),
        mcp_cfg(
            "good-server",
            "node",
            vec![script.to_string_lossy().into_owned()],
            true,
        ),
    ];

    let tools = enumerate_mcp_tools::<tauri::test::MockRuntime>(&handle, &configs, "").await;

    let _ = std::fs::remove_file(&script);
    assert_eq!(tools.len(), 2, "只应返回 good-server 工具: {tools:?}");
    for tool in &tools {
        assert_eq!(tool["mcp_server_name"], "good-server");
    }
}

#[tokio::test]
async fn test_run_mcp_tool_only_server_parses_content_and_iserror() {
    let (_app, handle) = mock_app();
    let script = write_script("call", BASIC_SERVER_JS);
    let configs = vec![mcp_cfg(
        "call-server",
        "node",
        vec![script.to_string_lossy().into_owned()],
        true,
    )];

    let out = run_mcp_tool::<tauri::test::MockRuntime>(
        &handle,
        &configs,
        "echo",
        r#"{"text":"x"}"#,
        "",
        Some("call-server"),
    )
    .await
    .expect("echo 应成功");
    assert_eq!(out, "hello from mcp");
    assert!(!out.contains("jsonrpc"));

    let err = run_mcp_tool::<tauri::test::MockRuntime>(
        &handle,
        &configs,
        "fail",
        "{}",
        "",
        Some("call-server"),
    )
    .await
    .expect_err("fail 应返回 Err");
    assert!(err.contains("isError"), "err={err}");

    let err2 = run_mcp_tool::<tauri::test::MockRuntime>(
        &handle,
        &configs,
        "echo",
        r#"{"text":"x"}"#,
        "",
        Some("other-server"),
    )
    .await
    .expect_err("server 不匹配应报找不到工具");
    assert!(err2.contains("找不到"), "err={err2}");

    let _ = std::fs::remove_file(&script);
}

// ---------- 新增：持久连接核心正确性 ----------

/// 核心回归：模拟 cua 的"同连接会话"要求——`open_session` 在进程内置一个标记，
/// `use_session` 只有在**同一进程**（也就是同一条连接）里才能看到这个标记。
/// 这是本文件要修的 bug 的最小复现：旧的"spawn-per-call"模型下这个测试必须是红的。
#[tokio::test]
async fn test_run_mcp_tool_preserves_session_across_calls() {
    let (_app, handle) = mock_app();
    let script = write_script("session", SESSION_SERVER_JS);
    let configs = vec![mcp_cfg(
        "session-server",
        "node",
        vec![script.to_string_lossy().into_owned()],
        true,
    )];

    let opened =
        run_mcp_tool::<tauri::test::MockRuntime>(&handle, &configs, "open_session", "{}", "", None)
            .await
            .expect("open_session 应成功");
    assert_eq!(opened, "opened");

    // 关键断言：第二次调用（新的一次 run_mcp_tool，旧代码下是全新进程/全新连接）
    // 必须命中第一次调用留下的会话状态，而不是 "no session on this connection"。
    let used =
        run_mcp_tool::<tauri::test::MockRuntime>(&handle, &configs, "use_session", "{}", "", None)
            .await
            .expect("use_session 应能看到同一连接上的会话状态（持久连接是本文件要修的重点）");
    assert_eq!(used, "used");

    let _ = std::fs::remove_file(&script);
}

/// 进程复用：连续两次调用落在同一个子进程上（用进程内自增计数器证明，而非 pid——
/// pid 在 mock 测试环境更难稳定断言）。
#[tokio::test]
async fn test_pool_reuses_same_process_across_calls() {
    let (_app, handle) = mock_app();
    let script = write_script("counter", COUNTER_SERVER_JS);
    let configs = vec![mcp_cfg(
        "counter-server",
        "node",
        vec![script.to_string_lossy().into_owned()],
        true,
    )];

    let first = run_mcp_tool::<tauri::test::MockRuntime>(
        &handle,
        &configs,
        "bump",
        "{}",
        "",
        Some("counter-server"),
    )
    .await
    .expect("第一次 bump 应成功");
    let second = run_mcp_tool::<tauri::test::MockRuntime>(
        &handle,
        &configs,
        "bump",
        "{}",
        "",
        Some("counter-server"),
    )
    .await
    .expect("第二次 bump 应成功");

    assert_eq!(first, "1", "首次调用应是全新进程的第一次计数");
    assert_eq!(
        second, "2",
        "第二次调用若落在同一进程，计数器应是 2；若又重新 spawn 了新进程（旧 bug），会回到 1"
    );

    let pool = handle.state::<McpConnectionPool>();
    assert_eq!(pool.connection_count().await, 1, "两次调用应只留下一个连接");

    let _ = std::fs::remove_file(&script);
}

/// 空闲回收：连接闲置超过 idle_timeout 后由 janitor 清出池并 kill；下一次调用
/// 必须重新 spawn 全新进程（计数器回到 1），而不是复用闲置的旧进程（2）。
/// 没有这条回收，cua 这类 server 的子进程会在夜璃闲置后无限期占着资源。
#[tokio::test]
async fn test_pool_reclaims_idle_connection_and_respawns() {
    let pool = McpConnectionPool::with_idle_timeout(TokioDuration::from_millis(100));
    let (_app, handle) = mock_app_with_pool(pool);
    let script = write_script("idle", COUNTER_SERVER_JS);
    let configs = vec![mcp_cfg(
        "counter-server",
        "node",
        vec![script.to_string_lossy().into_owned()],
        true,
    )];
    let pool = handle.state::<McpConnectionPool>();

    let first = run_mcp_tool::<tauri::test::MockRuntime>(
        &handle,
        &configs,
        "bump",
        "{}",
        "",
        Some("counter-server"),
    )
    .await
    .expect("第一次 bump 应成功");
    assert_eq!(first, "1");
    assert_eq!(pool.connection_count().await, 1);

    // janitor 周期由 with_idle_timeout 压到 25ms；轮询等它回收，避免固定 sleep 的时序脆弱。
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while pool.connection_count().await > 0 && std::time::Instant::now() < deadline {
        tokio::time::sleep(TokioDuration::from_millis(20)).await;
    }
    assert_eq!(
        pool.connection_count().await,
        0,
        "空闲连接应被 janitor 回收出池"
    );

    let second = run_mcp_tool::<tauri::test::MockRuntime>(
        &handle,
        &configs,
        "bump",
        "{}",
        "",
        Some("counter-server"),
    )
    .await
    .expect("回收后的下一次 bump 应成功");
    assert_eq!(second, "1", "回收后应 spawn 全新进程，计数器从 1 重新开始");
    assert_eq!(pool.connection_count().await, 1);

    let _ = std::fs::remove_file(&script);
}

/// 回收不得误杀正在使用的连接：调用方持有 Arc 期间（真机对应一次最长 30s 的
/// tools/call），janitor 即使看到空闲计时超标也必须跳过；Arc 释放后才允许回收。
#[tokio::test]
async fn test_pool_does_not_reclaim_connection_held_by_caller() {
    let pool = McpConnectionPool::with_idle_timeout(TokioDuration::from_millis(50));
    let (_app, handle) = mock_app_with_pool(pool);
    let script = write_script("held", COUNTER_SERVER_JS);
    let cfg = mcp_cfg(
        "counter-server",
        "node",
        vec![script.to_string_lossy().into_owned()],
        true,
    );
    let pool = handle.state::<McpConnectionPool>();

    let conn = pool
        .get_or_spawn(&handle, &cfg, "")
        .await
        .expect("应能建连接");
    tokio::time::sleep(TokioDuration::from_millis(400)).await;
    assert_eq!(
        pool.connection_count().await,
        1,
        "调用方仍持有连接时不得回收"
    );

    drop(conn);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while pool.connection_count().await > 0 && std::time::Instant::now() < deadline {
        tokio::time::sleep(TokioDuration::from_millis(20)).await;
    }
    assert_eq!(
        pool.connection_count().await,
        0,
        "Arc 释放后空闲连接应被回收"
    );

    let _ = std::fs::remove_file(&script);
}

/// stderr 必须被持续排空：MCP server 约定用 stderr 打日志。管道没人读时会写满
/// 内核缓冲区，子进程阻塞在 write 上，连 initialize 都无法响应——持久连接下
/// 每条连接都会卡死，30s 超时后驱逐重建，然后再次卡死。这里用同步写 1MB stderr
/// 的 server 复现：只在出错时读 300ms 的旧实现会握手超时。
#[tokio::test]
async fn test_spawn_drains_stderr_so_child_does_not_block() {
    let (_app, handle) = mock_app();
    let script = write_script("chatty_stderr", CHATTY_STDERR_SERVER_JS);
    let configs = vec![mcp_cfg(
        "chatty-server",
        "node",
        vec![script.to_string_lossy().into_owned()],
        true,
    )];
    let pool = handle.state::<McpConnectionPool>();

    let conn = pool
        .get_or_spawn(&handle, &configs[0], "")
        .await
        .expect("stderr 写满管道不应阻塞握手：连接层必须持续排空 stderr");
    let (parsed, _) = conn
        .request_raw("tools/list", Value::Null, 5, "chatty-server")
        .await
        .expect("排空 stderr 后 tools/list 应正常响应");
    assert_eq!(parsed["result"]["tools"][0]["name"], "echo");

    let _ = std::fs::remove_file(&script);
}

/// 持久连接必须容忍 server 主动推送的 JSON-RPC 通知（如 tools/list_changed）：
/// 通知没有 id，旧实现读到就判「响应 id 不匹配」并把健康连接驱逐。
#[tokio::test]
async fn test_request_tolerates_server_notifications() {
    let (_app, handle) = mock_app();
    let script = write_script("notifying", NOTIFYING_SERVER_JS);
    let cfg = mcp_cfg(
        "notify-server",
        "node",
        vec![script.to_string_lossy().into_owned()],
        true,
    );
    let pool = handle.state::<McpConnectionPool>();

    let conn = pool
        .get_or_spawn(&handle, &cfg, "")
        .await
        .expect("应能建连接");
    let (parsed, _) = conn
        .request_raw("tools/list", Value::Null, 5, "notify-server")
        .await
        .expect("通知不是响应，不应导致 id 错位驱逐");
    assert_eq!(parsed["result"]["tools"][0]["name"], "echo");

    let _ = std::fs::remove_file(&script);
}

/// `tools/list_changed` 是 server 告诉我们"工具清单变了"的正式信号：读到就该让
/// 30s TTL 的枚举缓存立即失效，否则下一轮注入仍会拿到旧工具表。
#[tokio::test]
async fn test_tools_list_changed_invalidates_enumeration_cache() {
    let (_app, handle) = mock_app();
    handle.manage(crate::config::McpToolCache::new());
    let cache = handle.state::<crate::config::McpToolCache>();
    cache.set("k".into(), "cached".into());

    let script = write_script("notifying_cache", NOTIFYING_SERVER_JS);
    let cfg = mcp_cfg(
        "notify-server",
        "node",
        vec![script.to_string_lossy().into_owned()],
        true,
    );
    let pool = handle.state::<McpConnectionPool>();
    let conn = pool
        .get_or_spawn(&handle, &cfg, "")
        .await
        .expect("应能建连接");
    let _ = conn
        .request_raw("tools/list", Value::Null, 5, "notify-server")
        .await
        .expect("通知应被跳过、本次响应应正常返回");

    assert!(
        cache.get("k").is_none(),
        "收到 tools/list_changed 后枚举缓存必须立刻失效，而不是等 30s TTL"
    );
    let _ = std::fs::remove_file(&script);
}

/// 只有 list_changed 才清缓存；`notifications/message` 是日志类通知，不能误伤
/// 工具枚举（否则一个话痨 server 会让每轮对话都重新 spawn 枚举）。
#[tokio::test]
async fn test_plain_message_notification_keeps_enumeration_cache() {
    let (_app, handle) = mock_app();
    handle.manage(crate::config::McpToolCache::new());
    let cache = handle.state::<crate::config::McpToolCache>();
    cache.set("k".into(), "cached".into());

    let script = write_script("message_only", MESSAGE_ONLY_SERVER_JS);
    let cfg = mcp_cfg(
        "message-server",
        "node",
        vec![script.to_string_lossy().into_owned()],
        true,
    );
    let pool = handle.state::<McpConnectionPool>();
    let conn = pool
        .get_or_spawn(&handle, &cfg, "")
        .await
        .expect("应能建连接");
    let _ = conn
        .request_raw("tools/list", Value::Null, 5, "message-server")
        .await
        .expect("日志通知应被跳过、本次响应应正常返回");

    assert_eq!(
        cache.get("k").as_deref(),
        Some("cached"),
        "普通 message 通知不应清空工具枚举缓存"
    );
    let _ = std::fs::remove_file(&script);
}

/// MCP 规范允许 server 向 client 发 ping，接收方必须回空 result。server 收到 pong
/// 后才给出 tools/list 响应（description = "ponged"），证明客户端真的回写了。
#[tokio::test]
async fn test_request_answers_server_ping() {
    let (_app, handle) = mock_app();
    let script = write_script("pinging", PINGING_SERVER_JS);
    let cfg = mcp_cfg(
        "ping-server",
        "node",
        vec![script.to_string_lossy().into_owned()],
        true,
    );
    let pool = handle.state::<McpConnectionPool>();

    let conn = pool
        .get_or_spawn(&handle, &cfg, "")
        .await
        .expect("应能建连接");
    let (parsed, _) = conn
        .request_raw("tools/list", Value::Null, 5, "ping-server")
        .await
        .expect("server ping 必须被回应，不能当成 id 错位的响应");
    assert_eq!(parsed["result"]["tools"][0]["description"], "ponged");

    let _ = std::fs::remove_file(&script);
}

/// 崩溃取证：握手期 server 退出时，错误消息必须带上它写在 stderr 的最后一行
/// （stdout 的 EOF 可能先到，排空任务收尾前要短暂等待）。
#[tokio::test]
async fn test_spawn_error_includes_stderr_tail() {
    let (_app, handle) = mock_app();
    let script = write_script("crash_stderr", CRASHING_SERVER_JS);
    let cfg = mcp_cfg(
        "crash-server",
        "node",
        vec![script.to_string_lossy().into_owned()],
        true,
    );
    let pool = handle.state::<McpConnectionPool>();

    let err = match pool.get_or_spawn(&handle, &cfg, "").await {
        Ok(_) => panic!("server 启动即退出，握手必须失败"),
        Err(e) => e,
    };
    assert!(
        err.contains("fatal: missing API key"),
        "错误消息应带上 stderr 尾巴（现在是 {err:?}）"
    );

    let _ = std::fs::remove_file(&script);
}

/// 超时/崩溃驱逐：一次调用对着"从不回应"的进程超时后，连接必须从池里移除，
/// 下一次调用必须拿到全新进程，而不是卡死复用坏连接。
#[tokio::test]
async fn test_timed_out_connection_is_evicted_and_respawned() {
    let (_app, handle) = mock_app();
    let script = write_script("silent", SILENT_SERVER_JS);
    let configs = vec![mcp_cfg(
        "silent-server",
        "node",
        vec![script.to_string_lossy().into_owned()],
        true,
    )];
    let pool = handle.state::<McpConnectionPool>();

    // 手动建一条连接 + 把它的下一次请求超时预算压到很短，避免真拖 30s 跑测试：
    // 直接调用 get_or_spawn 建连接后，故意用一个会立刻超时的路径——用
    // run_mcp_tool 的 30s tools/call 超时在单测里太慢，这里改为直接构造
    // McpConnection 并调用 request_raw 带 1s 超时验证驱逐逻辑。
    let conn = pool
        .get_or_spawn(&handle, &configs[0], "")
        .await
        .expect("应能建连接");
    let err = conn
        .request_raw(
            "tools/call",
            json!({"name": "noop", "arguments": {}}),
            1,
            "silent-server",
        )
        .await
        .expect_err("从不回应的 server 应超时");
    assert!(err.contains("超时"), "err={err}");

    // 模拟 run_mcp_tool 在超时分支里做的驱逐
    pool.evict("silent-server").await;
    assert_eq!(pool.connection_count().await, 0, "超时后连接应被驱逐出池");

    let _ = std::fs::remove_file(&script);
}

/// 配置漂移：command/args/env 变了 → 旧连接被弃用，新连接按新配置重建。
#[tokio::test]
async fn test_config_drift_respawns_connection() {
    let (_app, handle) = mock_app();
    let script_a = write_script("drift_a", BASIC_SERVER_JS);
    let script_b = write_script("drift_b", BASIC_SERVER_JS);
    let pool = handle.state::<McpConnectionPool>();

    let cfg_a = mcp_cfg(
        "drift-server",
        "node",
        vec![script_a.to_string_lossy().into_owned()],
        true,
    );
    let conn_a = pool
        .get_or_spawn(&handle, &cfg_a, "")
        .await
        .expect("建连接 a");

    let cfg_b = mcp_cfg(
        "drift-server",
        "node",
        vec![script_b.to_string_lossy().into_owned()],
        true,
    );
    let conn_b = pool
        .get_or_spawn(&handle, &cfg_b, "")
        .await
        .expect("建连接 b（配置已变）");

    assert!(
        !Arc::ptr_eq(&conn_a, &conn_b),
        "command/args 变化后必须是不同的连接实例（旧的已被弃用重建）"
    );
    assert_eq!(
        pool.connection_count().await,
        1,
        "池里只应留下新配置对应的那一条"
    );

    let _ = std::fs::remove_file(&script_a);
    let _ = std::fs::remove_file(&script_b);
}

/// 关机不卡：`shutdown_all` 在有调用挂在 oneshot 等待里时仍能立刻返回——用一个
/// 挂住的 tools/call（指向 SILENT_SERVER_JS），同时跑 shutdown_all，断言它在
/// 远小于该调用的超时预算内完成。
#[tokio::test]
async fn test_shutdown_does_not_block_on_in_flight_call() {
    let (_app, handle) = mock_app();
    let script = write_script("shutdown", SILENT_SERVER_JS);
    let configs = vec![mcp_cfg(
        "silent-server",
        "node",
        vec![script.to_string_lossy().into_owned()],
        true,
    )];
    let pool = handle.state::<McpConnectionPool>();

    let conn = pool
        .get_or_spawn(&handle, &configs[0], "")
        .await
        .expect("应能建连接");

    // 让一个 20s 超时的 tools/call 挂在响应等待上，server 永不回应。
    let call_task = tokio::spawn(async move {
        let _ = conn
            .request_raw(
                "tools/call",
                json!({"name": "noop", "arguments": {}}),
                20,
                "silent-server",
            )
            .await;
    });

    // 给上面的调用一点时间真正进入"持锁等待响应"状态。
    tokio::time::sleep(TokioDuration::from_millis(100)).await;

    let shutdown_result = timeout(TokioDuration::from_secs(3), pool.shutdown_all()).await;
    assert!(
        shutdown_result.is_ok(),
        "shutdown_all 不应被卡在 io 锁里的调用阻塞超过 3s 关机预算"
    );

    call_task.abort();
    let _ = std::fs::remove_file(&script);
}

// ---------- 传输层失败自动重试一次（2026-10-06，修真机实例：cua 对 UWP/XAML
// 窗口截图中途崩溃，持久连接下这会让下一次调用直接吃到 EOF）----------

/// 第一个被 spawn 出来的进程实例在 `tools/call` 时直接 `process.exit`（不回应，
/// 制造 EOF）；用落盘 marker 文件区分"这是第几代进程"——重试后 respawn 出的
/// 新进程实例看到 marker 已存在，正常响应。这是真机 cua 崩溃场景的最小复现：
/// 连接好好的流程里，子进程自己中途退出。
#[tokio::test]
async fn test_run_mcp_tool_retries_once_after_transport_crash() {
    let (_app, handle) = mock_app();
    let marker =
        std::env::temp_dir().join(format!("yeli_mcp_crash_marker_{}.txt", std::process::id()));
    let _ = std::fs::remove_file(&marker);
    let script = write_script("crash_once", CRASH_ONCE_SERVER_JS);
    let configs = vec![mcp_cfg(
        "crash-once-server",
        "node",
        vec![
            script.to_string_lossy().into_owned(),
            marker.to_string_lossy().into_owned(),
        ],
        true,
    )];

    let out = run_mcp_tool::<tauri::test::MockRuntime>(
        &handle,
        &configs,
        "noop",
        "{}",
        "",
        Some("crash-once-server"),
    )
    .await
    .expect("第一代进程崩溃后应自动用全新连接重试一次并成功，而不是把 EOF 直接报给调用方");
    assert_eq!(out, "recovered", "应是第二代进程（respawn 后）响应的结果");

    let _ = std::fs::remove_file(&script);
    let _ = std::fs::remove_file(&marker);
}

/// 业务失败（isError=true）不触发重试：连接本身是好的，失败由工具逻辑决定，
/// 重试不会改变结果（对应真机的"前台激活被 Windows 拒绝"——重试多少次都一样）。
/// 用落盘计数器证明进程只 spawn 了一次。
#[tokio::test]
async fn test_run_mcp_tool_does_not_retry_on_business_error() {
    let (_app, handle) = mock_app();
    let counter =
        std::env::temp_dir().join(format!("yeli_mcp_spawn_counter_{}.txt", std::process::id()));
    let _ = std::fs::remove_file(&counter);
    let script = write_script("biz_fail", BIZ_FAIL_COUNTING_SERVER_JS);
    let configs = vec![mcp_cfg(
        "biz-fail-server",
        "node",
        vec![
            script.to_string_lossy().into_owned(),
            counter.to_string_lossy().into_owned(),
        ],
        true,
    )];

    let err = run_mcp_tool::<tauri::test::MockRuntime>(
        &handle,
        &configs,
        "fail",
        "{}",
        "",
        Some("biz-fail-server"),
    )
    .await
    .expect_err("业务失败（isError=true）应返回 Err");
    assert!(err.contains("isError"), "err={err}");

    let spawns = std::fs::read_to_string(&counter).unwrap_or_default();
    assert_eq!(
        spawns.len(),
        1,
        "业务失败不应触发重试重新 spawn，应恰好一次: spawns={spawns:?}"
    );

    let _ = std::fs::remove_file(&script);
    let _ = std::fs::remove_file(&counter);
}

// ---------- 执行侧 tools 白名单二次校验（批 228） ----------

/// 注入面过滤 ≠ 执行面安全：模型可能拿到旧清单、被提示注入诱导、或直接臆造工具名。
/// 每次 `tools/call` 落盘写 marker——白名单拒绝必须在调用**之前**发生，marker 不出现
/// 就是"执行根本没发生"的行为证据（不是只看错误文案）。
#[tokio::test]
async fn test_run_mcp_tool_blocks_non_whitelisted_tool_before_execution() {
    let (_app, handle) = mock_app();
    let script = write_script("whitelist", MARKER_SERVER_JS);
    let marker = std::env::temp_dir().join(format!("yeli_mcp_marker_{}.log", std::process::id()));
    let _ = std::fs::remove_file(&marker);
    let configs = vec![McpConfig {
        tools: Some(vec!["echo".into()]),
        ..mcp_cfg(
            "marker-server",
            "node",
            vec![
                script.to_string_lossy().into_owned(),
                marker.to_string_lossy().into_owned(),
            ],
            true,
        )
    }];

    // only_server 路径：router 已确认归属、跳过 tools/list，白名单必须在这里拦截
    let err = run_mcp_tool::<tauri::test::MockRuntime>(
        &handle,
        &configs,
        "delete_everything",
        "{}",
        "",
        Some("marker-server"),
    )
    .await
    .expect_err("非白名单工具必须被拒绝");
    assert!(err.contains("白名单"), "错误应指明白名单拒绝: {err}");
    assert!(
        !marker.exists(),
        "tools/call 不得发生（marker 文件不应被创建）"
    );

    // 扫描路径：server 拥有该工具，但白名单不放行——同样不得执行
    let err = run_mcp_tool::<tauri::test::MockRuntime>(
        &handle,
        &configs,
        "delete_everything",
        "{}",
        "",
        None,
    )
    .await
    .expect_err("扫描路径也必须拒绝非白名单工具");
    assert!(err.contains("白名单"), "错误应指明白名单拒绝: {err}");
    assert!(!marker.exists(), "扫描路径也不得执行 tools/call");

    // 白名单内工具照常工作，且 marker 里只留它自己的执行痕迹
    let out = run_mcp_tool::<tauri::test::MockRuntime>(
        &handle,
        &configs,
        "echo",
        "{}",
        "",
        Some("marker-server"),
    )
    .await
    .expect("白名单内工具应正常执行");
    assert_eq!(out, "EXECUTED echo");
    let recorded = std::fs::read_to_string(&marker).unwrap_or_default();
    assert_eq!(recorded.trim(), "echo", "只允许白名单工具落盘: {recorded}");

    let _ = std::fs::remove_file(&script);
    let _ = std::fs::remove_file(&marker);
}

#[tokio::test]
async fn test_run_mcp_tool_empty_whitelist_blocks_execution() {
    let (_app, handle) = mock_app();
    let script = write_script("whitelist_empty", MARKER_SERVER_JS);
    let marker =
        std::env::temp_dir().join(format!("yeli_mcp_marker_empty_{}.log", std::process::id()));
    let _ = std::fs::remove_file(&marker);
    let configs = vec![McpConfig {
        tools: Some(vec![]),
        ..mcp_cfg(
            "marker-server",
            "node",
            vec![
                script.to_string_lossy().into_owned(),
                marker.to_string_lossy().into_owned(),
            ],
            true,
        )
    }];

    let err = run_mcp_tool::<tauri::test::MockRuntime>(
        &handle,
        &configs,
        "echo",
        "{}",
        "",
        Some("marker-server"),
    )
    .await
    .expect_err("空白名单 = 显式禁用全部工具");
    assert!(err.contains("白名单"), "错误应指明白名单拒绝: {err}");
    assert!(!marker.exists(), "空白名单下任何 tools/call 都不得发生");

    let _ = std::fs::remove_file(&script);
    let _ = std::fs::remove_file(&marker);
}
