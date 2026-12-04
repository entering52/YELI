// src-tauri/crates/yeli-core/src/runtime/mcp_connection/reader.rs
// 所属层级：L3 Agent 核心层
// 职责：常驻 stdout reader——连接上唯一的 stdout 读者。按 id 把响应交给等待中的
//       请求；无 id 的通知即时处理（list_changed 清枚举缓存）；server ping 立刻
//       回 pong，其它 server→client 请求回 -32601。
//
// 为什么请求不再自己读：旧实现把 stdout 锁在请求里，空闲时 server 发的 ping /
// list_changed 要等下一条请求才被读到；有状态 server 可能因 ping 得不到回应而
// 单方面关闭连接。reader 常驻后，请求只写 stdin + 等 oneshot；超时也不会让流
// 错位——迟到响应按 id 丢弃，不会再被当成"下一个请求的响应"。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde_json::{json, Value};
use tauri::Manager;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::ChildStdout;

use super::conn::{PendingMap, StdinHandle};
use crate::emit_log;

/// 回写 pong / 错误响应的上限：server 不读 stdin 时不能让 reader 永远卡在写。
const REPLY_WRITE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

pub(super) fn spawn<R: tauri::Runtime>(
    stdout: ChildStdout,
    stdin: StdinHandle,
    pending: Arc<PendingMap>,
    closed: Arc<AtomicBool>,
    app: tauri::AppHandle<R>,
    server_name: String,
) {
    tauri::async_runtime::spawn(async move {
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            let parsed: Value = match serde_json::from_str(&line) {
                Ok(v) => v,
                Err(e) => {
                    emit_log(
                        &app,
                        "error",
                        "MCP",
                        &format!(
                            "插件 [{}] stdout 非法 JSON，关闭连接: {}; raw={}",
                            server_name,
                            e,
                            excerpt(&line)
                        ),
                    );
                    break;
                }
            };
            if let Some(method) = parsed.get("method").and_then(Value::as_str) {
                let Some(id) = parsed.get("id") else {
                    if method == "notifications/tools/list_changed" {
                        if let Some(cache) = app.try_state::<crate::config::McpToolCache>() {
                            cache.clear();
                        }
                    }
                    continue;
                };
                let reply = if method == "ping" {
                    json!({"jsonrpc": "2.0", "id": id, "result": {}})
                } else {
                    emit_log(
                        &app,
                        "warning",
                        "MCP",
                        &format!(
                            "插件 [{}] 发起了客户端未声明的请求: {}（已回 -32601）",
                            server_name, method
                        ),
                    );
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": {"code": -32601, "message": "Method not found"}
                    })
                };
                let write = async {
                    stdin
                        .lock()
                        .await
                        .write_all(format!("{}\n", reply).as_bytes())
                        .await
                };
                match tokio::time::timeout(REPLY_WRITE_TIMEOUT, write).await {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => {
                        emit_log(
                            &app,
                            "error",
                            "MCP",
                            &format!("插件 [{}] 回写 {} 失败: {}", server_name, method, e),
                        );
                        break;
                    }
                    Err(_) => {
                        emit_log(
                            &app,
                            "error",
                            "MCP",
                            &format!("插件 [{}] 回写 {} 超时，关闭连接", server_name, method),
                        );
                        break;
                    }
                }
                continue;
            }
            let Some(id) = parsed.get("id").and_then(Value::as_i64) else {
                continue;
            };
            let waiter = pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
            if let Some(tx) = waiter {
                let _ = tx.send((parsed, line.clone()));
            }
        }
        // 与 request_raw 的「持锁检查 closed 后插入」配对：先置 closed 再清空，
        // 不会让一个刚插入的 waiter 永远等不到响应。
        let mut waiting = pending.lock().unwrap_or_else(|e| e.into_inner());
        closed.store(true, Ordering::SeqCst);
        waiting.clear();
    });
}

fn excerpt(line: &str) -> String {
    line.trim_end().chars().take(160).collect()
}
