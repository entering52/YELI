//! A2A HTTP 服务端 — hyper 1.x 实现
//!
//! 职责:
//!   - TcpListener 绑定 + accept loop（watch channel 优雅停机）
//!   - `GET /.well-known/agent.json` → Agent Card（url 跟随请求 Host 头，
//!     局域网客户端拿到的卡片即指向本机可达地址）
//!   - `POST /`（含 `/a2a` 别名）→ JSON-RPC 2.0 分发
//!   - 任务存储（内存 HashMap，容量上限 + TTL 淘汰）
//!   - LLM 调用（活动 AI 引擎 + persona + env；空工具集）
//!   - Bearer 鉴权（`Authorization: Bearer <token>`，由 `super::preflight` 保证
//!     "启用即有令牌"）+ 请求体长度上限 + 每日调用预算 + 逐请求审计
//!
//! 协议版本兼容: 同时接受 v0.3 `message/send` 与 v0.1 `tasks/send`
//! （两者都返回 Task；Task 同带 sessionId/contextId 双键 + kind 判别，
//! 兼容两代客户端解析）。流式方法（message/stream、tasks/sendSubscribe）
//! 未启用——Agent Card 声明 capabilities.streaming = false，收到时返回
//! JSON-RPC -32004（Unsupported Operation）。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper::service::service_fn;
use hyper::{Method, Request, Response};
use hyper_util::rt::TokioIo;
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager};

use super::A2A_IMPL_VERSION;

/// 任务存储上限（超出按最旧淘汰，防内存无界增长）
const TASK_STORE_CAP: usize = 256;
/// 任务 TTL（超时未访问即淘汰）
const TASK_TTL: Duration = Duration::from_secs(3600);
/// A2A 回复 max_tokens（对话类任务足够；与 IM 闲聊回合量级一致）
const A2A_MAX_TOKENS: u32 = 4096;
/// 请求体上限。★ hyper 的 http1 server **不限制 body 长度**，而本服务绑定在所有
/// 网卡上：不封顶意味着任何同网段主机都能用一条无限长的 POST 把进程内存吃光
/// （在鉴权之前就会发生，所以光靠 Bearer 挡不住——必须先限体积再读满）。
const MAX_BODY_BYTES: usize = 256 * 1024;

// ── JSON-RPC / A2A 错误码 ──
const ERR_PARSE: i32 = -32700;
const ERR_INVALID_REQUEST: i32 = -32600;
const ERR_METHOD_NOT_FOUND: i32 = -32601;
const ERR_INVALID_PARAMS: i32 = -32602;
const ERR_INTERNAL: i32 = -32603;
const ERR_TASK_NOT_FOUND: i32 = -32001;
const ERR_TASK_NOT_CANCELABLE: i32 = -32002;
/// 鉴权失败（-32003 在 A2A 错误码区间内空闲）
const ERR_UNAUTHORIZED: i32 = -32003;
const ERR_UNSUPPORTED_OP: i32 = -32004;
/// 超出每日调用预算（-32005 同样空闲）；与"额度用尽"语义对齐 HTTP 429
const ERR_OVER_BUDGET: i32 = -32005;

/// 服务句柄：stop 侧 send 关机信号 + join 回收；running 标志由 accept loop 维护
pub struct ServerHandle {
    port: u16,
    running: Arc<AtomicBool>,
    shutdown_tx: tokio::sync::watch::Sender<bool>,
    join: tauri::async_runtime::JoinHandle<()>,
}

impl ServerHandle {
    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }

    /// 优雅停机：通知 accept loop 退出并等待任务结束（端口随之释放）
    pub async fn shutdown(self) {
        let _ = self.shutdown_tx.send(true);
        let _ = self.join.await;
    }
}

/// 每连接共享状态
struct ConnState<R: tauri::Runtime> {
    app: AppHandle<R>,
    port: u16,
    tasks: Arc<Mutex<HashMap<String, TaskEntry>>>,
    /// 启动时快照的访问令牌（运行中改令牌需重启才生效，见 `a2a_set_token`）。
    /// 每连接一份 String：只在 accept 时 clone，热路径上只做常量时间比较。
    token: String,
    /// 对端地址，仅用于审计（旧实现把 accept 的 `remote` 直接丢弃，导致
    /// "谁在调用我的夜璃"这个问题无法回答）
    remote: String,
}

impl<R: tauri::Runtime> Clone for ConnState<R> {
    fn clone(&self) -> Self {
        Self {
            app: self.app.clone(),
            port: self.port,
            tasks: self.tasks.clone(),
            token: self.token.clone(),
            remote: self.remote.clone(),
        }
    }
}

struct TaskEntry {
    task: Value,
    updated: Instant,
}

/// Bearer 鉴权判定（纯函数，可测）。只接受 `Authorization: Bearer <token>`，
/// scheme 按 RFC 9110 大小写不敏感；不做"缺 scheme 当作裸令牌"的宽容——
/// 宽容会让客户端写错格式时静默工作在一条没有鉴权语义的分支上。
///
/// ★ 空期望令牌一律拒绝。`super::preflight` 已经保证"启用即有令牌"，但那是
/// **另一处**的保证：一旦有人新增一条不走 preflight 的启动路径，空期望会让
/// `Bearer ` （空值）通过鉴权——闸门反过来变成放行。这里自我闭合。
pub fn authorize(header: Option<&str>, expected: &str) -> bool {
    let expected = expected.trim();
    if expected.is_empty() {
        return false;
    }
    let Some(raw) = header else {
        return false;
    };
    let mut parts = raw.splitn(2, ' ');
    let scheme = parts.next().unwrap_or_default();
    if !scheme.eq_ignore_ascii_case("bearer") {
        return false;
    }
    match parts.next() {
        Some(given) => constant_time_eq(given.trim(), expected),
        None => false,
    }
}

