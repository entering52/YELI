// src-tauri/crates/yeli-core/src/runtime/mcp_connection.rs
// 所属层级：L3 Agent 核心层
// 职责：MCP stdio server 的**持久连接池**——按 server name 保活子进程 + JSON-RPC
//       连接，取代此前「每次工具调用现场 spawn → 一次往返 → 立即 kill」的一次性
//       进程模型；同时承载 enumerate_mcp_tools/run_mcp_tool（自 agent_loop.rs 迁入，
//       原址 `pub use` 保留旧调用路径）。
// 对应规则：R3.3.1（MCP 命令校验）、限制.md #15（tokio 锁不跨 await 持有要留心死锁）
//
// 起因（实机日志确证，非推测）：cua-driver（电脑操作 MCP）的 `click` 依赖
// `get_window_state` 在**同一条连接**内捕获的截图快照——"No current snapshot ...
// owned by this session. Call get_window_state ... on the same connection"。旧的
// 一次性进程模型下每次调用都是全新连接，这类有状态 server 的工具必然失败，与模型
// 调用顺序无关。filesystem/fetch 这类无状态 server 不受影响（本文件对它们的可观测
// 行为保持不变）。
//
// 设计说明（对齐 orchestrator/acp/frame.rs::AcpTransport 的分锁思路，换成 MCP wire 类型）：
//   stdout 由 `reader::spawn` 的**常驻 reader 任务**独占：请求只写 stdin + 等按 id
//   投递的 oneshot。空闲期 server 主动发的 ping / tools/list_changed 也能被即时
//   处理，不再"等下一次请求才读到"；超时后的迟到响应按 id 丢弃，不会污染下一次
//   调用。`call` 把请求串行化，有状态 server 看到的顺序与旧实现一致。
//   `child` 锁独立于请求路径：`shutdown_all` 只经它 kill，不等卡在 30s tools/call
//   里的调用。stderr 不在任何一把锁里——由 `stderr::spawn_drain` 的后台任务持续
//   排空（见该文件头注释），否则 server 日志写满管道会把子进程卡死。
//   `McpConnectionPool.conns`（server name → Arc<McpConnection> 的映射）锁只在
//   「查找 / 判活 / 必要时 spawn+握手」这段操作内持有——握手本身有既有的 10s 超时
//   兜底（与迁移前 enumerate_mcp_tools 的初始化超时一致），可接受；真正慢的
//   tools/call（30s 预算）发生在释放 `conns` 锁之后。
//   任何请求/响应环节失败（超时/写失败/连接关闭）都必须把该连接整条移出池并
//   kill——持久连接下，流已断/状态不明的连接没有复用价值。

use serde_json::{json, Value};
use tauri::Manager;

use crate::config::McpConfig;
use crate::emit_log;

mod conn;
mod pool;
mod reader;
mod stderr;
pub use pool::McpConnectionPool;

/// P0-1：从 MCP tools/call 响应 result 提取给 LLM 的文本内容。
/// content 数组：text 字段拼接；image 标占位（二进制不回传）；其余条目 JSON 序列化。
/// 无 content → structuredContent 序列化（有则）；再无 → 空串（调用方兜底原样返回）。
pub(crate) fn extract_mcp_content(result: &Value) -> String {
    if let Some(content) = result.get("content").and_then(|c| c.as_array()) {
        let mut parts: Vec<String> = Vec::new();
        for item in content {
            if let Some(text) = item.get("text").and_then(|t| t.as_str()) {
                if !text.is_empty() {
                    parts.push(text.to_string());
                }
            } else if item.get("type").and_then(|t| t.as_str()) == Some("image") {
                parts.push("[图片内容（已省略）]".to_string());
            } else {
                parts.push(item.to_string());
            }
        }
        if !parts.is_empty() {
            return parts.join("\n");
        }
    }
    result
        .get("structuredContent")
        .map(|s| s.to_string())
        .unwrap_or_default()
}

/// mcp_cache_key：workspace + 全部配置序列化拼成枚举缓存 key（30s TTL，
/// `config.rs::McpToolCache`）。保留原序列化口径（`serde_json::to_string(configs)`，
/// 不走 `config_fingerprint`）——这是缓存键，不是连接复用判定，语义不同不合并。
pub fn mcp_cache_key(workspace_path: &str, configs: &[McpConfig]) -> String {
    format!(
        "{}|{}",
        workspace_path,
        serde_json::to_string(configs).unwrap_or_default()
    )
}

