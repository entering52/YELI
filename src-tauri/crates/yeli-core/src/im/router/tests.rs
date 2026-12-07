//! router 单测：对齐前端 `router.test.ts` / `pairing.test.ts` 的核心判据。

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::runtime::Handle;

use super::*;
use crate::events::EVENT_IM_PAIRING_PENDING;
use crate::im::pairing::test_doubles::{MemOwners, RecEvents};
use crate::im::test_doubles::{MockHost, StubAdapter};
use crate::im::types::ImContentType;

struct Fx {
    router: Arc<ImRouter>,
    host: Arc<MockHost>,
    qq: Arc<StubAdapter>,
    owners: Arc<MemOwners>,
    events: Arc<RecEvents>,
    pairing: Arc<PairingManager>,
}

/// 默认夹具：qq 渠道已绑定 owner = `user1`，AI 已配置，限流 10/分钟。
fn fx() -> Fx {
    let host = MockHost::new();
    let qq = Arc::new(StubAdapter::new("qq", "QQ"));
    host.add_adapter(qq.clone());
    let owners = Arc::new(MemOwners::default());
    owners.map.lock().insert("qq".into(), "user1".into());
    let events = Arc::new(RecEvents::default());
    let pairing = Arc::new(PairingManager::new(owners.clone(), events.clone()));
    let router = ImRouter::new(
        host.clone(),
        owners.clone(),
        pairing.clone(),
        Handle::current(),
    );
    Fx {
        router,
        host,
        qq,
        owners,
        events,
        pairing,
    }
}

fn msg(channel: &str, user: &str, text: &str) -> InboundImMessage {
    InboundImMessage {
        channel: channel.into(),
        external_user_id: user.into(),
        external_conversation_id: "conv1".into(),
        content_type: ImContentType::Text,
        text: Some(text.into()),
        media_url: None,
        raw: json!({ "id": "msg-1" }),
        received_at: 0,
    }
}

async fn settle() {
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
}

// ── SessionLoop 驱动（唯一路径）──────────────────────────────────────────

#[tokio::test]
async fn persistence_failure_does_not_enqueue_and_tells_the_user() {
    let f = fx();
    *f.host.fail_insert.lock() = true;
    f.router.handle_message(msg("qq", "user1", "retry")).await;
    assert!(f.host.pushed.lock().is_empty(), "落库失败不得投递回合");
    assert_eq!(f.host.listen_calls.load(Ordering::SeqCst), 0);
    let texts = f.qq.texts();
    assert_eq!(texts.len(), 1);
    assert!(texts[0].contains("保存失败"), "{texts:?}");
}

#[tokio::test]
async fn owner_message_is_pushed_to_im_owner_and_reply_goes_back_to_origin() {
    let f = fx();
    f.router.handle_message(msg("qq", "user1", "hi")).await;

    assert_eq!(
        f.host.pushed.lock().as_slice(),
        &[(
            "im-owner".to_string(),
            "user1".to_string(),
            "hi".to_string()
        )]
    );
    // 用户消息落库也进统一会话
    assert_eq!(
        f.host.inserted.lock().as_slice(),
        &[("im-owner".to_string(), "hi".to_string())]
    );
    assert_eq!(f.host.listen_calls.load(Ordering::SeqCst), 1);
    assert_eq!(f.router.pending_count(OWNER_SESSION_ID), 1);

    f.host.fire("im-owner", "你好！");
    f.router.flush().await;

    let sent = f.qq.sent.lock().clone();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].channel, "qq");
    assert_eq!(sent[0].external_user_id, "user1");
    assert_eq!(sent[0].external_conversation_id, "conv1");
    assert_eq!(sent[0].text.as_deref(), Some("你好！"));
    assert_eq!(
        sent[0].reply_token.as_deref(),
        Some("msg-1"),
        "被动回复令牌由 adapter 提取"
    );

    let emitted = f.host.emitted.lock().clone();
    let im_msgs: Vec<_> = emitted
        .iter()
        .filter(|(e, _)| e == EVENT_IM_MESSAGE)
        .collect();
    assert_eq!(im_msgs.len(), 1);
    assert_eq!(im_msgs[0].1["sessionId"], "im-owner");
    assert_eq!(im_msgs[0].1["channel"], "qq");
    assert_eq!(im_msgs[0].1["title"], "[QQ] user1");

    // 队列清空即退订（防泄漏）
    assert_eq!(f.host.active_listeners(), 0);
    assert_eq!(f.router.pending_count(OWNER_SESSION_ID), 0);
}

