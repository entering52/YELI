use crate::ai_chat::types::{ChatRequest, ProviderConfig, YeliError, YeliErrorCode};
use std::sync::LazyLock;

/// Known provider identifiers with default configuration templates.
///
/// Reference: OpenCode `packages/llm/src/route/` — Route 四轴分解
/// (Protocol × Endpoint × Auth × Transport) 简化为 base_url + model_name + api_key。
pub enum KnownProvider {
    OpenAI,
    Anthropic,
    DeepSeek,
    OpenRouter,
    SiliconFlow,
    AzureOpenAI,
}

impl KnownProvider {
    pub fn from_id(id: &str) -> Option<Self> {
        match id.to_lowercase().as_str() {
            "openai" => Some(Self::OpenAI),
            "anthropic" => Some(Self::Anthropic),
            "deepseek" => Some(Self::DeepSeek),
            "openrouter" => Some(Self::OpenRouter),
            "siliconflow" => Some(Self::SiliconFlow),
            "azure" | "azure-openai" | "azure_openai" => Some(Self::AzureOpenAI),
            _ => None,
        }
    }
}

/// 构建 OpenAI 兼容的 chat completions URL。
///
/// 对应 OpenCode `endpoint.ts` 中 Endpoint.render 模式：
/// `{base_url}/chat/completions`
pub fn chat_completions_url(base_url: &str) -> String {
    format!("{}/chat/completions", base_url.trim_end_matches('/'))
}

/// Anthropic API 根地址：去掉结尾 `/` 与冗余 `/v1` 后缀。
/// 官方 base 为 `https://api.anthropic.com`（无 /v1），但从中转站/按 OpenAI 习惯
/// 复制来的 base 常带 `/v1` —— 直接拼接会得到 `/v1/v1/messages` 必 404。
pub fn anthropic_base_url(base_url: &str) -> String {
    let base = base_url.trim_end_matches('/');
    base.strip_suffix("/v1").unwrap_or(base).to_string()
}

/// 构建 Anthropic messages API URL。
pub fn anthropic_messages_url(base_url: &str) -> String {
    format!("{}/v1/messages", anthropic_base_url(base_url))
}

/// 构建 Anthropic models 列表 URL（limit=100 拉满分页上限）。
pub fn anthropic_models_url(base_url: &str) -> String {
    format!("{}/v1/models?limit=100", anthropic_base_url(base_url))
}

/// 判断 provider 是否为 Anthropic。
/// 优先精确匹配 KnownProvider 枚举，失败时使用启发式 fallback：
/// provider_id 包含 "anthropic" 或 "claude" → Anthropic 格式。
pub fn is_anthropic(provider_id: &str) -> bool {
    match KnownProvider::from_id(provider_id) {
        Some(KnownProvider::Anthropic) => true,
        Some(_) => false,
        None => {
            let lower = provider_id.to_lowercase();
            lower.contains("anthropic") || lower.contains("claude")
        }
    }
}

/// 共享 LLM HTTP client 的连接超时（秒）。R3.2.3 对话基线：connect 10s / total 120s。
const LLM_CONNECT_TIMEOUT_SECS: u64 = 10;
const LLM_TOTAL_TIMEOUT_SECS: u64 = 120;

/// 把 YELI_PROXY 代理应用到 builder。
///
/// ⚠️ `None`（未设 `YELI_PROXY`）这一支**刻意什么都不做** = 跟随系统代理，不是漏配（第一百八十六批
/// 自决，理由三条）：① 本仓 5 处生产客户端都是 `Client::builder()` 起步，默认全都读系统代理，
/// 只把媒体这一条改成 `.no_proxy()` 会让"对话能出海而图片/视频出不了"，比统一更糟；② 这台的
/// `ProxyEnable=1 / ProxyServer=127.0.0.1:7897` 就是用户 reach 境外供应商的路径，砍掉系统代理
/// 等于让代理依赖型网络环境下所有出站请求失败 —— 那是用户可见的行为变化，没有证据支持；
/// ③ 真正不稳的是**测试**（它指望"连不上"），所以确定性做在测试侧：`media/mock.rs::direct_client()`
/// 与 `media/client.rs` 那格传输用例都显式 `no_proxy()`。⇒ 下次看见"未设 YELI_PROXY 时行为随本机变"
/// 别再去改这一支，要改的是仍然裸建客户端的测试。
///
/// 代理 URL 非法时不 panic：warn 后忽略（限制#8：URL 可能含 user:pass@ 凭据，只记错误原因不打印 URL）。
/// 分离为纯函数以便单测代理解析路径（reqwest 0.12 的 Client 无代理/timeout getter，见 tests）。
///
/// `pub(crate)`（2026-09-24）：媒体生成客户端（media/client.rs）必须用**不同的总超时**，
/// 不能复用 shared_llm_client，但代理解析逻辑不该因此出现第二份。
pub(crate) fn apply_proxy(
    builder: reqwest::ClientBuilder,
    proxy_url: Option<&str>,
) -> reqwest::ClientBuilder {
    let Some(proxy_url) = proxy_url else {
        return builder;
    };
    match reqwest::Proxy::all(proxy_url) {
        Ok(proxy) => builder.proxy(proxy),
        Err(e) => {
            tracing::warn!("YELI_PROXY 解析失败，忽略代理设置: {e}");
            builder
        }
    }
}

