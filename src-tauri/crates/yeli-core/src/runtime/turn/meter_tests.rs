//! Per-turn Meter（`[meter]`）的请求装配：位置（dynamic_tail）、缓存前缀字节稳定、注入面。
//! 与 `runtime::meter` / `ContextManager` 的单元测试互补——这里验证的是 `build_request` 的最终线上形状。

use super::tests::provider_with_secret;
use super::*;
use crate::runtime::{history::ResponseItem, protocol::ThreadEvent};
use crate::session_loop::types::TurnSource;

/// Per-turn Meter：`[meter]` 只进 dynamic_tail（历史之后、env 之后、当前 user 之前），绝不进稳定前缀——
/// meter 文本每回合变化，也不得波及历史之前的任何字节（OpenAI 字节前缀 / Anthropic 顶层 system 均稳定）。
/// 注入面：仅 Full 工作模式的 Normal 与 GoalStep；Minimal、IM、汇报、感知回合一律不注入。
#[tokio::test]
async fn meter_sits_in_dynamic_tail_and_never_touches_stable_prefix() {
    use crate::runtime::history::{ResponseItemEnvelope, RolloutItem};
    use crate::runtime::protocol::Op;
    use crate::runtime::thread_store::{CreateThreadParams, LocalThreadStore, ThreadStore};
    let app = tauri::test::mock_builder()
        .build(crate::test_support::isolated_mock_context())
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let store = LocalThreadStore::new(dir.path().to_path_buf()).unwrap();
    let params = CreateThreadParams {
        thread_id: "meter-wire".into(),
        session_id: "meter".into(),
        title: "test".into(),
        originator: "test".into(),
        forked_from: None,
        parent_thread: None,
        rollout_id: None,
        history_base: None,
        interrupted_turn: None,
    };
    store.create_thread(params.clone()).await.unwrap();
    let (sess, tx, mut events) = Session::spawn(app.handle(), store, params, vec![])
        .await
        .unwrap();
    let ctx = TurnContext {
        provider: provider_with_secret(),
        workspace: String::new(),
        persona: "PERSONA_MARK".into(),
        env_block: build_env_block(""),
        limits: None,
        emotion_prefix_enabled: false,
        core_profile: None,
    };
    let (provider, persona) = (ctx.provider.clone(), ctx.persona.clone());
    let front = |text: &str, mode: AgentMode| ChatRequest {
        session_id: "meter".into(),
        provider: provider.clone(),
        messages: vec![
            ChatMessage {
                role: "system".into(),
                content: persona.clone(),
            },
            ChatMessage {
                role: "user".into(),
                content: text.into(),
            },
        ],
        system_prompt: String::new(),
        tools: vec![],
        workspace_path: String::new(),
        temperature: None,
        round: 0,
        request_id: "m".into(),
        turn_kind: TurnKind::Normal,
        tools_curated: false,
        agent_mode: mode,
        subject: String::new(),
    };
    let turn = |id: &str, kind: TurnKind, payload: TurnInputPayload| TurnInputRequest {
        turn_id: id.into(),
        session_id: "meter".into(),
        thread_id: None,
        turn_kind: kind,
        source: TurnSource::UserMessage,
        payload,
        limits: None,
        created_at_ms: now_ms(),
    };
    // 先留一轮历史（用户 + 助手）+ 上一轮真实采样，再构造第二轮请求
    let first = turn(
        "t1",
        TurnKind::Normal,
        TurnInputPayload::ChatRequest(Box::new(front("HISTORY_USER_MARK", AgentMode::Full))),
    );
    record_turn_input(&sess, &first).await;
    sess.record_item(RolloutItem::ResponseItem(ResponseItemEnvelope {
        item: ResponseItem::message("assistant", "HISTORY_REPLY_MARK"),
        turn_id: Some("t1".into()),
    }))
    .await;
    sess.context()
        .lock()
        .await
        .record_turn_sample(12_000, 300, Some(9_000), 0, 1_800);

    let input = turn(
        "t2",
        TurnKind::Normal,
        TurnInputPayload::ChatRequest(Box::new(front("CURRENT_USER_MARK", AgentMode::Full))),
    );
    record_turn_input(&sess, &input).await;
    let req = build_request(&sess, app.handle(), &input, &ctx, &[], &["t2".into()])
        .await
        .unwrap();
    let at =
        |r: &ChatRequest, needle: &str| r.messages.iter().position(|m| m.content.contains(needle));
    let meters: Vec<usize> = (0..req.messages.len())
        .filter(|&i| req.messages[i].content.starts_with("[meter]"))
        .collect();
    assert_eq!(meters.len(), 1, "[meter] 恰好一份: {meters:?}");
    let meter_at = meters[0];
    let persona_at = at(&req, "PERSONA_MARK").unwrap();
    let reply_at = at(&req, "HISTORY_REPLY_MARK").unwrap();
    let env_at = req
        .messages
        .iter()
        .position(|m| m.content.starts_with("<env>"))
        .unwrap();
    let current_at = req
        .messages
        .iter()
        .rposition(|m| m.content.contains("CURRENT_USER_MARK"))
        .unwrap();
    assert!(persona_at < reply_at, "稳定前缀在历史之前");
    assert!(
        reply_at < env_at && env_at < meter_at && meter_at < current_at,
        "[meter] 在历史、env 之后，当前 user 之前: reply={reply_at} env={env_at} meter={meter_at} current={current_at}"
    );
    assert_eq!(req.messages[meter_at].role, "system");
    assert!(
        req.messages[meter_at].content.contains(
            "last: in=12000 (cached 75%) out=300 1800ms | window: 1 turns, in=12000, out=300"
        ),
        "{}",
        req.messages[meter_at].content
    );
    assert!(
        crate::ai_chat::anthropic_body::is_dynamic_system_block(&req.messages[meter_at].content),
        "Anthropic 路径必须把 [meter] 当动态块"
    );
    for m in &req.messages[..=reply_at] {
        assert!(
            !m.content.contains("[meter]"),
            "[meter] 混进了稳定前缀/历史: {}",
            m.content
        );
    }

    // 缓存前缀稳定性：再记一轮采样（meter 文本变了）→ 历史之前（含历史）的消息与 OpenAI 字节前缀一字不差
    sess.context()
        .lock()
        .await
        .record_turn_sample(15_500, 700, Some(12_000), 0, 2_400);
    let later = build_request(&sess, app.handle(), &input, &ctx, &[], &["t2".into()])
        .await
        .unwrap();
    let later_meter_at = (0..later.messages.len())
        .find(|&i| later.messages[i].content.starts_with("[meter]"))
        .unwrap();
    assert_ne!(
        req.messages[meter_at].content,
        later.messages[later_meter_at].content
    );
    assert!(later.messages[later_meter_at]
        .content
        .contains("window: 2 turns"));
    assert_eq!(
        serde_json::to_string(&req.messages[..=reply_at]).unwrap(),
        serde_json::to_string(&later.messages[..=reply_at]).unwrap(),
        "meter 变化不得波及历史之前的任何字节"
    );
    let (w1, w2) = (
        crate::ai_chat::stream::build_request_body(&req).to_string(),
        crate::ai_chat::stream::build_request_body(&later).to_string(),
    );
    let cut = w1.find("<env>").expect("wire 里有 env");
    assert_eq!(cut, w2.find("<env>").unwrap());
    assert_eq!(
        &w1[..cut],
        &w2[..cut],
        "OpenAI 路径 env/meter 之前的字节前缀必须稳定"
    );
    assert!(
        w1.find("HISTORY_REPLY_MARK").unwrap() < w1.find("[meter]").unwrap()
            && w1.find("[meter]").unwrap() < w1.find("CURRENT_USER_MARK").unwrap(),
        "wire 上 [meter] 在历史之后、当前消息之前"
    );
    assert!(!w1[..cut].contains("[meter]"));
    // Anthropic：顶层 system（稳定区）不含 [meter]，它随当前 user 的 reminder 走
    let body = crate::ai_chat::anthropic_body::build_anthropic_request_body(&req);
    for b in body["system"].as_array().unwrap() {
        assert!(!b["text"].as_str().unwrap().contains("[meter]"));
    }
    assert_eq!(body["messages"].to_string().matches("[meter]").count(), 1);

    // 注入面：只有 (Normal+Full) 与 GoalStep 有 [meter]
    let has_meter = |r: &ChatRequest| r.messages.iter().any(|m| m.content.starts_with("[meter]"));
    let instruction = |kind: TurnKind| {
        turn(
            "t3",
            kind,
            TurnInputPayload::Instruction {
                user_message: Some("CURRENT_USER_MARK".into()),
                system_prompt_override: None,
            },
        )
    };
    let minimal = turn(
        "t3",
        TurnKind::Normal,
        TurnInputPayload::ChatRequest(Box::new(front("CURRENT_USER_MARK", AgentMode::Minimal))),
    );
    let im = turn(
        "t3",
        TurnKind::Normal,
        TurnInputPayload::ImMessage {
            user_id: "owner".into(),
            content: "CURRENT_USER_MARK".into(),
        },
    );
    let cases = [
        ("Minimal 日常模式（无 context_fold）", minimal, false),
        ("IM（Minimal 工具集）", im, false),
        ("HiddenReport", instruction(TurnKind::HiddenReport), false),
        (
            "GoalCompletionReport",
            instruction(TurnKind::GoalCompletionReport),
            false,
        ),
        ("Perception", instruction(TurnKind::Perception), false),
        ("GoalStep", instruction(TurnKind::GoalStep), true),
    ];
    for (name, input, expected) in cases {
        let r = build_request(&sess, app.handle(), &input, &ctx, &[], &["t3".into()])
            .await
            .unwrap();
        assert_eq!(has_meter(&r), expected, "{name}");
        if expected {
            let mi = r
                .messages
                .iter()
                .position(|m| m.content.starts_with("[meter]"))
                .unwrap();
            let ci = r
                .messages
                .iter()
                .rposition(|m| m.content.contains("CURRENT_USER_MARK"))
                .unwrap();
            assert!(
                at(&r, "HISTORY_REPLY_MARK").unwrap() < mi && mi < ci,
                "{name}: [meter] 位置"
            );
        }
    }

    tx.send(Op::Shutdown).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while let Ok(event) = events.recv().await {
            if matches!(event, ThreadEvent::ThreadClosed { .. }) {
                break;
            }
        }
    })
    .await
    .unwrap();
}