/// 枚举全部启用的 MCP 服务器的工具清单（自驱动发现，对齐 grok-build/opencode 启动自动发现）。
///
/// 对齐 rpc.rs GetAllMcpTools 原 handler 逻辑；stream.rs 注入段 cache miss 时惰性调用。
/// 逐 server 容错：任一环节失败只记日志跳过该 server（不整体失败，不阻塞对话）。
/// 每个 tool JSON 带 `mcp_server_name` 字段，供注入段按 server 映射危险等级。
///
/// 连接改为经 `McpConnectionPool` 保活复用（不再每次 spawn 全新进程）——枚举本身
/// 对无状态/有状态 server 的可观测结果不变，只是不再在枚举结束后 kill 掉子进程。
pub async fn enumerate_mcp_tools<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    configs: &[McpConfig],
    workspace_path: &str,
) -> Vec<Value> {
    let Some(pool) = app.try_state::<McpConnectionPool>() else {
        emit_log(
            app,
            "error",
            "MCP",
            "MCP 连接池未初始化（McpConnectionPool managed state 缺失），无法枚举工具",
        );
        return Vec::new();
    };

    let mut all = Vec::new();
    for c in configs {
        if !c.enabled {
            continue;
        }
        let conn = match pool.get_or_spawn(app, c, workspace_path).await {
            Ok(conn) => conn,
            Err(e) => {
                emit_log(
                    app,
                    "error",
                    "MCP",
                    &format!("MCP [{}] 启动失败，跳过: {e}", c.name),
                );
                continue;
            }
        };

        match conn
            .request_raw("tools/list", Value::Null, 10, &c.name)
            .await
        {
            Ok((parsed, _raw)) => {
                if let Some(tools) = parsed["result"]["tools"].as_array() {
                    for t in tools.iter().filter(|t| {
                        crate::mcp_policy::mcp_tool_allowed(
                            c.tools.as_deref(),
                            t["name"].as_str().unwrap_or(""),
                        )
                    }) {
                        all.push(json!({
                            "type": "function",
                            "function": {
                                "name": t["name"],
                                "description": t["description"].as_str().unwrap_or(""),
                                "parameters": t["inputSchema"]
                            },
                            "mcp_server_name": c.name
                        }));
                    }
                }
            }
            Err(e) => {
                emit_log(
                    app,
                    "warning",
                    "MCP",
                    &format!("插件 [{}] tools/list 失败，驱逐连接: {e}", c.name),
                );
                pool.evict(&c.name).await;
            }
        }
    }
    all
}

/// 单次尝试的结果：区分三种情况，驱动 `run_mcp_tool` 的重试/换 config 决策。
/// 与"业务失败"严格分开——业务失败（isError=true/逻辑 error）连接本身是好的，
/// 重试同一个坏操作毫无意义（真机实例：cua 对某些 UWP/XAML 窗口的前台激活被
/// Windows 长期拒绝，重试多少次结果都一样），只有 `TransportError` 才值得重试。
enum AttemptOutcome {
    /// tools/list 确认这个 server 不拥有该工具——换下一个 config，不重试。
    NotOwned,
    /// 传输层失败（EOF/超时/解析错位）——调用方已把坏连接驱逐；值得用全新
    /// 连接重试一次。
    TransportError(String),
    /// 拿到了业务结果（Ok 或 isError 导致的 Err）——到此为止，不重试。
    Done(Result<String, String>),
}

