//! rpc 测试 · provider（自原 `rpc.rs` 内联 `mod tests` 迁出，测试体逐字未改）。

use super::mock_app;
use crate::rpc::provider_probe::{
    classify_probe_failure, find_provider_for_key, parse_model_ids, probe_detail,
    resolve_llm_api_key, validate_llm_base_url,
};

// ---------- find_provider_for_key / resolve_llm_api_key：key 定位（401 回归）----------

fn test_provider(id: &str, provider_type: &str) -> crate::ai_chat::types::ProviderConfig {
    crate::ai_chat::types::ProviderConfig {
        id: id.into(),
        name: id.into(),
        provider: provider_type.into(),
        base_url: "http://127.0.0.1:1".into(),
        model_name: "m".into(),
        api_key: String::new(),
        temperature: None,
        thinking_level: None,
        max_tokens: None,
    }
}

/// 两个同类型（custom）引擎：provider_id 必须精确命中，绝不能拿第一个同类型的 key
///（旧逻辑 401 根因：编辑第二个中转却用了第一个的 key）。
#[test]
fn test_find_provider_for_key_id_overrides_type_fallback() {
    let providers = vec![test_provider("p1", "custom"), test_provider("p2", "custom")];
    // provider_id 精确匹配 p2（即使 p1 同类型且在前）
    assert_eq!(
        find_provider_for_key(&providers, Some("p2"), "custom").map(|p| p.id.as_str()),
        Some("p2")
    );
    // 旧 wire（无 provider_id）：类型回退取第一个 —— 兼容行为保留
    assert_eq!(
        find_provider_for_key(&providers, None, "custom").map(|p| p.id.as_str()),
        Some("p1")
    );
    // provider 字段为历史 id：仍可命中
    assert_eq!(
        find_provider_for_key(&providers, None, "p2").map(|p| p.id.as_str()),
        Some("p2")
    );
}

/// provider_id 匹配不到（新建未保存引擎 ai_xxx）时不得回退类型匹配：
/// 新引擎不得误用同类型旧引擎的 key。
#[test]
fn test_find_provider_for_key_no_type_fallback_when_id_misses() {
    let providers = vec![test_provider("p1", "custom")];
    assert!(
        find_provider_for_key(&providers, Some("ai_1724"), "custom").is_none(),
        "id 匹配不到时不得回退到同类型 p1"
    );
    // 无 provider_id 且类型匹配不到 → None（由 resolve_llm_api_key 按端点性质分流）
    assert!(find_provider_for_key(&providers, None, "deepseek").is_none());
}

/// resolve_llm_api_key：公网端点 + 定位不到 provider → 明确报错而非静默空 key 出站
///（旧行为空 Authorization 头 → 远端 401 AuthenticationRequired，无从排查）。
/// 错误码必须是 AUTH_ERROR —— 复用 CONFIG_UNAVAILABLE（降级专用码）会被前端误判为
/// 配置存储降级：点亮降级横幅并吞掉"缺 key"的真实原因。
#[tokio::test]
async fn test_resolve_llm_api_key_missing_reports_error_not_silent_empty() {
    let (_app, handle, _store_lock) = mock_app();
    let err = resolve_llm_api_key(
        &handle,
        "",
        Some("ai_1724"),
        "custom",
        "https://api.example.com/v1",
    )
    .expect_err("公网端点 key 缺失必须报错");
    assert_eq!(err.code, "AUTH_ERROR");
    assert!(
        err.message.contains("API Key"),
        "错误须指明缺 key: {}",
        err.message
    );
    assert!(
        !err.message.contains("配置存储不可用"),
        "不得误用配置降级文案: {}",
        err.message
    );
}

/// resolve_llm_api_key：本地端点（Ollama）+ 定位不到 provider → 放行空 key（本地免鉴权）。
#[tokio::test]
async fn test_resolve_llm_api_key_local_endpoint_allows_empty() {
    let (_app, handle, _store_lock) = mock_app();
    let key = resolve_llm_api_key(&handle, "", None, "ollama", "http://localhost:11434/v1")
        .expect("本地端点应放行空 key");
    assert_eq!(key, "");
}

/// resolve_llm_api_key：前端显式传入的 key 直接使用（新增引擎未保存时的主路径）。
#[tokio::test]
async fn test_resolve_llm_api_key_explicit_key_wins() {
    let (_app, handle, _store_lock) = mock_app();
    let key = resolve_llm_api_key(
        &handle,
        "sk-typed-in-input",
        Some("ai_1724"),
        "custom",
        "https://api.example.com/v1",
    )
    .expect("显式 key 应直接使用");
    assert_eq!(key, "sk-typed-in-input");
}

// ---------- parse_model_ids：/models 响应解析（OpenAI 兼容 / Ollama 原生）----------

#[test]
fn test_parse_model_ids_openai_compatible() {
    let body = r#"{"object":"list","data":[{"id":"gpt-4o"},{"id":"gpt-4o-mini"},{"id":"gpt-4o"}]}"#;
    let ids = parse_model_ids(body);
    assert_eq!(ids, vec!["gpt-4o".to_string(), "gpt-4o-mini".to_string()]);
}

#[test]
fn test_parse_model_ids_ollama_native() {
    let body = r#"{"models":[{"name":"qwen2:7b"},{"name":"llama3:8b"}]}"#;
    let ids = parse_model_ids(body);
    assert_eq!(ids, vec!["llama3:8b".to_string(), "qwen2:7b".to_string()]);
}