/// 共享 LLM HTTP client（进程级单例，连接池复用）。
///
/// 2026-08-06 收敛：全项目唯一的 LLM/TTS 出站客户端，替代旧 stream.rs `HTTP_CLIENT`、
/// tts.rs `TTS_HTTP_CLIENT` 与 `build_llm_client` 各自构建的实例。
/// - connect 10s / total 120s：对话主线程 SSE 行为基线（stream.rs 原值），
///   收敛后统一到全部出站分支（compaction/dream_writer/rpc 提取路径 30s→10s，属预期统一）。
/// - YELI_PROXY 代理支持：与旧 build_llm_client 一致（http/https 代理）。
/// - 限制#12：构建失败不 panic，降级为默认 Client 并 warn（对齐旧 stream/tts 的
///   unwrap_or_else 优雅降级）。
/// - LazyLock 语义：YELI_PROXY 只在首次构建时读取，中途修改环境变量不生效。
static SHARED_LLM_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    let builder = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(LLM_CONNECT_TIMEOUT_SECS))
        .timeout(std::time::Duration::from_secs(LLM_TOTAL_TIMEOUT_SECS));
    let proxy_url = std::env::var("YELI_PROXY").ok();
    // 测试二进制默认禁用代理（除非显式设了 YELI_PROXY）：本单例是全工程唯一的 LLM 出站客户端，
    // companion_smoke 等烟测用它打本机 mock LLM（127.0.0.1 随机端口），跟随本机系统代理
    // 会因 Clash bypass 格式问题让请求被递给代理、绿/红取决于这台机器今天开着什么代理（账本 #55/§7.172，
    // 与 media/client.rs::build_client 同理）。只在 cfg(test) 生效，生产二进制里这段代码不存在，
    // 不影响「未设 YELI_PROXY 就跟随系统代理」这条有意保留的默认行为。
    #[cfg(test)]
    let builder = if proxy_url.is_none() {
        builder.no_proxy()
    } else {
        builder
    };
    apply_proxy(builder, proxy_url.as_deref())
        .build()
        .unwrap_or_else(|e| {
            tracing::warn!("共享 LLM HTTP client 构建失败，降级为默认 Client: {e}");
            reqwest::Client::new()
        })
});

/// 返回共享 LLM HTTP client 句柄。
/// reqwest::Client 内部为 Arc，`.clone()` 廉价，调用方直接 clone 即可持有连接池引用。
pub(crate) fn shared_llm_client() -> &'static reqwest::Client {
    &SHARED_LLM_CLIENT
}

/// 构建 LLM HTTP client（可选 YELI_PROXY 代理支持）。
///
/// 2026-08-06 收敛：返回共享单例 `shared_llm_client()` 的 clone。
/// 签名保留 `Result<reqwest::Client, YeliError>` 以兼容 compaction.rs / dream_writer.rs /
/// rpc.rs 三个调用点（零改动）。
///
/// 行为差异（相对 2026-08-02 合并版）：
/// - connect 超时 30s→10s / total 保持 120s（与对话主线程基线统一，见交付报告）。
/// - 旧的「构建失败返回 Err」路径不再可达：客户端构建失败降级为默认 Client + warn（限制#12）。
/// - YELI_PROXY 非法时旧版静默忽略，新版 warn 记录（限制#8：不打印 proxy_url 防凭据泄漏）。
/// - LazyLock 语义：YELI_PROXY 仅首次构建读取，中途修改不生效。
pub fn build_llm_client() -> Result<reqwest::Client, YeliError> {
    Ok(shared_llm_client().clone())
}

