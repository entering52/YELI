//! QQ 渠道单测：协议解析（纯函数）+ mock HTTP / mock WS 回归 + WS 门禁回归。

use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use parking_lot::Mutex;
use serde_json::{json, Value};
use tokio::runtime::Handle;
use tokio_tungstenite::tungstenite::Message;

use super::adapter::{
    parse_c2c_event, resolve_target, QqChannelAdapter, QqEndpoints, Target, INTENTS_C2C,
};
use super::gateway::{
    GatewayParams, GatewayStatus, QqEvent, QqGateway, ValidatedWsConnector, WsConnector,
};
use crate::im::mock_net::{accept_ws, bind_ws, HttpHandler, LocalWsConnector, MockHttp};
use crate::im::test_doubles::TestCtx;
use crate::im::types::{
    ImChannelAdapter, ImContentType, InboundImMessage, OutboundImMedia, OutboundImMessage,
};
use crate::im::ImChannelStatus;

const OPENID: &str = "OPENID123";

fn ev(v: Value) -> QqEvent {
    serde_json::from_value(v).expect("event json")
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

fn out(text: &str) -> OutboundImMessage {
    OutboundImMessage {
        channel: "qq".into(),
        external_user_id: OPENID.into(),
        external_conversation_id: OPENID.into(),
        text: Some(text.into()),
        ..Default::default()
    }
}

// ── 协议解析（纯函数）────────────────────────────────────────────────────

#[test]
fn parses_c2c_message_create() {
    let e = ev(json!({
        "op": 0, "s": 7, "t": "C2C_MESSAGE_CREATE",
        "d": { "author": { "user_openid": OPENID }, "content": "你好", "msg_id": "m-1" }
    }));
    let (msg_id, inbound) = parse_c2c_event(&e, 42).expect("应解析");
    assert_eq!(msg_id, "m-1");
    assert_eq!(inbound.channel, "qq");
    assert_eq!(inbound.external_user_id, OPENID);
    assert_eq!(inbound.external_conversation_id, OPENID);
    assert_eq!(inbound.content_type, ImContentType::Text);
    assert_eq!(inbound.text.as_deref(), Some("你好"));
    assert_eq!(inbound.received_at, 42);
    assert_eq!(
        inbound.raw["msg_id"], "m-1",
        "raw 即 dispatch d，供 extract_reply_token"
    );
}

#[test]
fn ignores_other_events_and_malformed_payloads() {
    // 非 dispatch / 非 C2C / 群 @ 消息一律不解析
    assert!(parse_c2c_event(
        &ev(json!({ "op": 10, "d": { "heartbeat_interval": 1 } })),
        0
    )
    .is_none());
    assert!(parse_c2c_event(&ev(json!({ "op": 0, "t": "READY", "d": {} })), 0).is_none());
    let group = json!({
        "op": 0, "t": "GROUP_AT_MESSAGE_CREATE",
        "d": { "author": { "member_openid": "M" }, "content": "x", "group_openid": "G" }
    });
    assert!(parse_c2c_event(&ev(group), 0).is_none());
    // 缺 author
    assert!(parse_c2c_event(
        &ev(json!({ "op": 0, "t": "C2C_MESSAGE_CREATE", "d": { "content": "x" } })),
        0
    )
    .is_none());
}

#[test]
fn missing_msg_id_parses_with_empty_id_and_content_defaults_empty() {
    let e = ev(json!({
        "op": 0, "t": "C2C_MESSAGE_CREATE",
        "d": { "author": { "user_openid": OPENID } }
    }));
    let (msg_id, inbound) = parse_c2c_event(&e, 0).expect("应解析");
    assert_eq!(msg_id, "");
    assert_eq!(inbound.text.as_deref(), Some(""));
}

#[test]
fn target_resolution_c2c_group_and_injection_guard() {
    let mut m = out("x");
    assert_eq!(resolve_target(&m), Ok(Target::C2c(OPENID.into())));
    m.external_conversation_id = "group:GROUP_OPENID-1".into();
    assert_eq!(
        resolve_target(&m),
        Ok(Target::Group("GROUP_OPENID-1".into()))
    );
    // 路径注入 / 空 / 超长 / 非法字符
    for bad in ["../admin", "a/b", "", "a b", "x?y=1", "a%2Fb"] {
        let mut m = out("x");
        m.external_user_id = bad.into();
        assert!(resolve_target(&m).is_err(), "应拒绝 user {bad:?}");
        let mut g = out("x");
        g.external_conversation_id = format!("group:{bad}");
        assert!(resolve_target(&g).is_err(), "应拒绝 group {bad:?}");
    }
    let mut long = out("x");
    long.external_user_id = "A".repeat(129);
    assert!(resolve_target(&long).is_err());
}

#[test]
fn gateway_status_maps_resuming_into_reconnecting() {
    assert_eq!(
        GatewayStatus::Resuming.to_channel(),
        ImChannelStatus::Reconnecting
    );
    assert_eq!(
        GatewayStatus::Reconnecting.to_channel(),
        ImChannelStatus::Reconnecting
    );
    assert_eq!(
        GatewayStatus::Connected.to_channel(),
        ImChannelStatus::Connected
    );
    assert_eq!(GatewayStatus::Error.to_channel(), ImChannelStatus::Error);
    assert_eq!(
        GatewayStatus::Disconnected.to_channel(),
        ImChannelStatus::Disconnected
    );
}

#[tokio::test]
async fn reply_token_is_the_dispatch_msg_id() {
    let a = QqChannelAdapter::new().expect("adapter");
    assert_eq!(
        a.extract_reply_token(&json!({ "msg_id": "abc" })),
        Some("abc".into())
    );
    assert_eq!(a.extract_reply_token(&json!({ "msg_id": 5 })), None);
    assert_eq!(a.extract_reply_token(&json!({})), None);
}

// ── WS 门禁回归（生产连接器）─────────────────────────────────────────────

#[tokio::test]
async fn production_connector_rejects_everything_outside_the_qq_gate() {
    let c = ValidatedWsConnector;
    for url in [
        "ws://api.sgroup.qq.com/websocket",           // 非 wss
        "wss://evil.example.com/websocket",           // 外部域名
        "wss://api.sgroup.qq.com.evil.com/websocket", // 后缀混淆
        "wss://user:pw@api.sgroup.qq.com/websocket",  // userinfo
        "wss://127.0.0.1/websocket",                  // IP
        "wss://api.sgroup.qq.com:8443/websocket",     // 非 443
        "",
    ] {
        assert!(c.connect(url).await.is_err(), "门禁应拒绝: {url}");
    }
}

#[tokio::test]
async fn gateway_never_connects_to_an_address_that_fails_the_gate() {
    // 服务端「下发」一个回环地址：网关必须拒绝（IP 字面量不在 QQ 域名白名单）
    let (listener, ws_url) = bind_ws().await;
    let evil = ws_url.replace("ws://", "wss://");
    let body = json!({ "url": evil }).to_string();
    let handler: HttpHandler = Arc::new(move |_| (200, body.clone()));
    let http = MockHttp::start(handler).await;

    let gw = QqGateway::new(
        crate::im::mock_net::test_client(),
        Arc::new(ValidatedWsConnector),
        Handle::current(),
    );
    gw.connect(GatewayParams {
        api_base: http.base.clone(),
        intents: INTENTS_C2C,
        access_token: Arc::new(Mutex::new("tok".into())),
        token_refresher: None,
        reconnect_base_ms: 10_000,
    });
    wait_until("网关取到地址", || http.count("/gateway/bot") >= 1).await;
    wait_until("进入重连等待", || {
        gw.status() == GatewayStatus::Reconnecting
    })
    .await;
    // 没有任何连接打到 mock 服务器上
    let accepted = tokio::time::timeout(Duration::from_millis(200), listener.accept()).await;
    assert!(accepted.is_err(), "不得向未通过门禁的地址发起连接");
    assert_ne!(gw.status(), GatewayStatus::Connected);
    gw.disconnect();
}

// ── mock 网关：握手 / 心跳 / 事件 / 重连续传 ───────────────────────────────

fn gateway_http(ws_url: String) -> (HttpHandler, Arc<Mutex<usize>>) {
    let hits = Arc::new(Mutex::new(0usize));
    let h = hits.clone();
    let handler: HttpHandler = Arc::new(move |req| {
        if req.path.starts_with("/gateway/bot") {
            *h.lock() += 1;
            (200, json!({ "url": ws_url }).to_string())
        } else {
            (404, "{}".into())
        }
    });
    (handler, hits)
}

#[tokio::test]
async fn gateway_identifies_heartbeats_and_forwards_events() {
    let (listener, ws_url) = bind_ws().await;
    let (handler, _hits) = gateway_http(ws_url);
    let http = MockHttp::start(handler).await;

    let events: Arc<Mutex<Vec<QqEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let statuses: Arc<Mutex<Vec<GatewayStatus>>> = Arc::new(Mutex::new(Vec::new()));
    let gw = QqGateway::new(
        crate::im::mock_net::test_client(),
        Arc::new(LocalWsConnector),
        Handle::current(),
    );
    let e2 = events.clone();
    gw.on_event(Arc::new(move |e| e2.lock().push(e)));
    let s2 = statuses.clone();
    gw.on_status(Arc::new(move |s| s2.lock().push(s)));
    gw.connect(GatewayParams {
        api_base: http.base.clone(),
        intents: INTENTS_C2C,
        access_token: Arc::new(Mutex::new("tok1".into())),
        token_refresher: None,
        reconnect_base_ms: 20,
    });

    let mut ws = accept_ws(&listener).await;
    // gateway/bot 带鉴权头
    assert_eq!(
        http.find("/gateway/bot")[0]
            .headers
            .get("authorization")
            .map(String::as_str),
        Some("QQBot tok1")
    );

    ws.send(Message::Text(
        json!({ "op": 10, "d": { "heartbeat_interval": 40 } })
            .to_string()
            .into(),
    ))
    .await
    .expect("hello");
    // Identify：token / intents / shard
    let Some(Ok(Message::Text(t))) = ws.next().await else {
        panic!("应收到 Identify")
    };
    let identify: Value = serde_json::from_str(t.as_str()).expect("json");
    assert_eq!(identify["op"], 2);
    assert_eq!(identify["d"]["token"], "QQBot tok1");
    assert_eq!(identify["d"]["intents"], INTENTS_C2C);
    assert_eq!(identify["d"]["shard"], json!([0, 1]));

    ws.send(Message::Text(
        json!({ "op": 0, "s": 1, "t": "READY", "d": { "session_id": "sess-1", "user": { "id": "bot" } } })
            .to_string()
            .into(),
    ))
    .await
    .expect("ready");
    wait_until("connected", || gw.is_connected()).await;

    // 心跳：op 1，d = 最新 seq
    let Some(Ok(Message::Text(t))) = ws.next().await else {
        panic!("应收到心跳")
    };
    let hb: Value = serde_json::from_str(t.as_str()).expect("json");
    assert_eq!(hb["op"], 1);
    assert_eq!(hb["d"], 1);

    // 业务事件原样转发给订阅者
    ws.send(Message::Text(
        json!({ "op": 0, "s": 2, "t": "C2C_MESSAGE_CREATE", "d": { "content": "hi" } })
            .to_string()
            .into(),
    ))
    .await
    .expect("event");
    wait_until("事件转发", || {
        events
            .lock()
            .iter()
            .any(|e| e.t.as_deref() == Some("C2C_MESSAGE_CREATE"))
    })
    .await;
    assert!(statuses.lock().contains(&GatewayStatus::Connected));

    gw.disconnect();
    assert_eq!(gw.status(), GatewayStatus::Disconnected);
}

#[tokio::test]
async fn gateway_reconnects_and_resumes_the_session_with_last_seq() {
    let (listener, ws_url) = bind_ws().await;
    let (handler, hits) = gateway_http(ws_url);
    let http = MockHttp::start(handler).await;
    let gw = QqGateway::new(
        crate::im::mock_net::test_client(),
        Arc::new(LocalWsConnector),
        Handle::current(),
    );
    gw.connect(GatewayParams {
        api_base: http.base.clone(),
        intents: INTENTS_C2C,
        access_token: Arc::new(Mutex::new("tok1".into())),
        token_refresher: Some(Arc::new(|| Box::pin(async { Ok("tok2".to_string()) }))),
        reconnect_base_ms: 10,
    });

    // 第一次连接：Identify → READY(s=5) → 服务端断开
    let mut ws1 = accept_ws(&listener).await;
    ws1.send(Message::Text(
        json!({ "op": 10, "d": { "heartbeat_interval": 10_000 } })
            .to_string()
            .into(),
    ))
    .await
    .expect("hello");
    let _identify = ws1.next().await;
    ws1.send(Message::Text(
        json!({ "op": 0, "s": 5, "t": "READY", "d": { "session_id": "sess-1" } })
            .to_string()
            .into(),
    ))
    .await
    .expect("ready");
    wait_until("connected", || gw.is_connected()).await;
    drop(ws1);

    // 第二次连接：必须 Resume（op 6），带 session_id / seq，且 token 已被刷新
    let mut ws2 = accept_ws(&listener).await;
    ws2.send(Message::Text(
        json!({ "op": 10, "d": { "heartbeat_interval": 10_000 } })
            .to_string()
            .into(),
    ))
    .await
    .expect("hello");
    let Some(Ok(Message::Text(t))) = ws2.next().await else {
        panic!("应收到 Resume")
    };
    let resume: Value = serde_json::from_str(t.as_str()).expect("json");
    assert_eq!(resume["op"], 6);
    assert_eq!(resume["d"]["session_id"], "sess-1");
    assert_eq!(resume["d"]["seq"], 5);
    assert_eq!(
        resume["d"]["token"], "QQBot tok2",
        "重连前经 refresher 刷新 token"
    );
    ws2.send(Message::Text(
        json!({ "op": 0, "s": 6, "t": "RESUMED", "d": {} })
            .to_string()
            .into(),
    ))
    .await
    .expect("resumed");
    wait_until("resumed → connected", || gw.is_connected()).await;
    assert_eq!(*hits.lock(), 2, "每次重连都重新取网关地址");
    gw.disconnect();
}

#[tokio::test]
async fn invalid_session_without_resume_falls_back_to_identify() {
    let (listener, ws_url) = bind_ws().await;
    let (handler, _hits) = gateway_http(ws_url);
    let http = MockHttp::start(handler).await;
    let gw = QqGateway::new(
        crate::im::mock_net::test_client(),
        Arc::new(LocalWsConnector),
        Handle::current(),
    );
    gw.connect(GatewayParams {
        api_base: http.base.clone(),
        intents: INTENTS_C2C,
        access_token: Arc::new(Mutex::new("tok".into())),
        token_refresher: None,
        reconnect_base_ms: 10,
    });
    let mut ws1 = accept_ws(&listener).await;
    ws1.send(Message::Text(
        json!({ "op": 10, "d": { "heartbeat_interval": 10_000 } })
            .to_string()
            .into(),
    ))
    .await
    .expect("hello");
    let _ = ws1.next().await; // identify
    ws1.send(Message::Text(
        json!({ "op": 0, "s": 1, "t": "READY", "d": { "session_id": "s" } })
            .to_string()
            .into(),
    ))
    .await
    .expect("ready");
    wait_until("connected", || gw.is_connected()).await;
    // op 9, d=false：会话不可恢复 → 丢会话，重连后重新 Identify
    ws1.send(Message::Text(
        json!({ "op": 9, "d": false }).to_string().into(),
    ))
    .await
    .expect("invalid");

    let mut ws2 = accept_ws(&listener).await;
    ws2.send(Message::Text(
        json!({ "op": 10, "d": { "heartbeat_interval": 10_000 } })
            .to_string()
            .into(),
    ))
    .await
    .expect("hello");
    let Some(Ok(Message::Text(t))) = ws2.next().await else {
        panic!("应收到 Identify")
    };
    let v: Value = serde_json::from_str(t.as_str()).expect("json");
    assert_eq!(
        v["op"], 2,
        "不可恢复的会话失效后必须重新 Identify，而不是 Resume"
    );
    gw.disconnect();
}

#[tokio::test]
async fn gateway_gives_up_with_error_status_after_the_cap() {
    // 网关地址接口恒 500 ⇒ network_error 档位（上限 10 次）；用极小退避基准快速耗尽
    let handler: HttpHandler = Arc::new(|_| (500, "{}".into()));
    let http = MockHttp::start(handler).await;
    let gw = QqGateway::new(
        crate::im::mock_net::test_client(),
        Arc::new(LocalWsConnector),
        Handle::current(),
    );
    gw.connect(GatewayParams {
        api_base: http.base.clone(),
        intents: INTENTS_C2C,
        access_token: Arc::new(Mutex::new("tok".into())),
        token_refresher: None,
        reconnect_base_ms: 1,
    });
    wait_until("放弃重连 → error", || {
        gw.status() == GatewayStatus::Error
    })
    .await;
    assert_eq!(http.count("/gateway/bot"), 11, "首次 + 10 次重连后超限");
}

// ── 适配器：OAuth / 去重 / 发送 / 401 刷新 / 媒体 ───────────────────────────

struct QqFx {
    adapter: QqChannelAdapter,
    http: MockHttp,
    listener: tokio::net::TcpListener,
    sends: Arc<Mutex<Vec<(String, Value)>>>,
    token_calls: Arc<Mutex<u32>>,
    first_post_401: Arc<Mutex<bool>>,
}

async fn qq_fx() -> QqFx {
    let (listener, ws_url) = bind_ws().await;
    let sends: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
    let token_calls = Arc::new(Mutex::new(0u32));
    let first_post_401 = Arc::new(Mutex::new(false));
    let (s2, t2, f2) = (sends.clone(), token_calls.clone(), first_post_401.clone());
    let handler: HttpHandler = Arc::new(move |req| {
        if req.path == "/app/getAppAccessToken" {
            let mut n = t2.lock();
            *n += 1;
            return (
                200,
                json!({ "access_token": format!("tok{n}"), "expires_in": "7200" }).to_string(),
            );
        }
        if req.path.starts_with("/gateway/bot") {
            return (200, json!({ "url": ws_url }).to_string());
        }
        if req.method == "POST" && req.path.starts_with("/v2/") {
            let mut flag = f2.lock();
            if *flag {
                *flag = false;
                return (401, json!({ "message": "token expired" }).to_string());
            }
            if req.path.ends_with("/files") {
                return (200, json!({ "file_info": "FILE_INFO_1" }).to_string());
            }
            s2.lock().push((req.path.clone(), req.json()));
            return (200, json!({ "id": "sent-1" }).to_string());
        }
        (404, "{}".into())
    });
    let http = MockHttp::start(handler).await;
    let endpoints = QqEndpoints {
        token_url: format!("{}/app/getAppAccessToken", http.base),
        api_base: http.base.clone(),
        api_base_sandbox: format!("{}/sandbox", http.base),
    };
    let adapter = QqChannelAdapter::with_parts(
        crate::im::mock_net::test_client(),
        endpoints,
        Arc::new(LocalWsConnector),
        Handle::current(),
    )
    .expect("adapter");
    QqFx {
        adapter,
        http,
        listener,
        sends,
        token_calls,
        first_post_401,
    }
}

fn qq_ctx(app_id: &str, secret: &str, sandbox: bool) -> Arc<TestCtx> {
    let ctx = TestCtx::arc();
    {
        let mut c = ctx.config.lock();
        c.qq.app_id = app_id.into();
        c.qq.sandbox = sandbox;
    }
    ctx.secrets.lock().qq_app_secret = secret.into();
    ctx
}

#[tokio::test]
async fn boot_skips_when_credentials_are_incomplete() {
    let f = qq_fx().await;
    assert_eq!(f.adapter.boot(qq_ctx("", "s", false)).await, Ok(false));
    assert_eq!(f.adapter.boot(qq_ctx("app", "", false)).await, Ok(false));
    assert_eq!(
        f.http.count("/app/getAppAccessToken"),
        0,
        "凭证不全不发任何请求"
    );
    assert_eq!(f.adapter.status(), ImChannelStatus::Disconnected);
}

#[tokio::test]
async fn boot_surfaces_token_failure_as_error() {
    let handler: HttpHandler = Arc::new(|_| (500, "oops token=SECRET123".into()));
    let http = MockHttp::start(handler).await;
    let endpoints = QqEndpoints {
        token_url: format!("{}/app/getAppAccessToken", http.base),
        ..QqEndpoints::default()
    };
    let adapter = QqChannelAdapter::with_parts(
        crate::im::mock_net::test_client(),
        endpoints,
        Arc::new(LocalWsConnector),
        Handle::current(),
    )
    .expect("adapter");
    let err = adapter
        .boot(qq_ctx("app", "secret", false))
        .await
        .expect_err("应失败");
    assert!(err.contains("500"), "{err}");
    assert!(!err.contains("SECRET123"), "错误文案必须脱敏: {err}");
}

#[tokio::test]
async fn full_flow_boot_receive_dedup_and_send() {
    let f = qq_fx().await;
    let received: Arc<Mutex<Vec<InboundImMessage>>> = Arc::new(Mutex::new(Vec::new()));
    let r2 = received.clone();
    f.adapter.on_message(Arc::new(move |m| r2.lock().push(m)));

    let ctx = qq_ctx("app-1", "secret-1", false);
    assert_eq!(f.adapter.boot(ctx).await, Ok(true));
    // OAuth 请求体：appId + clientSecret
    let tok_req = &f.http.find("/app/getAppAccessToken")[0];
    assert_eq!(
        tok_req.json(),
        json!({ "appId": "app-1", "clientSecret": "secret-1" })
    );

    let mut ws = accept_ws(&f.listener).await;
    ws.send(Message::Text(
        json!({ "op": 10, "d": { "heartbeat_interval": 10_000 } })
            .to_string()
            .into(),
    ))
    .await
    .expect("hello");
    let Some(Ok(Message::Text(t))) = ws.next().await else {
        panic!("identify")
    };
    let identify: Value = serde_json::from_str(t.as_str()).expect("json");
    assert_eq!(identify["d"]["token"], "QQBot tok1");
    ws.send(Message::Text(
        json!({ "op": 0, "s": 1, "t": "READY", "d": { "session_id": "s" } })
            .to_string()
            .into(),
    ))
    .await
    .expect("ready");
    wait_until("connected", || {
        f.adapter.status() == ImChannelStatus::Connected
    })
    .await;

    // 同一 msg_id 重投两次 → 只投递一次（网关 resume 重放场景）
    let dispatch = json!({
        "op": 0, "s": 2, "t": "C2C_MESSAGE_CREATE",
        "d": { "author": { "user_openid": OPENID }, "content": "你好", "msg_id": "dup-1" }
    })
    .to_string();
    ws.send(Message::Text(dispatch.clone().into()))
        .await
        .expect("e1");
    ws.send(Message::Text(dispatch.into())).await.expect("e2");
    wait_until("收到消息", || !received.lock().is_empty()).await;
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(received.lock().len(), 1, "msg_id 去重");
    assert_eq!(received.lock()[0].text.as_deref(), Some("你好"));

    // 文本发送：被动回复令牌 → msg_id，鉴权头带 token
    let mut m = out("回复内容");
    m.reply_token = Some("dup-1".into());
    assert!(f.adapter.send(m).await.ok);
    let (path, body) = f.sends.lock()[0].clone();
    assert_eq!(path, format!("/v2/users/{OPENID}/messages"));
    assert_eq!(
        body,
        json!({ "content": "回复内容", "msg_type": 0, "msg_id": "dup-1" })
    );
    let post = f.http.find("/v2/users").pop().expect("post");
    assert_eq!(
        post.headers.get("authorization").map(String::as_str),
        Some("QQBot tok1")
    );

    // 无回复令牌：不带 msg_id 字段
    assert!(f.adapter.send(out("主动消息")).await.ok);
    assert_eq!(
        f.sends.lock()[1].1,
        json!({ "content": "主动消息", "msg_type": 0 })
    );

    // 群发送走 /v2/groups
    let mut g = out("群消息");
    g.external_conversation_id = "group:GROUP9".into();
    assert!(f.adapter.send(g).await.ok);
    assert_eq!(f.sends.lock()[2].0, "/v2/groups/GROUP9/messages");

    f.adapter.stop().await;
    assert_eq!(f.adapter.status(), ImChannelStatus::Disconnected);
}

#[tokio::test]
async fn send_refreshes_token_once_on_401_and_retries() {
    let f = qq_fx().await;
    assert_eq!(
        f.adapter.boot(qq_ctx("app", "secret", false)).await,
        Ok(true)
    );
    *f.first_post_401.lock() = true;
    assert!(f.adapter.send(out("hi")).await.ok);
    assert_eq!(*f.token_calls.lock(), 2, "boot 一次 + 401 后刷新一次");
    let posts = f.http.find("/v2/users");
    assert_eq!(posts.len(), 2);
    assert_eq!(
        posts[0].headers.get("authorization").map(String::as_str),
        Some("QQBot tok1")
    );
    assert_eq!(
        posts[1].headers.get("authorization").map(String::as_str),
        Some("QQBot tok2")
    );
    f.adapter.stop().await;
}

#[tokio::test]
async fn send_reports_api_error_with_status_and_body() {
    let handler: HttpHandler = Arc::new(|req| {
        if req.path == "/app/getAppAccessToken" {
            (200, json!({ "access_token": "t" }).to_string())
        } else if req.path.starts_with("/gateway/bot") {
            (500, "{}".into())
        } else {
            (
                403,
                json!({ "code": 304003, "message": "no permission" }).to_string(),
            )
        }
    });
    let http = MockHttp::start(handler).await;
    let endpoints = QqEndpoints {
        token_url: format!("{}/app/getAppAccessToken", http.base),
        api_base: http.base.clone(),
        api_base_sandbox: http.base.clone(),
    };
    let adapter = QqChannelAdapter::with_parts(
        crate::im::mock_net::test_client(),
        endpoints,
        Arc::new(LocalWsConnector),
        Handle::current(),
    )
    .expect("adapter");
    assert_eq!(adapter.boot(qq_ctx("a", "s", false)).await, Ok(true));
    let res = adapter.send(out("x")).await;
    assert!(!res.ok);
    let err = res.error.unwrap_or_default();
    assert!(err.starts_with("QQ API 403"), "{err}");
    assert!(err.contains("304003"), "{err}");
    adapter.stop().await;
}

#[tokio::test]
async fn sticker_media_uploads_then_sends_msg_type_7() {
    let f = qq_fx().await;
    assert_eq!(
        f.adapter.boot(qq_ctx("app", "secret", false)).await,
        Ok(true)
    );
    let mut m = out("");
    m.text = None;
    m.reply_token = Some("rt-1".into());
    m.media = Some(OutboundImMedia {
        file_name: "a.png".into(),
        data_base64: "QUJD".into(),
    });
    assert!(f.adapter.send(m).await.ok);
    let upload = f
        .http
        .find(&format!("/v2/users/{OPENID}/files"))
        .pop()
        .expect("upload");
    assert_eq!(
        upload.json(),
        json!({ "file_type": 1, "file_data": "QUJD", "srv_send_msg": false })
    );
    let (_, body) = f.sends.lock()[0].clone();
    assert_eq!(
        body,
        json!({ "msg_type": 7, "media": { "file_info": "FILE_INFO_1" }, "msg_id": "rt-1" })
    );
    f.adapter.stop().await;
}

#[tokio::test]
async fn sandbox_flag_switches_api_base() {
    let f = qq_fx().await;
    assert_eq!(
        f.adapter.boot(qq_ctx("app", "secret", true)).await,
        Ok(true)
    );
    // 沙箱基址（测试里是 {base}/sandbox）：gateway/bot 请求落在沙箱前缀下（网关任务异步发起，需等待）
    wait_until("沙箱网关地址请求", || {
        f.http.count("/sandbox/gateway/bot") >= 1
    })
    .await;
    assert_eq!(f.http.count("/gateway/bot"), 0, "沙箱模式不走正式基址");
    f.adapter.stop().await;
    let _ = f.adapter.gateway();
}
