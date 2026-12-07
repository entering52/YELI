//! QQ 渠道适配器（移植自前端 `QQChannelAdapter.ts`，阶段四 Commit 2）。
//!
//! - OAuth：`POST bots.qq.com/app/getAppAccessToken`（15s 超时），每 7100s 主动刷新，
//!   发送遇 401 刷新后重试一次；
//! - 入站：只处理 `C2C_MESSAGE_CREATE`（`GROUP_AT_MESSAGE_CREATE` 等其它事件忽略——
//!   群成员 openid 与 C2C 的 user_openid 不是同一身份，按 owner 口径不应进 agent），
//!   经 `msg_id` 去重（网关重连/resume 会重投）；
//! - 出站：C2C `POST /v2/users/{openid}/messages`；会话 ID 形如 `group:<group_openid>` 时走
//!   `POST /v2/groups/{group_openid}/messages`；富媒体（表情）先 `files` 上传拿 `file_info`
//!   再 `msg_type=7` 发送。openid 作为 URL 路径段，只接受 `[A-Za-z0-9_-]{1,128}`。

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::{json, Value};
use tokio::runtime::Handle;
use tokio::task::JoinHandle;

use super::gateway::{
    GatewayParams, GatewayStatus, QqEvent, QqGateway, TokenRefresher, ValidatedWsConnector,
    WsConnector,
};
use crate::im::channels::build_http_client;
use crate::im::dedup::MessageDeduplicator;
use crate::im::types::{
    ImBootContext, ImChannelAdapter, ImContentType, ImSendOutcome, InboundHandler,
    InboundImMessage, OutboundImMessage, StatusHandler,
};
use crate::im::ImChannelStatus;

/// 事件订阅位：GUILDS(1<<0) | C2C_GROUP_AT_MESSAGES(1<<25)。
pub const INTENTS_C2C: u32 = (1 << 0) | (1 << 25);
const TOKEN_REFRESH_INTERVAL: Duration = Duration::from_secs(7100);
const HTTP_TIMEOUT: Duration = Duration::from_secs(15);
/// 每 N 条消息做一次去重表清理（1h 滚动窗口）。
const DEDUP_CLEANUP_EVERY: u32 = 100;
const GROUP_PREFIX: &str = "group:";

/// QQ 的三个 HTTP 端点（生产常量；测试把它们指向本地 mock）。
#[derive(Clone)]
pub struct QqEndpoints {
    pub token_url: String,
    pub api_base: String,
    pub api_base_sandbox: String,
}

impl Default for QqEndpoints {
    fn default() -> Self {
        Self {
            token_url: "https://bots.qq.com/app/getAppAccessToken".into(),
            api_base: "https://api.sgroup.qq.com".into(),
            api_base_sandbox: "https://sandbox.api.sgroup.qq.com".into(),
        }
    }
}

struct Inner {
    http: reqwest::Client,
    endpoints: QqEndpoints,
    gateway: QqGateway,
    rt: Handle,
    access_token: Arc<Mutex<String>>,
    creds: Mutex<(String, String)>,
    api_base: Mutex<String>,
    handler: Mutex<Option<InboundHandler>>,
    dedup: Mutex<MessageDeduplicator>,
    msg_counter: Mutex<u32>,
    refresh_task: Mutex<Option<JoinHandle<()>>>,
}

pub struct QqChannelAdapter {
    inner: Arc<Inner>,
}

/// 发送目标：C2C 单聊 / 群。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Target {
    C2c(String),
    Group(String),
}

impl Target {
    fn segment(&self) -> (&'static str, &str) {
        match self {
            Target::C2c(id) => ("users", id),
            Target::Group(id) => ("groups", id),
        }
    }
}