/// 一次完整尝试：取（或建）连接 → （可能）确认归属 → `tools/call`。
/// 失败路径里已经把坏连接驱逐，调用方只需决定"要不要再给一次机会"。
async fn try_call_once<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    pool: &McpConnectionPool,
    config: &McpConfig,
    tool_name: &str,
    args_json: &Value,
    workspace_path: &str,
    only_server: Option<&str>,
) -> AttemptOutcome {
    let conn = match pool.get_or_spawn(app, config, workspace_path).await {
        Ok(c) => c,
        Err(e) => {
            emit_log(
                app,
                "warning",
                "MCP",
                &format!("跳过 [{}]: {}", config.name, e),
            );
            return AttemptOutcome::TransportError(e);
        }
    };

    let mut owns_tool = true; // only_server 命中时缓存已确认归属，跳过 list
    if only_server.is_none() {
        owns_tool = false;
        match conn
            .request_raw("tools/list", Value::Null, 5, &config.name)
            .await
        {
            Ok((parsed, _raw)) => {
                if let Some(tools) = parsed["result"]["tools"].as_array() {
                    owns_tool = tools.iter().any(|t| t["name"].as_str() == Some(tool_name));
                }
            }
            Err(e) => {
                emit_log(
                    app,
                    "warning",
                    "MCP",
                    &format!("插件 [{}] tools/list 超时: {}", config.name, e),
                );
                pool.evict(&config.name).await;
                return AttemptOutcome::TransportError(e);
            }
        }
    }

    if !owns_tool {
        return AttemptOutcome::NotOwned;
    }

    // 授权边界在服务端执行点强制，不依赖模型可见性（批 228）。
    if let Some(msg) = crate::mcp_policy::mcp_execution_denial(app, config, tool_name) {
        return AttemptOutcome::Done(Err(msg));
    }

    let call_params = json!({"name": tool_name, "arguments": args_json});
    match conn
        .request_raw("tools/call", call_params, 30, &config.name)
        .await
    {
        Ok((parsed, raw_line)) => {
            if let Some(err) = parsed.get("error") {
                emit_log(
                    app,
                    "error",
                    "MCP",
                    &format!("插件 [{}] 返回逻辑错误: {}", config.name, err),
                );
                return AttemptOutcome::Done(Err(format!("插件返回逻辑错误: {}", err)));
            }
            let result = &parsed["result"];
            if result["isError"].as_bool().unwrap_or(false) {
                let text = extract_mcp_content(result);
                let err = if text.is_empty() {
                    "插件返回 isError=true（工具执行失败）".to_string()
                } else {
                    format!("插件返回 isError=true（工具执行失败）: {}", text)
                };
                emit_log(
                    app,
                    "error",
                    "MCP",
                    &format!("插件 [{}] 工具执行失败: {}", config.name, err),
                );
                return AttemptOutcome::Done(Err(err));
            }
            let text = extract_mcp_content(result);
            if !text.is_empty() {
                return AttemptOutcome::Done(Ok(text));
            }
            // 兜底：无法解析/无内容时原样返回原始行（LLM 可自行判断）
            AttemptOutcome::Done(Ok(raw_line))
        }
        Err(e) => {
            emit_log(
                app,
                "error",
                "MCP",
                &format!("插件 [{}] 执行超时: {}", config.name, e),
            );
            pool.evict(&config.name).await;
            AttemptOutcome::TransportError(e)
        }
    }
}

/// 直连执行一个 MCP 工具：经 `McpConnectionPool` 取（或建）该 server 的保活连接，
/// 做一次 `tools/call`。失败（超时/isError/逻辑错误）→ 把该连接驱逐（防半读响应
/// 污染下一次调用），错误回传 LLM。
///
/// P0-2：`only_server = Some(server)` 时只尝试该 server 且**跳过 tools/list**
/// （工具归属已由调用方从枚举缓存反查确认）。
///
/// **传输层失败自动重试一次**（2026-10-06，修真机实例：cua 在对某些 UWP/XAML
/// 窗口做截图时中途崩溃，持久连接下这会让下一次调用直接吃到 EOF）：`tools/list`
/// 或 `tools/call` 任一环节遇到 `AttemptOutcome::TransportError`（EOF/超时/解析
/// 错位，已被 `try_call_once` 驱逐），立即用全新连接重试一次；业务失败
/// （`Done`，包括 isError）**不重试**——连接是好的，工具本身就是失败，重试没有
/// 意义。重试仍失败：`only_server` 指定路径直接回传错误；否则换下一个 config。
pub async fn run_mcp_tool<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    configs: &[McpConfig],
    tool_name: &str,
    tool_args: &str,
    workspace_path: &str,
    only_server: Option<&str>,
) -> Result<String, String> {
    let args_json: Value =
        serde_json::from_str(tool_args).map_err(|e| format!("参数格式错误: {}", e))?;

    let Some(pool) = app.try_state::<McpConnectionPool>() else {
        return Err("MCP 连接池未初始化（McpConnectionPool managed state 缺失）".into());
    };

    for config in configs {
        if !config.enabled {
            continue;
        }
        if let Some(only) = only_server {
            if config.name != only {
                continue;
            }
        }

        let mut outcome = try_call_once(
            app,
            &pool,
            config,
            tool_name,
            &args_json,
            workspace_path,
            only_server,
        )
        .await;
        if let AttemptOutcome::TransportError(_) = &outcome {
            emit_log(
                app,
                "warning",
                "MCP",
                &format!("插件 [{}] 传输层失败，重建连接后重试一次", config.name),
            );
            outcome = try_call_once(
                app,
                &pool,
                config,
                tool_name,
                &args_json,
                workspace_path,
                only_server,
            )
            .await;
        }

        match outcome {
            AttemptOutcome::Done(result) => return result,
            AttemptOutcome::NotOwned => continue,
            AttemptOutcome::TransportError(e) => {
                if only_server.is_some() {
                    return Err(e);
                }
                continue;
            }
        }
    }

    emit_log(
        app,
        "error",
        "MCP",
        &format!("找不到工具 '{}' (在所有启用的插件中)", tool_name),
    );
    Err(format!("在启用的插件中找不到名为 '{}' 的工具", tool_name))
}

#[cfg(test)]
pub(crate) mod tests;
