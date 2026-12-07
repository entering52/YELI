//! iLink 协议客户端单测：纯函数解析 + mock HTTP 回归。

use std::sync::Arc;

use parking_lot::Mutex;
use serde_json::{json, Value};

use super::*;
use crate::im::mock_net::{HttpHandler, MockHttp, RecordedReq};

fn client_for(http: &MockHttp) -> ILinkClient {
    ILinkClient::with_base(crate::im::mock_net::test_client(), http.base.clone())
}

fn creds(base: &str) -> ILinkCredentials {
    ILinkCredentials {
        token: "bot_tok".into(),
        bot_id: "bot1".into(),
        user_id: "u@im.wechat".into(),
        base_url: base.into(),
    }
}

fn scripted(responses: Vec<(u16, Value)>) -> (HttpHandler, Arc<Mutex<Vec<RecordedReq>>>) {
    let queue = Arc::new(Mutex::new(std::collections::VecDeque::from(responses)));
    let seen: Arc<Mutex<Vec<RecordedReq>>> = Arc::new(Mutex::new(Vec::new()));
    let s2 = seen.clone();
    let h: HttpHandler = Arc::new(move |req| {
        s2.lock().push(req.clone());
        let (st, body) = queue.lock().pop_front().unwrap_or((200, json!({})));
        (st, body.to_string())
    });
    (h, seen)
}

// ── 纯函数 ──────────────────────────────────────────────────────────────

#[test]
fn client_version_is_encoded_as_uint32() {
    assert_eq!(encode_client_version("1.0.0"), 65_536);
    assert_eq!(encode_client_version("2.3.4"), (2 << 16) | (3 << 8) | 4);
    assert_eq!(encode_client_version("garbage"), 0);
}

#[test]
fn headers_carry_protocol_constants_and_bearer() {
    let h: std::collections::HashMap<_, _> = make_headers(Some("tkn")).into_iter().collect();
    assert_eq!(h["iLink-App-Id"], "bot");
    assert_eq!(h["iLink-App-ClientVersion"], "65536");
    assert_eq!(h["AuthorizationType"], "ilink_bot_token");
    assert_eq!(h["Authorization"], "Bearer tkn");
    assert!(!h["X-WECHAT-UIN"].is_empty());
    let anon: std::collections::HashMap<_, _> = make_headers(None).into_iter().collect();
    assert!(!anon.contains_key("Authorization"));
}

#[test]
fn body_from_item_list_picks_text_voice_and_quotes() {
    // 文本
    assert_eq!(
        body_from_item_list(&json!([{ "type": 1, "text_item": { "text": "你好" } }])),
        "你好"
    );
    // 语音转文字
    assert_eq!(
        body_from_item_list(&json!([{ "type": 3, "voice_item": { "text": "转写内容" } }])),
        "转写内容"
    );
    // 图片在前、文本在后：跳过图片取文本（仅取 item_list[0] 会丢）
    assert_eq!(
        body_from_item_list(
            &json!([{ "type": 2 }, { "type": 1, "text_item": { "text": "后面的文本" } }])
        ),
        "后面的文本"
    );
    // 引用：标题 + 被引内容
    let quoted = json!([{
        "type": 1, "text_item": { "text": "回复" },
        "ref_msg": { "title": "原消息", "message_item": { "type": 1, "text_item": { "text": "被引用的话" } } }
    }]);
    assert_eq!(
        body_from_item_list(&quoted),
        "[引用: 原消息 | 被引用的话]\n回复"
    );
    // 引用但无内容 → 只回正文
    let empty_ref = json!([{ "type": 1, "text_item": { "text": "正文" }, "ref_msg": {} }]);
    assert_eq!(body_from_item_list(&empty_ref), "正文");
    // 纯图片 / 空 / 非数组
    assert_eq!(body_from_item_list(&json!([{ "type": 2 }])), "");
    assert_eq!(body_from_item_list(&json!([])), "");
    assert_eq!(body_from_item_list(&Value::Null), "");
    assert_eq!(body_from_item_list(&json!("oops")), "");
}

#[test]
fn parse_message_maps_all_fields() {
    let m = parse_message(&json!({
        "seq": 3, "message_id": 12345, "from_user_id": "a@im.wechat", "to_user_id": "b",
        "create_time_ms": 1700000000000i64, "message_type": 1, "context_token": "ctx",
        "item_list": [{ "type": 1, "text_item": { "text": "hi" } }]
    }));
    assert_eq!(m.message_id, "12345", "数字 message_id 归一为字符串");
    assert_eq!(m.from_user_id, "a@im.wechat");
    assert_eq!(m.context_token.as_deref(), Some("ctx"));
    assert_eq!(m.text, "hi");
    assert_eq!(m.message_type, 1);
    assert!(parse_message(&json!({})).context_token.is_none());
}