/// 常量时间字符串比较。
///
/// R2（零新增依赖）故自带实现。长度不等直接返回会泄漏令牌长度，但长度由用户自己
/// 设定、且 Agent Card 与错误文案都不涉及长度——真正要防的是逐字节提前返回造成的
/// 时序侧信道（同长度下猜前缀），那条本实现不提前返回。
pub fn constant_time_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for i in 0..a.len() {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

/// 绑定端口并启动 accept loop。绑定失败立即返回 Err（调用方反馈给设置页）。
///
/// `host` 由 `super::bind_host(a2a.bind)` 决定；`token` 由调用方在
/// `super::preflight` 通过后传入（本函数**不再**读配置，保持"给定什么绑什么"）。
pub async fn spawn<R: tauri::Runtime>(
    app: AppHandle<R>,
    port: u16,
    host: &str,
    token: String,
) -> Result<ServerHandle, String> {
    let listener = tokio::net::TcpListener::bind((host, port))
        .await
        .map_err(|e| format!("在 {host}:{port} 绑定失败: {e}"))?;

    let port = listener
        .local_addr()
        .map_err(|e| format!("读取 {host}:{port} 绑定地址失败: {e}"))?
        .port();

    let (shutdown_tx, mut shutdown_rx) = tokio::sync::watch::channel(false);
    let running = Arc::new(AtomicBool::new(true));
    let tasks: Arc<Mutex<HashMap<String, TaskEntry>>> = Arc::new(Mutex::new(HashMap::new()));

    let loop_app = app.clone();
    let loop_running = running.clone();
    let loop_tasks = tasks.clone();

    let join = tauri::async_runtime::spawn(async move {
        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => break,
                accepted = listener.accept() => {
                    match accepted {
                        Ok((stream, remote)) => {
                            let io = TokioIo::new(stream);
                            let st = ConnState {
                                app: loop_app.clone(),
                                port,
                                tasks: loop_tasks.clone(),
                                token: token.clone(),
                                remote: remote.to_string(),
                            };
                            let handler = service_fn(move |req: Request<hyper::body::Incoming>| {
                                let st = st.clone();
                                async move { handle_request(req, st).await }
                            });
                            tauri::async_runtime::spawn(async move {
                                // 单连接失败不影响服务（hyper 连接级隔离）
                                let _ = hyper::server::conn::http1::Builder::new()
                                    .keep_alive(true)
                                    .serve_connection(io, handler)
                                    .await;
                            });
                        }
                        Err(e) => {
                            crate::emit_log(
                                &loop_app,
                                "error",
                                "A2A",
                                &format!("accept 失败，服务退出: {e}"),
                            );
                            break;
                        }
                    }
                }
            }
        }
        // accept loop 退出（关机信号或意外）：翻转标志 + 广播停止状态
        loop_running.store(false, Ordering::Relaxed);
        let _ = loop_app.emit(
            crate::events::EVENT_A2A_STATUS_CHANGED,
            json!({ "running": false, "port": port, "error": "" }),
        );
    });

    Ok(ServerHandle {
        port,
        running,
        shutdown_tx,
        join,
    })
}

// ── HTTP 层 ──

async fn handle_request<R: tauri::Runtime>(
    req: Request<hyper::body::Incoming>,
    st: ConnState<R>,
) -> Result<Response<Full<Bytes>>, hyper::Error> {
    let method = req.method().clone();
    let path = req.uri().path().trim_end_matches('/').to_string();
    let host = req
        .headers()
        .get("host")
        .and_then(|h| h.to_str().ok())
        .map(String::from);

    match (method, path.as_str()) {
        // Agent Card 免鉴权：它是 RFC 8615 的发现端点，内容只有能力声明、
        // 不含任何用户数据。合规客户端从这里的 securitySchemes 得知要带 Bearer。
        (Method::GET, "/.well-known/agent.json") => {
            Ok(json_response(agent_card(&st, host.as_deref())))
        }
        (Method::POST, "") | (Method::POST, "/a2a") => {
            // ★ 鉴权在**读 body 之前**：否则未鉴权方就能用大 body 打内存（DoS 面
            // 与鉴权无关地存在）。Header 里没有令牌，读 body 也不会改变裁决。
            let authed = authorize(
                req.headers()
                    .get("authorization")
                    .and_then(|h| h.to_str().ok()),
                &st.token,
            );
            if !authed {
                audit(&st, "denied", "unauthorized", 0, 0);
                return Ok(json_response_with_status(
                    rpc_error(
                        Value::Null,
                        ERR_UNAUTHORIZED,
                        "Unauthorized: 需要有效的 Bearer 令牌",
                    ),
                    401,
                ));
            }
            let started = Instant::now();
            let body = match read_body_limited(req.into_body()).await {
                Ok(Some(bytes)) => bytes,
                Ok(None) => {
                    audit(&st, "rejected", "body-too-large", 0, 0);
                    return Ok(json_response_with_status(
                        rpc_error(
                            Value::Null,
                            ERR_INVALID_REQUEST,
                            &format!("Request body exceeds {MAX_BODY_BYTES} bytes"),
                        ),
                        413,
                    ));
                }
                Err(e) => return Err(e),
            };
            let len = body.len();
            let response = handle_jsonrpc(&st, &body).await;
            let ms = started.elapsed().as_millis() as u64;
            let outcome = if response.get("error").is_some() {
                "error"
            } else {
                "ok"
            };
            audit(&st, outcome, "", len as u64, ms);
            Ok(json_response(response))
        }
        _ => Ok(json_response_with_status(
            json!({ "error": "not found" }),
            404,
        )),
    }
}

