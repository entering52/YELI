// MCP 常驻 reader 的行为测试：空闲期 ping / list_changed、超时后的迟到响应、
// server→client 未声明请求。拆出本文件只为让 tests.rs 留在 800 行上限内。

use super::fixtures::*;
use super::*;

/// 空闲期（没有在途请求）server 也会发 ping：常驻 reader 必须立刻回 pong，
/// 而不是等到下一次 tools/call 才读到。fixture 收到 pong 才落 marker。
#[tokio::test]
async fn test_idle_ping_is_answered_without_a_request() {
    let (_app, handle) = mock_app();
    let marker =
        std::env::temp_dir().join(format!("yeli_mcp_idle_pong_{}.txt", std::process::id()));
    let _ = std::fs::remove_file(&marker);
    let script = write_script("idle_ping", IDLE_PING_SERVER_JS);
    let cfg = mcp_cfg(
        "idle-ping",
        "node",
        vec![
            script.to_string_lossy().into_owned(),
            marker.to_string_lossy().into_owned(),
        ],
        true,
    );
    let pool = handle.state::<McpConnectionPool>();
    let _conn = pool
        .get_or_spawn(&handle, &cfg, "")
        .await
        .expect("应能建连接");

    let mut answered = false;
    for _ in 0..40 {
        if marker.exists() {
            answered = true;
            break;
        }
        tokio::time::sleep(TokioDuration::from_millis(50)).await;
    }
    pool.shutdown_all().await;
    let _ = std::fs::remove_file(&script);
    let _ = std::fs::remove_file(&marker);
    assert!(
        answered,
        "空闲期 ping 必须由常驻 reader 回 pong，而不是等下一次请求"
    );
}

/// 空闲期工具表变化：没有在途请求时收到的 list_changed 也必须立刻清缓存，
/// 否则下一轮注入会拿着过期工具表去调用。
#[tokio::test]
async fn test_idle_tools_list_changed_invalidates_enumeration_cache() {
    let (_app, handle) = mock_app();
    handle.manage(crate::config::McpToolCache::new());
    let cache = handle.state::<crate::config::McpToolCache>();
    cache.set("k".into(), "cached".into());

    let script = write_script("idle_list_changed", IDLE_LIST_CHANGED_SERVER_JS);
    let cfg = mcp_cfg(
        "idle-list-changed",
        "node",
        vec![script.to_string_lossy().into_owned()],
        true,
    );
    let pool = handle.state::<McpConnectionPool>();
    let _conn = pool
        .get_or_spawn(&handle, &cfg, "")
        .await
        .expect("应能建连接");

    let mut cleared = false;
    for _ in 0..40 {
        if cache.get("k").is_none() {
            cleared = true;
            break;
        }
        tokio::time::sleep(TokioDuration::from_millis(50)).await;
    }
    pool.shutdown_all().await;
    let _ = std::fs::remove_file(&script);
    assert!(
        cleared,
        "空闲期 list_changed 必须立刻失效枚举缓存，而不是等下一条请求"
    );
}

/// 超时后的迟到响应必须按 id 丢弃：旧实现的下一次请求会把它读成「响应 id 不匹配」
/// 并驱逐健康连接；新 reader 在迟到行到达时就消费掉它，下一次调用拿到自己的响应。
#[tokio::test]
async fn test_late_response_after_timeout_does_not_poison_next_request() {
    let (_app, handle) = mock_app();
    let marker = std::env::temp_dir().join(format!("yeli_mcp_late_{}.txt", std::process::id()));
    let _ = std::fs::remove_file(&marker);
    let script = write_script("late_response", LATE_RESPONSE_SERVER_JS);
    let cfg = mcp_cfg(
        "late-server",
        "node",
        vec![
            script.to_string_lossy().into_owned(),
            marker.to_string_lossy().into_owned(),
        ],
        true,
    );
    let pool = handle.state::<McpConnectionPool>();
    let conn = pool
        .get_or_spawn(&handle, &cfg, "")
        .await
        .expect("应能建连接");

    let err = conn
        .request_raw(
            "tools/call",
            json!({"name": "slow", "arguments": {}}),
            1,
            "late-server",
        )
        .await
        .expect_err("1s 等不到 1.2s 的响应，必须超时");
    assert!(err.contains("超时"), "err={err}");

    // 等迟到响应真的写进管道（不靠猜 sleep 时长），再发下一次请求。
    let mut late_sent = false;
    for _ in 0..60 {
        if marker.exists() {
            late_sent = true;
            break;
        }
        tokio::time::sleep(TokioDuration::from_millis(50)).await;
    }
    assert!(late_sent, "fixture 应已写出迟到响应");

    let (parsed, _) = conn
        .request_raw(
            "tools/call",
            json!({"name": "fast", "arguments": {}}),
            2,
            "late-server",
        )
        .await
        .expect("迟到响应不应污染下一次调用");
    assert_eq!(parsed["result"]["content"][0]["text"], "fast");

    pool.shutdown_all().await;
    let _ = std::fs::remove_file(&script);
    let _ = std::fs::remove_file(&marker);
}

/// 客户端未声明的 server→client 请求回 -32601 后连接必须继续可用；fixture 收到
/// 错误响应才回 tools/list（description = "rejected-unknown"），证明错误真的送达。
#[tokio::test]
async fn test_unknown_server_request_gets_method_not_found_and_keeps_connection() {
    let (_app, handle) = mock_app();
    let script = write_script("unknown_request", UNKNOWN_REQUEST_SERVER_JS);
    let cfg = mcp_cfg(
        "unknown-request",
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
        .request_raw("tools/list", Value::Null, 5, "unknown-request")
        .await
        .expect("未声明请求应被 -32601 拒绝，而不是杀掉连接");
    assert_eq!(
        parsed["result"]["tools"][0]["description"],
        "rejected-unknown"
    );

    pool.shutdown_all().await;
    let _ = std::fs::remove_file(&script);
}
