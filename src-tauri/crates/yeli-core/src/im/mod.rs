//! L3 Agent 核心层 — 即时通讯集成
//! 职责: IM 频道管理; 消息收发适配 (QQ/微信)
//! 规则: R3.10.1, R3.10.2, R8.6.4
//!
//! 阶段四（IM 网关逻辑下沉）：IM 运行时已整体在 Rust（原前端 `IMLifecycle` / `src/core/im/` 已删除）。
//! - `types`    渠道类型与 `ImChannelAdapter` trait（原对齐前端 `types.ts`，现为唯一实现）
//! - `dedup`    有界去重缓存 + TTL
//! - `pairing`  配对码挑战/确认 + owner 绑定持久化
//! - `markdown` 出站 Markdown → 纯文本
//! - `router`   每用户限流 / owner 鉴权 / 投递 SessionLoop / FIFO 回发
//! - `host`     router 的 Tauri 宿主适配（配置/落库/事件/RuntimeState）
//! - `ws`       QQ 网关 WebSocket URL 门禁（`validate_ws_url`，安全核心，勿放宽）
//!
//! 本文件保留跨 IPC 的类型层（回显配置 + 凭证回传）。

pub mod channels;
pub mod dedup;
pub mod host;
pub mod manager;
pub mod markdown;
pub mod pairing;
pub mod registry;
pub mod router;
pub mod types;
pub mod ws;

#[cfg(test)]
pub(crate) mod mock_net;
#[cfg(test)]
pub(crate) mod test_doubles;

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use ts_rs::TS;

use crate::config::ConfigManager;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ImChannelType {
    Qq,
    WeChat,
}

impl ImChannelType {
    pub fn as_str(&self) -> &'static str {
        match self {
            ImChannelType::Qq => "qq",
            ImChannelType::WeChat => "wechat",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            ImChannelType::Qq => "QQ",
            ImChannelType::WeChat => "微信",
        }
    }
}

impl std::fmt::Display for ImChannelType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub enum ImChannelStatus {
    Disconnected,
    Connecting,
    Connected,
    /// 断线后自动重连中
    Reconnecting,
    /// 启动/运行出错（原因见日志）
    Error,
}

impl ImChannelStatus {
    /// 线格式字符串（与 serde camelCase 与前端 `IMChannelStatus` 一致）
    pub fn as_str(&self) -> &'static str {
        match self {
            ImChannelStatus::Disconnected => "disconnected",
            ImChannelStatus::Connecting => "connecting",
            ImChannelStatus::Connected => "connected",
            ImChannelStatus::Reconnecting => "reconnecting",
            ImChannelStatus::Error => "error",
        }
    }
}

// ── 公开层：设置页回显 + owner 判定（R2.4.2：凭证值不出 Rust，只回传存在标志）──