/// openid 作为 URL 路径段：白名单字符集，杜绝 `../` 之类的路径注入。
fn valid_openid(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// 解析发送目标：`external_conversation_id = "group:<openid>"` → 群，否则按 `external_user_id` 走 C2C。
pub(crate) fn resolve_target(msg: &OutboundImMessage) -> Result<Target, String> {
    let target = match msg.external_conversation_id.strip_prefix(GROUP_PREFIX) {
        Some(g) => Target::Group(g.to_string()),
        None => Target::C2c(msg.external_user_id.clone()),
    };
    let (_, id) = target.segment();
    if valid_openid(id) {
        Ok(target)
    } else {
        Err("QQ 收件人 openid 非法".to_string())
    }
}

/// 解析 `C2C_MESSAGE_CREATE` 事件（纯函数）：非该事件 / 字段缺失返回 `None`。
pub(crate) fn parse_c2c_event(ev: &QqEvent, now_ms: i64) -> Option<(String, InboundImMessage)> {
    if ev.op != 0 || ev.t.as_deref() != Some("C2C_MESSAGE_CREATE") {
        return None;
    }
    let d = ev.d.as_ref()?;
    let openid = d.get("author")?.get("user_openid")?.as_str()?.to_string();
    let content = d
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let msg_id = d
        .get("msg_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    Some((
        msg_id,
        InboundImMessage {
            channel: "qq".into(),
            external_user_id: openid.clone(),
            external_conversation_id: openid,
            content_type: ImContentType::Text,
            text: Some(content),
            media_url: None,
            raw: d.clone(),
            received_at: now_ms,
        },
    ))
}

fn send_body(content: &str, reply_token: Option<&str>) -> Value {
    let mut body = json!({ "content": content, "msg_type": 0 });
    if let (Some(t), Some(obj)) = (reply_token.filter(|t| !t.is_empty()), body.as_object_mut()) {
        obj.insert("msg_id".into(), Value::String(t.into()));
    }
    body
}

impl QqChannelAdapter {
    pub fn new() -> Result<Self, String> {
        let rt = Handle::try_current().map_err(|e| format!("无 tokio 运行时: {e}"))?;
        Self::with_parts(
            build_http_client()?,
            QqEndpoints::default(),
            Arc::new(ValidatedWsConnector),
            rt,
        )
    }

    /// 注入 HTTP 客户端 / 端点 / WS 连接器（测试用；生产只用 [`Self::new`]）。
    pub(crate) fn with_parts(
        http: reqwest::Client,
        endpoints: QqEndpoints,
        connector: Arc<dyn WsConnector>,
        rt: Handle,
    ) -> Result<Self, String> {
        let gateway = QqGateway::new(http.clone(), connector, rt.clone());
        Ok(Self {
            inner: Arc::new(Inner {
                api_base: Mutex::new(endpoints.api_base.clone()),
                http,
                endpoints,
                gateway,
                rt,
                access_token: Arc::new(Mutex::new(String::new())),
                creds: Mutex::new((String::new(), String::new())),
                handler: Mutex::new(None),
                dedup: Mutex::new(MessageDeduplicator::new()),
                msg_counter: Mutex::new(0),
                refresh_task: Mutex::new(None),
            }),
        })
    }

    #[cfg(test)]
    pub(crate) fn gateway(&self) -> &QqGateway {
        &self.inner.gateway
    }
}

impl Inner {
    fn auth_header(&self) -> String {
        format!("QQBot {}", self.access_token.lock())
    }

    /// 取 access token 并写入共享槽。
    async fn refresh_token(&self) -> Result<(), String> {
        let (app_id, secret) = self.creds.lock().clone();
        if app_id.is_empty() || secret.is_empty() {
            return Err("QQ AppID or AppSecret not configured".into());
        }
        let res = self
            .http
            .post(&self.endpoints.token_url)
            .json(&json!({ "appId": app_id, "clientSecret": secret }))
            .timeout(HTTP_TIMEOUT)
            .send()
            .await
            .map_err(|e| {
                format!(
                    "QQ AccessToken 请求失败: {}",
                    crate::sanitize_log_message(&e.to_string())
                )
            })?;
        let status = res.status();
        if !status.is_success() {
            let body = res.text().await.unwrap_or_else(|_| "(无响应体)".into());
            return Err(format!(
                "获取 QQ AccessToken 失败 HTTP {}: {}",
                status.as_u16(),
                crate::sanitize_log_message(&body)
            ));
        }
        let data: Value = res
            .json()
            .await
            .map_err(|e| format!("解析 QQ AccessToken 响应失败: {e}"))?;
        match data
            .get("access_token")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
        {
            Some(t) => {
                *self.access_token.lock() = t.to_string();
                Ok(())
            }
            None => Err(format!(
                "Failed to get QQ access token: {}",
                crate::sanitize_log_message(&data.to_string())
            )),
        }
    }