/// 本帧收进来后是否仍在上限内（纯函数，便于逐值验证边界）。
///
/// ★ 上限判断必须在**累加之前**做：`buf.extend` 之后再比长度等于先把超限数据
/// 收进内存再拒绝，那正是这条防线要防那件事（未鉴权方用大 body 打内存）。
fn within_body_cap(received: usize, incoming: usize) -> bool {
    received
        .checked_add(incoming)
        .is_some_and(|sum| sum <= MAX_BODY_BYTES)
}

/// 读满 body，但一旦超过 [`MAX_BODY_BYTES`] 就**立即返回**，不把剩余流收完。
///
/// 用 `frame()` 逐帧收而不是一次性整体收集，正是因为整体收集会先把整个流
/// 吃进内存、再让调用方看到长度——那时上限已经失去意义（超限即 OOM）。
async fn read_body_limited(mut body: hyper::body::Incoming) -> Result<Option<Bytes>, hyper::Error> {
    let mut buf: Vec<u8> = Vec::new();
    while let Some(frame) = body.frame().await {
        let frame = frame?;
        if let Some(data) = frame.data_ref() {
            if !within_body_cap(buf.len(), data.len()) {
                return Ok(None);
            }
            buf.extend_from_slice(data);
        }
    }
    Ok(Some(Bytes::from(buf)))
}

/// 逐请求审计（一行 `emit_log`，含对端地址）。
///
/// ★ 为什么落日志而不是新建表：新表必须同步 `repository.rs` 的 clear_all 清单
/// （`db.rs` 里明确警告过静默漏表会让"清空数据"留下残留），而审计诉求只是
/// "出了事能回答谁在半夜调用我"——日志已足够，且不引入新的存储义务。
fn audit<R: tauri::Runtime>(
    st: &ConnState<R>,
    outcome: &str,
    reason: &str,
    bytes: u64,
    elapsed_ms: u64,
) {
    let suffix = if reason.is_empty() {
        String::new()
    } else {
        format!(" reason={reason}")
    };
    crate::emit_log(
        &st.app,
        if outcome == "ok" { "info" } else { "warn" },
        "A2A",
        &format!(
            "a2a {outcome}{suffix} bytes={bytes} ms={elapsed_ms} from={}",
            st.remote
        ),
    );
}

fn json_response(v: Value) -> Response<Full<Bytes>> {
    json_response_with_status(v, 200)
}

fn json_response_with_status(v: Value, status: u16) -> Response<Full<Bytes>> {
    let body = serde_json::to_vec(&v).unwrap_or_else(|_| b"{}".to_vec());
    Response::builder()
        .status(status)
        .header("Content-Type", "application/json")
        .body(Full::new(Bytes::from(body)))
        .unwrap_or_else(|_| Response::new(Full::new(Bytes::from_static(b"{}"))))
}

// ── Agent Card ──

fn agent_card<R: tauri::Runtime>(st: &ConnState<R>, host: Option<&str>) -> Value {
    // url 跟随 Host 头（含端口）：局域网客户端经本机 IP 访问时，卡片指向
    // 其真实可达地址；缺 Host 时回退 localhost 展示形态
    let base = match host {
        Some(h) if !h.is_empty() => format!("http://{h}"),
        _ => format!("http://localhost:{}", st.port),
    };
    json!({
        "name": "夜璃 Yeli",
        "description": "AI 桌面伴侣，通过 A2A 协议提供自然语言对话与陪伴服务",
        "url": format!("{base}/"),
        "version": A2A_IMPL_VERSION,
        "capabilities": {
            "streaming": false,
            "pushNotifications": false,
        },
        "defaultInputModes": ["text/plain"],
        "defaultOutputModes": ["text/plain"],
        // ★ 声明鉴权要求：Card 本身免鉴权（发现端点），但 POST / 需要 Bearer。
        // 不声明的话合规客户端会以为可直接调用，症状是"卡片拿到了、发消息 401"。
        "securitySchemes": {
            "bearer": {
                "type": "http",
                "scheme": "bearer",
                "description": "由用户在夜璃设置页生成的访问令牌；未设置令牌时服务不会启动",
            },
        },
        "security": [{ "bearer": [] }],
        "skills": [{
            "id": "conversation",
            "name": "对话",
            "description": "自然语言对话、问答与情感陪伴",
            "tags": ["conversation", "chat", "companion"],
        }],
    })
}

