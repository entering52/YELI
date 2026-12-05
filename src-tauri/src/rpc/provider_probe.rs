//! Provider 连通性 / 模型列表探测的辅助函数。
//!
//! 自 `rpc.rs` 原样拆出（零行为变更）：函数体逐字搬迁。

use super::config_unavailable;
use crate::config::ConfigManager;
use crate::error::{AppError, ErrorPayload};
use serde_json::Value;
use tauri::Manager;

/// B5（回归修复 2026-08-06）：ProviderTestConnection 的 base_url 格式校验。
/// 上一轮 B5 把回环/私网一刀切拒绝，误伤了内置 Ollama 预设
/// （AiProviderSettings.vue:15 `http://localhost:11434/v1`）——「测试连通性」必然失败。
///
/// 修复：**放行用户自配置端点指向 loopback 与 RFC1918 私网**（Ollama/本地推理，
/// 这是自配置端点，SSRF 面收敛可接受），保留 scheme 与格式校验，继续拒绝：
/// - 非 http/https scheme
/// - 空主机 / 畸形 URL（parse 失败）
/// - 无法路由的保留地址（链路本地 169.254/fe80::、未指定 0.0.0.0/::、广播 255.255.255.255，
///   IPv6 unique-local fc00::/7）——这些不是合法 LLM 端点
pub(super) fn validate_llm_base_url(base_url: &str) -> Result<(), String> {
    let url = reqwest::Url::parse(base_url).map_err(|e| format!("base_url 不是合法 URL: {e}"))?;
    match url.scheme() {
        "http" | "https" => {}
        s => return Err(format!("base_url scheme 必须是 http/https，当前: {s}")),
    }
    let host = url.host_str().unwrap_or("");
    if host.is_empty() {
        return Err("base_url 缺少主机".into());
    }
    // host_str() 对 IPv6 字面量带方括号（[::1]），去括号后再解析
    let ip_host = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = ip_host.parse::<std::net::IpAddr>() {
        let blocked = match ip {
            std::net::IpAddr::V4(v4) => {
                // 放行 loopback（127.0.0.0/8）与 RFC1918 私网（10/8, 172.16/12, 192.168/16）
                v4.is_link_local() // 169.254/16
                    || v4.is_unspecified() // 0.0.0.0
                    || v4.is_broadcast() // 255.255.255.255
            }
            std::net::IpAddr::V6(v6) => {
                // 放行 ::1；仍拒绝无法路由的 IPv6 保留地址
                v6.is_unspecified() // ::
                    || v6.is_unique_local() // fc00::/7
                    || v6.is_unicast_link_local() // fe80::/10
            }
        };
        if blocked {
            return Err(format!("base_url 不允许指向保留/链路本地地址: {host}"));
        }
    }
    Ok(())
}

/// 探测链路盯点日志：数据每经过一步即输出到 Console（yeli-broadcast-log），
/// emit_log 内部 sanitize_log_message 二次脱敏，且此处绝不打印 api_key 明文。
pub(super) fn probe_log<R: tauri::Runtime>(app: &tauri::AppHandle<R>, level: &str, msg: &str) {
    crate::emit_log(app, level, "ProviderProbe", msg);
}

/// LLM 出站请求鉴权头：Anthropic → x-api-key + version；OpenAI 兼容 → Bearer。
/// 空 key（本地端点免鉴权）不加头。
pub(super) fn apply_llm_auth(
    req: reqwest::RequestBuilder,
    is_anthropic: bool,
    key: &str,
) -> reqwest::RequestBuilder {
    if is_anthropic {
        req.header("x-api-key", key)
            .header("anthropic-version", "2023-06-01")
    } else if !key.is_empty() {
        req.header("Authorization", format!("Bearer {key}"))
    } else {
        req
    }
}

