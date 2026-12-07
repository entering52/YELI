//! IM 渠道类型层（原对齐前端 `types.ts`，阶段四 Commit 1 下沉；前端 `src/core/im/` 已删除，本文件是唯一实现）。
//!
//! - 渠道标识是开放字符串：新平台只需实现 [`ImChannelAdapter`] 并在 manager 注册，
//!   核心（router / pairing / manager）不出现平台分支。
//! - 配置装配（凭证读取/恢复）下沉到 `ImChannelAdapter::boot(ctx)`；
//! - 交互式登录（扫码等）抽象为 [`LoginCapableAdapter`]，经通用事件驱动。
//!
//! 本模块只含类型与 trait，不含运行时逻辑；Tauri 相关的实现（事件发射、配置读写）
//! 在 manager / router 的宿主适配层里，保证 router 可以脱离 Tauri 单测。

use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{ImChannelSecrets, ImChannelStatus, ImConfig};

/// 渠道标识：开放字符串（如 `qq` / `wechat` / 未来的 `telegram`）。
pub type ImChannelId = String;

/// 入站消息内容类型（线格式小写，与前端 `contentType` 一致）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImContentType {
    Text,
    Image,
    Voice,
    File,
    Video,
}

/// 渠道入站消息。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InboundImMessage {
    pub channel: ImChannelId,
    pub external_user_id: String,
    pub external_conversation_id: String,
    pub content_type: ImContentType,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub media_url: Option<String>,
    /// 平台原始载荷（被动回复令牌等渠道私有字段从这里提取）
    #[serde(default)]
    pub raw: Value,
    /// 接收时间（Unix 毫秒）
    pub received_at: i64,
}

/// 出站富媒体（`send_sticker` 的 QQ 表情）：字节 base64 直传，由适配器走平台上传链路。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutboundImMedia {
    pub file_name: String,
    pub data_base64: String,
}

/// 渠道出站消息。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutboundImMessage {
    pub channel: ImChannelId,
    pub external_user_id: String,
    pub external_conversation_id: String,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub media: Option<OutboundImMedia>,
    #[serde(default)]
    pub reply_token: Option<String>,
}

/// 单次发送结果（对齐前端 `{ ok, error? }`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImSendOutcome {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl ImSendOutcome {
    pub fn success() -> Self {
        Self {
            ok: true,
            error: None,
        }
    }

    pub fn failure(error: impl Into<String>) -> Self {
        Self {
            ok: false,
            error: Some(error.into()),
        }
    }
}

/// 交互式登录（扫码等）发起后返回的登录凭据展示信息。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginPrompt {
    /// 展示给用户的登录提示（如二维码图片 URL）
    pub prompt_url: String,
    /// 轮询登录状态所需的平台载荷（如微信 qrcode token），`poll_login` 时回传
    #[serde(default)]
    pub payload: Value,
}

/// 需要用户补充输入（如微信配对验证码）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginNeedInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

/// 交互式登录单次轮询结果（渠道无关）：确认 / 需用户补充输入 / 提示已自动刷新。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginPollOutcome {
    pub confirmed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub need_input: Option<LoginNeedInput>,
    /// 原提示已失效并自动刷新（如二维码过期换码）：前端需用新 `prompt_url` 替换展示并继续轮询
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refreshed_prompt: Option<LoginPrompt>,
}

/// 入站消息回调（适配器 → router）。同步闭包：由接收方自行 spawn 异步处理。
pub type InboundHandler = Arc<dyn Fn(InboundImMessage) + Send + Sync>;
/// 渠道状态跃迁回调（适配器 → manager，事件总线单一归属 manager）。
pub type StatusHandler = Arc<dyn Fn(ImChannelStatus) + Send + Sync>;

/// 渠道启动上下文（manager 注入到 `adapter.boot`）：
/// - `config` / `secrets`：既有平台的结构化配置与凭证；
/// - `get` / `persist`：通用配置读写（新平台按 `im.<channel>.*` 键约定直读直写）。
pub trait ImBootContext: Send + Sync {
    fn config(&self) -> ImConfig;
    fn secrets(&self) -> ImChannelSecrets;
    fn get(&self, key: &str) -> Option<Value>;
    fn persist(&self, key: &str, value: Value) -> Result<(), String>;
}

/// 事件出口抽象（router / pairing 经此广播 `im://*`），生产实现包 `AppHandle::emit`，
/// 测试实现记录调用。
pub trait ImEventSink: Send + Sync {
    fn emit(&self, event: &str, payload: Value);
}