#[tokio::test]
async fn completed_for_other_session_is_ignored_and_keeps_listening() {
    let f = fx();
    f.router.handle_message(msg("qq", "user1", "hi")).await;
    f.host.fire("im-stranger", "不该回");
    f.router.flush().await;
    assert!(f.qq.sent.lock().is_empty());
    assert_eq!(
        f.router.pending_count(OWNER_SESSION_ID),
        1,
        "非匹配 session 不弹队"
    );
    assert_eq!(f.host.active_listeners(), 1, "也不退订");
}

#[tokio::test]
async fn two_concurrent_messages_share_one_listener_and_reply_in_fifo_order() {
    let f = fx();
    tokio::join!(
        f.router.handle_message(msg("qq", "user1", "第一条")),
        f.router.handle_message(msg("qq", "user1", "第二条")),
    );

    assert_eq!(f.host.pushed.lock().len(), 2);
    // 同 session 只注册一个监听器（并发复用，防重复监听双发）
    assert_eq!(f.host.listen_calls.load(Ordering::SeqCst), 1);
    assert_eq!(f.host.active_listeners(), 1);

    f.host.fire("im-owner", "回复一");
    f.host.fire("im-owner", "回复二");
    f.router.flush().await;

    assert_eq!(
        f.qq.texts(),
        vec!["回复一", "回复二"],
        "按序一一对应：无重复、无丢失"
    );
    assert_eq!(f.host.active_listeners(), 0, "队列清空后退订");
}

#[tokio::test(start_paused = true)]
async fn replies_stay_in_order_even_when_the_first_send_is_slow() {
    let f = fx();
    tokio::join!(
        f.router.handle_message(msg("qq", "user1", "A")),
        f.router.handle_message(msg("qq", "user1", "B")),
    );
    // 第一次发送慢 500ms：若并发发送，回复二会先落地
    f.qq.delays.lock().push_back(Duration::from_millis(500));
    f.host.fire("im-owner", "回复一");
    f.host.fire("im-owner", "回复二");
    f.router.flush().await;
    assert_eq!(f.qq.texts(), vec!["回复一", "回复二"]);
}

#[tokio::test]
async fn stale_listener_generation_cannot_pop_the_queue() {
    let f = fx();
    f.router.handle_message(msg("qq", "user1", "hi")).await;
    let payload = TurnCompletedPayload {
        turn_id: "t".into(),
        session_id: "im-owner".into(),
        reply_text: "x".into(),
        source: "im".into(),
    };
    // 世代号不匹配（模拟已被取代、尚未退订的旧监听器）→ 忽略
    f.router.on_turn_completed(payload, "im-owner", u64::MAX);
    f.router.flush().await;
    assert_eq!(f.router.pending_count(OWNER_SESSION_ID), 1);
    assert!(f.qq.sent.lock().is_empty());
}

#[tokio::test]
async fn push_failure_replies_with_error_and_removes_the_item() {
    let f = fx();
    *f.host.push_error.lock() = Some("boom".into());
    f.router.handle_message(msg("qq", "user1", "hi")).await;
    assert_eq!(f.qq.texts(), vec!["网络不太稳定，稍后再试"]);
    // 该消息已从队列移除 → 队列空 → 监听已退订
    assert_eq!(f.router.pending_count(OWNER_SESSION_ID), 0);
    assert_eq!(f.host.active_listeners(), 0);
}

#[tokio::test]
async fn push_failure_maps_known_error_codes_to_friendly_text() {
    for (err, expect) in [
        ("API_KEY_INVALID", "API Key 好像失效了，去设置里看看吧？"),
        ("RATE_LIMIT_REACHED", "呼... 说得太快了，歇一会儿再聊吧。"),
    ] {
        let f = fx();
        *f.host.push_error.lock() = Some(err.into());
        f.router.handle_message(msg("qq", "user1", "hi")).await;
        assert_eq!(f.qq.texts(), vec![expect.to_string()], "{err}");
    }
}

#[tokio::test(start_paused = true)]
async fn head_timeout_replies_with_apology_and_clears_queue() {
    let f = fx();
    f.router.handle_message(msg("qq", "user1", "hi")).await;
    assert!(f.qq.sent.lock().is_empty());

    tokio::time::advance(STREAM_TIMEOUT + Duration::from_millis(1)).await;
    settle().await;
    f.router.flush().await;

    assert_eq!(f.qq.texts(), vec!["这次思考太久了，我有点累了..."]);
    assert_eq!(f.router.pending_count(OWNER_SESSION_ID), 0);
    assert_eq!(f.host.active_listeners(), 0, "超时清空队列 → 退订");
}