    async fn post(&self, url: &str, body: &Value) -> Result<(u16, Value), String> {
        let res = self
            .http
            .post(url)
            .header("Authorization", self.auth_header())
            .json(body)
            .timeout(HTTP_TIMEOUT)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let status = res.status().as_u16();
        let data = res.json::<Value>().await.unwrap_or(Value::Null);
        Ok((status, data))
    }

    /// POST；401 时刷新 token 重试一次。返回最终 `(status, body)`。
    async fn post_with_retry(&self, url: &str, body: &Value) -> Result<(u16, Value), String> {
        let (status, data) = self.post(url, body).await?;
        if status != 401 {
            return Ok((status, data));
        }
        tracing::warn!("[im-qq] 发送遇 401，刷新 token 后重试");
        self.refresh_token().await?;
        self.post(url, body).await
    }

    async fn send_text(&self, msg: &OutboundImMessage) -> Result<(), String> {
        let target = resolve_target(msg)?;
        let (kind, id) = target.segment();
        let url = format!("{}/v2/{kind}/{id}/messages", self.api_base.lock());
        let body = send_body(
            msg.text.as_deref().unwrap_or(""),
            msg.reply_token.as_deref(),
        );
        let (status, data) = self.post_with_retry(&url, &body).await?;
        if (200..300).contains(&status) {
            Ok(())
        } else {
            Err(format!("QQ API {status}: {data}"))
        }
    }

    /// 富媒体表情（send_sticker）：files 上传拿 file_info → msg_type=7 发送。
    async fn send_media(&self, msg: &OutboundImMessage) -> Result<(), String> {
        let Some(media) = msg.media.as_ref() else {
            return Err("缺少 media".into());
        };
        let target = resolve_target(msg)?;
        let (kind, id) = target.segment();
        let base = self.api_base.lock().clone();
        let upload_body =
            json!({ "file_type": 1, "file_data": media.data_base64, "srv_send_msg": false });
        let (status, data) = self
            .post_with_retry(&format!("{base}/v2/{kind}/{id}/files"), &upload_body)
            .await?;
        if !(200..300).contains(&status) {
            return Err(format!("QQ 富媒体上传 {status}: {data}"));
        }
        let Some(file_info) = data.get("file_info").filter(|v| !v.is_null()).cloned() else {
            return Err(format!("QQ 富媒体上传响应缺少 file_info: {data}"));
        };
        let mut body = json!({ "msg_type": 7, "media": { "file_info": file_info } });
        if let (Some(t), Some(obj)) = (
            msg.reply_token.as_deref().filter(|t| !t.is_empty()),
            body.as_object_mut(),
        ) {
            obj.insert("msg_id".into(), Value::String(t.into()));
        }
        let (status, data) = self
            .post_with_retry(&format!("{base}/v2/{kind}/{id}/messages"), &body)
            .await?;
        if (200..300).contains(&status) {
            Ok(())
        } else {
            Err(format!("QQ API {status}: {data}"))
        }
    }

    fn handle_event(&self, ev: QqEvent) {
        let now = crate::runtime::history::now_ms();
        let Some((msg_id, inbound)) = parse_c2c_event(&ev, now) else {
            return;
        };
        {
            // 网关重连/resume 会重投同一条消息：按 msg_id 去重（QQ 必带 msg_id）
            let mut dedup = self.dedup.lock();
            if dedup.is_duplicate(&msg_id, &[]) {
                return;
            }
            let mut counter = self.msg_counter.lock();
            *counter += 1;
            if *counter >= DEDUP_CLEANUP_EVERY {
                *counter = 0;
                dedup.cleanup();
            }
        }
        let handler = self.handler.lock().clone();
        if let Some(h) = handler {
            h(inbound);
        }
    }