/// 渠道适配器（QQ / 微信 / 未来渠道）。
#[async_trait]
pub trait ImChannelAdapter: Send + Sync {
    fn channel_id(&self) -> &str;
    /// 展示名（会话标题/日志用），如 `QQ` / `微信`
    fn label(&self) -> &str;
    /// 装配配置并启动：从 ctx 读取自身配置与凭证、恢复会话状态、拉起连接。
    /// 凭证不全时返回 `Ok(false)`（跳过启动，不算错误）；启动失败返回 `Err`（由调用方反馈）。
    /// `ctx` 是 `Arc`：适配器的后台任务（长轮询/重连）需要在 boot 返回后继续持久化游标与凭据。
    async fn boot(&self, ctx: Arc<dyn ImBootContext>) -> Result<bool, String>;
    async fn stop(&self);
    fn status(&self) -> ImChannelStatus;
    fn on_message(&self, handler: InboundHandler);
    async fn send(&self, msg: OutboundImMessage) -> ImSendOutcome;
    /// 可选：从入站消息 raw 中提取被动回复令牌（QQ 的 msg_id / 微信的 contextToken）
    fn extract_reply_token(&self, _raw: &Value) -> Option<String> {
        None
    }
    /// 可选：渠道已登录账号的外部用户 ID（扫码/授权登录者本人）。
    /// manager 在 boot 后据此自动绑定 owner（仅未绑定时，不覆盖手动配置）。
    fn login_account_id(&self) -> Option<String> {
        None
    }
    /// 可选：注入事件出口（如微信会话过期时广播 `im://login-required`）。
    /// manager 在创建适配器后立即调用；不需要主动广播的渠道忽略即可。
    fn set_event_sink(&self, _sink: Arc<dyn ImEventSink>) {}
    /// 可选：订阅渠道状态跃迁。渠道内部的状态变化经此回调上报，
    /// 由 manager 统一转 `im://status-changed`——渠道不自行 emit。
    fn on_status_change(&self, _handler: StatusHandler) {}
    /// 支持交互式登录的渠道返回自身的登录视图；其余返回 `None`。
    fn as_login_capable(&self) -> Option<&dyn LoginCapableAdapter> {
        None
    }
}

/// 支持交互式登录（扫码/授权链接等）的渠道。
#[async_trait]
pub trait LoginCapableAdapter: Send + Sync {
    async fn login(&self) -> Result<LoginPrompt, String>;
    async fn poll_login(&self, prompt: &LoginPrompt) -> Result<LoginPollOutcome, String>;
    /// 可选：提交交互式登录的补充输入（如微信配对验证码），由后续 `poll_login` 轮询携带消费
    fn submit_login_input(&self, _input: &str) {}
}

/// 按渠道字段读取 `enabled`（新平台在 `ImConfig` 同构追加字段并在此补一行即可被发现）。
pub fn is_channel_enabled(cfg: &ImConfig, channel_id: &str) -> bool {
    match channel_id {
        "qq" => cfg.qq.enabled,
        "wechat" => cfg.wechat.enabled,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_type_wire_is_lowercase() {
        let v = serde_json::to_value(ImContentType::Voice).unwrap_or(Value::Null);
        assert_eq!(v, Value::String("voice".into()));
        let back: Result<ImContentType, _> = serde_json::from_value(Value::String("video".into()));
        assert_eq!(back.ok(), Some(ImContentType::Video));
    }

    #[test]
    fn inbound_message_wire_is_camel_case() {
        let msg = InboundImMessage {
            channel: "qq".into(),
            external_user_id: "u1".into(),
            external_conversation_id: "c1".into(),
            content_type: ImContentType::Text,
            text: Some("hi".into()),
            media_url: None,
            raw: serde_json::json!({ "id": "m1" }),
            received_at: 42,
        };
        let v = serde_json::to_value(&msg).unwrap_or(Value::Null);
        assert_eq!(v["externalUserId"], "u1");
        assert_eq!(v["externalConversationId"], "c1");
        assert_eq!(v["contentType"], "text");
        assert_eq!(v["receivedAt"], 42);
        assert!(v.get("external_user_id").is_none());
    }

    #[test]
    fn send_outcome_omits_error_on_success() {
        let ok = serde_json::to_value(ImSendOutcome::success()).unwrap_or(Value::Null);
        assert_eq!(ok, serde_json::json!({ "ok": true }));
        let bad = ImSendOutcome::failure("boom");
        assert!(!bad.ok);
        assert_eq!(bad.error.as_deref(), Some("boom"));
    }

    #[test]
    fn login_poll_outcome_defaults_and_camel_case() {
        let out = LoginPollOutcome {
            confirmed: false,
            need_input: Some(LoginNeedInput {
                hint: Some("输入验证码".into()),
            }),
            refreshed_prompt: Some(LoginPrompt {
                prompt_url: "https://x/qr.png".into(),
                payload: serde_json::json!({ "qrcode": "t" }),
            }),
        };
        let v = serde_json::to_value(&out).unwrap_or(Value::Null);
        assert_eq!(v["needInput"]["hint"], "输入验证码");
        assert_eq!(v["refreshedPrompt"]["promptUrl"], "https://x/qr.png");
        let empty = serde_json::to_value(LoginPollOutcome::default()).unwrap_or(Value::Null);
        assert_eq!(empty, serde_json::json!({ "confirmed": false }));
    }

    #[test]
    fn channel_enabled_follows_config_fields() {
        let mut cfg = ImConfig::default();
        assert!(!is_channel_enabled(&cfg, "qq"));
        cfg.qq.enabled = true;
        assert!(is_channel_enabled(&cfg, "qq"));
        assert!(!is_channel_enabled(&cfg, "wechat"));
        cfg.wechat.enabled = true;
        assert!(is_channel_enabled(&cfg, "wechat"));
        assert!(!is_channel_enabled(&cfg, "telegram"), "未知渠道一律未启用");
    }
}
