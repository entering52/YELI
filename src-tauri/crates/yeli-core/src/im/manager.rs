//! IM 渠道生命周期管理（取代前端 `IMLifecycle.ts`，阶段四 Commit 2）。
//!
//! 由 `src-tauri/src/lib.rs` 的 `setup` 启动、`ordered_shutdown` 回收——**不再依赖 hub 窗口是否
//! 加载/刷新**。职责：
//! - 渠道发现（`AdapterRegistry` 工厂）→ 创建适配器 → `boot`（配置/凭证装配）→ 状态跃迁转
//!   `im://status-changed`（事件总线单一归属 manager，渠道不自行 emit）；
//! - 登录即绑定 owner（仅未绑定时，不覆盖手动配置），并作废该渠道挂起的配对挑战；
//! - 通用交互式登录（扫码等）：`im://login-prompt` / `-result` / `-fail` / `-input-required`；
//!   每渠道一个登录会话（`LoginSession`，带 `CancellationToken`）：`cancel_login` / 新登录 / 停机
//!   会真正取消在飞的 `login()` / `poll_login()` / 按需 `boot()`，不会事后再把已关闭的弹窗弹回；
//!   `poll_login` 每渠道单飞（前端 2s 轮询 × 35s 长轮询不堆积并发）；
//! - 并发治理：每渠道一把异步串行锁（`start_channel` / `stop_channel` / `restart` 全程互斥），
//!   `stop` / `restart` / 停机取消在飞的 `boot()`，避免自启动、自动重登与设置页重启并发产生孤儿连接；
//! - 主人配对确认（`PairingManager`）→ `im://pairing-result`；
//! - 工具主动发送（`im_send` / `send_sticker`）：[`ImManager::send`] 统一校验渠道就绪、
//!   应用 `im.plainTextReply` 剥离 Markdown 后直接调适配器（不再经前端往返回执）。
//!
//! 控制面（启停/登录/配对确认）由 `src-tauri/src/rpc/im.rs` 的强类型 `FrontendCmd` 调用本结构的方法；
//! 结果仍经 `im://status-changed` / `im://login*` / `im://pairing*` 事件回传设置页。

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::{json, Value};
use tauri::Manager;
use tokio::runtime::Handle;
use tokio::sync::Mutex as AsyncMutex;
use tokio::sync::OwnedMutexGuard;
use tokio_util::sync::CancellationToken;

use super::channels::register_builtin_factories;
use super::host::{TauriEventSink, TauriRouterHost};
use super::markdown::markdown_to_plain;
use super::pairing::{ConfigOwnerStore, OwnerStore, PairingConfirm, PairingManager};
use super::registry::AdapterRegistry;
use super::router::{ImRouter, RouterHost};
use super::types::{
    is_channel_enabled, ImBootContext, ImChannelAdapter, ImEventSink, ImSendOutcome,
    InboundImMessage, LoginPrompt, OutboundImMedia, OutboundImMessage,
};
use super::{ImChannelSecrets, ImChannelStatus, ImConfig};
use crate::config::ConfigManager;
use crate::events::{
    EVENT_IM_LOGIN_FAIL, EVENT_IM_LOGIN_INPUT_REQUIRED, EVENT_IM_LOGIN_PROMPT,
    EVENT_IM_LOGIN_REQUIRED, EVENT_IM_LOGIN_RESULT, EVENT_IM_PAIRING_RESULT,
    EVENT_IM_STATUS_CHANGED,
};

/// 单次主动发送的预算（适配器网络调用各自 15–20s 超时，这里留余量）。
const SEND_TIMEOUT: Duration = Duration::from_secs(25);

/// 发送超时文案里的「结果未知」关键词：超时只说明 25s 内没等到回执，消息可能已送达。
/// 调用方（`anima::spontaneous` 的 L11 防重发保护）按它判定「按已发处理」，**改文案必须保留它**——
/// 一律经 [`is_send_outcome_unknown`] 匹配，不要各自写字面量。
pub const SEND_OUTCOME_UNKNOWN: &str = "发送结果未知";

