// L3 Agent 核心 — 网络原子工具（websearch/webfetch）
// 职责: Exa 托管 MCP 搜索 + 公共网页抓取 + 工具结果 TTL 缓存（方案 2，R3.2.3 限制#34）
// 规则: R2.4.3 限制#7, R3.2.3 超时/退避, 限制#65, SSRF 门禁（im/ws.rs 规格）
use crate::ai_chat::types::{ToolResultCache, WEB_TTL_SECS};
use std::net::IpAddr;
use std::sync::LazyLock;
use tauri::Manager;
use tokio::time::{timeout, Duration};
use url::{Host, Url};

/// webfetch 专用 client：不跟随重定向（SSRF 六道闸只校验首跳，跟随会绕过门禁直达内网；
/// webfetch 是单页抓取工具，3xx 状态码如实回传 LLM 让其自行处理）。
/// 全局总超时 60s（P1-A 2026-08-22）：覆盖连接→响应体读完的完整生命周期——
/// 此前只对 send() 有 30s 超时，慢滴流服务器可让 resp.text() 无限挂起
///（滑动窗口 drain 语义下会拖死整组工具执行）。
/// ⚠️ 构建失败只能返回 `Err`，**不许**照 `provider.rs` 的 `unwrap_or_else(|| Client::new())` 降级：
/// 默认 Client 跟随重定向，而上面那六道闸只校验首跳 ⇒ 降级等于把"3xx 绕过门禁直达内网"这条缝打开。
/// `LazyLock` 会把这条 `Err` 当作**初始化成功**缓存下来 ⇒ 之后每次 webfetch/websearch 都返回同一条
/// 错误、不再重试构建。对照原写法（`.expect()`）：初始化 panic 会让 std 的 `LazyLock` 进入 poisoned
/// 状态（`library/std/src/sync/lazy_lock.rs:156-158`）⇒ 此后每次访问都 panic，且文案里不再带失败原因。
static WEB_FETCH_CLIENT: LazyLock<Result<reqwest::Client, String>> = LazyLock::new(|| {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(60))
        .build()
        .map_err(|e| format!("构建 webfetch client 失败: {e}"))
});

/// URL 门禁（SSRF 防护，规格对齐 im/ws.rs WS-1/2/3）：
/// 仅 https；拒 userinfo；拒 IP 字面量（含 IPv6）；拒回环/私网/链路本地；DNS 解析后二次校验
pub(crate) fn validate_public_https_url(raw: &str) -> Result<Url, String> {
    let url = Url::parse(raw).map_err(|e| format!("URL 解析失败: {}", e))?;
    if url.scheme() != "https" {
        return Err("仅允许 https 协议".to_string());
    }
    if url.username() != "" || url.password().is_some() {
        return Err("URL 不允许携带凭据 (userinfo)".to_string());
    }
    // 用 Host 枚举判断而非 host_str().parse::<IpAddr>()：IPv6 的 host_str 带方括号（如 "[::1]"），
    // parse 失败会漏过 IP 字面量拒绝分支
    let host = url.host().ok_or("URL 缺少主机")?;
    if let Host::Ipv4(_) | Host::Ipv6(_) = host {
        return Err("不允许使用 IP 字面量主机".to_string());
    }
    let host_str = url.host_str().ok_or("URL 缺少主机")?;
    check_blocked_host(host_str).map_err(|e| format!("{}: {}", e, host_str))?;
    Ok(url)
}

fn check_blocked_host(host: &str) -> Result<(), String> {
    // DNS 解析 + 保留地址检查（拦截域名指向私网的重定向攻击面）
    use std::net::ToSocketAddrs;
    let addrs = format!("{}:443", host)
        .to_socket_addrs()
        .map_err(|_| "域名解析失败")?;
    for addr in addrs {
        let ip = addr.ip();
        if is_blocked_ip(ip) {
            return Err("目标指向保留/私网地址，已拒绝".to_string());
        }
    }
    Ok(())
}

fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_loopback() || v4.is_private() || v4.is_link_local()
                || v4.is_broadcast() || v4.is_unspecified()
                || (v4.octets()[0] == 100 && v4.octets()[1] & 0xC0 == 64) // 100.64.0.0/10
                || (v4.octets()[0] == 192 && v4.octets()[1] == 0 && v4.octets()[2] == 0) // 192.0.0.0/24
                || (v4.octets()[0] >= 224) // 组播/保留
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_blocked_ip(IpAddr::V4(v4));
            }
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_unique_local()
                || v6.is_unicast_link_local()
                || v6.is_multicast()
        }
    }
}