/// ProviderTestConnection / ProviderListModels 共用前置管道（合并两 handler 的重复数据流）：
/// wire 入参 → base_url 校验 → key 解析 → client 构建，每步盯点日志。
pub(super) enum ProbePrep {
    Ready {
        client: reqwest::Client,
        key: String,
        is_anthropic: bool,
    },
    /// 用户可修复错误（畸形 URL / 缺 key）→ handler 转 ok:false 直达呈现。
    /// kind 与 classify_probe_failure 同域（2026-08-26 上架体验：错误必须说清楚哪里错）。
    Invalid { kind: &'static str, message: String },
}

pub(super) fn prepare_llm_probe<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    base_url: &str,
    api_key: &str,
    provider_id: Option<&str>,
    provider: &str,
    model_name: Option<&str>,
) -> Result<ProbePrep, ErrorPayload> {
    // 步骤 1：wire 入参落地（key 只输出来源，不输出值）
    probe_log(
        app,
        "info",
        &format!(
            "收到请求: base_url={base_url}, provider={provider}, provider_id={provider_id:?}, model={model_name:?}, key={}",
            if api_key.is_empty() { "后端解析" } else { "输入框直传" }
        ),
    );
    // 步骤 2：base_url 格式校验（防 SSRF）
    if let Err(msg) = validate_llm_base_url(base_url) {
        probe_log(app, "warn", &format!("base_url 校验失败: {msg}"));
        return Ok(ProbePrep::Invalid {
            kind: "base_url",
            message: format!(
                "Base URL 问题：{msg}。请检查地址格式（如 https://api.deepseek.com/v1）。"
            ),
        });
    }
    probe_log(app, "info", "base_url 校验通过");
    // 步骤 3：key 解析（provider_id 精确命中已保存引擎；命中详情见 resolve_llm_api_key 内日志）
    let key = match resolve_llm_api_key(app, api_key, provider_id, provider, base_url) {
        Ok(k) => k,
        // AUTH_ERROR（缺 key/key 链读取失败）→ ok:false 呈现；
        // CONFIG_UNAVAILABLE（配置存储不可用）→ 保持 Err 走前端降级通道
        Err(e) if e.code == "AUTH_ERROR" => {
            probe_log(app, "warn", &format!("key 解析失败: {}", e.message));
            return Ok(ProbePrep::Invalid {
                kind: "api_key",
                message: format!("API Key 问题：{}", e.message),
            });
        }
        Err(e) => return Err(e),
    };
    probe_log(
        app,
        "info",
        &format!(
            "key 解析: {}",
            if key.is_empty() {
                "空（本地端点免鉴权）"
            } else {
                "已取得"
            }
        ),
    );
    // 步骤 4：构建出站 client（30s 超时）
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| AppError::Internal(e.to_string()))?;
    Ok(ProbePrep::Ready {
        client,
        key,
        is_anthropic: crate::ai_chat::provider::is_anthropic(provider),
    })
}

/// key 解析的 provider 定位（纯函数，可单测）：
/// 1. provider_id 精确匹配（新 wire，编辑已保存引擎的主路径——多同类型引擎间唯一）；
///    匹配不到**不回退**类型匹配（新建引擎不得误用同类型旧引擎的 key）。
/// 2. 仅当未传 provider_id（旧 wire）才按 provider（类型名或历史 id）回退取第一个匹配。
pub(super) fn find_provider_for_key<'a>(
    providers: &'a [crate::ai_chat::types::ProviderConfig],
    provider_id: Option<&str>,
    provider: &str,
) -> Option<&'a crate::ai_chat::types::ProviderConfig> {
    match provider_id {
        Some(id) => providers.iter().find(|p| p.id == id),
        None => providers
            .iter()
            .find(|p| p.id == provider || p.provider == provider),
    }
}

