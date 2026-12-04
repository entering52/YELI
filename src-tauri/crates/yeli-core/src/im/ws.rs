//! IM WebSocket 传输层 — QQ 网关专用受控 WebSocket（WS 门禁）
//!
//! 背景: 前端唯一的 WebSocket 使用点（QQ 网关，`core/im/channels/qq/gateway.ts`）此前直接经
//! tauri-plugin-websocket `invoke('plugin:websocket|connect')`。该插件 `websocket:allow-connect`
//! 是**命令级权限**，无 URL scope 支持——任何窗口 JS 可连任意 wss:// URL（SSRF/数据外传面）。
//! 本模块以自建 tokio-tungstenite 传输 + 真 URL 门禁替换之；gateway.ts 仅把
//! `WebSocket.connect(url)` 换成 `wsConnect(url)`（消息形态一致），其余逻辑零改动。
//!
//! URL 门禁规则（`validate_ws_url`，安全核心，纯函数）:
//!   WS-1  scheme 必须 `wss`（拒绝 ws/http/https/file 等一切其它 scheme）
//!   WS-2  拒绝 userinfo（`user:pass@host`，防凭据走私）
//!   WS-3  host 必须精确等于 `api.sgroup.qq.com` / `sandbox.api.sgroup.qq.com` 或是其子域
//!         （按 label 边界精确匹配，拒绝 `api.sgroup.qq.com.evil.com` 后缀混淆）
//!   WS-4  端口必须 443 或缺省（其它端口拒绝）
//! IP 字面量（含回环/私网）一律拒绝——QQ 网关只走域名。
//!
//! 消息回传形态镜像插件（`{"type":"Text"|"Binary"|"Ping"|"Pong"|"Close","data":...}`），
//! 且比插件更稳：连接异常/EOF 也回传 `{"type":"Close"}`，保证 gateway.ts 的 handleClose
//! 能触发重连（插件对非 Close 异常回传错误串，gateway 会静默挂死）。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use tauri::ipc::Channel;
use tauri::{Manager, Runtime, State, Window};
use tokio::net::TcpStream;
use tokio::sync::Mutex;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use crate::ai_chat::types::{YeliError, YeliErrorCode};

/// 允许的 QQ 网关 host 基准（精确匹配或子域）
const QQ_WS_HOSTS: [&str; 2] = ["api.sgroup.qq.com", "sandbox.api.sgroup.qq.com"];

type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;
type WsWriter = futures_util::stream::SplitSink<WsStream, Message>;

/// 单连接发送/关闭的超时上限：对端不消费（TCP 零窗口）时避免永久挂起。
const WS_SEND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// 会话表：id → 连接 write half（per-connection 独立锁）。
/// reader 任务持 read half，经 Channel 回传消息。
/// 设计：全局表锁只保护 HashMap 增删（短临界区）；发送在每连接的独立锁上进行——
/// 单连接对端假死（不读、TCP 缓冲满）只阻塞该连接自身（且有超时兜底），
/// 不再冻结全局会话表（原实现在表锁内 await send，一个假死连接卡死全部 ws_send/ws_close）。
#[derive(Default)]
pub struct WsManager {
    sessions: Mutex<HashMap<u64, Arc<Mutex<WsWriter>>>>,
    next_id: AtomicU64,
}

impl WsManager {
    fn next_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed) + 1
    }
}

/// 回传消息形态（镜像 tauri-plugin-websocket 的 WebSocketMessage，gateway.ts 只认 Text/Close）
#[derive(Serialize)]
#[serde(tag = "type", content = "data")]
enum WsMessage {
    Text(String),
    Binary(Vec<u8>),
    Ping(Vec<u8>),
    Pong(Vec<u8>),
    Close(Option<WsCloseFrame>),
}

#[derive(Serialize)]
struct WsCloseFrame {
    code: u16,
    reason: String,
}

fn msg_value(m: WsMessage) -> serde_json::Value {
    serde_json::to_value(m).unwrap_or(serde_json::Value::Null)
}