#[test]
fn redirect_host_must_be_a_plain_hostname() {
    assert!(is_plain_host("idc2.weixin.qq.com"));
    assert!(!is_plain_host(""));
    assert!(!is_plain_host("evil.com/path"));
    assert!(!is_plain_host("a@evil.com"));
    assert!(!is_plain_host("evil.com:8080"));
    assert!(!is_plain_host("a..b"));
}

// ── mock HTTP ────────────────────────────────────────────────────────────

#[tokio::test]
async fn login_posts_local_token_list_and_returns_qr_content() {
    let (h, seen) = scripted(vec![(
        200,
        json!({ "qrcode": "QR_TOKEN", "qrcode_img_content": "https://liteapp/q/abc" }),
    )]);
    let http = MockHttp::start(h).await;
    let c = client_for(&http);
    c.set_credentials(creds(&http.base));
    let qr = c.login().await.expect("login");
    assert_eq!(
        qr,
        QrLogin {
            qr_content: "https://liteapp/q/abc".into(),
            qrcode: "QR_TOKEN".into()
        }
    );
    let req = seen.lock()[0].clone();
    assert_eq!(req.method, "POST");
    assert_eq!(req.path, "/ilink/bot/get_bot_qrcode?bot_type=3");
    assert_eq!(req.json(), json!({ "local_token_list": ["bot_tok"] }));
    assert_eq!(
        req.headers.get("ilink-app-id").map(String::as_str),
        Some("bot")
    );
    assert!(
        !req.headers.contains_key("authorization"),
        "扫码接口不带 Bearer"
    );
}

#[tokio::test]
async fn login_errors_are_descriptive() {
    let (h, _) = scripted(vec![(500, json!({ "x": 1 }))]);
    let http = MockHttp::start(h).await;
    let err = client_for(&http).login().await.expect_err("500");
    assert!(err.starts_with("HTTP 500"), "{err}");

    let (h, _) = scripted(vec![(200, json!({ "errmsg": "bot_type invalid" }))]);
    let http = MockHttp::start(h).await;
    assert_eq!(
        client_for(&http).login().await,
        Err("bot_type invalid".into())
    );

    let (h, _) = scripted(vec![(200, json!({ "qrcode": "q" }))]);
    let http = MockHttp::start(h).await;
    assert_eq!(
        client_for(&http).login().await,
        Err("API 返回的二维码内容为空".into())
    );
}

#[tokio::test]
async fn qr_status_machine_covers_every_official_state() {
    let (h, seen) = scripted(vec![
        (200, json!({ "status": "wait" })),
        (200, json!({ "status": "scaned" })),
        (
            200,
            json!({ "status": "need_verifycode", "verify_tip": "验证码输入错误" }),
        ),
        (200, json!({ "status": "verify_code_blocked" })),
        (200, json!({ "status": "expired" })),
        (200, json!({ "status": "binded_redirect" })),
        (500, json!({})),
        (200, json!({ "status": "something_new" })),
    ]);
    let http = MockHttp::start(h).await;
    let c = client_for(&http);
    assert_eq!(c.poll_qr_code("Q").await, Ok(QrStatus::Wait));
    assert_eq!(c.poll_qr_code("Q").await, Ok(QrStatus::Scaned));
    assert_eq!(
        c.poll_qr_code("Q").await,
        Ok(QrStatus::NeedVerifyCode {
            verify_tip: Some("验证码输入错误".into())
        })
    );
    assert_eq!(c.poll_qr_code("Q").await, Ok(QrStatus::VerifyCodeBlocked));
    assert_eq!(c.poll_qr_code("Q").await, Ok(QrStatus::Expired));
    assert_eq!(c.poll_qr_code("Q").await, Ok(QrStatus::BindedRedirect));
    assert_eq!(
        c.poll_qr_code("Q").await,
        Ok(QrStatus::Wait),
        "非 200 按 wait 继续轮询"
    );
    assert_eq!(
        c.poll_qr_code("Q").await,
        Ok(QrStatus::Wait),
        "未知状态按 wait"
    );
    assert!(seen.lock()[0]
        .path
        .starts_with("/ilink/bot/get_qrcode_status?qrcode=Q"));
}