#[test]
fn test_parse_model_ids_anthropic_shape() {
    // Anthropic /v1/models：{"data":[{"id":"claude-3-5-haiku-..."}], "has_more":false}
    let body = r#"{"data":[{"id":"claude-sonnet-4-20250514"},{"id":"claude-3-5-haiku-20241022"}],"has_more":false,"first_id":"x","last_id":"y"}"#;
    let ids = parse_model_ids(body);
    assert_eq!(ids.len(), 2);
    assert!(ids.contains(&"claude-sonnet-4-20250514".to_string()));
}

#[test]
fn test_parse_model_ids_empty_or_invalid() {
    assert!(parse_model_ids(r#"{"data":[]}"#).is_empty());
    assert!(parse_model_ids(r#"{"error":"not found"}"#).is_empty());
    assert!(parse_model_ids("not json").is_empty());
}

// ---------- 连通性失败分类（classify_probe_failure，2026-08-26） ----------

#[test]
fn test_classify_probe_http_status_kinds() {
    // 401/403 → api_key
    assert_eq!(
        classify_probe_failure(None, Some(401), "invalid api key").0,
        "api_key"
    );
    assert_eq!(
        classify_probe_failure(None, Some(403), "forbidden").0,
        "api_key"
    );
    // 402/429 → api_key（欠费/限流）
    assert_eq!(classify_probe_failure(None, Some(402), "").0, "api_key");
    assert_eq!(
        classify_probe_failure(None, Some(429), "rate limited").0,
        "api_key"
    );
    // 404 + 模型措辞 → model；404 裸 → base_url
    assert_eq!(
        classify_probe_failure(None, Some(404), "model not found").0,
        "model"
    );
    assert_eq!(
        classify_probe_failure(None, Some(404), "Model Not Exist").0,
        "model"
    );
    assert_eq!(
        classify_probe_failure(None, Some(404), "404 page not found").0,
        "base_url"
    );
    // 400 + 模型措辞 → model；400 裸 → unknown
    assert_eq!(
        classify_probe_failure(None, Some(400), "invalid model: xx").0,
        "model"
    );
    assert_eq!(
        classify_probe_failure(None, Some(400), "max_tokens too large").0,
        "unknown"
    );
    // 5xx → server
    assert_eq!(classify_probe_failure(None, Some(500), "oops").0, "server");
    assert_eq!(classify_probe_failure(None, Some(503), "").0, "server");
    // 其余 → unknown
    assert_eq!(
        classify_probe_failure(None, Some(418), "teapot").0,
        "unknown"
    );
    assert_eq!(classify_probe_failure(None, None, "").0, "unknown");
}

#[test]
fn test_classify_probe_message_has_guidance() {
    let (kind, msg) = classify_probe_failure(None, Some(401), "Incorrect API key provided");
    assert_eq!(kind, "api_key");
    assert!(msg.contains("API Key"), "分类消息应指明问题类别");
    // 分类函数不拼接原始响应（由 handler 追加 probe_detail），消息应只有指引
    assert!(!msg.contains("Incorrect"), "分类消息不含原始响应体");
    // 无状态码（连接中断）→ unknown 且有指引文案
    let (kind, msg) = classify_probe_failure(None, None, "");
    assert_eq!(kind, "unknown");
    assert!(msg.contains("未收到 HTTP 状态码"));
}

#[test]
fn test_probe_detail_truncation() {
    assert_eq!(probe_detail(""), "");
    assert!(probe_detail("  ").is_empty());
    assert!(probe_detail("short").ends_with("short"));
    let long = "y".repeat(300);
    let d = probe_detail(&long);
    assert!(d.contains('…'), "超长响应以省略号截断");
    assert!(d.chars().count() < 250);
}

/// B5（回归修复）：ProviderTestConnection base_url 格式校验 —— 放行用户自配
/// loopback/RFC1918 私网（Ollama 预设），仍拒绝畸形/保留地址。
#[test]
fn test_validate_llm_base_url_allows_local_and_blocks_malformed() {
    // 公网正常放行
    assert!(validate_llm_base_url("https://api.deepseek.com").is_ok());
    assert!(validate_llm_base_url("https://api.sgroup.qq.com/v1").is_ok());
    // B5 回归：用户自配端点放行 loopback / RFC1918 私网（Ollama 预设不再误伤）
    assert!(validate_llm_base_url("http://localhost:8080").is_ok());
    assert!(validate_llm_base_url("http://localhost:11434/v1").is_ok());
    assert!(validate_llm_base_url("http://127.0.0.1:8080").is_ok());
    assert!(validate_llm_base_url("http://10.0.0.5").is_ok());
    assert!(validate_llm_base_url("http://172.16.3.4").is_ok());
    assert!(validate_llm_base_url("http://192.168.1.1").is_ok());
    assert!(validate_llm_base_url("http://[::1]:8080").is_ok());
    // 仍拒绝：非 http/https scheme、畸形 URL、空主机
    assert!(validate_llm_base_url("ftp://example.com").is_err());
    assert!(validate_llm_base_url("not-a-url").is_err());
    assert!(validate_llm_base_url("http://").is_err());
    // 仍拒绝：无法路由的保留/链路本地地址
    assert!(validate_llm_base_url("http://169.254.1.1").is_err());
    assert!(validate_llm_base_url("http://0.0.0.0").is_err());
    assert!(validate_llm_base_url("http://255.255.255.255").is_err());
    assert!(validate_llm_base_url("http://[fe80::1]").is_err());
    assert!(validate_llm_base_url("http://[fc00::1]").is_err());
}
