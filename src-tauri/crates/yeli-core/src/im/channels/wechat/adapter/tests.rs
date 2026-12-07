//! 微信适配器单测：会话恢复 / 登录状态机映射 / 轮询派发 / 过期重登 / 发送，均走 mock HTTP。

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::{json, Value};
use tokio::runtime::Handle;

use super::*;
use crate::im::mock_net::{HttpHandler, MockHttp};
use crate::im::pairing::test_doubles::RecEvents;
use crate::im::test_doubles::TestCtx;

const FAST: Timing = Timing {
    base_ms: 1,
    session_base_ms: 1,
    idle_pause_ms: 1,
};

struct Fx {
    adapter: WeChatChannelAdapter,
    http: MockHttp,
    updates: Arc<Mutex<VecDeque<Value>>>,
    qr_status: Arc<Mutex<VecDeque<Value>>>,
}

async fn fx() -> Fx {
    let updates: Arc<Mutex<VecDeque<Value>>> = Arc::new(Mutex::new(VecDeque::new()));
    let qr_status: Arc<Mutex<VecDeque<Value>>> = Arc::new(Mutex::new(VecDeque::new()));
    let (u2, q2) = (updates.clone(), qr_status.clone());
    let handler: HttpHandler = Arc::new(move |req| {
        let body = if req.path.starts_with("/ilink/bot/get_bot_qrcode") {
            json!({ "qrcode": "QR1", "qrcode_img_content": "https://liteapp/q/1" })
        } else if req.path.starts_with("/ilink/bot/get_qrcode_status") {
            q2.lock()
                .pop_front()
                .unwrap_or_else(|| json!({ "status": "wait" }))
        } else if req.path.starts_with("/ilink/bot/getupdates") {
            u2.lock()
                .pop_front()
                .unwrap_or_else(|| json!({ "ret": 0, "msgs": [] }))
        } else if req.path.starts_with("/ilink/bot/sendmessage") {
            json!({ "ret": 0 })
        } else {
            json!({})
        };
        (200, body.to_string())
    });
    let http = MockHttp::start(handler).await;
    let client = Arc::new(ILinkClient::with_base(
        crate::im::mock_net::test_client(),
        http.base.clone(),
    ));
    let adapter = WeChatChannelAdapter::with_client(client, Handle::current(), FAST);
    Fx {
        adapter,
        http,
        updates,
        qr_status,
    }
}

fn logged_in_ctx(base: &str) -> Arc<TestCtx> {
    let ctx = TestCtx::arc();
    ctx.config.lock().wechat.bot_id = "bot1".into();
    ctx.config.lock().wechat.user_id = "owner@im.wechat".into();
    {
        let mut s = ctx.secrets.lock();
        s.wechat_bot_token = "wx_tok".into();
        s.wechat_sync_buf = "CURSOR_0".into();
        s.wechat_base_url = base.into();
        s.wechat_context_tokens = [("owner@im.wechat".to_string(), "ctx0".to_string())].into();
    }
    ctx
}

fn text_msg(id: &str, from: &str, text: &str, ctx_token: &str) -> Value {
    json!({
        "seq": 1, "message_id": id, "from_user_id": from, "to_user_id": "bot",
        "message_type": 1, "context_token": ctx_token,
        "item_list": [{ "type": 1, "text_item": { "text": text } }]
    })
}