/// 错误文案是否表示「发送结果未知」（超时类，消息可能已送达，不可当作失败重发）。
pub fn is_send_outcome_unknown(error: &str) -> bool {
    error.contains(SEND_OUTCOME_UNKNOWN)
}

/// 渠道启动被取消（stop / restart 覆盖、登录被取消、停机）。
const BOOT_CANCELLED: &str = "渠道启动已取消";
/// 管理器已停机：停机是终态，不再接受启动（防 `ordered_shutdown` 之后又被异步拉起）。
const MANAGER_STOPPED: &str = "IM 管理器已停止";

/// 工具主动发送请求（`im_send` / `send_sticker`）。
#[derive(Debug, Clone)]
pub struct ImSendRequest {
    pub channel: String,
    pub to_user: String,
    pub text: String,
    pub media: Option<OutboundImMedia>,
}

/// 生产 boot 上下文：直读直写 Rust 配置存储。
pub struct TauriBootContext<R: tauri::Runtime> {
    app: tauri::AppHandle<R>,
}

impl<R: tauri::Runtime> TauriBootContext<R> {
    pub fn new(app: tauri::AppHandle<R>) -> Self {
        Self { app }
    }
}

impl<R: tauri::Runtime> ImBootContext for TauriBootContext<R> {
    fn config(&self) -> ImConfig {
        self.app
            .try_state::<ConfigManager<R>>()
            .map(|cm| ImConfig::load(&cm))
            .unwrap_or_default()
    }

    fn secrets(&self) -> ImChannelSecrets {
        self.app
            .try_state::<ConfigManager<R>>()
            .map(|cm| ImChannelSecrets::load(&cm))
            .unwrap_or_default()
    }

    fn get(&self, key: &str) -> Option<Value> {
        self.app
            .try_state::<ConfigManager<R>>()
            .and_then(|cm| cm.get::<Value>(key))
    }

    fn persist(&self, key: &str, value: Value) -> Result<(), String> {
        let cm = self
            .app
            .try_state::<ConfigManager<R>>()
            .ok_or_else(|| "配置管理器未就绪".to_string())?;
        cm.set_raw(key, value).map_err(|e| e.to_string())
    }
}

/// 每渠道控制块。
struct ChannelCtl {
    /// 串行化 start / stop / restart（含 `boot()` 全程）
    lock: Arc<AsyncMutex<()>>,
    /// 当前在飞 `boot()` 的取消令牌（`stop` / `restart` 会取消它）
    boot_cancel: Mutex<CancellationToken>,
}

/// 一次交互式登录会话（`login` 创建；`cancel_login` / 新登录 / 确认 / 停机 结束）。
#[derive(Clone)]
struct LoginSession {
    id: u64,
    token: CancellationToken,
}

/// `poll_login` 单飞守卫：同一渠道已有轮询在飞时 `try_acquire` 返回 `None`。
struct PollFlight<'a> {
    set: &'a Mutex<HashSet<String>>,
    channel: String,
}

impl<'a> PollFlight<'a> {
    fn try_acquire(set: &'a Mutex<HashSet<String>>, channel: &str) -> Option<Self> {
        if set.lock().insert(channel.to_string()) {
            Some(Self {
                set,
                channel: channel.to_string(),
            })
        } else {
            None
        }
    }
}

impl Drop for PollFlight<'_> {
    fn drop(&mut self) {
        self.set.lock().remove(&self.channel);
    }
}