#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", default)]
#[ts(export, rename_all = "camelCase")]
pub struct QqChannelConfig {
    pub enabled: bool,                 // im.qq.enabled
    pub app_id: String,                // im.qq.appId
    pub app_secret_exists: bool,       // im.qq.appSecret 非空
    pub bot_token_exists: bool,        // im.qq.botToken 非空
    pub sandbox: bool,                 // im.qq.sandbox
    pub owner_open_id: Option<String>, // im.qq.ownerOpenId
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", default)]
#[ts(export, rename_all = "camelCase")]
pub struct WeChatChannelConfig {
    pub enabled: bool,          // im.wechat.enabled
    pub bot_token_exists: bool, // im.wechat.botToken 非空（wechatLoggedIn 判定用）
    pub bot_id: String,         // im.wechat.botId
    pub user_id: String,        // im.wechat.userId
    #[ts(type = "number")] // u64 在线上是 JSON number（ts-rs 默认 bigint 与运行时不符）
    pub login_time: u64, // im.wechat.loginTime
    pub owner_ilink_user_id: Option<String>, // im.wechat.ownerIlinkUserId
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", default)]
#[ts(export, rename_all = "camelCase")]
pub struct ImConfig {
    pub qq: QqChannelConfig,
    pub wechat: WeChatChannelConfig,
}

impl ImConfig {
    /// 逐键读取，缺失键/类型不符一律回退默认值（限制#30）；exists 判定 = 凭证值非空
    pub fn load<R: tauri::Runtime>(cm: &ConfigManager<R>) -> Self {
        let b = |k: &str| cm.get::<bool>(k).unwrap_or_default();
        let s = |k: &str| cm.get::<String>(k).unwrap_or_default();
        let opt = |k: &str| cm.get::<Option<String>>(k).unwrap_or_default();
        Self {
            qq: QqChannelConfig {
                enabled: b("im.qq.enabled"),
                app_id: s("im.qq.appId"),
                app_secret_exists: !s("im.qq.appSecret").is_empty(),
                bot_token_exists: !s("im.qq.botToken").is_empty(),
                sandbox: b("im.qq.sandbox"),
                owner_open_id: opt("im.qq.ownerOpenId"),
            },
            wechat: WeChatChannelConfig {
                enabled: b("im.wechat.enabled"),
                bot_token_exists: !s("im.wechat.botToken").is_empty(),
                bot_id: s("im.wechat.botId"),
                user_id: s("im.wechat.userId"),
                login_time: cm.get::<u64>("im.wechat.loginTime").unwrap_or_default(),
                owner_ilink_user_id: opt("im.wechat.ownerIlinkUserId"),
            },
        }
    }
}

// ── 运行层：渠道适配器 boot 时从 Rust 内直读凭证/运行时状态（`TauriBootContext::secrets`）──
// 阶段四审计：旧「前端适配器」架构下凭证必须经 IPC 回传到前端（曾登记为 R2.4.2/R2.4.3 的 IM 域例外）；
// IM 网关下沉 Rust 后该例外已消失——本结构体**不再序列化给任何前端窗口**（`ImGetChannelSecrets` 命令、
// ts-rs 绑定、前端类型已全部移除），凭证只在 Rust 进程内流转。前端只拿得到掩码后的
// `ImConfig`（`*Exists` 标志）。serde 派生保留仅供测试往返。

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ImChannelSecrets {
    pub qq_app_secret: String,    // im.qq.appSecret
    pub qq_bot_token: String,     // im.qq.botToken
    pub wechat_bot_token: String, // im.wechat.botToken
    // B7 修复 (2026-08-06)：wechatSyncBuf 必须**始终序列化**。
    // 旧实现带 skip_serializing → 空游标/缺省被省略 → 重启后前端拿到 undefined →
    // ilinkClient 游标丢失 → 微信增量续拉漏增量/重放。空时序列化为合法空游标形态
    // （""，前端防御性读取由 Fix C 负责，Rust 侧保证 round-trip 完整）。
    // 说明：该字段是微信更新游标，非凭据；进回传面不会泄露 token/secret（R2.4.2 不受影响）。
    pub wechat_sync_buf: String, // im.wechat.syncBuf
    // 说明（与 syncBuf 同理，2026-09-11）：以下两项同样**非用户配置的凭据**，
    // 而是前端自产自用、重启后需回读以恢复出站路由的运行时状态。经此回传不增加
    // 前端已知信息量（值本就由前端从入站响应产生并写入），R2.4.2 不受影响。
    // 它们必须走本结构体而非 configGet：im.wechat.* 命中 SENSITIVE_KEY_PREFIXES，
    // rpc.rs 读侧 ConfigGet 对敏感前缀恒返回 Null（写侧豁免、读侧无——读/写不对称），
    // 走 configGet 会恒读回 null → baseUrl 恒落硬编码、contextTokens 永不恢复。
    /// 登录确认返回的 IDC baseurl（服务端下发的域名，需沿用而非硬编码）
    pub wechat_base_url: String, // im.wechat.baseUrl
    /// 按用户缓存的被动回复令牌（userId → contextToken）
    pub wechat_context_tokens: HashMap<String, String>, // im.wechat.contextTokens
}

impl ImChannelSecrets {
    pub fn load<R: tauri::Runtime>(cm: &ConfigManager<R>) -> Self {
        let s = |k: &str| cm.get::<String>(k).unwrap_or_default();
        Self {
            qq_app_secret: s("im.qq.appSecret"),
            qq_bot_token: s("im.qq.botToken"),
            wechat_bot_token: s("im.wechat.botToken"),
            wechat_sync_buf: s("im.wechat.syncBuf"),
            // 缺省/被清空（clearPersistedSession 写 null）→ unwrap_or_default 归空，
            // 与前端 `?? ''` / `?? {}` 的防御口径一致
            wechat_base_url: s("im.wechat.baseUrl"),
            wechat_context_tokens: cm
                .get::<HashMap<String, String>>("im.wechat.contextTokens")
                .unwrap_or_default(),
        }
    }
}

// ── 主动发送（im_send / send_sticker）──
//
// 阶段四 Commit 2：不再有 emit → hub 前端 → `im_send_result` 回执的往返链路；
// 工具层直接调 `manager::ImManager::send`。

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_IM_JSON: &str = r#"{
        "qq": {
            "enabled": true,
            "appId": "102000000",
            "appSecretExists": true,
            "botTokenExists": false,
            "sandbox": false,
            "ownerOpenId": "owner_open_1"
        },
        "wechat": {
            "enabled": true,
            "botTokenExists": true,
            "botId": "bot_1",
            "userId": "user_1",
            "loginTime": 1780000000000,
            "ownerIlinkUserId": null
        }
    }"#;