#[tokio::test]
async fn confirmed_installs_credentials_and_fires_callback() {
    let (h, _) = scripted(vec![(
        200,
        json!({ "status": "confirmed", "bot_token": "NEWTOK", "ilink_bot_id": "bid", "ilink_user_id": "uid@im.wechat", "baseurl": "https://idc.example" }),
    )]);
    let http = MockHttp::start(h).await;
    let c = client_for(&http);
    let got: Arc<Mutex<Option<ILinkCredentials>>> = Arc::new(Mutex::new(None));
    let g2 = got.clone();
    c.set_on_credentials_updated(Arc::new(move |cr| *g2.lock() = Some(cr.clone())));
    let st = c.poll_qr_code("Q").await.expect("poll");
    let QrStatus::Confirmed(cr) = st else {
        panic!("应 confirmed: {st:?}")
    };
    assert_eq!(cr.token, "NEWTOK");
    assert_eq!(
        cr.base_url, "https://idc.example",
        "沿用服务端下发的 IDC baseurl"
    );
    assert_eq!(got.lock().as_ref(), Some(&cr));
    assert!(c.is_logged_in());
}

#[tokio::test]
async fn verify_code_is_attached_once_then_consumed_on_scaned() {
    let (h, seen) = scripted(vec![
        (200, json!({ "status": "need_verifycode" })),
        (200, json!({ "status": "scaned" })),
        (200, json!({ "status": "wait" })),
    ]);
    let http = MockHttp::start(h).await;
    let c = client_for(&http);
    c.submit_verify_code("  123456 ");
    let _ = c.poll_qr_code("Q").await;
    let _ = c.poll_qr_code("Q").await; // 服务端接受（scaned）→ 消费
    let _ = c.poll_qr_code("Q").await;
    let paths: Vec<String> = seen.lock().iter().map(|r| r.path.clone()).collect();
    assert!(paths[0].contains("verify_code=123456"), "{}", paths[0]);
    assert!(paths[1].contains("verify_code=123456"), "{}", paths[1]);
    assert!(
        !paths[2].contains("verify_code"),
        "scaned 后验证码已消费: {}",
        paths[2]
    );
}

#[tokio::test]
async fn idc_redirect_switches_status_polling_host_but_rejects_garbage() {
    let (h, seen) = scripted(vec![
        (
            200,
            json!({ "status": "scaned_but_redirect", "redirect_host": "evil.com/x" }),
        ),
        (200, json!({ "status": "wait" })),
    ]);
    let http = MockHttp::start(h).await;
    let c = client_for(&http);
    assert_eq!(
        c.poll_qr_code("Q").await,
        Ok(QrStatus::ScanedButRedirect {
            redirect_host: "evil.com/x".into()
        })
    );
    // 非法主机不切换：下一次仍打到原 mock
    assert_eq!(c.poll_qr_code("Q").await, Ok(QrStatus::Wait));
    assert_eq!(seen.lock().len(), 2);
}

#[tokio::test]
async fn get_updates_advances_cursor_tokens_and_timeout() {
    let (h, seen) = scripted(vec![(
        200,
        json!({
            "ret": 0, "get_updates_buf": "CURSOR_2", "longpolling_timeout_ms": 5000,
            "msgs": [
                { "seq": 1, "message_id": "m1", "from_user_id": "a@im.wechat", "to_user_id": "bot", "message_type": 1,
                  "context_token": "ctx-a", "item_list": [{ "type": 1, "text_item": { "text": "hello" } }] },
                { "seq": 2, "message_id": "m2", "from_user_id": "a@im.wechat", "message_type": 1,
                  "context_token": "ctx-a2", "item_list": [] }
            ]
        }),
    )]);
    let http = MockHttp::start(h).await;
    let c = client_for(&http);
    c.set_credentials(creds(&http.base));
    c.set_sync_buf("CURSOR_1");
    let bufs: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let b2 = bufs.clone();
    c.set_on_sync_buf_updated(Arc::new(move |b| b2.lock().push(b.to_string())));
    let toks: Arc<Mutex<Vec<std::collections::HashMap<String, String>>>> =
        Arc::new(Mutex::new(Vec::new()));
    let t2 = toks.clone();
    c.set_on_context_tokens_updated(Arc::new(move |t| t2.lock().push(t.clone())));

    let msgs = c.get_updates().await.expect("updates");
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[0].text, "hello");
    // 请求携带上一轮游标 + Bearer
    let req = seen.lock()[0].clone();
    assert_eq!(req.path, "/ilink/bot/getupdates");
    assert_eq!(req.json()["get_updates_buf"], "CURSOR_1");
    assert_eq!(
        req.headers.get("authorization").map(String::as_str),
        Some("Bearer bot_tok")
    );
    // 游标推进并回调持久化
    assert_eq!(c.sync_buf(), "CURSOR_2");
    assert_eq!(bufs.lock().as_slice(), &["CURSOR_2".to_string()]);
    // context_token 按用户刷新为最新一条
    assert_eq!(
        c.context_tokens().get("a@im.wechat").map(String::as_str),
        Some("ctx-a2")
    );
    assert_eq!(toks.lock().len(), 1);
}