/// 判断 base_url 是否指向本机/内网（loopback 或 RFC1918 私网）。
///
/// B5 回归修复：Ollama 等本地 provider 不要求 API key（chat_completions 端默认免鉴权），
/// 上一轮 B8 剥离前端 apiKey 后本地 provider 的 config.api_key 恒空且 keychain 无记录，
/// 若无此特判 resolve_api_key 直接报 Authentication → Ollama 实际聊天被卡死。
/// 注意：本函数只识别字面 IP/localhost；主机名解析重绑定不在此轮范围（与 validate_llm_base_url 一致）。
/// 端点是否为本地/内网（loopback / RFC1918 私网）。
/// 本地推理服务（Ollama 等）通常免鉴权：key 缺失时允许空 key 出站。
pub fn is_local_endpoint(base_url: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(base_url) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let ip_host = host.trim_start_matches('[').trim_end_matches(']');
    // M12 修复：补齐遗漏的本地形态——0.0.0.0（unspecified 监听地址）、
    // IPv4-mapped IPv6（[::ffff:127.0.0.1] parse 为 V6 后 is_loopback 为 false）、
    // ULA（fc00::/7，内网 IPv6）。遗漏会导致本地推理服务被要求 API key 卡死。
    let v4_local =
        |v4: std::net::Ipv4Addr| v4.is_loopback() || v4.is_private() || v4.is_unspecified();
    match ip_host.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(v4)) => v4_local(v4),
        Ok(std::net::IpAddr::V6(v6)) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_unique_local()
                || v6.to_ipv4_mapped().is_some_and(v4_local)
        }
        Err(_) => false,
    }
}

/// 非流式 completion（L2 拆解 / L3 定时自省共用）。
///
/// - 复用 `shared_llm_client` + URL 构建 + 429/5xx 指数退避重试（对齐 `send_chat_request`）。
/// - body 差异：`stream:false` + 短 `max_tokens`（拆解约 1500）；JSON 输出约束由调用方在
///   messages 中引导（本函数只做 completion + 提取文本，不做格式校验）。
/// - **受全局串行 gate**：由 SessionLoop actor 单点调用（同一时刻至多一个拆解/自省 completion），
///   与 `run_chat_stream` 经 actor 队列串行不并发。
/// - 返回：LLM 回复纯文本（OpenAI `choices[0].message.content` / Anthropic `content[].text`）。
pub async fn send_non_stream_completion<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    request: &ChatRequest,
    max_tokens: u32,
) -> Result<String, YeliError> {
    let api_key = resolve_api_key(&request.provider)?;
    let client = shared_llm_client().clone();
    let anthropic = is_anthropic(&request.provider.provider);
    let url = if anthropic {
        anthropic_messages_url(&request.provider.base_url)
    } else {
        chat_completions_url(&request.provider.base_url)
    };
    let body = build_non_stream_body(request, anthropic, max_tokens);

    let max_attempts: u32 = 3;
    let mut last_err: Option<YeliError> = None;
    for attempt in 0u32..max_attempts {
        let mut req_builder = client.post(&url).header("Content-Type", "application/json");
        req_builder = if anthropic {
            req_builder
                .header("x-api-key", &api_key)
                .header("anthropic-version", "2023-06-01")
        } else {
            req_builder.header("Authorization", format!("Bearer {}", api_key))
        };
        let response = match req_builder.json(&body).send().await {
            Ok(r) => r,
            Err(e) => {
                let err = YeliError::new(YeliErrorCode::Transport, e.to_string());
                if attempt + 1 < max_attempts {
                    let wait = std::time::Duration::from_secs(1u64 << attempt);
                    tokio::time::sleep(wait).await;
                }
                last_err = Some(err);
                continue;
            }
        };
        let status = response.status();
        if status.is_success() {
            let text = response
                .text()
                .await
                .map_err(|e| YeliError::new(YeliErrorCode::Transport, e.to_string()))?;
            return Ok(extract_completion_text(&text, anthropic));
        }
        let resp_body = response.text().await.unwrap_or_default();
        let err = crate::ai_chat::stream::classify_error(status, &resp_body);
        // 4xx（除 429）不可重试 → 立即失败
        if !err.retryable {
            return Err(err);
        }
        if attempt + 1 < max_attempts {
            let wait = std::time::Duration::from_secs(1u64 << attempt);
            tokio::time::sleep(wait).await;
        }
        last_err = Some(err);
    }
    let msg = last_err
        .as_ref()
        .map(|e| e.message.clone())
        .unwrap_or_else(|| "retry exhausted".to_string());
    crate::emit_log(
        app,
        "error",
        "Provider",
        &format!(
            "非流式 completion 失败（req={}）: {}",
            request.request_id, msg
        ),
    );
    Err(last_err.unwrap_or_else(|| YeliError::new(YeliErrorCode::Unknown, "retry exhausted")))
}