    fn start_token_refresh(self: &Arc<Self>) {
        self.stop_token_refresh();
        let weak = Arc::downgrade(self);
        let task = self.rt.spawn(async move {
            loop {
                tokio::time::sleep(TOKEN_REFRESH_INTERVAL).await;
                let Some(inner) = weak.upgrade() else { break };
                if let Err(e) = inner.refresh_token().await {
                    tracing::error!(
                        "[im-qq] 主动刷新 token 失败: {}",
                        crate::sanitize_log_message(&e)
                    );
                }
            }
        });
        *self.refresh_task.lock() = Some(task);
    }

    fn stop_token_refresh(&self) {
        if let Some(t) = self.refresh_task.lock().take() {
            t.abort();
        }
    }
}

#[async_trait]
impl ImChannelAdapter for QqChannelAdapter {
    fn channel_id(&self) -> &str {
        "qq"
    }

    fn label(&self) -> &str {
        "QQ"
    }

    async fn boot(&self, ctx: Arc<dyn ImBootContext>) -> Result<bool, String> {
        let cfg = ctx.config();
        let sec = ctx.secrets();
        let app_id = cfg.qq.app_id;
        let app_secret = sec.qq_app_secret;
        if app_id.is_empty() || app_secret.is_empty() {
            return Ok(false); // 凭证不全：跳过启动（不算错误）
        }
        let inner = &self.inner;
        inner.dedup.lock().reset();
        *inner.creds.lock() = (app_id, app_secret);
        let api_base = if cfg.qq.sandbox {
            inner.endpoints.api_base_sandbox.clone()
        } else {
            inner.endpoints.api_base.clone()
        };
        tracing::info!("[im-qq] Starting, sandbox={}", cfg.qq.sandbox);
        *inner.api_base.lock() = api_base.clone();

        inner.refresh_token().await?;

        let weak = Arc::downgrade(inner);
        inner.gateway.on_event(Arc::new(move |ev| {
            if let Some(i) = weak.upgrade() {
                i.handle_event(ev);
            }
        }));
        inner.start_token_refresh();

        let weak = Arc::downgrade(inner);
        let refresher: TokenRefresher = Arc::new(move || {
            let weak = weak.clone();
            Box::pin(async move {
                let inner = weak.upgrade().ok_or_else(|| "适配器已释放".to_string())?;
                inner.refresh_token().await?;
                let token = inner.access_token.lock().clone();
                Ok(token)
            })
        });
        inner.gateway.connect(GatewayParams {
            api_base,
            intents: INTENTS_C2C,
            access_token: inner.access_token.clone(),
            token_refresher: Some(refresher),
            reconnect_base_ms: 1000,
        });
        Ok(true)
    }

    async fn stop(&self) {
        self.inner.stop_token_refresh();
        self.inner.gateway.disconnect();
    }

    fn status(&self) -> ImChannelStatus {
        self.inner.gateway.status().to_channel()
    }

    fn on_message(&self, handler: InboundHandler) {
        *self.inner.handler.lock() = Some(handler);
    }

    async fn send(&self, msg: OutboundImMessage) -> ImSendOutcome {
        let result = if msg.media.is_some() {
            self.inner.send_media(&msg).await
        } else {
            self.inner.send_text(&msg).await
        };
        match result {
            Ok(()) => ImSendOutcome::success(),
            Err(e) => ImSendOutcome::failure(e),
        }
    }

    /// QQ 被动回复令牌：C2C_MESSAGE_CREATE 的 dispatch payload `d` 携带 `msg_id`。
    fn extract_reply_token(&self, raw: &Value) -> Option<String> {
        raw.get("msg_id")
            .and_then(Value::as_str)
            .map(str::to_string)
    }

    fn on_status_change(&self, handler: StatusHandler) {
        self.inner
            .gateway
            .on_status(Arc::new(move |s: GatewayStatus| handler(s.to_channel())));
    }
}