async fn wait_until<F: Fn() -> bool>(what: &str, cond: F) {
    for _ in 0..400 {
        if cond() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("等待超时: {what}");
}

// ── boot / 会话恢复 ──────────────────────────────────────────────────────

#[tokio::test]
async fn boot_restores_persisted_session_and_exposes_login_account() {
    let f = fx().await;
    let ctx = logged_in_ctx(&f.http.base);
    assert_eq!(f.adapter.boot(ctx).await, Ok(true));
    assert!(f.adapter.client().is_logged_in());
    assert_eq!(f.adapter.client().sync_buf(), "CURSOR_0");
    assert_eq!(
        f.adapter
            .client()
            .context_tokens()
            .get("owner@im.wechat")
            .map(String::as_str),
        Some("ctx0")
    );
    assert_eq!(
        f.adapter.login_account_id().as_deref(),
        Some("owner@im.wechat"),
        "供 manager 自动绑定 owner"
    );
    assert_eq!(f.adapter.status(), ImChannelStatus::Connected);
    f.adapter.stop().await;
    assert_eq!(f.adapter.status(), ImChannelStatus::Disconnected);
}

#[tokio::test]
async fn boot_without_credentials_stays_disconnected_and_always_returns_true() {
    let f = fx().await;
    assert_eq!(
        f.adapter.boot(TestCtx::arc()).await,
        Ok(true),
        "微信无预置凭证要求：恒启动"
    );
    // 未扫码登录时不得长期显示「连接中」：保持 disconnected，仅经 im://login-required 提示
    assert_eq!(f.adapter.status(), ImChannelStatus::Disconnected);
    assert!(f.adapter.login_account_id().is_none());
    assert_eq!(f.http.count("/ilink/bot/getupdates"), 0, "未登录不发长轮询");
    f.adapter.stop().await;
}

#[tokio::test]
async fn partial_credentials_do_not_restore_a_session() {
    let f = fx().await;
    let ctx = logged_in_ctx(&f.http.base);
    ctx.config.lock().wechat.user_id = String::new();
    f.adapter.boot(ctx).await.expect("boot");
    assert!(!f.adapter.client().is_logged_in());
    f.adapter.stop().await;
}

// ── 登录状态机映射 ────────────────────────────────────────────────────────

#[tokio::test]
async fn login_returns_qr_content_as_prompt_and_token_as_payload() {
    let f = fx().await;
    let p = f.adapter.login().await.expect("login");
    assert_eq!(p.prompt_url, "https://liteapp/q/1");
    assert_eq!(p.payload, json!("QR1"));
}

#[tokio::test]
async fn poll_login_confirmed_persists_credentials_and_login_time() {
    let f = fx().await;
    let ctx = TestCtx::arc();
    f.adapter.boot(ctx.clone()).await.expect("boot");
    f.qr_status.lock().push_back(json!({
        "status": "confirmed", "bot_token": "NEW", "ilink_bot_id": "b9", "ilink_user_id": "scanner@im.wechat", "baseurl": "https://idc.x"
    }));
    let out = f
        .adapter
        .poll_login(&LoginPrompt {
            prompt_url: "u".into(),
            payload: json!("QR1"),
        })
        .await
        .expect("poll");
    assert!(out.confirmed);
    assert_eq!(ctx.last_persisted("im.wechat.botToken"), Some(json!("NEW")));
    assert_eq!(ctx.last_persisted("im.wechat.botId"), Some(json!("b9")));
    assert_eq!(
        ctx.last_persisted("im.wechat.userId"),
        Some(json!("scanner@im.wechat"))
    );
    assert_eq!(
        ctx.last_persisted("im.wechat.baseUrl"),
        Some(json!("https://idc.x"))
    );
    assert!(
        ctx.last_persisted("im.wechat.loginTime")
            .and_then(|v| v.as_i64())
            .unwrap_or(0)
            > 0
    );
    assert_eq!(
        f.adapter.login_account_id().as_deref(),
        Some("scanner@im.wechat")
    );
    f.adapter.stop().await;
}

#[tokio::test]
async fn poll_login_wait_and_scaned_do_not_confirm_or_persist() {
    let f = fx().await;
    let ctx = TestCtx::arc();
    f.adapter.boot(ctx.clone()).await.expect("boot");
    f.qr_status.lock().push_back(json!({ "status": "wait" }));
    f.qr_status.lock().push_back(json!({ "status": "scaned" }));
    let prompt = LoginPrompt {
        prompt_url: "u".into(),
        payload: json!("QR1"),
    };
    assert_eq!(
        f.adapter.poll_login(&prompt).await,
        Ok(LoginPollOutcome::default())
    );
    assert_eq!(
        f.adapter.poll_login(&prompt).await,
        Ok(LoginPollOutcome::default())
    );
    assert!(ctx.last_persisted("im.wechat.loginTime").is_none());
    f.adapter.stop().await;
}

#[tokio::test]
async fn poll_login_need_verifycode_surfaces_hint_and_input_is_submitted() {
    let f = fx().await;
    f.adapter.boot(TestCtx::arc()).await.expect("boot");
    f.qr_status
        .lock()
        .push_back(json!({ "status": "need_verifycode", "verify_tip": "验证码输入错误" }));
    f.qr_status
        .lock()
        .push_back(json!({ "status": "need_verifycode" }));
    let prompt = LoginPrompt {
        prompt_url: "u".into(),
        payload: json!("QR1"),
    };
    let out = f.adapter.poll_login(&prompt).await.expect("poll");
    assert_eq!(
        out.need_input.and_then(|n| n.hint).as_deref(),
        Some("验证码输入错误")
    );
    // 服务端没给 tip：用默认文案
    f.adapter.submit_login_input("654321");
    let out = f.adapter.poll_login(&prompt).await.expect("poll");
    assert_eq!(
        out.need_input.and_then(|n| n.hint).as_deref(),
        Some("请输入手机微信上显示的配对验证码")
    );
    // 第二次轮询携带了提交的验证码
    let polls = f.http.find("/ilink/bot/get_qrcode_status");
    assert!(!polls[0].path.contains("verify_code"));
    assert!(
        polls[1].path.contains("verify_code=654321"),
        "{}",
        polls[1].path
    );
    f.adapter.stop().await;
}

#[tokio::test]
async fn poll_login_expired_refreshes_qr_within_budget_then_fails() {
    let f = fx().await;
    f.adapter.boot(TestCtx::arc()).await.expect("boot");
    let prompt = LoginPrompt {
        prompt_url: "u".into(),
        payload: json!("QR1"),
    };
    f.adapter.login().await.expect("login 归零预算");
    for _ in 0..3 {
        f.qr_status.lock().push_back(json!({ "status": "expired" }));
        let out = f.adapter.poll_login(&prompt).await.expect("预算内换码");
        assert!(!out.confirmed);
        assert_eq!(
            out.refreshed_prompt.map(|p| p.prompt_url).as_deref(),
            Some("https://liteapp/q/1")
        );
    }
    f.qr_status.lock().push_back(json!({ "status": "expired" }));
    let err = f.adapter.poll_login(&prompt).await.expect_err("预算耗尽");
    assert!(err.contains("多次失效"), "{err}");
    // verify_code_blocked 与 expired 共享预算
    f.adapter.login().await.expect("重新发起登录 → 预算归零");
    f.qr_status
        .lock()
        .push_back(json!({ "status": "verify_code_blocked" }));
    assert!(f
        .adapter
        .poll_login(&prompt)
        .await
        .expect("换码")
        .refreshed_prompt
        .is_some());
    f.adapter.stop().await;
}

#[tokio::test]
async fn poll_login_binded_redirect_needs_a_valid_local_session() {
    let f = fx().await;
    f.adapter.boot(TestCtx::arc()).await.expect("boot");
    f.qr_status
        .lock()
        .push_back(json!({ "status": "binded_redirect" }));
    let prompt = LoginPrompt {
        prompt_url: "u".into(),
        payload: json!("QR1"),
    };
    let err = f.adapter.poll_login(&prompt).await.expect_err("本地无凭证");
    assert!(err.contains("请重新扫码"), "{err}");
    f.adapter.stop().await;

    let f = fx().await;
    f.adapter
        .boot(logged_in_ctx(&f.http.base))
        .await
        .expect("boot");
    f.qr_status
        .lock()
        .push_back(json!({ "status": "binded_redirect" }));
    assert!(
        f.adapter
            .poll_login(&prompt)
            .await
            .expect("已登录")
            .confirmed
    );
    f.adapter.stop().await;
}

// ── 轮询循环 ─────────────────────────────────────────────────────────────

#[tokio::test]
async fn poll_loop_dispatches_text_skips_noise_and_dedups() {
    let f = fx().await;
    let got: Arc<Mutex<Vec<InboundImMessage>>> = Arc::new(Mutex::new(Vec::new()));
    let g2 = got.clone();
    f.adapter.on_message(Arc::new(move |m| g2.lock().push(m)));
    let statuses: Arc<Mutex<Vec<ImChannelStatus>>> = Arc::new(Mutex::new(Vec::new()));
    let s2 = statuses.clone();
    f.adapter
        .on_status_change(Arc::new(move |s| s2.lock().push(s)));

    let mut bot_msg = text_msg("m-bot", "owner@im.wechat", "机器人消息", "c");
    bot_msg["message_type"] = json!(2);
    let mut image_only = text_msg("m3", "owner@im.wechat", "", "c");
    image_only["item_list"] = json!([{ "type": 2 }]);
    f.updates.lock().push_back(json!({
        "ret": 0, "get_updates_buf": "CURSOR_9",
        "msgs": [
            text_msg("m1", "owner@im.wechat", "你好", "ctx-1"),
            text_msg("m1", "owner@im.wechat", "你好（重投）", "ctx-1"),     // 同 id → 去重
            bot_msg,                                                         // 非用户消息 → 跳过
            image_only,                                                      // 纯图片 → 跳过
            text_msg("m4", "owner@im.wechat", "第二条", "ctx-2"),
        ]
    }));
    let ctx = logged_in_ctx(&f.http.base);
    f.adapter.boot(ctx.clone()).await.expect("boot");
    wait_until("收到两条", || got.lock().len() == 2).await;
    let msgs = got.lock().clone();
    assert_eq!(msgs[0].text.as_deref(), Some("你好"));
    assert_eq!(msgs[1].text.as_deref(), Some("第二条"));
    assert_eq!(msgs[0].channel, "wechat");
    assert_eq!(msgs[0].external_user_id, "owner@im.wechat");
    assert_eq!(msgs[0].external_conversation_id, "owner@im.wechat");
    assert_eq!(
        f.adapter.extract_reply_token(&msgs[0].raw).as_deref(),
        Some("ctx-1")
    );
    // 游标与 context_token 经 ctx 持久化
    assert_eq!(
        ctx.last_persisted("im.wechat.syncBuf"),
        Some(json!("CURSOR_9"))
    );
    assert_eq!(
        ctx.last_persisted("im.wechat.contextTokens"),
        Some(json!({ "owner@im.wechat": "ctx-2" }))
    );
    f.adapter.stop().await;
}

#[tokio::test]
async fn poll_loop_promotes_disconnected_to_connected_after_first_poll() {
    let f = fx().await;
    let ctx = TestCtx::arc();
    f.adapter.boot(ctx).await.expect("boot");
    assert_eq!(f.adapter.status(), ImChannelStatus::Disconnected);
    // 扫码确认后（凭证注入）轮询自动开始，首个响应后进入 connected
    let statuses: Arc<Mutex<Vec<ImChannelStatus>>> = Arc::new(Mutex::new(Vec::new()));
    let s2 = statuses.clone();
    f.adapter
        .on_status_change(Arc::new(move |s| s2.lock().push(s)));
    f.adapter.client().set_credentials(ILinkCredentials {
        token: "t".into(),
        bot_id: "b".into(),
        user_id: "u".into(),
        base_url: f.http.base.clone(),
    });
    wait_until("connected", || {
        f.adapter.status() == ImChannelStatus::Connected
    })
    .await;
    assert_eq!(statuses.lock().as_slice(), &[ImChannelStatus::Connected]);
    f.adapter.stop().await;
}

#[tokio::test]
async fn session_expiry_clears_persisted_session_and_requests_relogin() {
    let f = fx().await;
    let events = Arc::new(RecEvents::default());
    f.adapter.set_event_sink(events.clone());
    f.updates.lock().push_back(json!({ "ret": -14 }));
    let ctx = logged_in_ctx(&f.http.base);
    f.adapter.boot(ctx.clone()).await.expect("boot");
    wait_until("发出重登请求", || {
        events.count(EVENT_IM_LOGIN_REQUIRED) >= 1
    })
    .await;
    // 服务器判死的会话不得在重启后复活：凭据/游标/context_tokens 全清
    assert_eq!(ctx.last_persisted("im.wechat.botToken"), Some(json!("")));
    assert_eq!(ctx.last_persisted("im.wechat.botId"), Some(json!("")));
    assert_eq!(ctx.last_persisted("im.wechat.userId"), Some(json!("")));
    assert_eq!(ctx.last_persisted("im.wechat.loginTime"), Some(json!(0)));
    assert_eq!(ctx.last_persisted("im.wechat.syncBuf"), Some(json!("")));
    assert_eq!(
        ctx.last_persisted("im.wechat.contextTokens"),
        Some(json!({}))
    );
    assert_eq!(ctx.last_persisted("im.wechat.baseUrl"), Some(Value::Null));
    assert!(!f.adapter.client().is_logged_in());
    assert!(f.adapter.login_account_id().is_none());
    let ev = events.events.lock()[0].1.clone();
    assert_eq!(
        ev,
        json!({ "channel": "wechat", "reason": "session-expired" })
    );
    f.adapter.stop().await;
}

#[tokio::test]
async fn repeated_session_expiry_ends_in_error_state() {
    let f = fx().await;
    // 每次轮询都 -14；每次过期后补回凭证模拟「重登又过期」（额度 3 次，第 4 次转 error）
    for _ in 0..8 {
        f.updates.lock().push_back(json!({ "ret": -14 }));
    }
    let ctx = logged_in_ctx(&f.http.base);
    f.adapter.boot(ctx).await.expect("boot");
    let base = f.http.base.clone();
    let client = f.adapter.client().clone();
    for _ in 0..400 {
        if f.adapter.status() == ImChannelStatus::Error {
            break;
        }
        if !client.is_logged_in() {
            client.set_credentials(ILinkCredentials {
                token: "t".into(),
                bot_id: "b".into(),
                user_id: "u".into(),
                base_url: base.clone(),
            });
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(f.adapter.status(), ImChannelStatus::Error);
}

#[tokio::test]
async fn boot_twice_restarts_polling_without_duplicating_it() {
    let f = fx().await;
    let ctx = logged_in_ctx(&f.http.base);
    f.adapter.boot(ctx.clone()).await.expect("boot1");
    f.adapter.boot(ctx).await.expect("boot2");
    tokio::time::sleep(Duration::from_millis(60)).await;
    f.adapter.stop().await;
    tokio::time::sleep(Duration::from_millis(40)).await; // 让飞行中的请求落地
    let after_stop = f.http.count("/ilink/bot/getupdates");
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(
        f.http.count("/ilink/bot/getupdates"),
        after_stop,
        "stop 后不再轮询"
    );
}

// ── 发送 ─────────────────────────────────────────────────────────────────

#[tokio::test]
async fn send_delegates_to_ilink_with_reply_token_fallback() {
    let f = fx().await;
    f.adapter
        .boot(logged_in_ctx(&f.http.base))
        .await
        .expect("boot");
    let msg = OutboundImMessage {
        channel: "wechat".into(),
        external_user_id: "owner@im.wechat".into(),
        external_conversation_id: "owner@im.wechat".into(),
        text: Some("回复".into()),
        ..Default::default()
    };
    assert!(f.adapter.send(msg.clone()).await.ok);
    let mut with_token = msg;
    with_token.reply_token = Some("explicit-ctx".into());
    assert!(f.adapter.send(with_token).await.ok);
    let sends = f.http.find("/ilink/bot/sendmessage");
    assert_eq!(sends.len(), 2);
    assert_eq!(
        sends[0].json()["msg"]["context_token"],
        "ctx0",
        "缓存的 context_token 兜底"
    );
    assert_eq!(sends[1].json()["msg"]["context_token"], "explicit-ctx");
    f.adapter.stop().await;
}

#[tokio::test]
async fn send_without_session_fails_cleanly() {
    let f = fx().await;
    let res = f
        .adapter
        .send(OutboundImMessage {
            channel: "wechat".into(),
            external_user_id: "u".into(),
            external_conversation_id: "u".into(),
            text: Some("x".into()),
            ..Default::default()
        })
        .await;
    assert!(!res.ok);
    assert_eq!(res.error.as_deref(), Some("Not logged in"));
}

#[tokio::test]
async fn adapter_declares_login_capability_and_identity() {
    let f = fx().await;
    assert_eq!(f.adapter.channel_id(), "wechat");
    assert_eq!(f.adapter.label(), "微信");
    assert!(f.adapter.as_login_capable().is_some());
}