/// 剥离 HTML 标签与多余空白（webfetch 转文本）
fn strip_html(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

const EXA_MCP_URL: &str = "https://mcp.exa.ai/mcp";

fn build_exa_request(
    query: &str,
    num: Option<u64>,
    livecrawl: Option<&str>,
    ty: Option<&str>,
    ctx: Option<u64>,
) -> serde_json::Value {
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "web_search_exa",
            "arguments": {
                "query": query,
                "numResults": num.unwrap_or(8),
                "livecrawl": livecrawl.unwrap_or("fallback"),
                "type": ty.unwrap_or("auto"),
                "contextMaxCharacters": ctx.unwrap_or(10000),
            }
        }
    })
}

/// 解析 Exa SSE 流式响应，提取首个 result.content[].text
/// 裁决 2：兼容 data: 前缀 SSE 行；[DONE] 跳过；错误帧返回 Err
fn parse_exa_sse(body: &str) -> Result<String, String> {
    for line in body.lines() {
        let line = line.trim();
        if !line.starts_with("data:") {
            continue;
        }
        let payload = line.trim_start_matches("data:").trim();
        if payload == "[DONE]" {
            continue;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(payload) else {
            continue;
        };
        if v.get("error").is_some() {
            return Err(format!("Exa 错误: {}", v["error"]));
        }
        if let Some(result) = v.get("result") {
            if let Some(contents) = result.get("content").and_then(|c| c.as_array()) {
                for c in contents {
                    if let Some(text) = c.get("text").and_then(|t| t.as_str()) {
                        return Ok(text.to_string());
                    }
                }
            }
        }
    }
    Err("Exa 响应中未找到结果".to_string())
}

pub(crate) async fn exa_search(args: &serde_json::Value) -> Result<String, String> {
    let query = args["query"].as_str().ok_or("缺少 query 参数")?;
    let req = build_exa_request(
        query,
        args["numResults"].as_u64(),
        args["livecrawl"].as_str(),
        args["type"].as_str(),
        args["contextMaxCharacters"].as_u64(),
    );
    let client = WEB_FETCH_CLIENT.as_ref().map_err(|e| e.clone())?;
    // Exa 强制要求 Accept 同时含 application/json 与 text/event-stream（实测缺一即 -32000 Not Acceptable）
    let resp = timeout(
        Duration::from_secs(30),
        client
            .post(EXA_MCP_URL)
            .header("Accept", "application/json, text/event-stream")
            .json(&req)
            .send(),
    )
    .await
    .map_err(|_| "Exa 请求超时 (30s)".to_string())?
    .map_err(|e| format!("Exa 请求失败: {}", e))?;
    if !resp.status().is_success() {
        return Err(format!("Exa 服务返回 HTTP {}", resp.status()));
    }
    let body = timeout(Duration::from_secs(30), resp.text())
        .await
        .map_err(|_| "读取 Exa 响应超时 (30s)".to_string())?
        .map_err(|e| format!("读取 Exa 响应失败: {}", e))?;
    parse_exa_sse(&body)
}

/// 工具结果缓存 key：`{tool_name}|{args 哈希}`（DefaultHasher 确定性：同 args 同 key，
/// 不同 args 不同 key）。只用于 websearch/webfetch（幂等外部调用）；副作用工具禁止入缓存。
fn cache_key(name: &str, args: &str) -> String {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    args.hash(&mut hasher);
    format!("{}|{:016x}", name, hasher.finish())
}

pub(crate) async fn execute_web_tool<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    name: &str,
    args: &str,
) -> Result<String, String> {
    let v: serde_json::Value =
        serde_json::from_str(args).map_err(|e| format!("参数解析失败: {}", e))?;
    match name {
        // 方案 2 中间件缓存：先查 ToolResultCache（TTL 内命中直接返），未命中执行后写缓存。
        // 只缓存 websearch/webfetch（幂等外部数据调用）；只缓存成功结果，错误（超时/网络/参数）不缓存。
        "websearch" | "webfetch" => {
            let key = cache_key(name, args);
            let cache = app.state::<ToolResultCache>();
            if let Some(hit) = cache.get(&key, WEB_TTL_SECS) {
                return Ok(hit);
            }
            let result = match name {
                "webfetch" => {
                    let url = v["url"].as_str().ok_or("缺少 url 参数")?;
                    let u = validate_public_https_url(url)?;
                    let client = WEB_FETCH_CLIENT.as_ref().map_err(|e| e.clone())?;
                    let resp = timeout(Duration::from_secs(30), client.get(u).send())
                        .await
                        .map_err(|_| "请求超时 (30s)".to_string())?
                        .map_err(|e| format!("请求失败: {}", e))?;
                    let status = resp.status();
                    // P1-A（2026-08-22）：body 读取显式 30s 超时——慢滴流服务器防挂死
                    //（client 全局 60s 是最后防线，这里快速失败并让错误可读）
                    let text = timeout(Duration::from_secs(30), resp.text())
                        .await
                        .map_err(|_| "读取响应超时 (30s)".to_string())?
                        .map_err(|e| format!("读取响应失败: {}", e))?;
                    let clean = strip_html(&text);
                    Ok(format!("HTTP {} ({} bytes)\n{}", status, text.len(), clean))
                }
                "websearch" => exa_search(&v).await,
                _ => unreachable!(),
            };
            if let Ok(ref text) = result {
                cache.set(key, text.clone());
            }
            result
        }
        _ => Err(format!("未知网络工具: {}", name)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_url_gate_rejects_http() {
        assert!(validate_public_https_url("http://example.com").is_err());
    }
    #[test]
    fn test_url_gate_rejects_userinfo() {
        assert!(validate_public_https_url("https://user:pass@example.com/").is_err());
    }
    #[test]
    fn test_url_gate_rejects_private_ip() {
        assert!(validate_public_https_url("https://192.168.1.1/").is_err());
        assert!(validate_public_https_url("https://10.0.0.1/").is_err());
        assert!(validate_public_https_url("https://127.0.0.1/").is_err());
        assert!(validate_public_https_url("https://[::1]/").is_err());
    }
    #[test]
    fn test_url_gate_accepts_public_domain() {
        // 依赖真实 DNS：sub.example.com 无记录会误红，改 www.example.com（实测可解析）
        assert!(validate_public_https_url("https://example.com/page?q=1").is_ok());
        assert!(validate_public_https_url("https://www.example.com/").is_ok());
    }
    #[test]
    fn test_is_blocked_ipv4_mapped() {
        use std::net::Ipv6Addr;
        let mapped_loopback = IpAddr::V6(Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0x7f00, 0x0001)); // ::ffff:127.0.0.1
        let mapped_private = IpAddr::V6(Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0xc0a8, 0x0101)); // ::ffff:192.168.1.1
        assert!(is_blocked_ip(mapped_loopback));
        assert!(is_blocked_ip(mapped_private));
    }
    #[test]
    fn test_strip_html() {
        let html = "<html><body><h1>标题</h1><p>第一段 <b>加粗</b> 内容</p></body></html>";
        let clean = strip_html(html);
        assert!(clean.contains("标题"));
        assert!(clean.contains("第一段"));
        assert!(!clean.contains('<'));
        assert!(!clean.contains('>'));
        assert!(!clean.contains("加粗</b>"));
    }
    #[test]
    fn test_build_exa_request_shape() {
        let req = build_exa_request("rust", Some(5), Some("fallback"), Some("auto"), None);
        assert_eq!(req["jsonrpc"], "2.0");
        assert_eq!(req["method"], "tools/call");
        let params = &req["params"];
        assert_eq!(params["name"], "web_search_exa");
        let input = &params["arguments"];
        assert_eq!(input["query"], "rust");
        assert_eq!(input["numResults"], 5);
        assert_eq!(input["livecrawl"], "fallback");
        assert_eq!(input["type"], "auto");
    }

    #[tokio::test]
    async fn test_exa_search_network_error_returns_err() {
        // 构造非法请求（缺 query）→ 应返回参数错误而非 panic
        let res = exa_search(&serde_json::json!({})).await;
        assert!(res.is_err());
    }

    #[test]
    fn test_parse_exa_sse_extracts_text() {
        let body = "data: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"搜索结果一\"}]}}\n\ndata: [DONE]\n";
        let res = parse_exa_sse(body);
        assert_eq!(res.unwrap(), "搜索结果一");
    }

    #[test]
    fn test_parse_exa_sse_no_result() {
        let body = "data: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"content\":[]}}\n";
        let res = parse_exa_sse(body);
        assert!(res.is_err());
        assert!(res.unwrap_err().contains("未找到结果"));
    }

    #[test]
    fn test_cache_key_deterministic() {
        let args1 = r#"{"query":"rust 内存安全","numResults":8}"#;
        let k1 = cache_key("websearch", args1);
        assert_eq!(
            k1,
            cache_key("websearch", args1),
            "同 args → 同 key（确定性）"
        );
        assert_ne!(
            k1,
            cache_key("websearch", r#"{"query":"rust 内存安全","numResults":5}"#),
            "args 不同 → key 不同"
        );
        assert_ne!(k1, cache_key("webfetch", args1), "工具名不同 → key 不同");
        assert!(k1.starts_with("websearch|"), "key 前缀带工具名");
    }
}