#[tokio::test(start_paused = true)]
async fn reply_before_timeout_cancels_the_timer() {
    let f = fx();
    f.router.handle_message(msg("qq", "user1", "hi")).await;
    tokio::time::advance(Duration::from_secs(10)).await;
    f.host.fire("im-owner", "及时回复");
    f.router.flush().await;
    tokio::time::advance(Duration::from_secs(60)).await;
    settle().await;
    f.router.flush().await;
    assert_eq!(f.qq.texts(), vec!["及时回复"], "不得再补发超时文案");
}

#[tokio::test(start_paused = true)]
async fn timeout_advances_to_the_next_queued_message() {
    let f = fx();
    tokio::join!(
        f.router.handle_message(msg("qq", "user1", "第一条")),
        f.router.handle_message(msg("qq", "user1", "第二条")),
    );
    tokio::time::advance(STREAM_TIMEOUT + Duration::from_millis(1)).await;
    settle().await;
    f.router.flush().await;
    assert_eq!(f.qq.texts().len(), 1, "只有队首超时");
    assert_eq!(f.router.pending_count(OWNER_SESSION_ID), 1);

    // 第二条成为队首后重新计时，再满 STREAM_TIMEOUT 才超时
    tokio::time::advance(STREAM_TIMEOUT + Duration::from_millis(1)).await;
    settle().await;
    f.router.flush().await;
    assert_eq!(f.qq.texts().len(), 2);
    assert_eq!(f.router.pending_count(OWNER_SESSION_ID), 0);
}

/// 短超时夹具：同 `fx()`，但队首超时改为 50ms（配合 `start_paused` 的虚拟时钟）。
fn fx_short_timeout() -> Fx {
    let host = MockHost::new();
    let qq = Arc::new(StubAdapter::new("qq", "QQ"));
    host.add_adapter(qq.clone());
    let owners = Arc::new(MemOwners::default());
    owners.map.lock().insert("qq".into(), "user1".into());
    let events = Arc::new(RecEvents::default());
    let pairing = Arc::new(PairingManager::new(owners.clone(), events.clone()));
    let router = ImRouter::with_timeout(
        host.clone(),
        owners.clone(),
        pairing.clone(),
        Handle::current(),
        Duration::from_millis(50),
    );
    Fx {
        router,
        host,
        qq,
        owners,
        events,
        pairing,
    }
}

const TIMEOUT_NOTICE: &str = "这次思考太久了，我有点累了...";

#[tokio::test(start_paused = true)]
async fn late_completion_of_a_timed_out_message_does_not_shift_the_fifo() {
    // 第一条超时被弹出后，其迟到的 completed 不能把第二条弹掉、把回复一发给第二条。
    let f = fx_short_timeout();
    tokio::join!(
        f.router.handle_message(msg("qq", "user1", "msg1")),
        f.router.handle_message(msg("qq", "user1", "msg2")),
    );
    assert_eq!(f.router.pending_count(OWNER_SESSION_ID), 2);
    let turns = f.host.pushed_turns.lock().clone();
    assert_eq!(turns.len(), 2);

    // msg1 超时：发出超时提示，msg2 成为队首（重新计时 50ms，尚未到期）
    tokio::time::advance(Duration::from_millis(51)).await;
    settle().await;
    f.router.flush().await;
    assert_eq!(f.qq.texts(), vec![TIMEOUT_NOTICE]);
    assert_eq!(f.router.pending_count(OWNER_SESSION_ID), 1);

    // msg1 的迟到 completed（带 msg1 自己的 turn_id）：必须被丢弃，不弹出 msg2
    f.host.fire_turn("im-owner", &turns[0], "reply1");
    f.router.flush().await;
    assert_eq!(f.qq.texts().len(), 1, "迟到的 reply1 不得发送");
    assert_eq!(f.router.pending_count(OWNER_SESSION_ID), 1, "msg2 仍在队首");

    // msg2 自己的 completed：正常匹配 msg2
    f.host.fire_turn("im-owner", &turns[1], "reply2");
    f.router.flush().await;
    let texts = f.qq.texts();
    assert_eq!(texts.len(), 2, "{texts:?}");
    assert_eq!(texts[1], "reply2", "msg2 应收到 reply2 而不是 reply1");
    assert!(!texts.iter().any(|t| t == "reply1"), "{texts:?}");
    assert_eq!(f.router.pending_count(OWNER_SESSION_ID), 0);
    assert_eq!(f.host.active_listeners(), 0, "队列清空后退订");
}