/// 解析 LLM API key：前端显式传入（新增/编辑未保存时输入框的值）仅本次请求内存使用；
/// 为空时按 provider_id 精确匹配已保存配置（key 不经前端回传，编辑已保存引擎的主路径），
/// 仅当未传 provider_id（旧 wire）才回退按 provider 类型名匹配。
/// ProviderTestConnection / ProviderListModels 共用。
///
/// 回归修复（2026-08-25 用户报 401 AuthenticationRequired）：
/// 旧逻辑按类型名取第一个匹配，多个同类型引擎（如多个自定义中转）时拿错 key；
/// 匹配不到时静默返回空 key 出站 → 远端 401 且无从排查。现在：
/// - 传了 provider_id 但匹配不到 → 不回退类型匹配（新建引擎不得误用同类型旧引擎的 key），
///   本地端点（Ollama 等）放行空 key，公网端点返回明确的中文指引错误；
/// - 仅类型名匹配不到（旧 wire）→ 同样按端点性质分流，不再静默空 key。
pub(super) fn resolve_llm_api_key<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    api_key: &str,
    provider_id: Option<&str>,
    provider: &str,
    base_url: &str,
) -> Result<String, ErrorPayload> {
    if !api_key.is_empty() {
        return Ok(api_key.to_string());
    }
    let Some(cfg) = app.try_state::<ConfigManager<R>>() else {
        return Err(config_unavailable());
    };
    // 鉴权类错误统一 AUTH_ERROR + 完整中文指引：
    // - 不走 AppError::Config(...).to_payload()（会把消息剥成笼统的"配置错误"）；
    // - 不用 CONFIG_UNAVAILABLE 码（那是"配置存储不可用"降级态专用码，前端据此降级、
    //   触发全局降级横幅并吞掉真实原因）。通用 CONFIG_ERROR 同样不合适：语义是"配置/参数
    //   错误"，与"缺 API key"这种需要用户按指引补 key 的场景不符。
    let auth_err = |msg: String| ErrorPayload {
        code: "AUTH_ERROR".into(),
        message: msg.clone(),
        retryable: false,
        detail: Some(msg),
    };
    match find_provider_for_key(&cfg.get_providers(), provider_id, provider) {
        Some(p) => {
            let matched_id = p.id.clone();
            crate::ai_chat::provider::resolve_api_key(p)
                .inspect(|_| {
                    probe_log(app, "info", &format!("命中已保存引擎: id={matched_id}"));
                })
                .map_err(|e| auth_err(format!("API Key 解析失败: {}", e.message)))
        }
        None => {
            if crate::ai_chat::provider::is_local_endpoint(base_url) {
                Ok(String::new())
            } else {
                probe_log(app, "warn", "未命中任何已保存引擎，且端点非本地");
                Err(auth_err(
                    "未找到该引擎的 API Key：请在「鉴权密钥」输入框填写后重试，或先保存配置再测试"
                        .into(),
                ))
            }
        }
    }
}

/// 解析 /models 响应中的模型 ID 列表。
/// 兼容 OpenAI/DeepSeek/中转/Ollama(OpenAI 兼容层) 的 `{"data":[{"id":"..."}]}`
/// 与 Ollama 原生 `{"models":[{"name":"..."}]}` 两种格式；排序去重后返回。
pub(super) fn parse_model_ids(body: &str) -> Vec<String> {
    let Ok(v) = serde_json::from_str::<Value>(body) else {
        return Vec::new();
    };
    let mut ids: Vec<String> = Vec::new();
    if let Some(arr) = v.get("data").and_then(Value::as_array) {
        for item in arr {
            if let Some(id) = item.get("id").and_then(Value::as_str) {
                ids.push(id.to_string());
            }
        }
    }
    if ids.is_empty() {
        if let Some(arr) = v.get("models").and_then(Value::as_array) {
            for item in arr {
                if let Some(name) = item.get("name").and_then(Value::as_str) {
                    ids.push(name.to_string());
                }
            }
        }
    }
    ids.sort();
    ids.dedup();
    ids
}

