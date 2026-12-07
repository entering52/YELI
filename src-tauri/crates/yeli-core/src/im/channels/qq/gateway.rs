//! QQ 网关会话（移植自前端 `gateway.ts`，阶段四 Commit 2）。
//!
//! 协议要点（QQ 机器人 OpenAPI v2）：
//! `GET {api}/gateway/bot` 取 wss 地址 → 连接 → 收 `op 10 Hello`（含 `heartbeat_interval`）→
//! 无会话则 `op 2 Identify`、有会话则 `op 6 Resume` → `READY`/`RESUMED` 即 connected →
//! 按间隔发 `op 1 Heartbeat`（带最新 seq）。`op 7` 服务端要求重连；`op 9` 会话失效
//! （`d == true` 可 Resume，否则丢会话重新 Identify）。
//!
//! **安全门禁**：WebSocket 连接经 [`WsConnector`]，生产实现 [`ValidatedWsConnector`] 只调
//! `ws::connect_validated`（= `validate_ws_url` + TLS）——仅 `wss://`、禁 userinfo、禁 IP、
//! 仅 `api.sgroup.qq.com` / `sandbox.api.sgroup.qq.com` 及子域、443 端口。服务端返回的网关
//! 地址同样要过门禁，不会被信任。
//!
//! 重连：失败计数按最近一次断开原因分档封顶（会话失效 3 / 网络错误 10 / 其它 5），
//! 延迟 `min(1s·2^n, 30s)` 指数退避，每次重连前经 `token_refresher` 刷新 token；超限转 `error`。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::runtime::Handle;
use tokio::task::JoinHandle;
use tokio::time::{interval_at, sleep, Instant};
use tokio_tungstenite::tungstenite::Message;
use tokio_util::sync::CancellationToken;

use crate::im::router::BoxFuture;
use crate::im::ws::{connect_validated, WsStream};
use crate::im::ImChannelStatus;

const WS_SEND_TIMEOUT: Duration = Duration::from_secs(10);
const HTTP_TIMEOUT: Duration = Duration::from_secs(15);

/// 网关会话状态（比渠道状态多一个 `Resuming`，对外归一为 `Reconnecting`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GatewayStatus {
    Disconnected,
    Connecting,
    Connected,
    Resuming,
    Reconnecting,
    Error,
}

impl GatewayStatus {
    /// `resuming`（恢复既有会话）归入 `reconnecting`，与前端五态展示口径一致。
    pub fn to_channel(self) -> ImChannelStatus {
        match self {
            GatewayStatus::Disconnected => ImChannelStatus::Disconnected,
            GatewayStatus::Connecting => ImChannelStatus::Connecting,
            GatewayStatus::Connected => ImChannelStatus::Connected,
            GatewayStatus::Resuming | GatewayStatus::Reconnecting => ImChannelStatus::Reconnecting,
            GatewayStatus::Error => ImChannelStatus::Error,
        }
    }
}

/// 网关事件（`op` / `d` / `s` / `t`）。
#[derive(Debug, Clone, Deserialize)]
pub struct QqEvent {
    pub op: i64,
    #[serde(default)]
    pub d: Option<Value>,
    #[serde(default)]
    pub s: Option<u64>,
    #[serde(default)]
    pub t: Option<String>,
}

pub type EventHandler = Arc<dyn Fn(QqEvent) + Send + Sync>;
pub type GatewayStatusHandler = Arc<dyn Fn(GatewayStatus) + Send + Sync>;
/// 重连前刷新 token：返回新的 access token。
pub type TokenRefresher = Arc<dyn Fn() -> BoxFuture<Result<String, String>> + Send + Sync>;

/// WebSocket 连接器。生产实现强制经 `validate_ws_url`；测试可注入本地连接器。
#[async_trait]
pub trait WsConnector: Send + Sync {
    async fn connect(&self, url: &str) -> Result<WsStream, String>;
}

/// 生产连接器：URL 必经 `validate_ws_url`（见 `ws::connect_validated`）。
pub struct ValidatedWsConnector;

#[async_trait]
impl WsConnector for ValidatedWsConnector {
    async fn connect(&self, url: &str) -> Result<WsStream, String> {
        connect_validated(url).await.map_err(|e| format!("{e:?}"))
    }
}

