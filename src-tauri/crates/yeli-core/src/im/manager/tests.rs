//! ImManager 单测：渠道生命周期 / 状态事件 / 登录即绑定 owner / 交互式登录 / 配对 / 主动发送 /
//! 并发治理（单飞轮询、登录取消、boot 取消、启停串行、停机终态）/ 停机。
//! 适配器用本地 `ProbeAdapter` 桩，router 宿主用 `MockHost`。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::{json, Value};

use super::*;
use crate::events::EVENT_IM_PAIRING_PENDING;
use crate::im::pairing::test_doubles::{MemOwners, RecEvents};
use crate::im::registry::ChannelFactory;
use crate::im::test_doubles::{MockHost, TestCtx};
use crate::im::types::{
    InboundHandler, LoginCapableAdapter, LoginNeedInput, LoginPollOutcome, StatusHandler,
};

type Mock = tauri::test::MockRuntime;

/// 可编排的适配器桩：支持登录能力、状态上报、入站注入、发送记录。
struct ProbeAdapter {
    id: String,
    boots: AtomicUsize,
    stops: AtomicUsize,
    status: Mutex<ImChannelStatus>,
    status_handler: Mutex<Option<StatusHandler>>,
    handler: Mutex<Option<InboundHandler>>,
    account: Mutex<Option<String>>,
    sent: Mutex<Vec<OutboundImMessage>>,
    fail_send: Mutex<Option<String>>,
    boot_error: Mutex<Option<String>>,
    inputs: Mutex<Vec<String>>,
    login_result: Mutex<Result<LoginPrompt, String>>,
    poll_results: Mutex<Vec<Result<LoginPollOutcome, String>>>,
    login_capable: bool,
    sink: Mutex<Option<Arc<dyn ImEventSink>>>,
    /// 人为延迟（并发/取消用例）：boot / login / poll_login 各自先睡再返回
    boot_delay: Mutex<Duration>,
    login_delay: Mutex<Duration>,
    poll_delay: Mutex<Duration>,
    poll_calls: AtomicUsize,
    /// boot 并发度记账：同一时刻在飞的 boot 数及历史峰值
    active_boots: AtomicUsize,
    max_active_boots: AtomicUsize,
}

/// boot 在飞计数守卫：future 被取消（drop）时也要回落计数。
struct BootGuard<'a>(&'a AtomicUsize);
impl Drop for BootGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl ProbeAdapter {
    fn new(id: &str, login_capable: bool) -> Arc<Self> {
        Arc::new(Self {
            id: id.into(),
            boots: AtomicUsize::new(0),
            stops: AtomicUsize::new(0),
            status: Mutex::new(ImChannelStatus::Disconnected),
            status_handler: Mutex::new(None),
            handler: Mutex::new(None),
            account: Mutex::new(None),
            sent: Mutex::new(Vec::new()),
            fail_send: Mutex::new(None),
            boot_error: Mutex::new(None),
            inputs: Mutex::new(Vec::new()),
            login_result: Mutex::new(Ok(LoginPrompt {
                prompt_url: "qr://1".into(),
                payload: json!("P1"),
            })),
            poll_results: Mutex::new(Vec::new()),
            login_capable,
            sink: Mutex::new(None),
            boot_delay: Mutex::new(Duration::ZERO),
            login_delay: Mutex::new(Duration::ZERO),
            poll_delay: Mutex::new(Duration::ZERO),
            poll_calls: AtomicUsize::new(0),
            active_boots: AtomicUsize::new(0),
            max_active_boots: AtomicUsize::new(0),
        })
    }

    fn set_status(&self, s: ImChannelStatus) {
        *self.status.lock() = s;
        let h = self.status_handler.lock().clone();
        if let Some(h) = h {
            h(s);
        }
    }
}