struct Inner<R: tauri::Runtime> {
    registry: Arc<AdapterRegistry>,
    owners: Arc<dyn OwnerStore>,
    pairing: Arc<PairingManager>,
    events: Arc<dyn ImEventSink>,
    host: Arc<dyn RouterHost>,
    boot_ctx: Arc<dyn ImBootContext>,
    router: Mutex<Option<Arc<ImRouter>>>,
    /// 每 channel 待确认的登录提示（login 发起 → poll_login 确认）
    pending_prompts: Mutex<HashMap<String, LoginPrompt>>,
    /// 每 channel 当前登录会话（锁序：先 `logins` 再 `pending_prompts`）
    logins: Mutex<HashMap<String, LoginSession>>,
    login_seq: AtomicU64,
    /// 正在轮询的渠道（单飞）
    polling: Mutex<HashSet<String>>,
    /// 每渠道控制块
    channels: Mutex<HashMap<String, Arc<ChannelCtl>>>,
    /// 停机令牌：所有在飞 boot / 登录的父令牌（停机是终态，不再重置）
    shutdown_token: CancellationToken,
    shut_down: AtomicBool,
    /// 运行时参数标记：`ImManager<R>` 作为 Tauri managed state 按 `R` 区分
    _runtime: std::marker::PhantomData<fn() -> R>,
}

/// IM 管理器（可廉价 `clone`，作为 Tauri managed state 使用）。
pub struct ImManager<R: tauri::Runtime> {
    inner: Arc<Inner<R>>,
}

// 手写 Clone：派生会无谓地要求 `R: Clone`（MockRuntime 不满足）。
impl<R: tauri::Runtime> Clone for ImManager<R> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

/// 转发 `im://login-required`：广播给前端的同时，自动拉起同款登录流程（如微信会话过期）。
struct RelaySink<R: tauri::Runtime> {
    next: Arc<dyn ImEventSink>,
    mgr: Weak<Inner<R>>,
    rt: Handle,
}

impl<R: tauri::Runtime> ImEventSink for RelaySink<R> {
    fn emit(&self, event: &str, payload: Value) {
        self.next.emit(event, payload.clone());
        if event == EVENT_IM_LOGIN_REQUIRED {
            let Some(channel) = payload
                .get("channel")
                .and_then(Value::as_str)
                .map(str::to_string)
            else {
                return;
            };
            let mgr = self.mgr.clone();
            self.rt.spawn(async move {
                if let Some(inner) = mgr.upgrade() {
                    ImManager { inner }.login(&channel).await;
                }
            });
        }
    }
}

impl<R: tauri::Runtime> ImManager<R> {
    /// 生产构造：Tauri 宿主适配 + 内置渠道工厂（qq / wechat）。
    pub fn new(app: tauri::AppHandle<R>) -> Self {
        let registry = Arc::new(AdapterRegistry::new());
        register_builtin_factories(&registry);
        let events: Arc<dyn ImEventSink> = Arc::new(TauriEventSink::new(app.clone()));
        let owners: Arc<dyn OwnerStore> = Arc::new(ConfigOwnerStore::new(app.clone()));
        let pairing = Arc::new(PairingManager::new(owners.clone(), events.clone()));
        let host: Arc<dyn RouterHost> =
            Arc::new(TauriRouterHost::new(app.clone(), registry.clone()));
        let boot_ctx: Arc<dyn ImBootContext> = Arc::new(TauriBootContext::new(app.clone()));
        Self::with_parts(registry, owners, pairing, events, host, boot_ctx)
    }

