//! IM WebSocket 传输层 — QQ 网关专用受控 WebSocket（WS 门禁）
//!
//! 背景: QQ 网关的 WebSocket 曾由前端经 `ws_connect` / `ws_send` / `ws_close` 三条 Tauri 命令驱动
//! （更早则直接经 tauri-plugin-websocket，其 `allow-connect` 是命令级权限、无 URL scope，
//! 任何窗口 JS 可连任意 wss:// URL，属 SSRF/数据外传面）。阶段四起网关整体下沉 Rust
//! （`im::channels::qq`），前端不再有任何 WebSocket 调用方，三条命令与会话表随之移除；
//! 本模块只保留**唯一出站入口** [`connect_validated`] 与它依赖的 URL 门禁。
//!
//! URL 门禁规则（`validate_ws_url`，安全核心，纯函数）:
//!   WS-1  scheme 必须 `wss`（拒绝 ws/http/https/file 等一切其它 scheme）
//!   WS-2  拒绝 userinfo（`user:pass@host`，防凭据走私）
//!   WS-3  host 必须精确等于 `api.sgroup.qq.com` / `sandbox.api.sgroup.qq.com` 或是其子域
//!         （按 label 边界精确匹配，拒绝 `api.sgroup.qq.com.evil.com` 后缀混淆）
//!   WS-4  端口必须 443 或缺省（其它端口拒绝）
//! IP 字面量（含回环/私网）一律拒绝——QQ 网关只走域名。

use tokio::net::TcpStream;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use crate::ai_chat::types::{YeliError, YeliErrorCode};

/// 允许的 QQ 网关 host 基准（精确匹配或子域）
const QQ_WS_HOSTS: [&str; 2] = ["api.sgroup.qq.com", "sandbox.api.sgroup.qq.com"];

pub(crate) type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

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
/// 原 tauri-plugin-websocket 在 setup 中做过同样的事；本模块独立存在，需自行补齐，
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

/// 阶段四：Rust 侧 QQ 网关（`im::channels::qq`）的唯一出站 WebSocket 入口。
/// **必经 [`validate_ws_url`]**（scheme / userinfo / 域名 / 端口 门禁一条不少），
/// 校验不过不发任何网络请求；通过后才经 tokio-tungstenite 发起 TLS 握手。
pub(crate) async fn connect_validated(url: &str) -> Result<WsStream, YeliError> {
    validate_ws_url(url)?;
    ensure_rustls_provider();
    let (stream, _resp) =
        tokio_tungstenite::connect_async_tls_with_config(url.to_string(), None, false, None)
            .await
            .map_err(|e| {
                YeliError::new(YeliErrorCode::Transport, format!("WebSocket 连接失败: {e}"))
            })?;
    Ok(stream)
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