#[tokio::test(start_paused = true)]
async fn lost_completion_of_a_timed_out_message_does_not_swallow_the_next_reply() {
    // 超时那条消息的 completed 永远不来（回合被中断 / 被 steer 合并等）：
    // 下一条消息的真实回复不能被「待跳过」误吞（计数器方案会在这里丢回复）。
    let f = fx_short_timeout();
    tokio::join!(
        f.router.handle_message(msg("qq", "user1", "msg1")),
        f.router.handle_message(msg("qq", "user1", "msg2")),
    );
    let turns = f.host.pushed_turns.lock().clone();

    tokio::time::advance(Duration::from_millis(51)).await;
    settle().await;
    f.router.flush().await;
    assert_eq!(f.qq.texts(), vec![TIMEOUT_NOTICE]);

    // msg1 的 completed 永远不来；msg2 的真实回复必须正常送达
    f.host.fire_turn("im-owner", &turns[1], "reply2");
    f.router.flush().await;
    assert_eq!(f.qq.texts(), vec![TIMEOUT_NOTICE, "reply2"]);
    assert_eq!(f.router.pending_count(OWNER_SESSION_ID), 0);
}

#[tokio::test(start_paused = true)]
async fn late_completion_after_the_queue_emptied_does_not_hit_a_new_message() {
    // 单条消息超时 → 队列清空、退订、session 状态删除；之后新消息重建监听，
    // 旧消息迟到的 completed 仍不能被当成新消息的回复。
    let f = fx_short_timeout();
    f.router.handle_message(msg("qq", "user1", "msg1")).await;
    tokio::time::advance(Duration::from_millis(51)).await;
    settle().await;
    f.router.flush().await;
    assert_eq!(f.qq.texts(), vec![TIMEOUT_NOTICE]);
    assert_eq!(f.host.active_listeners(), 0);

    f.router.handle_message(msg("qq", "user1", "msg2")).await;
    let turns = f.host.pushed_turns.lock().clone();
    assert_eq!(turns.len(), 2);
    assert_eq!(f.router.pending_count(OWNER_SESSION_ID), 1);

    f.host.fire_turn("im-owner", &turns[0], "reply1");
    f.router.flush().await;
    assert_eq!(f.qq.texts().len(), 1, "迟到的 reply1 不得发给 msg2");
    assert_eq!(f.router.pending_count(OWNER_SESSION_ID), 1);

    f.host.fire_turn("im-owner", &turns[1], "reply2");
    f.router.flush().await;
    assert_eq!(f.qq.texts(), vec![TIMEOUT_NOTICE, "reply2"]);
    assert_eq!(f.router.pending_count(OWNER_SESSION_ID), 0);
}

#[tokio::test(start_paused = true)]
async fn shutdown_cancels_timers_and_listeners() {
    let f = fx();
    f.router.handle_message(msg("qq", "user1", "hi")).await;
    f.router.shutdown();
    assert_eq!(f.host.active_listeners(), 0);
    assert_eq!(f.router.pending_count(OWNER_SESSION_ID), 0);
    tokio::time::advance(Duration::from_secs(60)).await;
    settle().await;
    f.router.flush().await;
    assert!(f.qq.sent.lock().is_empty(), "停机后不得再发超时文案");
}

// ── 非 owner / 配对 ─────────────────────────────────────────────────────