/// 网关启动参数。
#[derive(Clone)]
pub struct GatewayParams {
    pub api_base: String,
    pub intents: u32,
    /// 当前 access token（适配器刷新后原地更新，网关每次 Identify/Resume/取网关地址时读取）
    pub access_token: Arc<Mutex<String>>,
    pub token_refresher: Option<TokenRefresher>,
    /// 重连退避基准（毫秒；生产 1000，上限 = 30 × 基准）
    pub reconnect_base_ms: u64,
}

/// 断开原因 → 重连封顶档位。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DisconnectReason {
    InvalidSession,
    NetworkError,
    Other,
}

impl DisconnectReason {
    fn cap(self) -> u32 {
        match self {
            DisconnectReason::InvalidSession => 3,
            DisconnectReason::NetworkError => 10,
            DisconnectReason::Other => 5,
        }
    }
}

/// 跨重连保留的会话态（Resume 用）与重试计数。
struct SessionState {
    session_id: Option<String>,
    seq: u64,
    reason: DisconnectReason,
    failures: u32,
    attempt: u32,
}

impl SessionState {
    fn new() -> Self {
        Self {
            session_id: None,
            seq: 0,
            reason: DisconnectReason::Other,
            failures: 0,
            attempt: 0,
        }
    }

    fn reset_retry(&mut self) {
        self.failures = 0;
        self.attempt = 0;
        self.reason = DisconnectReason::Other;
    }
}

enum SessionEnd {
    Stopped,
    ConnectFailed,
    Closed,
}

struct Inner {
    http: reqwest::Client,
    connector: Arc<dyn WsConnector>,
    status: Mutex<GatewayStatus>,
    status_handler: Mutex<Option<GatewayStatusHandler>>,
    event_handler: Mutex<Option<EventHandler>>,
    /// 本进程内网关会话的世代，防旧任务的状态写入覆盖新会话
    generation: AtomicU64,
}

impl Inner {
    fn set_status(&self, s: GatewayStatus) {
        *self.status.lock() = s;
        let handler = self.status_handler.lock().clone();
        if let Some(h) = handler {
            h(s);
        }
    }
}

