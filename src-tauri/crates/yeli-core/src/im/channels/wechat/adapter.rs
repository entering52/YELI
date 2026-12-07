//! 微信渠道适配器（移植自前端 `WeChatChannelAdapter.ts`，阶段四 Commit 2）。

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::{json, Value};
use tokio::runtime::Handle;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::ilink::{ILinkClient, ILinkCredentials, ILinkError, ILinkMessage, QrStatus};
use crate::events::EVENT_IM_LOGIN_REQUIRED;
use crate::im::channels::build_http_client;
use crate::im::dedup::MessageDeduplicator;
use crate::im::types::{
    ImBootContext, ImChannelAdapter, ImContentType, ImEventSink, ImSendOutcome, InboundHandler,
    InboundImMessage, LoginCapableAdapter, LoginNeedInput, LoginPollOutcome, LoginPrompt,
    OutboundImMessage, StatusHandler,
};
use crate::im::ImChannelStatus;

/// 二维码自动换码预算（官方 MAX_QR_REFRESH_COUNT：expired / verify_code_blocked 共享计数）。
const QR_REFRESH_BUDGET: u32 = 3;
/// 会话过期后的重新扫码额度。
const SESSION_MAX_RETRIES: u32 = 3;
/// 每 ~60 轮长轮询做一次去重表清理。
const CLEANUP_EVERY: u32 = 60;

/// 轮询/退避时间基准（毫秒）。生产用 [`Timing::default`]，测试缩小以免等待真实时间。
#[derive(Clone, Copy)]
pub(crate) struct Timing {
    /// 通用退避单位（官方 1s）；上限 = 30 × 单位
    pub base_ms: u64,
    /// 会话过期退避单位（5s）；上限 = 12 × 单位（60s）
    pub session_base_ms: u64,
    /// 「瞬时返回且无消息」的空响应后的停顿
    pub idle_pause_ms: u64,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            base_ms: 1000,
            session_base_ms: 5000,
            idle_pause_ms: 1000,
        }
    }
}

struct Inner {
    client: Arc<ILinkClient>,
    rt: Handle,
    timing: Timing,
    status: Mutex<ImChannelStatus>,
    status_handler: Mutex<Option<StatusHandler>>,
    handler: Mutex<Option<InboundHandler>>,
    sink: Mutex<Option<Arc<dyn ImEventSink>>>,
    ctx: Mutex<Option<Arc<dyn ImBootContext>>>,
    dedup: Mutex<MessageDeduplicator>,
    retry_count: AtomicU32,
    qr_refresh_count: AtomicU32,
    /// 已登录账号的外部用户 ID（扫码者本人）：boot 恢复 / confirmed 时更新，供 manager 自动绑定 owner
    login_account: Mutex<Option<String>>,
    generation: AtomicU64,
    cancel: Mutex<Option<CancellationToken>>,
    task: Mutex<Option<JoinHandle<()>>>,
}

pub struct WeChatChannelAdapter {
    inner: Arc<Inner>,
}

impl WeChatChannelAdapter {
    pub fn new() -> Result<Self, String> {
        let rt = Handle::try_current().map_err(|e| format!("无 tokio 运行时: {e}"))?;
        Ok(Self::with_client(
            Arc::new(ILinkClient::new(build_http_client()?)),
            rt,
            Timing::default(),
        ))
    }

    /// 注入协议客户端 / 时间基准（测试用）。
    pub(crate) fn with_client(client: Arc<ILinkClient>, rt: Handle, timing: Timing) -> Self {
        Self {
            inner: Arc::new(Inner {
                client,
                rt,
                timing,
                status: Mutex::new(ImChannelStatus::Disconnected),
                status_handler: Mutex::new(None),
                handler: Mutex::new(None),
                sink: Mutex::new(None),
                ctx: Mutex::new(None),
                dedup: Mutex::new(MessageDeduplicator::new()),
                retry_count: AtomicU32::new(0),
                qr_refresh_count: AtomicU32::new(0),
                login_account: Mutex::new(None),
                generation: AtomicU64::new(0),
                cancel: Mutex::new(None),
                task: Mutex::new(None),
            }),
        }
    }