/// 构建非流式请求体（OpenAI chat completions / Anthropic messages）。
/// 系统角色消息提取：OpenAI 直接保留在 messages；Anthropic 提取到顶层 system 块。
/// provider 级参数（温度/思考强度/max_tokens）与流式路径 stream.rs 保持一致。
fn build_non_stream_body(
    request: &ChatRequest,
    anthropic: bool,
    max_tokens: u32,
) -> serde_json::Value {
    use super::stream::{anthropic_thinking_budget, thinking_effort_for};
    if anthropic {
        // thinking 开启时省略 temperature（互斥），max_tokens 必须 > budget_tokens
        let thinking_budget = anthropic_thinking_budget(&request.provider);
        let eff_max_tokens = match request.provider.max_tokens {
            Some(mt) => match thinking_budget {
                Some(b) => mt.max(b + 2048),
                None => mt,
            },
            None => match thinking_budget {
                Some(b) => (b + 2048).max(max_tokens),
                None => max_tokens,
            },
        };
        // system 提取到顶层；其余消息复用 stream 序列化（图片标记展开 + 工具 wire——
        // L2 屏幕摘要等多模态非流式路径与流式共用同一消息序列化真相源）
        let mut system_blocks: Vec<serde_json::Value> = Vec::new();
        let non_system: Vec<&super::types::ChatMessage> = request
            .messages
            .iter()
            .filter(|m| {
                if m.role == "system" {
                    system_blocks.push(serde_json::json!({ "type": "text", "text": m.content }));
                    false
                } else {
                    true
                }
            })
            .collect();
        let non_system_owned: Vec<super::types::ChatMessage> =
            non_system.into_iter().cloned().collect();
        let mut messages = super::stream::messages_to_anthropic_values(&non_system_owned);
        if messages.is_empty() {
            messages = request
                .messages
                .iter()
                .map(|m| serde_json::json!({ "role": m.role, "content": m.content }))
                .collect();
        }
        let mut body = serde_json::json!({
            "model": request.provider.model_name,
            "max_tokens": eff_max_tokens,
            "messages": messages,
            "stream": false,
        });
        // L13 修复（code review 2026-08-31）：非流式分支此前忽略 request.system_prompt
        //（与流式分支契约不一致）——追加为 system 末块，语义与 OpenAI 分支对齐。
        if !request.system_prompt.is_empty() {
            system_blocks
                .push(serde_json::json!({ "type": "text", "text": request.system_prompt }));
        }
        if !system_blocks.is_empty() {
            body["system"] = serde_json::json!(system_blocks);
        }
        if let Some(budget) = thinking_budget {
            body["thinking"] = serde_json::json!({ "type": "enabled", "budget_tokens": budget });
        } else if let Some(t) = request.provider.temperature.or(request.temperature) {
            body["temperature"] = serde_json::json!(t);
        }
        body
    } else {
        // 复用 stream 序列化（图片标记展开——L2 屏幕摘要多模态非流式路径）
        let mut messages = super::stream::messages_to_openai_values(&request.messages);
        if !request.system_prompt.is_empty() {
            messages.insert(
                messages
                    .iter()
                    .rposition(|m| m["role"] == "user")
                    .unwrap_or(messages.len()),
                serde_json::json!({ "role": "system", "content": request.system_prompt }),
            );
        }
        let mut body = serde_json::json!({
            "model": request.provider.model_name,
            "messages": messages,
            "stream": false,
            "max_tokens": request.provider.max_tokens.unwrap_or(max_tokens),
        });
        if let Some(t) = request.provider.temperature.or(request.temperature) {
            body["temperature"] = serde_json::json!(t);
        }
        if let Some(effort) = thinking_effort_for(&request.provider) {
            body["reasoning_effort"] = serde_json::json!(effort);
        }
        body
    }
}