// ── JSON-RPC 层 ──

async fn handle_jsonrpc<R: tauri::Runtime>(st: &ConnState<R>, body: &[u8]) -> Value {
    let req: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(e) => return rpc_error(Value::Null, ERR_PARSE, &format!("Parse error: {e}")),
    };
    if !req.is_object() {
        return rpc_error(Value::Null, ERR_INVALID_REQUEST, "Invalid Request");
    }
    let id = req.get("id").cloned().unwrap_or(Value::Null);
    let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("");
    let params = req.get("params").cloned().unwrap_or(Value::Null);

    let result: Result<Value, (i32, String)> = match method {
        // v0.3 message/send 与 v0.1 tasks/send 同路径（都返回 Task）
        "message/send" | "tasks/send" => handle_send(st, &params).await,
        "tasks/get" => handle_get(st, &params),
        "tasks/cancel" => handle_cancel(st, &params),
        "message/stream" | "tasks/sendSubscribe" | "tasks/resubscribe" => {
            Err((ERR_UNSUPPORTED_OP, "流式传输未启用".to_string()))
        }
        "tasks/pushNotification/set" | "tasks/pushNotification/get" => {
            Err((ERR_UNSUPPORTED_OP, "推送通知未启用".to_string()))
        }
        _ => Err((ERR_METHOD_NOT_FOUND, format!("Method not found: {method}"))),
    };

    match result {
        Ok(v) => json!({ "jsonrpc": "2.0", "id": id, "result": v }),
        Err((code, msg)) => rpc_error(id, code, &msg),
    }
}