    #[cfg(test)]
    pub(crate) fn client(&self) -> &Arc<ILinkClient> {
        &self.inner.client
    }
}

/// 入站消息 → `raw`（`extract_reply_token` 读 `contextToken`；形态镜像前端 ILinkMessage）。
fn raw_of(m: &ILinkMessage) -> Value {
    json!({
        "seq": m.seq,
        "messageId": m.message_id,
        "fromUserId": m.from_user_id,
        "toUserId": m.to_user_id,
        "createTimeMs": m.create_time_ms,
        "messageType": m.message_type,
        "contextToken": m.context_token,
        "text": m.text,
    })
}

impl Inner {
    /// 状态跃迁唯一出口：赋值 + 通知订阅者（仅在实际变化时，避免长轮询每轮重复广播）。
    fn set_status(&self, next: ImChannelStatus) {
        {
            let mut cur = self.status.lock();
            if *cur == next {
                return;
            }
            *cur = next;
        }
        let handler = self.status_handler.lock().clone();
        if let Some(h) = handler {
            h(next);
        }
    }

    fn persist(&self, key: &str, value: Value) {
        let ctx = self.ctx.lock().clone();
        if let Some(ctx) = ctx {
            if let Err(e) = ctx.persist(key, value) {
                tracing::warn!("[wechat] 持久化 {key} 失败: {e}");
            }
        }
    }

    /// 会话过期后的持久化清理：服务器已判死的 token/游标/context_tokens 不得在重启后复活。
    fn clear_persisted_session(&self) {
        *self.login_account.lock() = None;
        self.persist("im.wechat.botToken", json!(""));
        self.persist("im.wechat.botId", json!(""));
        self.persist("im.wechat.userId", json!(""));
        self.persist("im.wechat.loginTime", json!(0));
        self.persist("im.wechat.syncBuf", json!(""));
        self.persist("im.wechat.contextTokens", json!({}));
        self.persist("im.wechat.baseUrl", Value::Null);
    }

    fn dispatch(&self, msg: ILinkMessage) {
        // 仅处理普通消息（MessageType USER = 1）
        if msg.message_type != 1 {
            return;
        }
        let texts: Vec<&str> = Vec::new();
        if !msg.message_id.is_empty() && self.dedup.lock().is_duplicate(&msg.message_id, &texts) {
            return;
        }
        // 官方 bodyFromItemList 语义：语音转文字/引用消息也能取到文本；
        // 提取后仍为空（纯图片/文件等无转写媒体）的消息跳过，不投递空文本
        if msg.text.is_empty() {
            return;
        }
        let received_at = if msg.create_time_ms > 0 {
            msg.create_time_ms
        } else {
            crate::runtime::history::now_ms()
        };
        let inbound = InboundImMessage {
            channel: "wechat".into(),
            external_user_id: msg.from_user_id.clone(),
            external_conversation_id: msg.from_user_id.clone(),
            content_type: ImContentType::Text,
            text: Some(msg.text.clone()),
            media_url: None,
            raw: raw_of(&msg),
            received_at,
        };
        let handler = self.handler.lock().clone();
        if let Some(h) = handler {
            h(inbound);
        }
    }

    async fn sleep_or_cancel(&self, cancel: &CancellationToken, ms: u64) -> bool {
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(ms)) => false,
            _ = cancel.cancelled() => true,
        }
    }
}