#[async_trait]
impl ImChannelAdapter for ProbeAdapter {
    fn channel_id(&self) -> &str {
        &self.id
    }
    fn label(&self) -> &str {
        "探针"
    }
    async fn boot(&self, _ctx: Arc<dyn ImBootContext>) -> Result<bool, String> {
        self.boots.fetch_add(1, Ordering::SeqCst);
        let now = self.active_boots.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_active_boots.fetch_max(now, Ordering::SeqCst);
        let _active = BootGuard(&self.active_boots);
        let delay = *self.boot_delay.lock();
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        if let Some(e) = self.boot_error.lock().clone() {
            return Err(e);
        }
        self.set_status(ImChannelStatus::Connected);
        Ok(true)
    }
    async fn stop(&self) {
        self.stops.fetch_add(1, Ordering::SeqCst);
        self.set_status(ImChannelStatus::Disconnected);
    }
    fn status(&self) -> ImChannelStatus {
        *self.status.lock()
    }
    fn on_message(&self, handler: InboundHandler) {
        *self.handler.lock() = Some(handler);
    }
    async fn send(&self, msg: OutboundImMessage) -> ImSendOutcome {
        self.sent.lock().push(msg);
        match self.fail_send.lock().clone() {
            Some(e) => ImSendOutcome::failure(e),
            None => ImSendOutcome::success(),
        }
    }
    fn login_account_id(&self) -> Option<String> {
        self.account.lock().clone()
    }
    fn set_event_sink(&self, sink: Arc<dyn ImEventSink>) {
        *self.sink.lock() = Some(sink);
    }
    fn on_status_change(&self, handler: StatusHandler) {
        *self.status_handler.lock() = Some(handler);
    }
    fn as_login_capable(&self) -> Option<&dyn LoginCapableAdapter> {
        self.login_capable
            .then_some(self as &dyn LoginCapableAdapter)
    }
}

#[async_trait]
impl LoginCapableAdapter for ProbeAdapter {
    async fn login(&self) -> Result<LoginPrompt, String> {
        let delay = *self.login_delay.lock();
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        self.login_result.lock().clone()
    }
    async fn poll_login(&self, _p: &LoginPrompt) -> Result<LoginPollOutcome, String> {
        self.poll_calls.fetch_add(1, Ordering::SeqCst);
        let delay = *self.poll_delay.lock();
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        let mut q = self.poll_results.lock();
        if q.is_empty() {
            Ok(LoginPollOutcome::default())
        } else {
            q.remove(0)
        }
    }
    fn submit_login_input(&self, input: &str) {
        self.inputs.lock().push(input.into());
    }
}

struct Fx {
    mgr: ImManager<Mock>,
    host: Arc<MockHost>,
    owners: Arc<MemOwners>,
    events: Arc<RecEvents>,
    ctx: Arc<TestCtx>,
    registry: Arc<AdapterRegistry>,
}

fn fx() -> Fx {
    let registry = Arc::new(AdapterRegistry::new());
    let owners = Arc::new(MemOwners::default());
    let events = Arc::new(RecEvents::default());
    let pairing = Arc::new(PairingManager::new(owners.clone(), events.clone()));
    let host = MockHost::new();
    let ctx = TestCtx::arc();
    let mgr = ImManager::with_parts(
        registry.clone(),
        owners.clone(),
        pairing,
        events.clone(),
        host.clone(),
        ctx.clone(),
    );
    Fx {
        mgr,
        host,
        owners,
        events,
        ctx,
        registry,
    }
}

fn payloads(ev: &RecEvents, name: &str) -> Vec<Value> {
    ev.events
        .lock()
        .iter()
        .filter(|(e, _)| e == name)
        .map(|(_, p)| p.clone())
        .collect()
}