    /// 注入全部依赖（测试用）。
    pub(crate) fn with_parts(
        registry: Arc<AdapterRegistry>,
        owners: Arc<dyn OwnerStore>,
        pairing: Arc<PairingManager>,
        events: Arc<dyn ImEventSink>,
        host: Arc<dyn RouterHost>,
        boot_ctx: Arc<dyn ImBootContext>,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                registry,
                owners,
                pairing,
                events,
                host,
                boot_ctx,
                router: Mutex::new(None),
                pending_prompts: Mutex::new(HashMap::new()),
                logins: Mutex::new(HashMap::new()),
                login_seq: AtomicU64::new(0),
                polling: Mutex::new(HashSet::new()),
                channels: Mutex::new(HashMap::new()),
                shutdown_token: CancellationToken::new(),
                shut_down: AtomicBool::new(false),
                _runtime: std::marker::PhantomData,
            }),
        }
    }

    pub fn registry(&self) -> &Arc<AdapterRegistry> {
        &self.inner.registry
    }

    /// 创建（幂等）router；必须在 tokio 上下文内调用。
    fn ensure_router(&self) -> Result<Arc<ImRouter>, String> {
        let mut slot = self.inner.router.lock();
        // 与 `shutdown` 在 router 锁上串行：停机取走 router 之后不得被并发启动重建
        if self.inner.shut_down.load(Ordering::SeqCst) {
            return Err(MANAGER_STOPPED.to_string());
        }
        if let Some(r) = slot.as_ref() {
            return Ok(r.clone());
        }
        let rt = Handle::try_current().map_err(|e| format!("无 tokio 运行时: {e}"))?;
        let router = ImRouter::new(
            self.inner.host.clone(),
            self.inner.owners.clone(),
            self.inner.pairing.clone(),
            rt,
        );
        *slot = Some(router.clone());
        Ok(router)
    }

    /// 启动：创建 router + 自启动所有已启用的渠道（失败只留痕，不阻断应用）。
    pub async fn start(&self) {
        if self.inner.shut_down.load(Ordering::SeqCst) {
            tracing::warn!("IM 管理器已停机，忽略启动请求");
            return;
        }
        if let Err(e) = self.ensure_router() {
            tracing::error!("IM router 创建失败，跳过渠道自动启动: {e}");
            return;
        }
        let cfg = self.inner.boot_ctx.config();
        for factory in self.inner.registry.factories() {
            if !is_channel_enabled(&cfg, factory.channel_id) {
                continue;
            }
            if let Err(e) = self.start_channel(factory.channel_id).await {
                tracing::error!("IM 渠道 {} 启动失败: {e}", factory.channel_id);
            }
        }
    }

    /// 取（或建）某渠道的控制块。
    fn ctl(&self, channel: &str) -> Arc<ChannelCtl> {
        self.inner
            .channels
            .lock()
            .entry(channel.to_string())
            .or_insert_with(|| {
                Arc::new(ChannelCtl {
                    lock: Arc::new(AsyncMutex::new(())),
                    boot_cancel: Mutex::new(CancellationToken::new()),
                })
            })
            .clone()
    }

    /// 获取渠道串行锁：等锁期间停机 / `extra` 取消即放弃（不会卡在已被取消的操作后面）。
    async fn acquire(
        &self,
        ctl: &ChannelCtl,
        extra: Option<&CancellationToken>,
    ) -> Result<OwnedMutexGuard<()>, String> {
        let extra_cancelled = async {
            match extra {
                Some(t) => t.cancelled().await,
                None => std::future::pending::<()>().await,
            }
        };
        tokio::select! {
            g = ctl.lock.clone().lock_owned() => Ok(g),
            _ = self.inner.shutdown_token.cancelled() => Err(MANAGER_STOPPED.to_string()),
            _ = extra_cancelled => Err(BOOT_CANCELLED.to_string()),
        }
    }

    pub async fn start_channel(&self, channel: &str) -> Result<(), String> {
        self.start_channel_with(channel, None).await
    }

    /// `extra`：调用方自己的取消令牌（登录会话）——它被取消时同样中止本次启动。
    async fn start_channel_with(
        &self,
        channel: &str,
        extra: Option<&CancellationToken>,
    ) -> Result<(), String> {
        let ctl = self.ctl(channel);
        let _guard = self.acquire(&ctl, extra).await?;
        self.start_locked(channel, &ctl, extra).await
    }

    /// 前提：调用方已持有该渠道的串行锁。
    async fn start_locked(
        &self,
        channel: &str,
        ctl: &ChannelCtl,
        extra: Option<&CancellationToken>,
    ) -> Result<(), String> {
        let router = self.ensure_router()?;
        let existing = self.inner.registry.adapter(channel);
        let adapter: Arc<dyn ImChannelAdapter> = match existing.clone() {
            Some(a) => a,
            None => {
                let Some(factory) = self.inner.registry.factory(channel) else {
                    tracing::warn!("未注册的渠道: {channel}");
                    return Ok(());
                };
                (factory.create)()?
            }
        };

        if existing.is_none() {
            let r = router.clone();
            let rt = Handle::try_current().map_err(|e| format!("无 tokio 运行时: {e}"))?;
            adapter.on_message(Arc::new(move |msg: InboundImMessage| {
                let r = r.clone();
                rt.spawn(async move { r.handle_message(msg).await });
            }));
            adapter.set_event_sink(Arc::new(RelaySink {
                next: self.inner.events.clone(),
                mgr: Arc::downgrade(&self.inner),
                rt: Handle::try_current().map_err(|e| format!("无 tokio 运行时: {e}"))?,
            }));
            self.inner.registry.register_adapter(adapter.clone());
        }

        // 状态跃迁统一由 manager 转事件（渠道不自行 emit，事件总线单一归属）。
        // 每次（重新）启动都重新装配即可（渠道只保留单个 handler）。
        let events = self.inner.events.clone();
        let ch = channel.to_string();
        adapter.on_status_change(Arc::new(move |s| {
            events.emit(
                EVENT_IM_STATUS_CHANGED,
                json!({ "channel": ch, "status": s.as_str() }),
            );
        }));

        // boot 自装配配置：凭证不全返回 false（跳过启动），失败向上抛（由调用方反馈）。
        // boot 可被 stop / restart / 登录取消 / 停机真正取消：取消后补一次 `stop()` 回收已起的任务，
        // 不留孤儿连接。
        let boot_token = self.inner.shutdown_token.child_token();
        *ctl.boot_cancel.lock() = boot_token.clone();
        let extra_cancelled = async {
            match extra {
                Some(t) => t.cancelled().await,
                None => std::future::pending::<()>().await,
            }
        };
        let booted = tokio::select! {
            r = adapter.boot(self.inner.boot_ctx.clone()) => Some(r),
            _ = boot_token.cancelled() => None,
            _ = extra_cancelled => None,
        };
        let Some(result) = booted else {
            adapter.stop().await;
            return Err(BOOT_CANCELLED.to_string());
        };
        result?;
        // boot 刚好在停机的同一刻完成：停机已经扫过一遍适配器，这里自己收尾，不让它留在运行
        if self.inner.shut_down.load(Ordering::SeqCst) || boot_token.is_cancelled() {
            adapter.stop().await;
            return Err(BOOT_CANCELLED.to_string());
        }

        // 登录即绑定 owner（渠道无关）：扫码/授权登录者本人即 owner。
        self.auto_bind_owner(channel, &adapter);
        Ok(())
    }

    /// 仅未绑定时自动写入（不覆盖手动配置）；绑定后作废挂起的配对挑战，防旧码再覆盖新绑定。
    fn auto_bind_owner(&self, channel: &str, adapter: &Arc<dyn ImChannelAdapter>) {
        let Some(account) = adapter.login_account_id().filter(|a| !a.is_empty()) else {
            return;
        };
        if self.inner.owners.bound_owner(channel).is_some() {
            return; // 已绑定（本人或其他账号）→ 尊重既有配置，不覆盖
        }
        match self.inner.owners.bind(channel, &account) {
            Ok(()) => {
                self.inner.pairing.invalidate(channel);
                tracing::info!("{channel} owner 自动绑定完成");
            }
            // best-effort：绑定失败不阻塞渠道启动（用户仍可在设置页手动绑定）
            Err(e) => tracing::warn!("{channel} owner 自动绑定失败: {e}"),
        }
    }

    pub async fn stop_channel(&self, channel: &str) {
        let ctl = self.ctl(channel);
        // 先取消在飞的 boot（否则要等它自然结束），再排队拿锁
        ctl.boot_cancel.lock().cancel();
        let Ok(_guard) = self.acquire(&ctl, None).await else {
            return; // 停机中：`shutdown` 自己会停全部渠道
        };
        if let Some(a) = self.inner.registry.adapter(channel) {
            a.stop().await;
        }
    }

    pub async fn restart(&self, channel: &str) -> Result<(), String> {
        let ctl = self.ctl(channel);
        // 后来者覆盖先来者：取消在飞的 boot，排队拿锁后 stop → start 在同一把锁内完成
        ctl.boot_cancel.lock().cancel();
        let _guard = self.acquire(&ctl, None).await?;
        if let Some(a) = self.inner.registry.adapter(channel) {
            a.stop().await;
        }
        self.start_locked(channel, &ctl, None).await
    }

    pub fn status(&self, channel: &str) -> ImChannelStatus {
        self.inner
            .registry
            .adapter(channel)
            .map_or(ImChannelStatus::Disconnected, |a| a.status())
    }

    /// 广播某渠道当前状态（`im://status-changed`）。
    pub fn emit_status(&self, channel: &str) {
        self.inner.events.emit(
            EVENT_IM_STATUS_CHANGED,
            json!({ "channel": channel, "status": self.status(channel).as_str() }),
        );
    }

    // ── 通用交互式登录（扫码/授权链接等，渠道无关）──────────────────────────

    fn fail_login(&self, channel: &str, error: &str) {
        self.inner.events.emit(
            EVENT_IM_LOGIN_FAIL,
            json!({ "channel": channel, "error": error }),
        );
    }

    /// 开启新的登录会话：取消该渠道上一个会话（其在飞的请求随之中止）并作废旧提示。
    fn begin_login(&self, channel: &str) -> LoginSession {
        let session = LoginSession {
            id: self.inner.login_seq.fetch_add(1, Ordering::SeqCst) + 1,
            token: self.inner.shutdown_token.child_token(),
        };
        let prev = self
            .inner
            .logins
            .lock()
            .insert(channel.to_string(), session.clone());
        if let Some(p) = prev {
            p.token.cancel();
        }
        self.inner.pending_prompts.lock().remove(channel);
        session
    }

    fn session_is_current(&self, channel: &str, session: &LoginSession) -> bool {
        !session.token.is_cancelled()
            && self
                .inner
                .logins
                .lock()
                .get(channel)
                .is_some_and(|s| s.id == session.id)
    }

    /// 广播登录提示并登记为待确认：「会话仍有效」的判断、登记、广播都在 `logins` 锁内，
    /// 与 `cancel_login` 严格串行（取消之后不会再有提示被弹出）。会话已失效返回 false。
    fn publish_prompt(&self, channel: &str, session: &LoginSession, prompt: LoginPrompt) -> bool {
        let logins = self.inner.logins.lock();
        let current = !session.token.is_cancelled()
            && logins.get(channel).is_some_and(|s| s.id == session.id);
        if !current {
            return false;
        }
        let prompt_url = prompt.prompt_url.clone();
        self.inner
            .pending_prompts
            .lock()
            .insert(channel.to_string(), prompt);
        self.inner.events.emit(
            EVENT_IM_LOGIN_PROMPT,
            json!({ "channel": channel, "promptUrl": prompt_url }),
        );
        true
    }

    /// 发起交互式登录：按需启动渠道 → `login()` → 广播登录提示（二维码内容/授权链接）。
    /// 整个过程可被 `cancel_login` / 新登录 / 停机真正取消（取消后静默返回，不再 emit）。
    pub async fn login(&self, channel: &str) {
        if self.inner.shut_down.load(Ordering::SeqCst) {
            return;
        }
        let session = self.begin_login(channel);
        // 按需启动：用户可能在 start 完成前就点了「扫码登录」
        if self.inner.registry.adapter(channel).is_none() {
            if let Err(e) = self.start_channel_with(channel, Some(&session.token)).await {
                if session.token.is_cancelled() || self.inner.shut_down.load(Ordering::SeqCst) {
                    return; // 登录被取消/停机：静默
                }
                tracing::error!("按需启动 {channel} 失败: {e}");
                self.fail_login(channel, &format!("渠道启动失败: {e}"));
                return;
            }
        }
        if !self.session_is_current(channel, &session) {
            return;
        }
        let Some(adapter) = self.inner.registry.adapter(channel) else {
            self.fail_login(channel, "渠道未注册");
            return;
        };
        let Some(login) = adapter.as_login_capable() else {
            self.fail_login(channel, "该渠道不支持交互式登录");
            return;
        };
        let result = tokio::select! {
            r = login.login() => r,
            _ = session.token.cancelled() => return,
        };
        match result {
            Ok(prompt) => {
                self.publish_prompt(channel, &session, prompt);
            }
            Err(e) => {
                if self.session_is_current(channel, &session) {
                    self.fail_login(channel, &e);
                }
            }
        }
    }

    /// 轮询登录状态：确认后凭据已由 adapter 持久化，重启渠道恢复会话再广播结果。
    /// 每渠道单飞：已有轮询在飞时直接忽略（前端 2s 定时触发 × 长轮询 ~35s，不堆积并发）；
    /// `cancel_login` / 新登录 / 停机会取消在飞轮询，取消后不再 emit。
    pub async fn poll_login(&self, channel: &str) {
        let Some(adapter) = self.inner.registry.adapter(channel) else {
            return;
        };
        let Some(session) = self.inner.logins.lock().get(channel).cloned() else {
            return;
        };
        let Some(prompt) = self.inner.pending_prompts.lock().get(channel).cloned() else {
            return;
        };
        let Some(login) = adapter.as_login_capable() else {
            return;
        };
        let Some(_flight) = PollFlight::try_acquire(&self.inner.polling, channel) else {
            return; // 上一次轮询还在飞
        };
        let events = &self.inner.events;
        let polled = tokio::select! {
            r = login.poll_login(&prompt) => r,
            _ = session.token.cancelled() => return,
        };
        match polled {
            Ok(outcome) => {
                if outcome.confirmed {
                    // 凭据已由 adapter 落库：即便此刻并发被取消也要把收尾做完（重启渠道、广播真实状态）
                    {
                        let mut logins = self.inner.logins.lock();
                        if logins.get(channel).is_some_and(|s| s.id == session.id) {
                            logins.remove(channel);
                        }
                        self.inner.pending_prompts.lock().remove(channel);
                    }
                    if let Err(e) = self.restart(channel).await {
                        tracing::error!("登录确认后重启 {channel} 失败: {e}");
                    }
                    // 广播重启后的真实状态：本路径不经 start/stop/restart 命令处理器（各自事后 emit）
                    self.emit_status(channel);
                } else {
                    if !self.session_is_current(channel, &session) {
                        return; // 轮询期间会话已被取消/替换：丢弃结果
                    }
                    // 二维码过期自动换码：替换 pending 提示并广播（前端展示新码、继续轮询）
                    if let Some(p) = outcome.refreshed_prompt {
                        if !self.publish_prompt(channel, &session, p) {
                            return;
                        }
                    }
                    // 需要用户补充输入（如微信配对验证码）：前端经 im://login-input 提交
                    if let Some(need) = outcome.need_input {
                        events.emit(
                            EVENT_IM_LOGIN_INPUT_REQUIRED,
                            json!({ "channel": channel, "hint": need.hint }),
                        );
                    }
                }
                // 凭据落库之后再广播结果（pollLogin 返回即已落库），设置页读到的是新值
                events.emit(
                    EVENT_IM_LOGIN_RESULT,
                    json!({ "channel": channel, "confirmed": outcome.confirmed }),
                );
            }
            Err(e) => {
                if !self.session_is_current(channel, &session) {
                    return;
                }
                events.emit(
                    EVENT_IM_LOGIN_RESULT,
                    json!({ "channel": channel, "confirmed": false, "error": e }),
                );
            }
        }
    }

    /// 取消登录：真正中止在飞的 `login()` / `poll_login()` / 按需 `boot()`，并作废待确认提示。
    pub fn cancel_login(&self, channel: &str) {
        let mut logins = self.inner.logins.lock();
        if let Some(s) = logins.remove(channel) {
            s.token.cancel();
        }
        self.inner.pending_prompts.lock().remove(channel);
    }

    /// 提交交互式登录的补充输入（如微信配对验证码）。
    pub fn submit_login_input(&self, channel: &str, input: &str) {
        if let Some(a) = self.inner.registry.adapter(channel) {
            if let Some(login) = a.as_login_capable() {
                login.submit_login_input(input);
            }
        }
    }

    // ── 主人配对 ─────────────────────────────────────────────────────────────

    /// 校验设置页提交的配对码（显式放行）；结果经 `im://pairing-result` 广播并返回。
    pub fn confirm_pairing(&self, channel: &str, code: &str) -> PairingConfirm {
        let result = self.inner.pairing.confirm(channel, code);
        self.inner.events.emit(
            EVENT_IM_PAIRING_RESULT,
            json!({
                "channel": channel,
                "ok": result.ok,
                "externalUserId": result.external_user_id,
                "error": result.error,
            }),
        );
        if result.ok {
            // router 每条消息都实时读 owner 绑定（无缓存），无需重启渠道
            tracing::info!("{channel} owner 经配对码绑定完成");
        }
        result
    }

    // ── 工具主动发送 ─────────────────────────────────────────────────────────

    /// `im_send` / `send_sticker` 的统一出口：校验渠道就绪 → 按 `im.plainTextReply` 剥离
    /// Markdown → 调适配器。收件人白名单、限流与确认门由调用方（工具层）在 Rust 侧完成。
    pub async fn send(&self, req: ImSendRequest) -> ImSendOutcome {
        let ch = req.channel.as_str();
        // 富媒体（send_sticker 表情）仅 QQ 落地（2026-11-05 裁决：不做跨平台通用抽象）
        if req.media.is_some() && ch != "qq" {
            return ImSendOutcome::failure(format!("渠道 '{ch}' 不支持发送表情（仅 QQ）"));
        }
        let Some(adapter) = self.inner.registry.adapter(ch) else {
            return ImSendOutcome::failure(format!("渠道 '{ch}' 未启动（请在设置页开启并登录）"));
        };
        let status = adapter.status();
        if status != ImChannelStatus::Connected {
            return ImSendOutcome::failure(format!(
                "渠道 '{ch}' 当前状态为 {}，未就绪",
                status.as_str()
            ));
        }
        let text = if req.media.is_none() && self.inner.host.plain_text_reply() {
            markdown_to_plain(&req.text)
        } else {
            req.text.clone()
        };
        let out = OutboundImMessage {
            channel: req.channel.clone(),
            external_user_id: req.to_user.clone(),
            external_conversation_id: req.to_user.clone(),
            text: Some(text).filter(|t| !t.is_empty()),
            media: req.media.clone(),
            reply_token: None,
        };
        match tokio::time::timeout(SEND_TIMEOUT, adapter.send(out)).await {
            Ok(r) => r,
            // 超时≠失败：适配器的请求可能已送达对端。文案必须带 SEND_OUTCOME_UNKNOWN，
            // 调用方（spontaneous 的 L11 防重发）据此按已发处理。
            Err(_) => ImSendOutcome::failure(format!(
                "发送超时（{} 秒内未完成，{SEND_OUTCOME_UNKNOWN}）",
                SEND_TIMEOUT.as_secs()
            )),
        }
    }

    // ── 生命周期 ──

    /// 优雅停机（`ordered_shutdown` 调用）：取消所有在飞 boot / 登录、停 router、停全部渠道。幂等、终态。
    pub async fn shutdown(&self) {
        if self.inner.shut_down.swap(true, Ordering::SeqCst) {
            return;
        }
        // 子令牌全部级联取消：正在 boot 的渠道会自行 stop 收尾，等锁的启动/登录直接放弃
        self.inner.shutdown_token.cancel();
        self.inner.logins.lock().clear();
        self.inner.pending_prompts.lock().clear();
        let router = self.inner.router.lock().take();
        if let Some(r) = router {
            r.shutdown();
        }
        for a in self.inner.registry.adapters() {
            a.stop().await;
        }
    }
}

#[cfg(test)]
mod tests;
