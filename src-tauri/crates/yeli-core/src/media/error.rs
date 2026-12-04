// 媒体生成 — 错误归一化
// 职责: 把各家错误体收敛成一个带 code / kind / retryable 的 MediaError，保证
//       **没有任何一条退化成把原始 JSON 甩给用户**（设计稿 R3/A5 的核心诉求）。
//
// 为什么不复用 stream.rs 的 classify_error：
//   1. `extract_error_message`（ai_chat/stream.rs:1331-1336）只认 `error.message`，
//      实测 Agnes 有整批响应是 `{code,message,data}` 无 error 对象（V10/V12）——
//      走它会落到 `body.to_string()`，用户看到裸 JSON。
//   2. 它按 HTTP 状态码分类，`s >= 500 => ProviderInternal`（stream.rs:1325），
//      于是 503 `video_queue_full`（**可退避重试的容量问题**）被误判成供应商故障。
//   3. 它是 `pub(crate)`/private 且服务 LLM 语义，改它会把媒体侧的关注点漏进对话链路。
//   → 设计稿 R3/R4 的结论「媒体侧自建、不污染全局」成立，本文件就是这个自建。

use serde::Serialize;
use serde_json::Value;
use std::fmt;

use super::paths::{lookup_code, lookup_str};
// 中文安全截断（按 char 不按 byte）；被截断时追加省略号，总长不超过 `max_chars + 1`。
use crate::runtime::history::truncate_str as clip;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaErrorKind {
    /// 401/403 或 code 指示鉴权
    Auth,
    /// 参数/形状不对（400/404/422 一类），**重试无意义**
    InvalidRequest,
    /// 限流（429）
    RateLimited,
    /// 队列满载（实测 Agnes 503 video_queue_full）——语义上「等一下就有」，
    /// 与 RateLimited 同为可退避，但**文案要不同**（用户能理解"排队"与"你太快了"的差别）
    QueueFull,
    /// 任务不存在/已过期
    NotFound,
    /// 任务终态失败（轮询拿到 failed）
    TaskFailed,
    /// 该供应商不支持这个 capability（**发起前**判定）
    Unsupported,
    /// 配置缺失（base_url/key/model 未填齐）
    NotConfigured,
    /// 本地超时
    Timeout,
    /// 传输层失败（DNS/连接/TLS）
    Transport,
    /// 2xx 但提取不到任何资产
    EmptyResult,
    /// 预算闸拦截
    Budget,
    /// 用户取消
    Cancelled,
    /// 兜底：保留原文但不假装知道原因
    Unknown,
}

impl MediaErrorKind {
    /// 是否值得退避重试。**只有这两类**——其余重试是浪费额度或掩盖真错误。
    pub fn is_backoff_retryable(self) -> bool {
        matches!(self, Self::RateLimited | Self::QueueFull)
    }

    pub fn retry_hint(self) -> &'static str {
        match self {
            Self::QueueFull => "供应商队列满载，稍后再试",
            Self::RateLimited => "触发限流，稍后再试",
            Self::Auth => "密钥无效或已过期，请检查设置里的 API Key",
            Self::NotConfigured => "供应商配置不完整",
            Self::Unsupported => "当前供应商不支持这个能力",
            Self::Timeout => "请求超时",
            Self::EmptyResult => "供应商返回成功但没有图片/视频",
            Self::Budget => "已超出媒体生成预算",
            Self::Cancelled => "已取消",
            _ => "生成失败",
        }
    }
}

/// 归一化后的媒体错误。`Display` 输出**可直接展示给用户**的一句话。
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaError {
    pub kind: MediaErrorKind,
    pub message: String,
    /// 供应商原始 code（`video_queue_full` / `invalid_request` / `"404"`）。
    /// 与 kind 分开保留：kind 给我们自己的分支用，code 给用户排查和跨轮比对用。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    pub retryable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
}

impl fmt::Display for MediaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.code {
            Some(c) => write!(f, "{}（{c}）", self.message),
            None => write!(f, "{}", self.message),
        }
    }
}

impl MediaError {
    pub fn new(kind: MediaErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            code: None,
            retryable: kind.is_backoff_retryable(),
            status: None,
        }
    }
    pub fn unsupported(what: impl Into<String>) -> Self {
        Self::new(MediaErrorKind::Unsupported, what)
    }
    pub fn not_configured(what: impl Into<String>) -> Self {
        Self::new(MediaErrorKind::NotConfigured, what)
    }
}