async fn wait_until<F: Fn() -> bool>(what: &str, cond: F) {
    for _ in 0..300 {
        if cond() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("等待超时: {what}");
}

fn req(channel: &str, text: &str) -> ImSendRequest {
    ImSendRequest {
        channel: channel.into(),
        to_user: "owner-1".into(),
        text: text.into(),
        media: None,
    }
}

// ── 工厂路径：创建 → 装配 → 入站接 router ──────────────────────────────────

static FACTORY_PROBE: OnceLock<Arc<ProbeAdapter>> = OnceLock::new();

fn factory_create() -> Result<Arc<dyn ImChannelAdapter>, String> {
    let p = FACTORY_PROBE.get_or_init(|| ProbeAdapter::new("factory-probe", false));
    Ok(p.clone())
}

#[tokio::test]
async fn start_channel_creates_via_factory_boots_and_routes_inbound_messages() {
    let f = fx();
    f.registry.register_factory(ChannelFactory {
        channel_id: "factory-probe",
        label: "探针",
        create: factory_create,
    });
    f.owners
        .map
        .lock()
        .insert("factory-probe".into(), "user1".into());
    f.mgr.start_channel("factory-probe").await.expect("start");
    let probe = FACTORY_PROBE.get().expect("created").clone();
    assert_eq!(probe.boots.load(Ordering::SeqCst), 1);
    assert!(f.registry.adapter("factory-probe").is_some());
    assert!(probe.sink.lock().is_some(), "事件出口已注入");

    // 适配器入站 → router → SessionLoop 投递（host 桩记录）
    f.host
        .add_adapter(Arc::new(crate::im::test_doubles::StubAdapter::new(
            "factory-probe",
            "探针",
        )));
    let handler = probe.handler.lock().clone().expect("on_message 已接线");
    handler(InboundImMessage {
        channel: "factory-probe".into(),
        external_user_id: "user1".into(),
        external_conversation_id: "c".into(),
        content_type: crate::im::types::ImContentType::Text,
        text: Some("你好".into()),
        media_url: None,
        raw: json!({}),
        received_at: 0,
    });
    wait_until("消息进 SessionLoop", || !f.host.pushed.lock().is_empty()).await;
    assert_eq!(f.host.pushed.lock()[0].0, "im-owner");
}

#[tokio::test]
async fn unknown_channel_start_is_a_noop() {
    let f = fx();
    assert_eq!(f.mgr.start_channel("nope").await, Ok(()));
    assert!(f.registry.adapter("nope").is_none());
    assert_eq!(f.mgr.status("nope"), ImChannelStatus::Disconnected);
}

#[tokio::test]
async fn boot_failure_propagates_to_the_caller() {
    let f = fx();
    let p = ProbeAdapter::new("qq", false);
    *p.boot_error.lock() = Some("token 失败".into());
    f.registry.register_adapter(p);
    assert_eq!(f.mgr.start_channel("qq").await, Err("token 失败".into()));
}

#[tokio::test]
async fn start_autostarts_only_enabled_channels() {
    let f = fx();
    fn mk_qq() -> Result<Arc<dyn ImChannelAdapter>, String> {
        Ok(ProbeAdapter::new("qq", false))
    }
    fn mk_wx() -> Result<Arc<dyn ImChannelAdapter>, String> {
        Ok(ProbeAdapter::new("wechat", true))
    }
    f.registry.register_factory(ChannelFactory {
        channel_id: "qq",
        label: "QQ",
        create: mk_qq,
    });
    f.registry.register_factory(ChannelFactory {
        channel_id: "wechat",
        label: "微信",
        create: mk_wx,
    });
    f.ctx.config.lock().wechat.enabled = true;
    f.mgr.start().await;
    assert!(f.registry.adapter("wechat").is_some());
    assert!(f.registry.adapter("qq").is_none(), "未启用的渠道不自启动");
    f.mgr.shutdown().await;
}

// ── 状态事件 ─────────────────────────────────────────────────────────────

#[tokio::test]
async fn status_transitions_are_relayed_as_status_changed_events() {
    let f = fx();
    let p = ProbeAdapter::new("qq", false);
    f.registry.register_adapter(p.clone());
    f.mgr.start_channel("qq").await.expect("start");
    p.set_status(ImChannelStatus::Reconnecting);
    p.set_status(ImChannelStatus::Connected);
    let seen: Vec<Value> = payloads(&f.events, EVENT_IM_STATUS_CHANGED);
    let statuses: Vec<&str> = seen.iter().filter_map(|v| v["status"].as_str()).collect();
    assert_eq!(statuses, vec!["connected", "reconnecting", "connected"]);
    assert!(seen.iter().all(|v| v["channel"] == "qq"));
}

#[tokio::test]
async fn emit_status_reports_disconnected_for_unstarted_channels() {
    let f = fx();
    f.mgr.emit_status("wechat");
    assert_eq!(
        payloads(&f.events, EVENT_IM_STATUS_CHANGED),
        vec![json!({ "channel": "wechat", "status": "disconnected" })]
    );
}

#[tokio::test]
async fn stop_and_restart_drive_the_adapter() {
    let f = fx();
    let p = ProbeAdapter::new("qq", false);
    f.registry.register_adapter(p.clone());
    f.mgr.start_channel("qq").await.expect("start");
    f.mgr.stop_channel("qq").await;
    assert_eq!(f.mgr.status("qq"), ImChannelStatus::Disconnected);
    f.mgr.restart("qq").await.expect("restart");
    assert_eq!(
        p.stops.load(Ordering::SeqCst),
        2,
        "stop + restart 内的 stop"
    );
    assert_eq!(p.boots.load(Ordering::SeqCst), 2);
    assert_eq!(f.mgr.status("qq"), ImChannelStatus::Connected);
}

// ── 登录即绑定 owner ─────────────────────────────────────────────────────

#[tokio::test]
async fn login_account_is_auto_bound_as_owner_and_voids_pending_pairing() {
    let f = fx();
    // 先有一个挂起的配对挑战（陌生人先发了消息）
    let code = f.mgr.inner.pairing.challenge_for("wechat", "stranger");
    let p = ProbeAdapter::new("wechat", true);
    *p.account.lock() = Some("scanner@im.wechat".into());
    f.registry.register_adapter(p);
    f.mgr.start_channel("wechat").await.expect("start");
    assert!(f.owners.is_owner("wechat", "scanner@im.wechat"));
    // 登录路径绑定后，挂起的旧挑战码不得再用来「覆盖」刚绑定的 owner
    assert!(!f.mgr.inner.pairing.confirm("wechat", &code).ok);
    assert!(f.owners.is_owner("wechat", "scanner@im.wechat"));
}

#[tokio::test]
async fn auto_bind_never_overwrites_an_existing_owner() {
    let f = fx();
    f.owners
        .map
        .lock()
        .insert("wechat".into(), "manual-owner".into());
    let p = ProbeAdapter::new("wechat", true);
    *p.account.lock() = Some("scanner@im.wechat".into());
    f.registry.register_adapter(p);
    f.mgr.start_channel("wechat").await.expect("start");
    assert!(f.owners.is_owner("wechat", "manual-owner"));
    assert!(f.owners.bind_calls.lock().is_empty(), "已绑定时不得再写");
}

#[tokio::test]
async fn auto_bind_failure_does_not_block_start() {
    let f = fx();
    *f.owners.fail_bind.lock() = true;
    let p = ProbeAdapter::new("wechat", true);
    *p.account.lock() = Some("scanner@im.wechat".into());
    f.registry.register_adapter(p);
    assert_eq!(f.mgr.start_channel("wechat").await, Ok(()));
}

// ── 交互式登录 ───────────────────────────────────────────────────────────

#[tokio::test]
async fn login_broadcasts_prompt_and_poll_confirms_with_restart_and_result() {
    let f = fx();
    let p = ProbeAdapter::new("wechat", true);
    f.registry.register_adapter(p.clone());
    f.mgr.login("wechat").await;
    assert_eq!(
        payloads(&f.events, EVENT_IM_LOGIN_PROMPT),
        vec![json!({ "channel": "wechat", "promptUrl": "qr://1" })]
    );
    // 确认：重启渠道 + 广播真实状态 + 结果
    p.poll_results.lock().push(Ok(LoginPollOutcome {
        confirmed: true,
        ..Default::default()
    }));
    f.mgr.poll_login("wechat").await;
    assert_eq!(p.boots.load(Ordering::SeqCst), 1, "确认后重启 → boot");
    assert_eq!(
        payloads(&f.events, EVENT_IM_LOGIN_RESULT),
        vec![json!({ "channel": "wechat", "confirmed": true })]
    );
    assert!(
        payloads(&f.events, EVENT_IM_STATUS_CHANGED)
            .iter()
            .any(|v| v["status"] == "connected"),
        "重启后广播真实状态"
    );
    // 提示已消费：再 poll 不再有任何动作
    let before = f.events.events.lock().len();
    f.mgr.poll_login("wechat").await;
    assert_eq!(f.events.events.lock().len(), before);
}

#[tokio::test]
async fn poll_login_unconfirmed_variants_broadcast_prompt_refresh_and_input_request() {
    let f = fx();
    let p = ProbeAdapter::new("wechat", true);
    f.registry.register_adapter(p.clone());
    f.mgr.login("wechat").await;
    p.poll_results.lock().push(Ok(LoginPollOutcome {
        confirmed: false,
        refreshed_prompt: Some(LoginPrompt {
            prompt_url: "qr://2".into(),
            payload: json!("P2"),
        }),
        need_input: Some(LoginNeedInput {
            hint: Some("输入验证码".into()),
        }),
    }));
    f.mgr.poll_login("wechat").await;
    assert_eq!(
        payloads(&f.events, EVENT_IM_LOGIN_PROMPT).last(),
        Some(&json!({ "channel": "wechat", "promptUrl": "qr://2" }))
    );
    assert_eq!(
        payloads(&f.events, EVENT_IM_LOGIN_INPUT_REQUIRED),
        vec![json!({ "channel": "wechat", "hint": "输入验证码" })]
    );
    assert_eq!(
        payloads(&f.events, EVENT_IM_LOGIN_RESULT),
        vec![json!({ "channel": "wechat", "confirmed": false })]
    );
}

#[tokio::test]
async fn poll_login_error_is_reported_in_the_result_event() {
    let f = fx();
    let p = ProbeAdapter::new("wechat", true);
    f.registry.register_adapter(p.clone());
    f.mgr.login("wechat").await;
    p.poll_results.lock().push(Err("二维码多次失效".into()));
    f.mgr.poll_login("wechat").await;
    assert_eq!(
        payloads(&f.events, EVENT_IM_LOGIN_RESULT),
        vec![json!({ "channel": "wechat", "confirmed": false, "error": "二维码多次失效" })]
    );
}

#[tokio::test]
async fn login_failures_are_reported_as_login_fail() {
    let f = fx();
    // 渠道不存在
    f.mgr.login("ghost").await;
    // 渠道存在但不支持登录
    f.registry.register_adapter(ProbeAdapter::new("qq", false));
    f.mgr.login("qq").await;
    // adapter.login() 报错
    let p = ProbeAdapter::new("wechat", true);
    *p.login_result.lock() = Err("HTTP 502".into());
    f.registry.register_adapter(p);
    f.mgr.login("wechat").await;
    let errs: Vec<String> = payloads(&f.events, EVENT_IM_LOGIN_FAIL)
        .iter()
        .map(|v| v["error"].as_str().unwrap_or_default().to_string())
        .collect();
    assert_eq!(
        errs,
        vec!["渠道未注册", "该渠道不支持交互式登录", "HTTP 502"]
    );
}

#[tokio::test]
async fn cancel_login_drops_the_pending_prompt_and_input_is_forwarded() {
    let f = fx();
    let p = ProbeAdapter::new("wechat", true);
    f.registry.register_adapter(p.clone());
    f.mgr.login("wechat").await;
    f.mgr.cancel_login("wechat");
    p.poll_results.lock().push(Ok(LoginPollOutcome {
        confirmed: true,
        ..Default::default()
    }));
    f.mgr.poll_login("wechat").await;
    assert_eq!(p.boots.load(Ordering::SeqCst), 0, "取消后 poll 无效");
    f.mgr.submit_login_input("wechat", "123456");
    assert_eq!(p.inputs.lock().as_slice(), &["123456".to_string()]);
    // 不支持登录的渠道静默忽略
    f.registry.register_adapter(ProbeAdapter::new("qq", false));
    f.mgr.submit_login_input("qq", "x");
}

// ── 主人配对 ─────────────────────────────────────────────────────────────

#[tokio::test]
async fn pairing_confirm_binds_owner_and_broadcasts_result() {
    let f = fx();
    let pairing_events = f.events.clone();
    // 经 router 发起挑战：未绑定渠道的陌生人消息
    f.host
        .add_adapter(Arc::new(crate::im::test_doubles::StubAdapter::new(
            "qq", "QQ",
        )));
    let router = f.mgr.ensure_router().expect("router");
    router
        .handle_message(InboundImMessage {
            channel: "qq".into(),
            external_user_id: "stranger".into(),
            external_conversation_id: "c".into(),
            content_type: crate::im::types::ImContentType::Text,
            text: Some("hi".into()),
            media_url: None,
            raw: json!({}),
            received_at: 0,
        })
        .await;
    assert_eq!(pairing_events.count(EVENT_IM_PAIRING_PENDING), 1);
    let code = f.host.adapters.lock()["qq"]
        .texts()
        .first()
        .and_then(|t| {
            t.split_whitespace()
                .find(|w| w.len() == 6 && w.chars().all(|c| c.is_ascii_digit()))
                .map(str::to_string)
        })
        .expect("回复里带配对码");

    let wrong = f.mgr.confirm_pairing("qq", "not-it");
    assert!(!wrong.ok);
    let ok = f.mgr.confirm_pairing("qq", &code);
    assert!(ok.ok);
    assert!(f.owners.is_owner("qq", "stranger"));
    let results = payloads(&f.events, EVENT_IM_PAIRING_RESULT);
    assert_eq!(results.len(), 2);
    assert_eq!(results[0]["ok"], false);
    assert_eq!(
        results[1],
        json!({ "channel": "qq", "ok": true, "externalUserId": "stranger", "error": null })
    );
}

// ── 主动发送（im_send / send_sticker 出口）──────────────────────────────────

#[tokio::test]
async fn send_requires_a_started_and_connected_channel() {
    let f = fx();
    let out = f.mgr.send(req("qq", "hi")).await;
    assert!(!out.ok);
    assert!(out.error.unwrap_or_default().contains("未启动"));

    let p = ProbeAdapter::new("qq", false);
    f.registry.register_adapter(p.clone());
    let out = f.mgr.send(req("qq", "hi")).await;
    let err = out.error.unwrap_or_default();
    assert!(
        err.contains("disconnected") && err.contains("未就绪"),
        "{err}"
    );
    assert!(p.sent.lock().is_empty());
}

#[tokio::test]
async fn send_strips_markdown_by_default_and_honours_the_switch() {
    let f = fx();
    let p = ProbeAdapter::new("qq", false);
    p.set_status(ImChannelStatus::Connected);
    f.registry.register_adapter(p.clone());

    assert!(
        f.mgr
            .send(req("qq", "**重点**：看[文档](http://x)"))
            .await
            .ok
    );
    assert_eq!(
        p.sent.lock()[0].text.as_deref(),
        Some("重点：看文档"),
        "im_send 统一应用 plainTextReply"
    );
    assert_eq!(p.sent.lock()[0].external_user_id, "owner-1");
    assert_eq!(p.sent.lock()[0].external_conversation_id, "owner-1");

    *f.host.plain.lock() = false;
    assert!(f.mgr.send(req("qq", "**重点**")).await.ok);
    assert_eq!(p.sent.lock()[1].text.as_deref(), Some("**重点**"));
}

#[tokio::test]
async fn send_media_is_qq_only_and_skips_text_stripping() {
    let f = fx();
    let qq = ProbeAdapter::new("qq", false);
    qq.set_status(ImChannelStatus::Connected);
    let wx = ProbeAdapter::new("wechat", true);
    wx.set_status(ImChannelStatus::Connected);
    f.registry.register_adapter(qq.clone());
    f.registry.register_adapter(wx.clone());
    let mut r = req("wechat", "");
    r.media = Some(OutboundImMedia {
        file_name: "a.png".into(),
        data_base64: "QUJD".into(),
    });
    let out = f.mgr.send(r.clone()).await;
    assert!(out.error.unwrap_or_default().contains("仅 QQ"));
    assert!(wx.sent.lock().is_empty());

    r.channel = "qq".into();
    r.text = "*原样*".into();
    assert!(f.mgr.send(r).await.ok);
    let sent = qq.sent.lock()[0].clone();
    assert!(sent.media.is_some());
    assert_eq!(
        sent.text.as_deref(),
        Some("*原样*"),
        "带媒体时文本不做 Markdown 剥离"
    );
}

#[tokio::test]
async fn send_propagates_adapter_failure() {
    let f = fx();
    let p = ProbeAdapter::new("qq", false);
    p.set_status(ImChannelStatus::Connected);
    *p.fail_send.lock() = Some("QQ API 403".into());
    f.registry.register_adapter(p);
    let out = f.mgr.send(req("qq", "x")).await;
    assert_eq!(out, ImSendOutcome::failure("QQ API 403"));
}

// ── 停机 ──

#[tokio::test]
async fn shutdown_stops_channels_clears_pending_login_and_is_idempotent() {
    let f = fx();
    let p = ProbeAdapter::new("wechat", true);
    f.registry.register_adapter(p.clone());
    f.mgr.start_channel("wechat").await.expect("start");
    f.mgr.login("wechat").await;
    f.mgr.shutdown().await;
    f.mgr.shutdown().await;
    assert_eq!(p.stops.load(Ordering::SeqCst), 1, "幂等：只停一次");
    // 停机清掉待确认的登录提示：之后 poll_login 无任何动作
    p.poll_results.lock().push(Ok(LoginPollOutcome {
        confirmed: true,
        ..Default::default()
    }));
    let before = f.events.events.lock().len();
    f.mgr.poll_login("wechat").await;
    assert_eq!(f.events.events.lock().len(), before);
    assert_eq!(p.boots.load(Ordering::SeqCst), 1);
}

// 并发治理用例（单飞轮询 / 登录取消 / boot 取消 / 启停串行 / 停机终态 / 发送超时语义）单独成文件：
// 沿用本文件的探针适配器与夹具（子模块可见父模块私有项）。
#[cfg(test)]
mod concurrency;