/// 校验 QQ 网关 WebSocket URL（安全核心，纯函数）。失败返回结构化错误，可被前端展示。
pub fn validate_ws_url(url: &str) -> Result<(), YeliError> {
    let parsed = url::Url::parse(url).map_err(|e| {
        YeliError::new(
            YeliErrorCode::InvalidRequest,
            format!("无效的 WebSocket URL: {e}"),
        )
    })?;

    // WS-1: 仅允许 wss
    if parsed.scheme() != "wss" {
        return Err(YeliError::new(
            YeliErrorCode::InvalidRequest,
            format!(
                "仅允许 wss:// WebSocket（收到 scheme: {}）",
                parsed.scheme()
            ),
        ));
    }

    // WS-2: 拒绝 userinfo
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(YeliError::new(
            YeliErrorCode::InvalidRequest,
            "WebSocket URL 不允许携带 userinfo（user:pass@host）",
        ));
    }

    // WS-3: host 校验（域名/子域；IP、回环、私网、空 host 一律拒绝）
    let host = parsed
        .host_str()
        .ok_or_else(|| YeliError::new(YeliErrorCode::InvalidRequest, "WebSocket URL 缺少 host"))?;
    if !is_qq_ws_host(host) {
        return Err(YeliError::new(
            YeliErrorCode::InvalidRequest,
            format!("WebSocket 目标主机不被允许: {host}"),
        ));
    }

    // WS-4: 端口必须 443 或缺省
    if let Some(port) = parsed.port() {
        if port != 443 {
            return Err(YeliError::new(
                YeliErrorCode::InvalidRequest,
                format!("仅允许 443 端口（收到端口: {port}）"),
            ));
        }
    }

    Ok(())
}

/// host 是否命中 QQ 网关域：精确等于基准域，或是其合法子域。
/// label 边界精确匹配（`api.sgroup.qq.com.evil.com` 不满足 `.api.sgroup.qq.com` 后缀）。
fn is_qq_ws_host(host: &str) -> bool {
    // 归一化: url crate 保留 FQDN 尾点（`host.`），DNS 等价，剥掉再比
    let host = host.trim_end_matches('.');
    if host.is_empty() {
        return false;
    }
    QQ_WS_HOSTS.iter().any(|base| {
        if host == *base {
            return true;
        }
        let suffix = format!(".{base}");
        if !host.ends_with(&suffix) {
            return false;
        }
        let sub = &host[..host.len() - suffix.len()];
        !sub.is_empty() && !sub.ends_with('.') && !sub.contains("..")
    })
}

/// 确保 rustls 进程级默认 CryptoProvider 已安装。
/// 插件（tauri-plugin-websocket）在 setup 中做过同样的事；本模块独立存在后需自行补齐，
/// 否则 `ClientConfig::builder()` 在 rustls 0.23 下无默认 provider 会 panic。
fn ensure_rustls_provider() {
    use std::sync::OnceLock;
    static INSTALLED: OnceLock<()> = OnceLock::new();
    INSTALLED.get_or_init(|| {
        if rustls::crypto::CryptoProvider::get_default().is_none() {
            let _ = rustls::crypto::ring::default_provider().install_default();
        }
    });
}

/// 建立受控 WebSocket 连接：先校验 URL（不合格直接拒绝，不发任何网络请求），
/// 成功后才经 tokio-tungstenite 发起 TLS 握手。返回会话 id。
/// 消息经 on_message Channel 回传（形态与插件一致，见 `WsMessage`）。
#[tauri::command]
pub async fn ws_connect<R: Runtime>(
    window: Window<R>,
    url: String,
    on_message: Channel<serde_json::Value>,
) -> Result<u64, YeliError> {
    // 安全门禁: 任何不合法 URL 直接拒绝
    validate_ws_url(&url)?;

    ensure_rustls_provider();

    // 镜像插件默认路径: connect_async_tls_with_config(request, config=None, disable_nagle=false,
    // connector=None → 构建 webpki-roots 根证书的 rustls ClientConfig)
    let (ws_stream, _resp) =
        tokio_tungstenite::connect_async_tls_with_config(url, None, false, None)
            .await
            .map_err(|e| {
                YeliError::new(YeliErrorCode::Transport, format!("WebSocket 连接失败: {e}"))
            })?;

    let id = window.state::<WsManager>().next_id();

    tauri::async_runtime::spawn(async move {
        let (write, read) = ws_stream.split();
        {
            let manager = window.state::<WsManager>();
            manager
                .sessions
                .lock()
                .await
                .insert(id, Arc::new(Mutex::new(write)));
        }
        let mut read = read;
        let mut sent_terminal = false;
        while let Some(message) = read.next().await {
            let on_message_ = on_message.clone();
            let response = match &message {
                Ok(Message::Text(t)) => Some(msg_value(WsMessage::Text(t.to_string()))),
                Ok(Message::Binary(b)) => Some(msg_value(WsMessage::Binary(b.to_vec()))),
                Ok(Message::Ping(p)) => Some(msg_value(WsMessage::Ping(p.to_vec()))),
                Ok(Message::Pong(p)) => Some(msg_value(WsMessage::Pong(p.to_vec()))),
                Ok(Message::Close(c)) => {
                    sent_terminal = true;
                    let payload = c.as_ref().map(|v| WsCloseFrame {
                        code: v.code.into(),
                        reason: v.reason.to_string(),
                    });
                    Some(msg_value(WsMessage::Close(payload)))
                }
                Ok(Message::Frame(_)) => None,
                Err(_) => {
                    // 协议/网络异常 → 视为关闭，保证 gateway.ts 的 handleClose 能触发重连
                    sent_terminal = true;
                    Some(msg_value(WsMessage::Close(None)))
                }
            };
            if let Some(r) = response {
                let _ = on_message_.send(r);
            }
            if sent_terminal {
                break;
            }
        }
        // EOF（对端关闭流）→ 回传 Close 通知前端，并清理会话
        if !sent_terminal {
            let _ = on_message.send(msg_value(WsMessage::Close(None)));
        }
        let manager = window.state::<WsManager>();
        manager.sessions.lock().await.remove(&id);
    });

    Ok(id)
}