async fn poll_loop(inner: Arc<Inner>, generation: u64, cancel: CancellationToken) {
    let t = inner.timing;
    let mut fail_count: u32 = 0;
    let mut cleanup_counter: u32 = 0;
    loop {
        if cancel.is_cancelled() || inner.generation.load(Ordering::SeqCst) != generation {
            break;
        }
        if !inner.client.is_logged_in() {
            // 微信无预置凭证要求（扫码登录按需补齐）：未登录时自旋等待
            fail_count += 1;
            let delay = (t.base_ms << (fail_count - 1).min(5)).min(t.base_ms * 30);
            if inner.sleep_or_cancel(&cancel, delay).await {
                break;
            }
            continue;
        }
        fail_count = 0;

        let result = tokio::select! {
            r = inner.client.get_updates() => r,
            _ = cancel.cancelled() => break,
        };
        match result {
            Ok(messages) => {
                {
                    let cur = *inner.status.lock();
                    // Disconnected 也要晚升：未登录 boot 后凭证被注入（登录完成）的路径；
                    // 但已被 stop 取消的轮询不得把刚设的 Disconnected 再改回 Connected。
                    if matches!(
                        cur,
                        ImChannelStatus::Connecting
                            | ImChannelStatus::Reconnecting
                            | ImChannelStatus::Disconnected
                    ) && !cancel.is_cancelled()
                    {
                        inner.set_status(ImChannelStatus::Connected);
                    }
                }
                inner.retry_count.store(0, Ordering::SeqCst);
                let empty = messages.is_empty();
                for m in messages {
                    inner.dispatch(m);
                }
                cleanup_counter += 1;
                if cleanup_counter >= CLEANUP_EVERY {
                    cleanup_counter = 0;
                    inner.dedup.lock().cleanup();
                }
                // 官方 monitor 行为：响应后立即续拉（真实服务端 hold ~35s 控制节奏）。
                // 仅对「瞬时返回且无消息」的空响应加停顿，避免服务端未 hold 时忙自旋。
                if empty && inner.sleep_or_cancel(&cancel, t.idle_pause_ms).await {
                    break;
                }
            }
            Err(ILinkError::SessionExpired) => {
                // 响应式过期（服务器 ret/errcode -14 为唯一真相源）：先清内存会话 + 持久化
                // 凭证/游标/context_tokens，再按额度拉起重新扫码。
                inner.clear_persisted_session();
                inner.client.clear_session();
                let retry = inner.retry_count.fetch_add(1, Ordering::SeqCst) + 1;
                if retry > SESSION_MAX_RETRIES {
                    inner.set_status(ImChannelStatus::Error);
                    break;
                }
                inner.set_status(ImChannelStatus::Reconnecting);
                let sink = inner.sink.lock().clone();
                if let Some(sink) = sink {
                    sink.emit(
                        EVENT_IM_LOGIN_REQUIRED,
                        json!({ "channel": "wechat", "reason": "session-expired" }),
                    );
                }
                let backoff =
                    (t.session_base_ms << (retry - 1).min(16)).min(t.session_base_ms * 12);
                if inner.sleep_or_cancel(&cancel, backoff).await {
                    break;
                }
            }
            Err(e) => {
                if !matches!(e, ILinkError::Api(_)) {
                    tracing::error!(
                        "[wechat] 轮询异常: {}",
                        crate::sanitize_log_message(&e.to_string())
                    );
                }
                let delay = (t.base_ms << fail_count.min(5)).min(t.base_ms * 30);
                if inner.sleep_or_cancel(&cancel, delay).await {
                    break;
                }
                fail_count += 1;
            }
        }
    }
}

#[async_trait]
impl ImChannelAdapter for WeChatChannelAdapter {
    fn channel_id(&self) -> &str {
        "wechat"
    }

    fn label(&self) -> &str {
        "微信"
    }