/// 错误体里 code 的候选路径。顺序即优先级（实测四形态都能命中）。
const CODE_PATHS: &[&str] = &["error.code", "code", "error.type", "error_code"];
/// 错误体里 message 的候选路径。
const MESSAGE_PATHS: &[&str] = &[
    "error.message",
    "message",
    "error.msg",
    "msg",
    "error",
    "detail",
    "failure_reason",
];
/// 展示给用户的错误消息上限（按 char）。
const MAX_MESSAGE_CHARS: usize = 280;

/// code 词表：明确属于「容量/限流」的供应商 code。
/// 为什么不能只看状态码：503 既可能是队列满载（该退避）也可能是真故障（不该反复打）。
pub const QUEUE_FULL_CODES: &[&str] = &[
    "video_queue_full",
    "queue_full",
    "capacity_exceeded",
    "server_busy",
];
pub const RATE_LIMIT_CODES: &[&str] = &["rate_limit_exceeded", "too_many_requests", "throttled"];

/// 从**非 2xx 响应体**归一化出 MediaError。
/// `raw` 是响应体原文（用于 JSON 解析失败时兜底展示）。
pub fn normalize(status: u16, body: &Value, raw: &str) -> MediaError {
    let code = lookup_code_in(body);
    let message = message_of(body, raw);
    let code_lower = code.as_deref().unwrap_or("").to_ascii_lowercase();
    let msg_lower = message.to_ascii_lowercase();

    let kind = if QUEUE_FULL_CODES.iter().any(|c| code_lower == *c)
        || code_lower.contains("queue_full")
        || msg_lower.contains("queue is full")
        || msg_lower.contains("queue full")
    {
        MediaErrorKind::QueueFull
    } else if RATE_LIMIT_CODES.iter().any(|c| code_lower == *c) || status == 429 {
        // 429 优先按限流；设计稿 R11：Agnes 免费档十几次调用即 429
        MediaErrorKind::RateLimited
    } else if status == 401
        || status == 403
        || code_lower.contains("auth")
        || code_lower == "invalid_token"
    {
        MediaErrorKind::Auth
    } else if status == 404 || code_lower.contains("not_exist") || code_lower.contains("not_found")
    {
        MediaErrorKind::NotFound
    } else if status >= 500 {
        // 走到这里说明不是容量问题——真·供应商故障。仍标 retryable：
        // 5xx 短暂故障重试一次是合理的，但**轮询侧**会用独立上限防止无限打。
        MediaErrorKind::Transport
    } else {
        MediaErrorKind::InvalidRequest
    };

    MediaError {
        kind,
        message,
        code,
        retryable: kind.is_backoff_retryable() || status >= 500,
        status: Some(status),
    }
}

fn lookup_code_in(body: &Value) -> Option<String> {
    CODE_PATHS.iter().find_map(|p| lookup_code(body, p))
}