    #[test]
    fn im_config_serde_camel_case_roundtrip() {
        let cfg: ImConfig = serde_json::from_str(SAMPLE_IM_JSON).unwrap();
        assert!(cfg.qq.enabled);
        assert_eq!(cfg.qq.app_id, "102000000");
        assert!(cfg.qq.app_secret_exists, "非空 appSecret → exists=true");
        assert!(!cfg.qq.bot_token_exists, "空 botToken → exists=false");
        assert!(!cfg.qq.sandbox);
        assert_eq!(cfg.qq.owner_open_id.as_deref(), Some("owner_open_1"));
        assert!(cfg.wechat.bot_token_exists);
        assert_eq!(cfg.wechat.bot_id, "bot_1");
        assert_eq!(cfg.wechat.user_id, "user_1");
        assert_eq!(cfg.wechat.login_time, 1_780_000_000_000);
        assert!(cfg.wechat.owner_ilink_user_id.is_none(), "null → None");

        // camelCase 字段名断言（限制#30：TS 镜像依赖此形态）
        let json = serde_json::to_value(&cfg).unwrap();
        let qq = json["qq"].as_object().unwrap();
        assert!(qq.contains_key("appSecretExists"));
        assert!(qq.contains_key("botTokenExists"));
        assert!(qq.contains_key("ownerOpenId"));
        assert!(
            !qq.contains_key("app_secret_exists"),
            "不允许 snake_case 字段名"
        );
        let wechat = json["wechat"].as_object().unwrap();
        assert!(wechat.contains_key("botTokenExists"));
        assert!(wechat.contains_key("loginTime"));
        assert!(wechat.contains_key("ownerIlinkUserId"));
    }

    #[test]
    fn im_config_defaults_when_keys_missing() {
        // 空配置 → 全默认值（load() 的 unwrap_or_default 等价行为）
        let cfg: ImConfig = serde_json::from_value(serde_json::json!({})).unwrap();
        assert!(!cfg.qq.enabled);
        assert_eq!(cfg.qq.app_id, "");
        assert!(!cfg.qq.app_secret_exists);
        assert!(!cfg.qq.bot_token_exists);
        assert!(!cfg.qq.sandbox);
        assert!(cfg.qq.owner_open_id.is_none());
        assert!(!cfg.wechat.enabled);
        assert!(!cfg.wechat.bot_token_exists);
        assert_eq!(cfg.wechat.bot_id, "");
        assert_eq!(cfg.wechat.user_id, "");
        assert_eq!(cfg.wechat.login_time, 0);
        assert!(cfg.wechat.owner_ilink_user_id.is_none());
    }