#[tokio::test]
async fn bound_owner_makes_every_other_identity_silently_dropped() {
    let f = fx();
    f.router
        .handle_message(msg("qq", "stranger-9", "陌生人来试探"))
        .await;
    f.router.flush().await;
    // 不进 SessionLoop、不写历史、不回发、不发起挑战（不给探测面任何信号）
    assert!(f.host.pushed.lock().is_empty());
    assert!(f.host.inserted.lock().is_empty());
    assert!(f.qq.sent.lock().is_empty());
    assert_eq!(f.events.count(EVENT_IM_PAIRING_PENDING), 0);
    assert_eq!(f.host.interactions.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn unbound_channel_triggers_pairing_challenge_but_never_reaches_the_agent() {
    let f = fx();
    f.owners.map.lock().clear(); // 渠道尚未绑定主人
    f.router.handle_message(msg("qq", "user1", "你好呀")).await;

    let texts = f.qq.texts();
    assert_eq!(texts.len(), 1);
    assert!(texts[0].contains("主人配对"), "{}", texts[0]);
    assert_eq!(f.events.count(EVENT_IM_PAIRING_PENDING), 1);
    // 消息本身绝不进 agent
    assert!(f.host.pushed.lock().is_empty());
    assert!(f.host.inserted.lock().is_empty());

    // 回复里的码就是挂起挑战的码：本机确认后才绑定 owner
    let code: String = texts[0]
        .split_whitespace()
        .find(|w| w.len() == 6 && w.chars().all(|c| c.is_ascii_digit()))
        .unwrap_or_default()
        .to_string();
    assert_eq!(code.len(), 6, "回复里应含 6 位配对码: {}", texts[0]);
    let confirm = f.pairing.confirm("qq", &code);
    assert!(confirm.ok);
    assert!(f.owners.is_owner("qq", "user1"));

    // 绑定后同一身份的消息正常进 agent
    f.router
        .handle_message(msg("qq", "user1", "现在可以了"))
        .await;
    assert_eq!(f.host.pushed.lock().len(), 1);
}

#[tokio::test]
async fn repeated_unbound_messages_reuse_the_same_code() {
    let f = fx();
    f.owners.map.lock().clear();
    f.router.handle_message(msg("qq", "user1", "a")).await;
    f.router.handle_message(msg("qq", "user1", "b")).await;
    let texts = f.qq.texts();
    assert_eq!(texts.len(), 2);
    let code = |t: &str| {
        t.split_whitespace()
            .find(|w| w.len() == 6 && w.chars().all(|c| c.is_ascii_digit()))
            .unwrap_or_default()
            .to_string()
    };
    assert_eq!(code(&texts[0]), code(&texts[1]));
    assert_eq!(f.events.count(EVENT_IM_PAIRING_PENDING), 1);
}

// ── 其它入口分支 ─────────────────────────────────────────────────────────

#[tokio::test]
async fn non_text_message_gets_a_friendly_hint() {
    let f = fx();
    let mut m = msg("qq", "user1", "");
    m.content_type = ImContentType::Image;
    m.text = None;
    f.router.handle_message(m).await;
    assert_eq!(
        f.qq.texts(),
        vec!["图片/语音这类消息我还看不懂，发文字给我吧～"]
    );
    assert!(f.host.pushed.lock().is_empty());
    assert!(f.host.inserted.lock().is_empty());
    assert_eq!(
        f.host.interactions.load(Ordering::SeqCst),
        0,
        "非文本不记关系账"
    );
}

#[tokio::test]
async fn missing_ai_provider_is_reported_without_persisting() {
    let f = fx();
    *f.host.has_provider.lock() = false;
    f.router.handle_message(msg("qq", "user1", "hi")).await;
    assert_eq!(f.qq.texts(), vec!["AI 未配置哦！"]);
    assert!(f.host.inserted.lock().is_empty());
    assert!(f.host.pushed.lock().is_empty());
}

#[tokio::test]
async fn unknown_channel_is_ignored() {
    let f = fx();
    f.router
        .handle_message(msg("telegram", "user1", "hi"))
        .await;
    assert!(f.host.pushed.lock().is_empty());
    assert!(f.qq.sent.lock().is_empty());
}

#[tokio::test]
async fn rate_limit_drops_excess_messages_silently_and_recovers_after_the_window() {
    let f = fx();
    f.host.rate_limit.store(3, Ordering::SeqCst);
    for i in 0..5 {
        f.router
            .handle_message(msg("qq", "user1", &format!("m{i}")))
            .await;
    }
    assert_eq!(f.host.pushed.lock().len(), 3, "超限后静默丢弃");
    assert!(f.qq.sent.lock().is_empty(), "限流不回任何反馈");

    // 窗口过去后恢复
    f.host.now.fetch_add(61_000, Ordering::SeqCst);
    f.router.handle_message(msg("qq", "user1", "later")).await;
    assert_eq!(f.host.pushed.lock().len(), 4);
}

#[tokio::test]
async fn rate_limit_is_per_channel_and_user() {
    let f = fx();
    let wechat = Arc::new(StubAdapter::new("wechat", "微信"));
    f.host.add_adapter(wechat.clone());
    f.owners.map.lock().insert("wechat".into(), "user1".into());
    f.host.rate_limit.store(1, Ordering::SeqCst);
    f.router.handle_message(msg("qq", "user1", "a")).await;
    f.router.handle_message(msg("qq", "user1", "b")).await; // 同键超限
    f.router.handle_message(msg("wechat", "user1", "c")).await; // 另一渠道独立计数
    assert_eq!(f.host.pushed.lock().len(), 2);
}

// ── 单用户口径收敛 ───────────────────────────────────────────────────────

#[tokio::test]
async fn qq_and_wechat_owner_messages_share_one_session_and_one_listener() {
    let f = fx();
    let wechat = Arc::new(StubAdapter::new("wechat", "微信"));
    f.host.add_adapter(wechat.clone());
    f.owners.map.lock().insert("wechat".into(), "user1".into());

    f.router.handle_message(msg("qq", "user1", "QQ 上说")).await;
    let mut wx = msg("wechat", "user1", "微信上说");
    wx.external_conversation_id = "wx-conv".into();
    f.router.handle_message(wx).await;

    let pushed = f.host.pushed.lock().clone();
    assert_eq!(pushed.len(), 2);
    assert!(pushed
        .iter()
        .all(|(s, u, _)| s == "im-owner" && u == "user1"));
    let inserted = f.host.inserted.lock().clone();
    assert_eq!(inserted.len(), 2);
    assert!(inserted.iter().all(|(s, _)| s == "im-owner"));
    assert_eq!(
        f.host.listen_calls.load(Ordering::SeqCst),
        1,
        "跨通道复用同一监听器"
    );
}

#[tokio::test]
async fn relation_interaction_is_recorded_once_per_owner_text_message() {
    let f = fx();
    f.router.handle_message(msg("qq", "user1", "hi")).await;
    f.router.handle_message(msg("qq", "user1", "在吗")).await;
    assert_eq!(f.host.interactions.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn relation_failure_does_not_block_the_chat() {
    let f = fx();
    *f.host.fail_interaction.lock() = true;
    f.router.handle_message(msg("qq", "user1", "hi")).await;
    assert_eq!(f.host.pushed.lock().len(), 1);
}

// ── 出站格式 ─────────────────────────────────────────────────────────────

#[tokio::test]
async fn plain_text_reply_strips_markdown_by_default() {
    let f = fx();
    f.router.handle_message(msg("qq", "user1", "hi")).await;
    f.host.fire("im-owner", "# 标题\n\n- **加粗**项 `code`");
    f.router.flush().await;
    assert_eq!(f.qq.texts(), vec!["标题\n\n• 加粗项 code"]);
}

#[tokio::test]
async fn plain_text_reply_switch_off_keeps_markdown() {
    let f = fx();
    *f.host.plain.lock() = false;
    f.router.handle_message(msg("qq", "user1", "hi")).await;
    f.host.fire("im-owner", "**加粗**");
    f.router.flush().await;
    assert_eq!(f.qq.texts(), vec!["**加粗**"]);
}

#[tokio::test]
async fn empty_reply_text_sends_blank_mind_notice_without_broadcast() {
    let f = fx();
    f.router.handle_message(msg("qq", "user1", "hi")).await;
    f.host.fire("im-owner", "   ");
    f.router.flush().await;
    assert_eq!(f.qq.texts(), vec!["唔... 大脑一片空白，不知道说什么好了。"]);
    assert_eq!(f.host.emitted_count(EVENT_IM_MESSAGE), 0);
}

#[tokio::test]
async fn adapter_send_failure_is_logged_but_does_not_break_the_pipeline() {
    let f = fx();
    *f.qq.fail_send.lock() = Some("network down".into());
    f.router.handle_message(msg("qq", "user1", "hi")).await;
    f.host.fire("im-owner", "回复");
    f.router.flush().await;
    assert_eq!(f.qq.texts(), vec!["回复"]);
    assert_eq!(
        f.host.emitted_count(EVENT_IM_MESSAGE),
        1,
        "与前端版一致：发送结果不影响会话列表刷新"
    );
    assert_eq!(f.host.active_listeners(), 0);
}

#[test]
fn legacy_session_namespace_never_collides_with_owner_session() {
    assert_eq!(session_namespace("qq", "c1"), "im-qq-c1");
    // 旧口径分账命名永远落在 `im-<channel>-<conv>` 形态，不会退化成 owner 会话
    for (ch, conv) in [("qq", "owner"), ("", ""), ("owner", ""), ("wechat", "x")] {
        assert_ne!(session_namespace(ch, conv), OWNER_SESSION_ID, "{ch}/{conv}");
    }
}