/// 连通性探测失败分类（2026-08-26 上架体验）：错误必须说清楚是哪里出了问题，
/// 而不是甩一串 HTTP 原文。前端按 errorKind 弹窗呈现，message 自带分类前缀与修复指引。
/// kind 域：`network`（网络/DNS/超时/拒连）、`api_key`（鉴权/额度）、`base_url`（URL 格式
/// 或接口路径 404）、`model`（服务端不认识该模型）、`server`（5xx）、`unknown`（其余）。
pub(super) fn classify_probe_failure(
    send_err: Option<&reqwest::Error>,
    status: Option<u16>,
    body: &str,
) -> (&'static str, String) {
    // 阶段一：请求未发出（send 失败）——网络层
    if let Some(e) = send_err {
        if e.is_timeout() {
            return (
                "network",
                "网络问题：请求超时（30 秒无响应）。请检查网络连接、代理设置，或稍后重试。".into(),
            );
        }
        if e.is_connect() {
            return (
                "network",
                format!("网络问题：无法建立连接（{e}）。请检查网络是否可达、Base URL 主机名是否正确、本地服务（如 Ollama）是否已启动。"),
            );
        }
        return (
            "network",
            format!("网络问题：请求发送失败（{e}）。请检查网络连接与代理设置。"),
        );
    }
    let Some(code) = status else {
        return (
            "unknown",
            "请求失败：未收到 HTTP 状态码（连接被中断或响应异常）。".into(),
        );
    };
    // 响应体是否明确指向「模型不存在/非法」（跨服务商措辞启发式：deepseek "Model Not Exist"、
    // openai "model_not_found"、anthropic "model: not_found"、中转 "does not exist" 等）
    let lower = body.to_ascii_lowercase();
    let body_hints_model = !lower.is_empty()
        && lower.contains("model")
        && ["not", "invalid", "unknown", "exist", "found"]
            .iter()
            .any(|k| lower.contains(k));
    let (kind, msg): (&'static str, String) = match code {
        401 | 403 => (
            "api_key",
            format!("API Key 问题：服务器拒绝鉴权（HTTP {code}）。请检查 API Key 是否正确、是否属于该服务商、账户是否有访问权限。"),
        ),
        402 => (
            "api_key",
            "API Key 问题：账户欠费（HTTP 402）。请到服务商控制台查看余额并充值。".into(),
        ),
        429 => (
            "api_key",
            "API Key 问题：请求被限流（HTTP 429）。可能是额度用尽或请求过于频繁，请稍后重试或检查账户额度。".into(),
        ),
        404 if body_hints_model => (
            "model",
            format!("模型名称问题：服务端不认识该模型（HTTP {code}）。请检查 Model 代码拼写，或点「获取模型」查看可用列表。"),
        ),
        404 => (
            "base_url",
            "Base URL 问题：接口路径返回 404。请检查 Base URL 是否正确——OpenAI 兼容服务通常以 /v1 结尾，注意路径段勿重复或缺失。".into(),
        ),
        400 | 422 if body_hints_model => (
            "model",
            format!("模型名称问题：服务端拒绝该模型参数（HTTP {code}）。请检查 Model 代码拼写，或点「获取模型」查看可用列表。"),
        ),
        400 | 422 => (
            "unknown",
            format!("请求被服务端拒绝（HTTP {code}）。请检查各字段取值是否被该服务商支持。"),
        ),
        500..=599 => (
            "server",
            format!("服务端问题：对方服务器错误（HTTP {code}）。请稍后重试，或暂时切换其他引擎。"),
        ),
        _ => ("unknown", format!("请求失败（HTTP {code}）。")),
    };
    (kind, msg)
}

/// 服务端原始响应摘要（截断 200 字符），拼在分类消息后供深入排查。
pub(super) fn probe_detail(body: &str) -> String {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut s: String = trimmed.chars().take(200).collect();
    if trimmed.chars().count() > 200 {
        s.push('…');
    }
    format!("\n\n服务端原始返回：{s}")
}