    #[test]
    fn im_channel_secrets_serde_camel_case_roundtrip() {
        let sec: ImChannelSecrets = serde_json::from_value(serde_json::json!({
            "qqAppSecret": "s3cr3t",
            "qqBotToken": "",
            "wechatBotToken": "wx_token",
            "wechatSyncBuf": "sync_buf_1"
        }))
        .unwrap();
        assert_eq!(sec.qq_app_secret, "s3cr3t");
        assert_eq!(sec.qq_bot_token, "");
        assert_eq!(sec.wechat_bot_token, "wx_token");
        assert_eq!(sec.wechat_sync_buf, "sync_buf_1");

        let json = serde_json::to_value(&sec).unwrap();
        let obj = json.as_object().unwrap();
        assert!(obj.contains_key("qqAppSecret"));
        // B7 修复：wechatSyncBuf 必须始终序列化（否则重启后前端拿 undefined，游标丢失）
        assert!(
            obj.contains_key("wechatSyncBuf"),
            "B7: wechatSyncBuf 必须序列化（空也输出空游标形态）"
        );
        assert_eq!(obj["wechatSyncBuf"], "sync_buf_1");
        assert!(!obj.contains_key("qq_app_secret"));
    }

    /// B7 回归：空 syncBuf 也必须序列化为 ""（空游标合法形态），不得被省略。
    #[test]
    fn im_channel_secrets_empty_sync_buf_always_serialized() {
        let sec: ImChannelSecrets = serde_json::from_value(serde_json::json!({
            "qqAppSecret": "s",
            "qqBotToken": "",
            "wechatBotToken": "",
            "wechatSyncBuf": ""
        }))
        .unwrap();
        let json = serde_json::to_value(&sec).unwrap();
        let obj = json.as_object().unwrap();
        assert_eq!(
            obj.get("wechatSyncBuf"),
            Some(&serde_json::Value::String(String::new())),
            "空游标也必须序列化为空串，前端可安全读取（而非 undefined）"
        );
        // round-trip：反序列化回 struct 不丢字段
        let back: ImChannelSecrets = serde_json::from_value(json).unwrap();
        assert_eq!(back.wechat_sync_buf, "");
    }

    #[test]
    fn im_channel_secrets_defaults_when_keys_missing() {
        let sec: ImChannelSecrets = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(sec.qq_app_secret, "");
        assert_eq!(sec.qq_bot_token, "");
        assert_eq!(sec.wechat_bot_token, "");
        assert_eq!(sec.wechat_sync_buf, "");
        assert_eq!(sec.wechat_base_url, "");
        assert!(sec.wechat_context_tokens.is_empty());
    }

    /// D3 (2026-09-11)：baseUrl / contextTokens 与 syncBuf 同属「必须始终序列化」的
    /// 微信运行时状态——被省略会让前端回读 undefined（contextTokens 会静默退化为
    /// 空 map，重启后出站兜底路由失效且不报错）。
    #[test]
    fn im_channel_secrets_wechat_runtime_state_always_serialized() {
        let sec: ImChannelSecrets = serde_json::from_value(serde_json::json!({
            "wechatBaseUrl": "https://ilinkai-idc.weixin.qq.com",
            "wechatContextTokens": { "u@im.wechat": "ctx_tok_1" }
        }))
        .unwrap();
        assert_eq!(sec.wechat_base_url, "https://ilinkai-idc.weixin.qq.com");
        assert_eq!(
            sec.wechat_context_tokens
                .get("u@im.wechat")
                .map(String::as_str),
            Some("ctx_tok_1")
        );

        let json = serde_json::to_value(&sec).unwrap();
        let obj = json.as_object().unwrap();
        assert!(
            obj.contains_key("wechatBaseUrl"),
            "wechatBaseUrl 必须序列化"
        );
        assert!(
            obj.contains_key("wechatContextTokens"),
            "wechatContextTokens 必须序列化"
        );
        let back: ImChannelSecrets = serde_json::from_value(json).unwrap();
        assert_eq!(back.wechat_base_url, sec.wechat_base_url);
        assert_eq!(back.wechat_context_tokens, sec.wechat_context_tokens);

        // 空态也必须是合法可读形态而非被省略（前端读 undefined 会静默丢恢复）
        let empty: ImChannelSecrets = serde_json::from_value(serde_json::json!({})).unwrap();
        let ejson = serde_json::to_value(&empty).unwrap();
        let eobj = ejson.as_object().unwrap();
        assert_eq!(
            eobj.get("wechatBaseUrl"),
            Some(&serde_json::Value::String(String::new()))
        );
        assert_eq!(
            eobj.get("wechatContextTokens"),
            Some(&serde_json::json!({})),
            "空 map 也必须序列化为 {{}}，前端 setContextTokens 方可安全读取"
        );
    }
}