pub struct QqGateway {
    inner: Arc<Inner>,
    rt: Handle,
    cancel: Mutex<Option<CancellationToken>>,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl QqGateway {
    pub fn new(http: reqwest::Client, connector: Arc<dyn WsConnector>, rt: Handle) -> Self {
        Self {
            inner: Arc::new(Inner {
                http,
                connector,
                status: Mutex::new(GatewayStatus::Disconnected),
                status_handler: Mutex::new(None),
                event_handler: Mutex::new(None),
                generation: AtomicU64::new(0),
            }),
            rt,
            cancel: Mutex::new(None),
            task: Mutex::new(None),
        }
    }

    pub fn status(&self) -> GatewayStatus {
        *self.inner.status.lock()
    }

    pub fn is_connected(&self) -> bool {
        self.status() == GatewayStatus::Connected
    }

    pub fn on_event(&self, handler: EventHandler) {
        *self.inner.event_handler.lock() = Some(handler);
    }

    pub fn on_status(&self, handler: GatewayStatusHandler) {
        *self.inner.status_handler.lock() = Some(handler);
    }

    /// 启动网关会话循环（立即返回；连接/重连在后台任务里进行）。重复调用会先停掉旧会话。
    pub fn connect(&self, params: GatewayParams) {
        self.disconnect();
        let cancel = CancellationToken::new();
        *self.cancel.lock() = Some(cancel.clone());
        let generation = self.inner.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let inner = self.inner.clone();
        let handle = self.rt.spawn(async move {
            run(inner, params, cancel, generation).await;
        });
        *self.task.lock() = Some(handle);
    }

    /// 停止网关：取消后台任务、状态置 `disconnected`。
    pub fn disconnect(&self) {
        if let Some(c) = self.cancel.lock().take() {
            c.cancel();
        }
        if let Some(t) = self.task.lock().take() {
            t.abort();
        }
        self.inner.generation.fetch_add(1, Ordering::SeqCst);
        self.inner.set_status(GatewayStatus::Disconnected);
    }
}

async fn run(inner: Arc<Inner>, params: GatewayParams, cancel: CancellationToken, generation: u64) {
    let mut st = SessionState::new();
    loop {
        if cancel.is_cancelled() {
            break;
        }
        inner.set_status(GatewayStatus::Connecting);
        match session_once(&inner, &params, &cancel, &mut st).await {
            SessionEnd::Stopped => break,
            SessionEnd::ConnectFailed => st.reason = DisconnectReason::NetworkError,
            SessionEnd::Closed => {}
        }
        if cancel.is_cancelled() || inner.generation.load(Ordering::SeqCst) != generation {
            break;
        }

        st.failures += 1;
        let cap = st.reason.cap();
        if st.failures > cap {
            tracing::error!("[im-qq] 重连失败次数超过上限 ({cap})，放弃");
            inner.set_status(GatewayStatus::Error);
            break;
        }
        let base = params.reconnect_base_ms.max(1);
        let delay_ms = base
            .saturating_mul(1u64 << st.attempt.min(16))
            .min(base * 30);
        st.attempt += 1;
        tracing::info!(
            "[im-qq] {delay_ms}ms 后重连（第 {} 次，失败 {}/{cap}）",
            st.attempt,
            st.failures
        );
        inner.set_status(GatewayStatus::Reconnecting);
        tokio::select! {
            _ = sleep(Duration::from_millis(delay_ms)) => {}
            _ = cancel.cancelled() => break,
        }
        if let Some(refresh) = &params.token_refresher {
            match refresh().await {
                Ok(token) if !token.is_empty() => *params.access_token.lock() = token,
                Ok(_) => {}
                Err(e) => tracing::error!(
                    "[im-qq] 重连前刷新 token 失败: {}",
                    crate::sanitize_log_message(&e)
                ),
            }
        }
    }
}

async fn fetch_gateway_url(inner: &Inner, params: &GatewayParams) -> Result<String, String> {
    let token = params.access_token.lock().clone();
    let res = inner
        .http
        .get(format!("{}/gateway/bot", params.api_base))
        .header("Authorization", format!("QQBot {token}"))
        .timeout(HTTP_TIMEOUT)
        .send()
        .await
        .map_err(|e| {
            format!(
                "Gateway URL fetch failed: {}",
                crate::sanitize_log_message(&e.to_string())
            )
        })?;
    let status = res.status();
    if !status.is_success() {
        let body = res.text().await.unwrap_or_default();
        return Err(format!(
            "Gateway URL fetch {}: {}",
            status.as_u16(),
            crate::sanitize_log_message(&body)
        ));
    }
    let data: Value = res
        .json()
        .await
        .map_err(|e| format!("Gateway URL parse failed: {e}"))?;
    data.get("url")
        .and_then(Value::as_str)
        .filter(|u| !u.is_empty())
        .map(str::to_string)
        .ok_or_else(|| "Gateway URL empty in response".to_string())
}

async fn send_op<S>(write: &mut S, op: i64, d: Value) -> bool
where
    S: futures_util::Sink<Message> + Unpin,
{
    let payload = json!({ "op": op, "d": d }).to_string();
    match tokio::time::timeout(WS_SEND_TIMEOUT, write.send(Message::Text(payload.into()))).await {
        Ok(Ok(())) => true,
        Ok(Err(_)) => {
            tracing::warn!("[im-qq] sendOp({op}) 失败");
            false
        }
        Err(_) => {
            tracing::warn!("[im-qq] sendOp({op}) 超时");
            false
        }
    }
}

/// 一次完整的网关会话：取网关地址 → 连接 → 事件循环，直到被停止 / 连接断开。
async fn session_once(
    inner: &Arc<Inner>,
    params: &GatewayParams,
    cancel: &CancellationToken,
    st: &mut SessionState,
) -> SessionEnd {
    let url = match fetch_gateway_url(inner, params).await {
        Ok(u) => u,
        Err(e) => {
            tracing::error!("[im-qq] {e}");
            return SessionEnd::ConnectFailed;
        }
    };
    // 门禁：连接器（生产 = validate_ws_url + TLS）对服务端下发的地址同样把关
    let ws = match inner.connector.connect(&url).await {
        Ok(ws) => ws,
        Err(e) => {
            tracing::error!(
                "[im-qq] WebSocket 连接失败: {}",
                crate::sanitize_log_message(&e)
            );
            return SessionEnd::ConnectFailed;
        }
    };
    let (mut write, mut read) = ws.split();
    let mut heartbeat: Option<tokio::time::Interval> = None;

    loop {
        tokio::select! {
            _ = cancel.cancelled() => {
                // 尽力发 Close 帧（失败即放弃）
                if tokio::time::timeout(WS_SEND_TIMEOUT, write.send(Message::Close(None))).await.is_err() {
                    tracing::debug!("[im-qq] 关闭帧发送超时");
                }
                return SessionEnd::Stopped;
            }
            _ = async {
                match heartbeat.as_mut() {
                    Some(i) => {
                        i.tick().await;
                    }
                    None => std::future::pending::<()>().await,
                }
            } => {
                let seq = if st.seq == 0 { Value::Null } else { json!(st.seq) };
                if !send_op(&mut write, 1, seq).await {
                    return SessionEnd::Closed;
                }
            }
            next = read.next() => {
                let Some(Ok(msg)) = next else { return SessionEnd::Closed };
                match msg {
                    Message::Text(t) => {
                        let ev: QqEvent = match serde_json::from_str(t.as_str()) {
                            Ok(ev) => ev,
                            Err(e) => {
                                tracing::warn!("[im-qq] WS 消息解析失败: {e}");
                                continue;
                            }
                        };
                        match handle_event(inner, params, st, &mut write, &mut heartbeat, &ev).await {
                            Flow::Continue => {}
                            Flow::Close => return SessionEnd::Closed,
                        }
                        let handler = inner.event_handler.lock().clone();
                        if let Some(h) = handler {
                            h(ev);
                        }
                    }
                    Message::Close(_) => return SessionEnd::Closed,
                    _ => {}
                }
            }
        }
    }
}

enum Flow {
    Continue,
    Close,
}

async fn handle_event<S>(
    inner: &Arc<Inner>,
    params: &GatewayParams,
    st: &mut SessionState,
    write: &mut S,
    heartbeat: &mut Option<tokio::time::Interval>,
    ev: &QqEvent,
) -> Flow
where
    S: futures_util::Sink<Message> + Unpin,
{
    match ev.op {
        10 => {
            let interval_ms =
                ev.d.as_ref()
                    .and_then(|d| d.get("heartbeat_interval"))
                    .and_then(Value::as_u64)
                    .filter(|n| *n > 0)
                    .unwrap_or(41_250);
            tracing::info!("[im-qq] Hello, heartbeat_interval={interval_ms}");
            let token = format!("QQBot {}", params.access_token.lock());
            let ok = if let Some(sid) = st.session_id.clone() {
                inner.set_status(GatewayStatus::Resuming);
                send_op(
                    write,
                    6,
                    json!({ "token": token, "session_id": sid, "seq": st.seq }),
                )
                .await
            } else {
                inner.set_status(GatewayStatus::Connecting);
                send_op(
                    write,
                    2,
                    json!({ "token": token, "intents": params.intents, "shard": [0, 1] }),
                )
                .await
            };
            if !ok {
                return Flow::Close;
            }
            let dur = Duration::from_millis(interval_ms);
            *heartbeat = Some(interval_at(Instant::now() + dur, dur));
        }
        0 => {
            if let Some(s) = ev.s.filter(|s| *s > 0) {
                st.seq = s;
            }
            match ev.t.as_deref() {
                Some("READY") => {
                    st.session_id =
                        ev.d.as_ref()
                            .and_then(|d| d.get("session_id"))
                            .and_then(Value::as_str)
                            .map(str::to_string);
                    st.reset_retry();
                    tracing::info!("[im-qq] Ready");
                    inner.set_status(GatewayStatus::Connected);
                }
                Some("RESUMED") => {
                    st.reset_retry();
                    tracing::info!("[im-qq] Resumed");
                    inner.set_status(GatewayStatus::Connected);
                }
                _ => {}
            }
        }
        7 => tracing::info!("[im-qq] op 7：服务端要求重连，等待连接关闭"),
        9 => {
            let can_resume = ev.d.as_ref().and_then(Value::as_bool) == Some(true);
            tracing::warn!(
                "[im-qq] 会话失效 (op 9) canResume={can_resume} seq={}",
                st.seq
            );
            if !can_resume {
                st.session_id = None;
                st.reason = DisconnectReason::InvalidSession;
            }
            return Flow::Close;
        }
        _ => {}
    }
    Flow::Continue
}