    async fn boot(&self, ctx: Arc<dyn ImBootContext>) -> Result<bool, String> {
        let inner = &self.inner;
        // 重复 boot：先停掉上一轮轮询
        if let Some(c) = inner.cancel.lock().take() {
            c.cancel();
        }
        *inner.ctx.lock() = Some(ctx.clone());
        let cfg = ctx.config();
        let sec = ctx.secrets();

        // 恢复持久化凭据
        if !sec.wechat_bot_token.is_empty()
            && !cfg.wechat.bot_id.is_empty()
            && !cfg.wechat.user_id.is_empty()
        {
            // baseurl 持久化恢复（官方：confirmed 返回的 baseurl 可能为 IDC 域名，须沿用而非硬编码）
            let base_url = if sec.wechat_base_url.is_empty() {
                "https://ilinkai.weixin.qq.com".to_string()
            } else {
                sec.wechat_base_url.clone()
            };
            inner.client.set_credentials(ILinkCredentials {
                token: sec.wechat_bot_token.clone(),
                bot_id: cfg.wechat.bot_id.clone(),
                user_id: cfg.wechat.user_id.clone(),
                base_url,
            });
            inner.client.set_sync_buf(&sec.wechat_sync_buf);
            // context_token 按用户缓存恢复（重启后未触发新入站消息前，出站兜底仍可路由）
            inner
                .client
                .set_context_tokens(sec.wechat_context_tokens.clone());
            *inner.login_account.lock() = Some(cfg.wechat.user_id.clone());
        }

        // 持久化接线：游标 / context_tokens / 凭据
        let weak = Arc::downgrade(inner);
        inner.client.set_on_sync_buf_updated(Arc::new({
            let weak = weak.clone();
            move |buf: &str| {
                if let Some(i) = weak.upgrade() {
                    i.persist("im.wechat.syncBuf", json!(buf));
                }
            }
        }));
        inner.client.set_on_context_tokens_updated(Arc::new({
            let weak = weak.clone();
            move |tokens| {
                if let Some(i) = weak.upgrade() {
                    i.persist("im.wechat.contextTokens", json!(tokens));
                }
            }
        }));
        inner
            .client
            .set_on_credentials_updated(Arc::new(move |c: &ILinkCredentials| {
                if let Some(i) = weak.upgrade() {
                    i.persist("im.wechat.botToken", json!(c.token));
                    i.persist("im.wechat.botId", json!(c.bot_id));
                    i.persist("im.wechat.userId", json!(c.user_id));
                    i.persist("im.wechat.baseUrl", json!(c.base_url));
                }
            }));

        // 恒启动轮询，未登录时自旋等待
        let generation = inner.generation.fetch_add(1, Ordering::SeqCst) + 1;
        inner.retry_count.store(0, Ordering::SeqCst);
        // 未登录（未扫码 / 会话已被清理）时轮询只是空转等待扫码，渠道并没有在「连接中」：
        // 保持 Disconnected，仅经 `im://login-required` 提示登录——不在设置页长期显示「连接中」。
        // 扫码确认后 manager 会重启渠道，重新 boot 时按已登录走 Connected。
        inner.set_status(if inner.client.is_logged_in() {
            ImChannelStatus::Connected
        } else {
            ImChannelStatus::Disconnected
        });
        let cancel = CancellationToken::new();
        *inner.cancel.lock() = Some(cancel.clone());
        let task = inner.rt.spawn(poll_loop(inner.clone(), generation, cancel));
        if let Some(old) = inner.task.lock().replace(task) {
            old.abort();
        }
        Ok(true)
    }

    async fn stop(&self) {
        // 静默停止（不清理凭证/不触发重登）：stop 是用户主动关闭渠道，
        // 会话状态交由下次 boot 恢复或服务器 -14 判定
        if let Some(c) = self.inner.cancel.lock().take() {
            c.cancel();
        }
        self.inner.generation.fetch_add(1, Ordering::SeqCst);
        self.inner.set_status(ImChannelStatus::Disconnected);
    }

    fn status(&self) -> ImChannelStatus {
        let cur = *self.inner.status.lock();
        if matches!(
            cur,
            ImChannelStatus::Connecting | ImChannelStatus::Reconnecting
        ) {
            return cur;
        }
        if !self.inner.client.is_logged_in() {
            return ImChannelStatus::Disconnected;
        }
        cur
    }

    fn on_message(&self, handler: InboundHandler) {
        *self.inner.handler.lock() = Some(handler);
    }

    async fn send(&self, msg: OutboundImMessage) -> ImSendOutcome {
        // external_user_id 已含 @im.wechat 后缀；reply_token 缺省时 client 回填该用户最近入站 context_token。
        // SESSION_EXPIRED 不在此重试：会话已死，重试必然失败；poll_loop 检测 -14 后统一清理并拉起重新扫码。
        match self
            .inner
            .client
            .send_message(
                &msg.external_user_id,
                msg.text.as_deref().unwrap_or(""),
                msg.reply_token.as_deref().unwrap_or(""),
            )
            .await
        {
            Ok(()) => ImSendOutcome::success(),
            Err(e) => ImSendOutcome::failure(e.to_string()),
        }
    }