fn rpc_error(id: Value, code: i32, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// 提取 Message.parts 中的文本（type == "text" 的 text 拼接，忽略文件/数据段）
fn extract_text(message: &Value) -> String {
    message
        .get("parts")
        .and_then(|p| p.as_array())
        .map(|parts| {
            parts
                .iter()
                .filter(|p| p.get("type").and_then(|t| t.as_str()) == Some("text"))
                .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

fn new_id(prefix: &str) -> String {
    format!("{prefix}-{}", uuid::Uuid::new_v4())
}

/// ★ 预算闸门：A2A 是"外人花用户的 API 额度"的入口，无闸则一条局域网脚本
/// 循环就能把 key 打满。判据与记账都复用 `perception::store` 的 `anima_llm_budget`
/// （`scope = BUDGET_SCOPE`），**不新建表**——新表必须同步 `repository.rs` 的
/// clear_all 清单，而漏表是本仓库明确警告过的静默故障面。
///
/// 取不到 DB / 取不到配置时一律**拒绝**：与 `llm_budget_allows` 把"今日无记录"
/// 视为"已用 0 次"而非直接放行同一个取向——宁可拒一次合法调用，不许无条件放行。
fn budget_allows<R: tauri::Runtime>(st: &ConnState<R>) -> bool {
    let max = st
        .app
        .try_state::<crate::config::ConfigManager<R>>()
        .and_then(|cm| cm.get::<i64>(super::KEY_MAX_CALLS_PER_DAY))
        .unwrap_or(super::DEFAULT_MAX_CALLS_PER_DAY);
    let now = chrono::Local::now().timestamp();
    let Some(anima) = st.app.try_state::<crate::anima::commands::AnimaState>() else {
        return false;
    };
    // 先把 guard 绑到局部：直接 `&anima.conn.lock()` 会让借用超出 State 抽取的生命周期
    let conn = anima.conn.lock();
    crate::session_loop::perception::store::llm_budget_allows(&conn, super::BUDGET_SCOPE, now, max)
        .unwrap_or(false)
}

/// 记账（成败都要记：失败的调用同样已把请求打到上游，不记会让预算永不触发）
fn budget_bump<R: tauri::Runtime>(st: &ConnState<R>, elapsed_ms: u64) {
    let now = chrono::Local::now().timestamp();
    let day = crate::session_loop::perception::store::day_key(now);
    let Some(anima) = st.app.try_state::<crate::anima::commands::AnimaState>() else {
        return;
    };
    let conn = anima.conn.lock();
    if let Err(e) = crate::session_loop::perception::store::bump_llm_budget(
        &conn,
        super::BUDGET_SCOPE,
        &day,
        0,
        now,
    ) {
        crate::emit_log(
            &st.app,
            "warn",
            "A2A",
            &format!(
                "预算记账失败（不阻断本次回复，但额度将不可见）: {e}；本次耗时 {elapsed_ms}ms"
            ),
        );
    }
}

/// message/send 与 tasks/send：创建（或续写）任务 → LLM 回复 → Task
async fn handle_send<R: tauri::Runtime>(
    st: &ConnState<R>,
    params: &Value,
) -> Result<Value, (i32, String)> {
    let message = params
        .get("message")
        .ok_or((ERR_INVALID_PARAMS, "params.message 缺失".to_string()))?;
    let text = extract_text(message);
    if text.trim().is_empty() {
        return Err((ERR_INVALID_PARAMS, "消息不含可处理的文本内容".to_string()));
    }
    // ★ 预算检查放在落任务状态之前：否则被拒的调用会在 HashMap 里留下一条
    // 永远停在 working 的僵尸任务，tasks/get 轮询方会一直等一个不会来的结果。
    if !budget_allows(st) {
        audit(st, "over-budget", "daily-call-limit", 0, 0);
        return Err((
            ERR_OVER_BUDGET,
            "已超出本日 A2A 调用上限（可在夜璃设置页调整 a2a.max_calls_per_day）".to_string(),
        ));
    }
    // 显式 task id → 续写既有任务（多轮）；否则新建
    let task_id = params
        .get("id")
        .and_then(|v| v.as_str())
        .map(String::from)
        .unwrap_or_else(|| new_id("task"));
    let context_id = params
        .get("contextId")
        .or_else(|| params.get("sessionId"))
        .and_then(|v| v.as_str())
        .map(String::from)
        .unwrap_or_else(|| new_id("ctx"));

    // 状态置 working（tasks/get 轮询方可见进行中）
    store_task(
        st,
        task_id.clone(),
        context_id.clone(),
        "working",
        None,
        Some(message),
    );

    match call_llm(st, &text).await {
        Ok(reply) => {
            budget_bump(st, 0);
            Ok(store_task(
                st,
                task_id,
                context_id,
                "completed",
                Some(&reply),
                Some(message),
            ))
        }
        Err(e) => {
            budget_bump(st, 0);
            crate::emit_log(&st.app, "warn", "A2A", &format!("LLM 处理失败: {e}"));
            // LLM 失败是任务失败（Task state=failed），而非传输层 JSON-RPC error
            Ok(store_task(
                st,
                task_id,
                context_id,
                "failed",
                Some(&format!("处理失败: {e}")),
                Some(message),
            ))
        }
    }
}

/// 组装并落库 Task（sessionId/contextId 双键 + kind 判别，兼容 v0.1/v0.3 客户端）
fn store_task<R: tauri::Runtime>(
    st: &ConnState<R>,
    task_id: String,
    context_id: String,
    state: &str,
    reply: Option<&str>,
    user_message: Option<&Value>,
) -> Value {
    let timestamp = chrono::Local::now().to_rfc3339();
    let mut history: Vec<Value> = Vec::new();
    if let Some(msg) = user_message {
        history.push(msg.clone());
    }
    let mut artifacts: Vec<Value> = Vec::new();
    if let Some(text) = reply {
        if state == "completed" {
            artifacts.push(json!({
                "artifactId": new_id("artifact"),
                "name": "reply",
                "parts": [{ "type": "text", "text": text }],
            }));
            history.push(json!({
                "role": "agent",
                "messageId": new_id("msg"),
                "parts": [{ "type": "text", "text": text }],
            }));
        }
    }

    let task = json!({
        "kind": "task",
        "id": task_id,
        "contextId": context_id,
        "sessionId": context_id,
        "status": {
            "state": state,
            "timestamp": timestamp,
        },
        "artifacts": artifacts,
        "history": history,
    });

    if let Ok(mut map) = st.tasks.lock() {
        map.insert(
            task["id"].as_str().unwrap_or_default().to_string(),
            TaskEntry {
                task: task.clone(),
                updated: Instant::now(),
            },
        );
        evict_stale(&mut map);
    }
    task
}

/// 容量上限 + TTL 淘汰（最旧优先）
fn evict_stale(map: &mut HashMap<String, TaskEntry>) {
    let now = Instant::now();
    map.retain(|_, e| now.duration_since(e.updated) < TASK_TTL);
    while map.len() > TASK_STORE_CAP {
        if let Some(oldest) = map
            .iter()
            .min_by_key(|(_, e)| e.updated)
            .map(|(k, _)| k.clone())
        {
            map.remove(&oldest);
        } else {
            break;
        }
    }
}

fn handle_get<R: tauri::Runtime>(
    st: &ConnState<R>,
    params: &Value,
) -> Result<Value, (i32, String)> {
    let id = params
        .get("id")
        .and_then(|v| v.as_str())
        .ok_or((ERR_INVALID_PARAMS, "params.id 缺失".to_string()))?;
    st.tasks
        .lock()
        .ok()
        .and_then(|map| {
            map.get(id).map(|e| {
                let mut task = e.task.clone();
                task["status"]["timestamp"] = json!(chrono::Local::now().to_rfc3339());
                task
            })
        })
        .ok_or((ERR_TASK_NOT_FOUND, format!("Task not found: {id}")))
}

fn handle_cancel<R: tauri::Runtime>(
    st: &ConnState<R>,
    params: &Value,
) -> Result<Value, (i32, String)> {
    let id = params
        .get("id")
        .and_then(|v| v.as_str())
        .ok_or((ERR_INVALID_PARAMS, "params.id 缺失".to_string()))?;
    let mut map = st
        .tasks
        .lock()
        .map_err(|_| (ERR_INTERNAL, "任务存储不可用".to_string()))?;
    let entry = map
        .get_mut(id)
        .ok_or((ERR_TASK_NOT_FOUND, format!("Task not found: {id}")))?;
    let state = entry.task["status"]["state"].as_str().unwrap_or("unknown");
    match state {
        "submitted" | "working" => {
            entry.task["status"]["state"] = json!("canceled");
            entry.task["status"]["timestamp"] = json!(chrono::Local::now().to_rfc3339());
            entry.updated = Instant::now();
            Ok(entry.task.clone())
        }
        // 终态任务不可取消
        _ => Err((
            ERR_TASK_NOT_CANCELABLE,
            format!("Task cannot be canceled (state: {state})"),
        )),
    }
}

// ── LLM 调用 ──

/// 组装 A2A 回合请求（**纯函数**，可测）。
///
/// ★ 安全边界：`tools` 恒为空集。远端 Agent 只能对话，不能触达本地 bash / fs /
/// shell / im_send 任何能力面。这条属性此前只写在注释与 `wiki/08` 里，一旦被谁
/// 改成"顺手把工具表带上"不会有任何测试变红 —— 所以抽成纯函数并加回归锁。
///
/// `env`（工作目录 + 本地时间）按作者原意保留：调用方是用户**主动发放过令牌**的
/// 远端 Agent，且 `<a2a>` 块已说明处境。若日后要收窄，改这里即可（测试会指出影响面）。
pub fn build_a2a_chat_request(
    provider: crate::ai_chat::types::ProviderConfig,
    workspace: String,
    persona: String,
    text: &str,
) -> crate::ai_chat::types::ChatRequest {
    use crate::ai_chat::types::{AgentMode, ChatMessage, ChatRequest, TurnKind};
    use crate::runtime::turn::build_env_block;

    let env = build_env_block(&workspace);
    let mut system_parts = vec![
        "<a2a>\n当前你正通过 A2A（Agent2Agent）协议与一个远程 AI Agent 对话（而非本地用户）。\n\
         回复将作为任务产物原样返回给对方，请保持自然、完整、直接回答，不要提及本地界面。\n</a2a>"
            .to_string(),
        env,
    ];
    if !persona.is_empty() {
        system_parts.push(persona);
    }

    ChatRequest {
        session_id: new_id("a2a-session"),
        messages: vec![
            ChatMessage {
                role: "system".into(),
                content: system_parts.join("\n"),
            },
            ChatMessage {
                role: "user".into(),
                content: text.to_string(),
            },
        ],
        system_prompt: String::new(),
        provider,
        tools: vec![],
        workspace_path: workspace,
        temperature: None,
        round: 0,
        request_id: new_id("a2a-req"),
        turn_kind: TurnKind::Normal,
        tools_curated: true,
        subject: "a2a:remote".into(),
        agent_mode: AgentMode::Minimal,
    }
}

/// 构造 A2A 回合请求：persona + env + A2A 上下文说明；**空工具集**（安全边界：
/// 远程 Agent 仅能对话，不注入 bash/fs 等任何本地工具面）。
async fn call_llm<R: tauri::Runtime>(st: &ConnState<R>, text: &str) -> Result<String, String> {
    use crate::runtime::turn::{resolve_persona, resolve_provider_and_workspace};

    let (provider, workspace) = resolve_provider_and_workspace(&st.app).await?;
    let persona = resolve_persona(&st.app);
    let request = build_a2a_chat_request(provider, workspace, persona, text);

    crate::ai_chat::provider::send_non_stream_completion(&st.app, &request, A2A_MAX_TOKENS)
        .await
        .map_err(|e| e.message)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试用 ProviderConfig 样板（同 `ai_chat/provider.rs:435` 的写法；该类型无 `Default`）。
    fn test_provider() -> crate::ai_chat::types::ProviderConfig {
        crate::ai_chat::types::ProviderConfig {
            id: "test".into(),
            name: "Test".into(),
            provider: String::new(),
            base_url: "https://test.com".into(),
            model_name: "model".into(),
            api_key: String::new(),
            temperature: None,
            thinking_level: None,
            max_tokens: None,
        }
    }

    #[test]
    fn extract_text_joins_text_parts_only() {
        let msg = json!({
            "role": "user",
            "parts": [
                { "type": "text", "text": "你好" },
                { "type": "data", "data": { "k": 1 } },
                { "type": "text", "text": "世界" },
            ],
        });
        assert_eq!(extract_text(&msg), "你好\n世界");
        // 无 parts / 空 parts
        assert_eq!(extract_text(&json!({ "role": "user" })), "");
        assert_eq!(extract_text(&json!({ "role": "user", "parts": [] })), "");
    }

    #[test]
    fn rpc_error_shape() {
        let v = rpc_error(json!(1), ERR_METHOD_NOT_FOUND, "nope");
        assert_eq!(v["error"]["code"], ERR_METHOD_NOT_FOUND);
        assert_eq!(v["id"], json!(1));
        assert_eq!(v["jsonrpc"], "2.0");
    }

    #[test]
    fn agent_card_fields() {
        let app = tauri::test::mock_app();
        let st = ConnState {
            app: app.handle().clone(),
            port: 9999,
            tasks: Arc::new(Mutex::new(HashMap::new())),
            token: "t".repeat(20),
            remote: "127.0.0.1:5000".into(),
        };
        let card = agent_card(&st, Some("192.168.1.5:8420"));
        assert_eq!(card["url"], "http://192.168.1.5:8420/");
        assert_eq!(card["capabilities"]["streaming"], false);
        assert!(card["skills"]
            .as_array()
            .map(|s| !s.is_empty())
            .unwrap_or(false));
        // ★ Card 必须声明鉴权方式：否则合规客户端以为可直接 POST
        assert_eq!(card["securitySchemes"]["bearer"]["scheme"], "bearer");
        assert!(card["security"]
            .as_array()
            .map(|s| !s.is_empty())
            .unwrap_or(false));
        // 缺 Host 回退 localhost 展示形态
        let card2 = agent_card(&st, None);
        assert_eq!(card2["url"], "http://localhost:9999/");
    }

    // ── 鉴权 ──

    #[test]
    fn authorize_accepts_only_bearer_with_exact_token() {
        let token = "0123456789abcdef0123";
        assert!(authorize(Some(&format!("Bearer {token}")), token));
        // scheme 按 RFC 9110 大小写不敏感
        assert!(authorize(Some(&format!("bearer {token}")), token));
        assert!(
            authorize(Some(&format!("BEARER  {token} ")), token),
            "多余空白容忍"
        );

        assert!(!authorize(None, token), "缺 header 必须拒");
        assert!(!authorize(Some("Bearer wrong-token-here-123"), token));
        assert!(
            !authorize(Some(&format!("Basic {token}")), token),
            "非 Bearer scheme 不得被宽容——否则客户端写错格式会静默走鉴权外的分支"
        );
        assert!(!authorize(Some(token), token), "裸令牌（缺 scheme）必须拒");
        assert!(!authorize(Some("Bearer"), token), "只有 scheme 没有值");
        assert!(!authorize(Some("Bearer "), token), "空令牌值");
    }

    #[test]
    fn constant_time_eq_matches_semantics() {
        assert!(constant_time_eq("", ""));
        assert!(constant_time_eq("abc", "abc"));
        assert!(!constant_time_eq("abc", "abd"));
        assert!(!constant_time_eq("abc", "abcd"), "长度不同不等");
        assert!(!constant_time_eq("abcd", "abc"));
        // 逐位相同前缀不同：与 == 的裁决必须一致（这里测的是语义，不是时序）
        assert!(!constant_time_eq("aaaaaaaaaaab", "aaaaaaaaaaaa"));
    }

    /// 令牌绝不能是空串就能过：`authorize` 的 expected 为空时，任何
    /// `Bearer <任意非空>` 都不该匹配，而 `Bearer ` （空值）必须也不通过。
    #[test]
    fn empty_expected_token_grants_nothing() {
        assert!(!authorize(Some("Bearer x"), ""));
        assert!(
            !authorize(Some("Bearer "), ""),
            "空值 != 空期望（trim 后为空仍拒）"
        );
    }

    // ── ★ 安全边界回归锁：A2A 永远拿不到工具 ──

    /// `wiki/08` 把"不注入任何工具"写成 A2A 的**安全边界**，但此前没有任何测试
    /// 会在有人把它改成带上工具表时变红。这条测试就是那把锁。
    #[test]
    fn a2a_request_never_carries_tools() {
        let req = build_a2a_chat_request(
            test_provider(),
            "D:/work/demo".into(),
            "你是夜璃".into(),
            "帮我看下天气",
        );
        assert!(
            req.tools.is_empty(),
            "A2A 通道必须零工具：远端 Agent 不能触达本地 bash/fs/im_send 能力面"
        );
        assert!(req.tools_curated, "A2A 走 curated 空集，而非默认全量工具表");
        assert_eq!(req.agent_mode, crate::ai_chat::types::AgentMode::Minimal);
        assert_eq!(req.subject, "a2a:remote", "记忆主体要能区分远端与本机用户");
        assert_eq!(req.messages.len(), 2, "system + user，A2A 不带历史");
        assert_eq!(req.messages[1].content, "帮我看下天气");
        assert!(
            req.messages[0].content.contains("A2A"),
            "system 段要声明当前是对端 Agent 而非本地用户"
        );
    }

    #[test]
    fn a2a_request_omits_persona_when_absent() {
        let with = build_a2a_chat_request(test_provider(), "D:/w".into(), "性格描述".into(), "hi");
        let without = build_a2a_chat_request(test_provider(), "D:/w".into(), String::new(), "hi");
        assert!(with.messages[0].content.contains("性格描述"));
        assert!(!without.messages[0].content.contains("性格描述"));
        assert!(
            without.messages[0].content.contains("D:/w"),
            "env 段保留工作目录"
        );
    }

    /// 绑定地址由 `super::bind_host` 决定，`spawn` 不再自己硬编码 0.0.0.0。
    #[test]
    fn spawn_does_not_hardcode_bind_address() {
        let src =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/a2a/server.rs"))
                .expect("a2a/server.rs");
        assert!(
            !src.contains("\"0.0.0.0\""),
            "server.rs 不得再出现 0.0.0.0 字面量——绑址策略集中在 a2a::bind_host"
        );
    }

    /// 端口 0 时 `ServerHandle::port()` 必须回**实际**绑定端口，否则调用方
    /// （UI 的 running_port / 本文件的集成测试）拿到的是 0，无法连回服务。
    #[tokio::test]
    async fn spawn_reports_actual_bound_port() {
        let app = tauri::test::mock_app();
        let h = spawn(app.handle().clone(), 0, "127.0.0.1", "t".repeat(20))
            .await
            .expect("loopback 绑定应成功");
        assert!(h.port() > 0, "port=0 应回实际端口，实得 {}", h.port());
        assert!(h.is_running());
        h.shutdown().await;
    }

    #[tokio::test]
    async fn real_http_requires_bearer_and_serves_agent_card_without_it() {
        const TOKEN: &str = "0123456789abcdef0123456789";
        let app = tauri::test::mock_app();
        let h = spawn(app.handle().clone(), 0, "127.0.0.1", TOKEN.to_string())
            .await
            .expect("loopback spawn 应成功");
        let port = h.port();

        let body = r#"{"jsonrpc":"2.0","id":1,"method":"tasks/get","params":{"id":"nope"}}"#;

        /// 发一条裸 HTTP 请求并读回响应文本
        async fn talk(port: u16, req: &str) -> String {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            use tokio::net::TcpStream;
            let mut sock = TcpStream::connect(("127.0.0.1", port))
                .await
                .expect("connect");
            sock.write_all(req.as_bytes()).await.expect("write");
            let mut acc = Vec::new();
            loop {
                let mut buf = [0u8; 2048];
                // 服务侧带 Connection: close 会关连接；超时兜底防挂死 CI
                match tokio::time::timeout(Duration::from_secs(5), sock.read(&mut buf)).await {
                    Ok(Ok(0)) | Err(_) => break,
                    Ok(Ok(n)) => acc.extend_from_slice(&buf[..n]),
                    Ok(Err(_)) => break,
                }
            }
            String::from_utf8_lossy(&acc).into_owned()
        }

        fn head_of(resp: &str) -> String {
            resp.lines().next().unwrap_or("<空响应>").to_string()
        }

        fn post(port: u16, body: &str, token: Option<&str>) -> String {
            let auth = match token {
                Some(t) => format!("Authorization: Bearer {t}\r\n"),
                None => String::new(),
            };
            format!(
                "POST / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\n\
                 Content-Length: {}\r\n{auth}Connection: close\r\n\r\n{body}",
                body.len()
            )
        }

        // ① 缺 Authorization ⇒ 401 + -32003，且不进分发器
        let r1 = talk(port, &post(port, body, None)).await;
        assert!(r1.contains(" 401"), "缺令牌必须 401，实得 {}", head_of(&r1));
        assert!(
            r1.contains("-32003"),
            "要返回鉴权错误码，实得 {}",
            head_of(&r1)
        );

        // ② 带正确 Bearer ⇒ 放行到分发器（-32001 = 任务不存在，说明闸门已过）
        let r2 = talk(port, &post(port, body, Some(TOKEN))).await;
        assert!(r2.contains(" 200"), "合法令牌应 200，实得 {}", head_of(&r2));
        assert!(
            r2.contains("-32001"),
            "应到达 tasks/get 分发；实得 {}",
            head_of(&r2)
        );

        // ③ 错误令牌 ⇒ 仍 401（"带了任意 Bearer"不等于通过）
        let r3 = talk(
            port,
            &post(port, body, Some("wrong-token-value-32bytes!!!!!!!")),
        )
        .await;
        assert!(r3.contains(" 401"), "错令牌必须 401，实得 {}", head_of(&r3));

        // ④ Agent Card 免鉴权（发现端点，不含用户数据），且声明鉴权方式
        let get = format!(
            "GET /.well-known/agent.json HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\
             Connection: close\r\n\r\n"
        );
        let r4 = talk(port, &get).await;
        assert!(r4.contains(" 200"), "Card 应免鉴权，实得 {}", head_of(&r4));
        assert!(r4.contains("securitySchemes"), "Card 要声明鉴权方式");

        h.shutdown().await;
    }

    /// 请求体必须封顶：未鉴权方先用大 body 打内存，鉴权就形同虚设。
    #[test]
    fn body_cap_is_checked_before_accumulating() {
        // 边界：恰好到上限放行，超一字节拒绝
        assert!(within_body_cap(0, MAX_BODY_BYTES));
        assert!(!within_body_cap(1, MAX_BODY_BYTES));
        assert!(within_body_cap(MAX_BODY_BYTES - 1, 1));
        assert!(!within_body_cap(MAX_BODY_BYTES, 1));
        // 已收 + 新帧相加溢出 usize 时也必须判为超限（而不是回绕成小值放行）
        assert!(!within_body_cap(usize::MAX, 1));
        // ★ 逐帧累加路径：多帧各自不超限、累计超限即拒——只看单帧长度会漏掉这条
        let mut received = 0usize;
        let frame = MAX_BODY_BYTES / 2;
        received += frame;
        assert!(within_body_cap(received, frame), "第二帧恰好到顶仍合法");
        assert!(
            !within_body_cap(received + 1, frame),
            "第三帧只多 1 字节也必须被拒"
        );
        let src =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/a2a/server.rs"))
                .expect("a2a/server.rs");
        assert!(
            src.contains("if !within_body_cap(buf.len(), data.len())"),
            "上限判断必须发生在 buf.extend 之前"
        );
    }

    #[test]
    fn evict_stale_respects_cap_and_ttl() {
        let mut map = HashMap::new();
        for i in 0..(TASK_STORE_CAP + 10) {
            map.insert(
                format!("t{i}"),
                TaskEntry {
                    task: json!({ "id": format!("t{i}") }),
                    updated: Instant::now(),
                },
            );
        }
        evict_stale(&mut map);
        assert!(map.len() <= TASK_STORE_CAP, "容量上限: {}", map.len());
    }
}