/// 提取 completion 回复纯文本（失败回退原始 body，调用方做 JSON 校验时再兜底）。
fn extract_completion_text(body: &str, anthropic: bool) -> String {
    let v: serde_json::Value = match serde_json::from_str(body) {
        Ok(v) => v,
        Err(_) => return body.to_string(),
    };
    if anthropic {
        v["content"]
            .as_array()
            .and_then(|arr| {
                arr.iter()
                    .find(|c| c["type"] == "text")
                    .and_then(|c| c["text"].as_str())
            })
            .map(String::from)
            .unwrap_or_else(|| body.to_string())
    } else {
        v["choices"]
            .as_array()
            .and_then(|c| c.first())
            .and_then(|c| c["message"]["content"].as_str())
            .map(String::from)
            .unwrap_or_else(|| body.to_string())
    }
}

/// 从 ProviderConfig 读取 API key。
///
/// 对应 OpenCode `auth.ts` 中 Auth 认证提取模式。
/// Falls back to OS keychain if api_key is empty in config.
pub fn resolve_api_key(config: &ProviderConfig) -> Result<String, YeliError> {
    if !config.api_key.is_empty() {
        return Ok(config.api_key.clone());
    }
    // Fall back to keychain
    match crate::keyring::KeychainManager::get_api_key(&config.id) {
        Ok(Some(key)) => Ok(key),
        Ok(None) => {
            // B5 回归修复：本地/内网 provider（Ollama 等）允许缺失 key ——
            // 返回空 key 正常出站（请求不带 Authorization 或带空 Bearer，本地服务免鉴权）。
            if is_local_endpoint(&config.base_url) {
                return Ok(String::new());
            }
            Err(YeliError::new(
                YeliErrorCode::Authentication,
                format!("API key is not configured for provider '{}'", config.id),
            ))
        }
        Err(e) => Err(YeliError::new(
            YeliErrorCode::Authentication,
            format!(
                "Failed to retrieve API key for provider '{}': {}",
                config.id, e
            ),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_known_provider_from_id() {
        assert!(KnownProvider::from_id("openai").is_some());
        assert!(KnownProvider::from_id("OpenAI").is_some());
        assert!(KnownProvider::from_id("OPENAI").is_some());
        assert!(KnownProvider::from_id("deepseek").is_some());
        assert!(KnownProvider::from_id("anthropic").is_some());
        assert!(KnownProvider::from_id("unknown").is_none());
    }

    #[test]
    fn test_chat_completions_url() {
        assert_eq!(
            chat_completions_url("https://api.openai.com"),
            "https://api.openai.com/chat/completions"
        );
        assert_eq!(
            chat_completions_url("https://api.deepseek.com/"),
            "https://api.deepseek.com/chat/completions"
        );
    }

    #[test]
    fn test_resolve_api_key_empty() {
        let config = ProviderConfig {
            id: "test".into(),
            name: "Test".into(),
            provider: String::new(),
            base_url: "https://test.com".into(),
            model_name: "model".into(),
            api_key: String::new(),
            temperature: None,
            thinking_level: None,
            max_tokens: None,
        };
        let result = resolve_api_key(&config);
        assert!(result.is_err());
        assert_eq!(result.unwrap_err().code, YeliErrorCode::Authentication);
    }

    #[test]
    fn test_is_anthropic_heuristic() {
        // 精确匹配
        assert!(is_anthropic("anthropic"));
        // 启发式：id 包含 "anthropic"
        assert!(is_anthropic("anthropic-direct"));
        // 启发式：id 包含 "claude"
        assert!(is_anthropic("claude-haiku"));
        assert!(is_anthropic("claude-sonnet-4"));
    }

    /// anthropic 系 URL：base 以 /v1 结尾时去重（用户按 OpenAI 习惯填 /v1 结尾
    /// 时旧逻辑拼出 /v1/v1/messages 必 404）。
    #[test]
    fn test_anthropic_messages_url_v1_suffix_dedup() {
        assert_eq!(
            anthropic_messages_url("https://api.anthropic.com"),
            "https://api.anthropic.com/v1/messages"
        );
        assert_eq!(
            anthropic_messages_url("https://api.anthropic.com/v1"),
            "https://api.anthropic.com/v1/messages"
        );
        assert_eq!(
            anthropic_messages_url("https://relay.example.com/v1/"),
            "https://relay.example.com/v1/messages"
        );
        // 中转站子路径不受影响
        assert_eq!(
            anthropic_messages_url("https://relay.example.com/anthropic"),
            "https://relay.example.com/anthropic/v1/messages"
        );
        assert_eq!(
            anthropic_models_url("https://api.anthropic.com/v1"),
            "https://api.anthropic.com/v1/models?limit=100"
        );
    }

    #[test]
    fn test_is_anthropic_negative() {
        assert!(!is_anthropic("openai"));
        assert!(!is_anthropic("deepseek"));
        assert!(!is_anthropic("openrouter"));
        assert!(!is_anthropic(""));
    }

    #[test]
    fn test_resolve_api_key_ok() {
        let config = ProviderConfig {
            id: "test".into(),
            name: "Test".into(),
            provider: String::new(),
            base_url: "https://test.com".into(),
            model_name: "model".into(),
            api_key: "sk-valid".into(),
            temperature: None,
            thinking_level: None,
            max_tokens: None,
        };
        let result = resolve_api_key(&config);
        assert_eq!(result.unwrap(), "sk-valid");
    }

    /// B5 回归：本地/内网 provider（Ollama 预设 localhost:11434）缺 key 时允许出站。
    #[test]
    fn test_resolve_api_key_local_endpoint_allows_missing_key() {
        for base_url in [
            "http://localhost:11434/v1",
            "http://127.0.0.1:11434/v1",
            "http://192.168.1.5:8080/v1",
            "http://10.0.0.2:8080",
            "http://[::1]:11434/v1",
        ] {
            let config = ProviderConfig {
                id: "ollama".into(),
                name: "本地 Ollama".into(),
                provider: "ollama".into(),
                base_url: base_url.into(),
                model_name: "qwen2:7b".into(),
                api_key: String::new(),
                temperature: None,
                thinking_level: None,
                max_tokens: None,
            };
            let result = resolve_api_key(&config);
            assert_eq!(
                result.unwrap(),
                "",
                "本地端点 {} 缺 key 时应返回空 key（不卡死聊天）",
                base_url
            );
        }
    }

    /// 远程端点缺 key 仍必须报 Authentication（保留既有安全行为）。
    #[test]
    fn test_resolve_api_key_remote_endpoint_missing_key_still_errors() {
        let config = ProviderConfig {
            id: "deepseek".into(),
            name: "DeepSeek".into(),
            provider: String::new(),
            base_url: "https://api.deepseek.com/v1".into(),
            model_name: "deepseek-chat".into(),
            api_key: String::new(),
            temperature: None,
            thinking_level: None,
            max_tokens: None,
        };
        let result = resolve_api_key(&config);
        assert!(result.is_err());
        assert_eq!(result.unwrap_err().code, YeliErrorCode::Authentication);
    }

    /// is_local_endpoint 判定边界：localhost / 回环 / RFC1918 为真；公网 / 畸形为假。
    #[test]
    fn test_is_local_endpoint() {
        assert!(is_local_endpoint("http://localhost:11434/v1"));
        assert!(is_local_endpoint("http://127.0.0.1:8080"));
        assert!(is_local_endpoint("http://10.0.0.5"));
        assert!(is_local_endpoint("http://172.16.3.4"));
        assert!(is_local_endpoint("http://192.168.1.1"));
        assert!(is_local_endpoint("http://[::1]:8080"));
        assert!(!is_local_endpoint("https://api.deepseek.com/v1"));
        assert!(!is_local_endpoint("not-a-url"));
        assert!(!is_local_endpoint(""));
    }

    /// 共享客户端超时配置断言：connect 10s / total 120s（R3.2.3 对话基线，收敛后统一）。
    /// reqwest 0.12 的 Client 无 timeout getter，改断言驱动 builder 的配置常量，
    /// 常量即构建 shared_llm_client 时唯一来源（见 SHARED_LLM_CLIENT 初始化）。
    #[test]
    fn test_shared_llm_client_timeout_config() {
        assert_eq!(LLM_CONNECT_TIMEOUT_SECS, 10);
        assert_eq!(LLM_TOTAL_TIMEOUT_SECS, 120);
    }

    /// build_llm_client 保留 Result 签名（compaction/dream_writer/rpc 三个调用点零改动），
    /// 恒返回共享客户端 clone（Ok）。YELI_PROXY 是否设置都不影响构建成功。
    #[test]
    fn test_build_llm_client_returns_shared_client() {
        let _client = build_llm_client().expect("build_llm_client should always succeed now");
    }

    /// 代理应用路径：合法 URL 构建成功；非法 URL 不 panic、不吞错断裂，客户端仍可构建
    /// （对应「YELI_PROXY 设了但非法时不能静默吞掉」约束的降级行为）。
    /// 注意：reqwest 0.12 无代理 getter，无法直接断言代理已生效/被忽略，仅做构建烟测。
    #[test]
    fn test_apply_proxy_valid_and_invalid() {
        let _ok = apply_proxy(reqwest::Client::builder(), Some("http://127.0.0.1:7897"))
            .build()
            .expect("valid proxy must build");

        let _ignored = apply_proxy(reqwest::Client::builder(), Some("://not-a-proxy"))
            .build()
            .expect("invalid proxy must not break client build");

        // 未设置代理：原样构建
        let _none = apply_proxy(reqwest::Client::builder(), None)
            .build()
            .expect("no-proxy builder must build");
    }

    // ── send_non_stream_completion 配套（纯函数）──

    fn non_stream_request(provider: &str) -> ChatRequest {
        use crate::ai_chat::types::ChatMessage;
        ChatRequest {
            session_id: "s1".into(),
            messages: vec![ChatMessage {
                role: "user".into(),
                content: "拆解任务".into(),
            }],
            system_prompt: String::new(),
            provider: ProviderConfig {
                id: "p1".into(),
                name: "p1".into(),
                provider: provider.into(),
                base_url: "http://127.0.0.1:1".into(),
                model_name: "m".into(),
                api_key: String::new(),
                temperature: None,
                thinking_level: None,
                max_tokens: None,
            },
            tools: vec![],
            workspace_path: String::new(),
            temperature: None,
            round: 0,
            request_id: "req-1".into(),
            turn_kind: crate::ai_chat::types::TurnKind::Normal,
            tools_curated: false,
            agent_mode: Default::default(),
            subject: String::new(),
        }
    }

    #[test]
    fn test_build_non_stream_body_openai_has_stream_false_and_max_tokens() {
        let req = non_stream_request("openai");
        let body = build_non_stream_body(&req, false, 1500);
        assert_eq!(body["stream"], false);
        assert_eq!(body["max_tokens"], 1500);
        assert_eq!(body["model"], "m");
        assert_eq!(body["messages"][0]["role"], "user");
    }

    #[test]
    fn test_build_non_stream_body_anthropic_extracts_system_block() {
        use crate::ai_chat::types::ChatMessage;
        let mut req = non_stream_request("anthropic");
        req.messages.insert(
            0,
            ChatMessage {
                role: "system".into(),
                content: "persona".into(),
            },
        );
        let body = build_non_stream_body(&req, true, 800);
        assert_eq!(body["stream"], false);
        assert_eq!(body["max_tokens"], 800);
        // system 块提取到顶层 system；messages 只留 user
        assert_eq!(body["system"][0]["text"], "persona");
        assert_eq!(body["messages"][0]["role"], "user");
    }

    #[test]
    fn test_extract_completion_text_openai() {
        let body = r#"{"choices":[{"message":{"content":"\n{\"steps\":[{\"title\":\"a\"}]}"}}]}"#;
        let text = extract_completion_text(body, false);
        assert!(text.contains("steps"), "text={text}");
    }

    #[test]
    fn test_extract_completion_text_anthropic() {
        let body = r#"{"content":[{"type":"text","text":"{\"steps\":[]}"}]}"#;
        let text = extract_completion_text(body, true);
        assert!(text.contains("steps"), "text={text}");
    }

    #[test]
    fn test_extract_completion_text_invalid_falls_back_to_raw() {
        let body = "not-json";
        assert_eq!(extract_completion_text(body, false), body);
    }
}