/// 按候选路径找可读消息；全落空时**截断原文**而不是抛整段 JSON。
/// 截断是必要的：错误体里可能含 request id / 上游供应商名，全量回显既刷屏又可能泄内部信息。
fn message_of(body: &Value, raw: &str) -> String {
    if let Some(s) = MESSAGE_PATHS.iter().find_map(|p| lookup_str(body, p)) {
        return clip(s, MAX_MESSAGE_CHARS);
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "供应商未返回错误详情".to_string();
    }
    clip(trimmed, MAX_MESSAGE_CHARS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A5′ 的四形态，全部来自 2026-09-24 真机一手响应（修订稿 §1 表）。
    #[test]
    fn shape_standard_openai_error_object() {
        // V9: images 字段不被支持
        let b = json!({"error":{"message":"images is not supported by text image queue (request id: 2026…)","type":"invalid_request","param":"","code":"invalid_request"}});
        let e = normalize(400, &b, &b.to_string());
        assert_eq!(e.kind, MediaErrorKind::InvalidRequest);
        assert_eq!(e.code.as_deref(), Some("invalid_request"));
        assert!(!e.retryable);
        assert!(e.message.starts_with("images is not supported"), "{e}");
    }

    #[test]
    fn shape_error_object_with_numeric_code() {
        // V11: 轮询路径 404，code 是数字
        let b = json!({"error":{"code":404,"message":"task not found (request id: 2026…)"}});
        let e = normalize(404, &b, &b.to_string());
        assert_eq!(e.kind, MediaErrorKind::NotFound);
        assert_eq!(e.code.as_deref(), Some("404"));
    }

    #[test]
    fn shape_error_object_with_empty_string_code() {
        // V14: 错 key。code 是**空串**，必须不污染 code 字段
        let b = json!({"error":{"code":"","message":"Invalid token (request id: 2026…)","type":"AgnesAI_error"}});
        let e = normalize(401, &b, &b.to_string());
        assert_eq!(e.kind, MediaErrorKind::Auth);
        assert_eq!(
            e.code.as_deref(),
            Some("AgnesAI_error"),
            "空串 code 要回落到 error.type"
        );
        assert_ne!(e.code.as_deref(), Some(""), "空 code 不得原样带出去");
        assert!(!e.retryable);
    }

    #[test]
    fn shape_flat_body_without_error_object() {
        // V10: 视频队列满载 —— 这条是设计稿 R3 点名的畸形体
        let b = json!({"code":"video_queue_full","message":"video queue is full, please retry later","data":null});
        let e = normalize(503, &b, &b.to_string());
        assert_eq!(
            e.kind,
            MediaErrorKind::QueueFull,
            "503+queue_full 不得判成供应商故障"
        );
        assert!(e.retryable);
        assert_eq!(e.code.as_deref(), Some("video_queue_full"));
        assert!(!e.message.contains('{'), "绝不能把原始 JSON 当消息: {e}");
    }

    #[test]
    fn flat_task_not_exist_is_not_found() {
        // V12: GET /v1/videos/{id} 的扁平体
        let b = json!({"code":"task_not_exist","message":"task not found","data":null});
        let e = normalize(400, &b, &b.to_string());
        assert_eq!(
            e.kind,
            MediaErrorKind::NotFound,
            "code 含 not_exist 时不该按状态码判 400"
        );
    }

    #[test]
    fn rate_limit_status_wins_over_body() {
        // V13: 轮询侧独立限流（429 too many video status queries）
        let b = json!({"error":{"code":429,"message":"too many video status queries"}});
        let e = normalize(429, &b, &b.to_string());
        assert_eq!(e.kind, MediaErrorKind::RateLimited);
        assert!(e.retryable);
    }

    #[test]
    fn true_server_error_is_transport_but_still_retryable_once() {
        let b = json!({"error":{"message":"bad gateway"}});
        let e = normalize(502, &b, &b.to_string());
        assert_eq!(e.kind, MediaErrorKind::Transport);
        assert!(e.retryable);
    }

    #[test]
    fn non_json_and_empty_bodies_never_leak_raw_json() {
        // 网关吐 HTML/纯文本时
        let html = "<html><body>502 Bad Gateway</body></html>";
        let e = normalize(502, &Value::Null, html);
        assert!(!e.message.is_empty());
        assert!(
            e.message.chars().count() <= 281,
            "超长原文必须截断: {}",
            e.message.len()
        );

        let e2 = normalize(500, &Value::Null, "   ");
        assert_eq!(e2.message, "供应商未返回错误详情");
    }

    #[test]
    fn truncation_is_utf8_safe() {
        let long_raw = "错误".repeat(300); // 每字符 3 byte，按 byte 切会 panic
        let e = normalize(400, &Value::Null, &long_raw);
        assert!(e.message.chars().count() <= 281);
        assert!(e.message.ends_with('…'));
    }

    #[test]
    fn only_capacity_errors_are_backoff_retryable() {
        assert!(MediaErrorKind::QueueFull.is_backoff_retryable());
        assert!(MediaErrorKind::RateLimited.is_backoff_retryable());
        for k in [
            MediaErrorKind::Auth,
            MediaErrorKind::InvalidRequest,
            MediaErrorKind::NotFound,
            MediaErrorKind::TaskFailed,
            MediaErrorKind::Unsupported,
            MediaErrorKind::EmptyResult,
        ] {
            assert!(!k.is_backoff_retryable(), "{k:?} 不该触发退避重试");
        }
    }

    #[test]
    fn every_kind_has_a_user_facing_hint() {
        for k in [
            MediaErrorKind::Auth,
            MediaErrorKind::InvalidRequest,
            MediaErrorKind::RateLimited,
            MediaErrorKind::QueueFull,
            MediaErrorKind::NotFound,
            MediaErrorKind::TaskFailed,
            MediaErrorKind::Unsupported,
            MediaErrorKind::NotConfigured,
            MediaErrorKind::Timeout,
            MediaErrorKind::Transport,
            MediaErrorKind::EmptyResult,
            MediaErrorKind::Budget,
            MediaErrorKind::Cancelled,
            MediaErrorKind::Unknown,
        ] {
            assert!(!k.retry_hint().is_empty());
        }
    }
}