/// 向指定会话发送文本帧。
/// 短临界区取会话句柄（Arc clone）后立即释放表锁，发送在每连接独立锁上进行
/// （带超时兜底）——单连接对端假死不再冻结全局会话表的全部收发。
#[tauri::command]
pub async fn ws_send(
    state: State<'_, WsManager>,
    id: u64,
    payload: String,
) -> Result<(), YeliError> {
    let session = {
        let sessions = state.sessions.lock().await;
        sessions.get(&id).cloned()
    };
    let Some(session) = session else {
        return Err(YeliError::new(
            YeliErrorCode::Unknown,
            format!("WebSocket 连接不存在: {id}"),
        ));
    };
    let mut writer = session.lock().await;
    match tokio::time::timeout(WS_SEND_TIMEOUT, writer.send(Message::Text(payload.into()))).await {
        Ok(r) => r.map_err(|e| {
            YeliError::new(YeliErrorCode::Transport, format!("WebSocket 发送失败: {e}"))
        }),
        Err(_) => Err(YeliError::new(
            YeliErrorCode::Transport,
            format!("WebSocket 发送超时（{}s）", WS_SEND_TIMEOUT.as_secs()),
        )),
    }
}

/// 关闭指定会话：尽力发送 Close 帧后从会话表移除；reader 侧随后回传 Close 给前端。
#[tauri::command]
pub async fn ws_close(state: State<'_, WsManager>, id: u64) -> Result<(), YeliError> {
    let session = {
        let mut sessions = state.sessions.lock().await;
        sessions.remove(&id)
    };
    match session {
        Some(session) => {
            // 尽力而为发 Close 帧（取锁/发送均带超时；会话已出表，失败即放弃）
            if let Ok(mut writer) = tokio::time::timeout(WS_SEND_TIMEOUT, session.lock()).await {
                let _ =
                    tokio::time::timeout(WS_SEND_TIMEOUT, writer.send(Message::Close(None))).await;
            }
            Ok(())
        }
        None => Err(YeliError::new(
            YeliErrorCode::Unknown,
            format!("WebSocket 连接不存在: {id}"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_ok(url: &str) {
        assert!(validate_ws_url(url).is_ok(), "应通过: {url}");
    }

    fn assert_reject(url: &str) {
        assert!(validate_ws_url(url).is_err(), "应拒绝: {url}");
    }

    #[test]
    fn valid_qq_gateway_urls_accepted() {
        assert_ok("wss://api.sgroup.qq.com/websocket");
        assert_ok("wss://xx.api.sgroup.qq.com/path");
        assert_ok("wss://sandbox.api.sgroup.qq.com/");
        assert_ok("wss://api.sgroup.qq.com:443/websocket"); // 显式 443 允许
        assert_ok("wss://sub.sandbox.api.sgroup.qq.com/"); // 沙箱子域
    }

    #[test]
    fn non_wss_schemes_rejected() {
        assert_reject("ws://api.sgroup.qq.com/websocket");
        assert_reject("http://api.sgroup.qq.com/websocket");
        assert_reject("https://api.sgroup.qq.com/websocket");
    }

    #[test]
    fn foreign_or_literal_hosts_rejected() {
        assert_reject("wss://evil.com");
        assert_reject("wss://localhost");
        assert_reject("wss://127.0.0.1");
        assert_reject("wss://192.168.1.1");
    }

    #[test]
    fn suffix_confusion_rejected() {
        assert_reject("wss://api.sgroup.qq.com.evil.com/");
        assert_reject("wss://sandbox.api.sgroup.qq.com.evil.com/");
    }

    #[test]
    fn userinfo_rejected() {
        assert_reject("wss://user:pass@api.sgroup.qq.com");
        assert_reject("wss://token@api.sgroup.qq.com");
    }

    #[test]
    fn malformed_or_empty_rejected() {
        assert_reject("");
        assert_reject("not a url");
        assert_reject("wss://");
        assert_reject("wss:///websocket"); // 空 host
    }

    #[test]
    fn non_443_port_rejected() {
        assert_reject("wss://api.sgroup.qq.com:8443/websocket");
        assert_reject("wss://api.sgroup.qq.com:80/websocket");
    }
}