    /// 微信被动回复令牌：入站消息 raw 携带 `contextToken`。
    fn extract_reply_token(&self, raw: &Value) -> Option<String> {
        raw.get("contextToken")
            .and_then(Value::as_str)
            .map(str::to_string)
    }

    fn login_account_id(&self) -> Option<String> {
        self.inner.login_account.lock().clone()
    }

    fn set_event_sink(&self, sink: Arc<dyn ImEventSink>) {
        *self.inner.sink.lock() = Some(sink);
    }

    fn on_status_change(&self, handler: StatusHandler) {
        *self.inner.status_handler.lock() = Some(handler);
    }

    fn as_login_capable(&self) -> Option<&dyn LoginCapableAdapter> {
        Some(self)
    }
}

#[async_trait]
impl LoginCapableAdapter for WeChatChannelAdapter {
    /// 发起扫码登录：`prompt_url` 是二维码**内容串**（由设置页渲染成图），`payload` 是轮询用 qrcode token。
    async fn login(&self) -> Result<LoginPrompt, String> {
        self.inner.qr_refresh_count.store(0, Ordering::SeqCst);
        let qr = self.inner.client.login().await?;
        Ok(LoginPrompt {
            prompt_url: qr.qr_content,
            payload: Value::String(qr.qrcode),
        })
    }

    /// 轮询扫码状态（官方状态机）；确认后凭据/登录时间经 boot ctx 持久化。
    async fn poll_login(&self, prompt: &LoginPrompt) -> Result<LoginPollOutcome, String> {
        let inner = &self.inner;
        let qrcode = prompt.payload.as_str().unwrap_or("");
        match inner.client.poll_qr_code(qrcode).await? {
            QrStatus::Confirmed(creds) => {
                inner.persist(
                    "im.wechat.loginTime",
                    json!(crate::runtime::history::now_ms()),
                );
                *inner.login_account.lock() = Some(creds.user_id);
                Ok(LoginPollOutcome {
                    confirmed: true,
                    ..Default::default()
                })
            }
            // 该微信号已绑定本应用：本地凭证仍有效则直接视为登录成功（无需重新扫码）
            QrStatus::BindedRedirect => {
                if inner.client.is_logged_in() {
                    Ok(LoginPollOutcome {
                        confirmed: true,
                        ..Default::default()
                    })
                } else {
                    Err("微信账号已绑定过，但本地凭证缺失：请重新扫码".into())
                }
            }
            // 换码：二维码过期 / 验证码错误次数超限（共享预算，与官方一致）
            QrStatus::Expired | QrStatus::VerifyCodeBlocked => {
                if inner.qr_refresh_count.load(Ordering::SeqCst) >= QR_REFRESH_BUDGET {
                    return Err("二维码多次失效，请重新发起登录".into());
                }
                inner.qr_refresh_count.fetch_add(1, Ordering::SeqCst);
                let qr = inner.client.login().await?;
                Ok(LoginPollOutcome {
                    confirmed: false,
                    refreshed_prompt: Some(LoginPrompt {
                        prompt_url: qr.qr_content,
                        payload: Value::String(qr.qrcode),
                    }),
                    ..Default::default()
                })
            }
            QrStatus::NeedVerifyCode { verify_tip } => Ok(LoginPollOutcome {
                confirmed: false,
                need_input: Some(LoginNeedInput {
                    hint: Some(
                        verify_tip.unwrap_or_else(|| "请输入手机微信上显示的配对验证码".into()),
                    ),
                }),
                ..Default::default()
            }),
            QrStatus::Scaned | QrStatus::ScanedButRedirect { .. } | QrStatus::Wait => {
                Ok(LoginPollOutcome::default())
            }
        }
    }

    /// 提交配对验证码（手机微信上显示的数字），由下一次 `poll_login` 轮询携带。
    fn submit_login_input(&self, input: &str) {
        self.inner.client.submit_verify_code(input);
    }
}

#[cfg(test)]
mod tests;