#[tokio::test]
async fn get_updates_maps_errors() {
    let (h, _) = scripted(vec![
        (200, json!({ "ret": -14 })),
        (200, json!({ "ret": 5, "errmsg": "boom" })),
    ]);
    let http = MockHttp::start(h).await;
    let c = client_for(&http);
    assert_eq!(
        c.get_updates().await,
        Err(ILinkError::Other("Not logged in".into()))
    );
    c.set_credentials(creds(&http.base));
    assert_eq!(c.get_updates().await, Err(ILinkError::SessionExpired));
    assert!(matches!(c.get_updates().await, Err(ILinkError::Api(_))));
}

#[tokio::test]
async fn get_updates_network_failure_is_an_empty_poll() {
    let c = ILinkClient::with_base(
        crate::im::mock_net::test_client(),
        "http://127.0.0.1:1".into(),
    );
    c.set_credentials(creds("http://127.0.0.1:1"));
    assert_eq!(c.get_updates().await, Ok(Vec::new()));
}

#[tokio::test]
async fn send_message_uses_explicit_then_cached_context_token() {
    let (h, seen) = scripted(vec![
        (200, json!({ "ret": 0 })),
        (200, json!({})),
        (200, json!({ "errcode": -2 })),
        (200, json!({ "errcode": -14 })),
    ]);
    let http = MockHttp::start(h).await;
    let c = client_for(&http);
    c.set_credentials(creds(&http.base));
    c.set_context_tokens([("a@im.wechat".to_string(), "cached".to_string())].into());

    assert_eq!(
        c.send_message("a@im.wechat", "你好", "explicit").await,
        Ok(())
    );
    assert_eq!(c.send_message("a@im.wechat", "再见", "").await, Ok(()));
    assert_eq!(
        c.send_message("a@im.wechat", "x", "").await,
        Err(ILinkError::Other("rate_limited".into()))
    );
    assert_eq!(
        c.send_message("a@im.wechat", "x", "").await,
        Err(ILinkError::SessionExpired)
    );

    let reqs = seen.lock().clone();
    assert_eq!(reqs[0].path, "/ilink/bot/sendmessage");
    let j0 = reqs[0].json();
    let m0 = &j0["msg"];
    assert_eq!(m0["context_token"], "explicit");
    assert_eq!(m0["from_user_id"], "");
    assert_eq!(m0["to_user_id"], "a@im.wechat");
    assert_eq!(m0["message_type"], 2);
    assert_eq!(m0["message_state"], 2);
    assert_eq!(
        m0["item_list"],
        json!([{ "type": 1, "text_item": { "text": "你好" } }])
    );
    assert!(m0["client_id"]
        .as_str()
        .unwrap_or_default()
        .starts_with("yeli-"));
    assert_eq!(
        reqs[1].json()["msg"]["context_token"],
        "cached",
        "无显式令牌时回填该用户缓存令牌"
    );
}

#[tokio::test]
async fn send_requires_login_and_clear_session_wipes_state() {
    let c = ILinkClient::with_base(
        crate::im::mock_net::test_client(),
        "http://127.0.0.1:1".into(),
    );
    assert_eq!(
        c.send_message("u", "x", "").await,
        Err(ILinkError::Other("Not logged in".into()))
    );
    c.set_credentials(creds("http://127.0.0.1:1"));
    c.set_sync_buf("C");
    c.set_context_tokens([("u".to_string(), "t".to_string())].into());
    let cleared = Arc::new(Mutex::new(false));
    let c2 = cleared.clone();
    c.set_on_context_tokens_updated(Arc::new(move |t| *c2.lock() = t.is_empty()));
    c.clear_session();
    assert!(!c.is_logged_in());
    assert_eq!(c.sync_buf(), "");
    assert!(c.context_tokens().is_empty());
    assert!(*cleared.lock(), "清会话要通知持久化层清空 context_tokens");
}
