//! 网络层测试替身（仅 `cfg(test)`）：本地 mock HTTP 服务器 + 本地 WS 连接器/服务端。
//!
//! 生产路径的 WebSocket 一律经 `validate_ws_url` 门禁（只放行 QQ 网关域名的 `wss://`），
//! 因此本地回环 WS 服务器只能通过 [`LocalWsConnector`] 接入——它**只存在于测试构建**。

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::Mutex;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio_tungstenite::WebSocketStream;

use crate::im::channels::qq::gateway::WsConnector;
use crate::im::ws::WsStream;

/// 一条被记录的请求。
#[derive(Debug, Clone)]
pub struct RecordedReq {
    pub method: String,
    /// 含 query
    pub path: String,
    /// 头名小写
    pub headers: HashMap<String, String>,
    pub body: String,
}

impl RecordedReq {
    pub fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.body).unwrap_or(serde_json::Value::Null)
    }
}

pub type HttpHandler = Arc<dyn Fn(&RecordedReq) -> (u16, String) + Send + Sync>;

/// 极简 HTTP/1.1 mock 服务器（每连接一请求，`Connection: close`）。
pub struct MockHttp {
    pub base: String,
    pub requests: Arc<Mutex<Vec<RecordedReq>>>,
    task: JoinHandle<()>,
}

impl Drop for MockHttp {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl MockHttp {
    pub async fn start(handler: HttpHandler) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock http");
        let addr = listener.local_addr().expect("addr");
        let requests: Arc<Mutex<Vec<RecordedReq>>> = Arc::new(Mutex::new(Vec::new()));
        let reqs = requests.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let handler = handler.clone();
                let reqs = reqs.clone();
                tokio::spawn(async move {
                    serve_one(stream, handler, reqs).await;
                });
            }
        });
        Self {
            base: format!("http://{addr}"),
            requests,
            task,
        }
    }

    /// 路径前缀匹配的已记录请求。
    pub fn find(&self, path_prefix: &str) -> Vec<RecordedReq> {
        self.requests
            .lock()
            .iter()
            .filter(|r| r.path.starts_with(path_prefix))
            .cloned()
            .collect()
    }

    pub fn count(&self, path_prefix: &str) -> usize {
        self.find(path_prefix).len()
    }
}

async fn serve_one(
    mut stream: TcpStream,
    handler: HttpHandler,
    reqs: Arc<Mutex<Vec<RecordedReq>>>,
) {
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let path = parts.next().unwrap_or_default().to_string();
    let headers: HashMap<String, String> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
        .collect();
    let len: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    while buf.len() < header_end + len {
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    let body =
        String::from_utf8_lossy(&buf[header_end..buf.len().min(header_end + len)]).to_string();
    let req = RecordedReq {
        method,
        path,
        headers,
        body,
    };
    let (status, resp_body) = handler(&req);
    reqs.lock().push(req);
    let resp = format!(
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
        resp_body.len()
    );
    if stream.write_all(resp.as_bytes()).await.is_ok() {
        // 尽力冲刷；对端已断开则无需处理
        if stream.shutdown().await.is_err() {
            tracing::debug!("mock http shutdown 失败（对端已关闭）");
        }
    }
}

/// 本地 WS 连接器：**绕过门禁，仅测试构建存在**，用来连本地回环 mock 网关。
pub struct LocalWsConnector;

#[async_trait]
impl WsConnector for LocalWsConnector {
    async fn connect(&self, url: &str) -> Result<WsStream, String> {
        let (stream, _) = tokio_tungstenite::connect_async(url.to_string())
            .await
            .map_err(|e| e.to_string())?;
        Ok(stream)
    }
}

/// 绑定一个本地 WS 监听端口，返回 (listener, `ws://127.0.0.1:port`)。
pub async fn bind_ws() -> (TcpListener, String) {
    let l = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind ws");
    let addr = l.local_addr().expect("addr");
    (l, format!("ws://{addr}"))
}

/// 接受一条 WS 连接并完成握手（5s 超时：对端没来就让测试失败，而不是挂死）。
pub async fn accept_ws(l: &TcpListener) -> WebSocketStream<TcpStream> {
    let (tcp, _) = tokio::time::timeout(std::time::Duration::from_secs(5), l.accept())
        .await
        .expect("等待 WS 连接超时")
        .expect("accept");
    tokio_tungstenite::accept_async(tcp)
        .await
        .expect("ws handshake")
}

/// 测试用 HTTP 客户端：**禁用系统代理**（开发机常有全局代理，会把 127.0.0.1 的请求劫持成 502）。
pub fn test_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("test client")
}
