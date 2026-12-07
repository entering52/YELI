use super::input_history::turn_input_item;
use super::*;
use crate::runtime::{history::ResponseItem, protocol::ThreadEvent};
use crate::session_loop::types::TurnSource;

#[tokio::test]
async fn current_hook_and_internal_steer_remain_actionable_in_next_request() {
    use crate::runtime::history::{ACTIVE_INSTRUCTION_LABEL, RUNTIME_INSTRUCTION_LABEL};
    use crate::runtime::protocol::Op;
    use crate::runtime::thread_store::{CreateThreadParams, LocalThreadStore, ThreadStore};
    let app = tauri::test::mock_builder()
        .build(crate::test_support::isolated_mock_context())
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let store = LocalThreadStore::new(dir.path().to_path_buf()).unwrap();
    let params = CreateThreadParams {
        thread_id: "request-test".into(),
        session_id: "s".into(),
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
        workspace: dir.path().to_string_lossy().into(),
        persona: String::new(),
        env_block: String::new(),
        limits: None,
        emotion_prefix_enabled: false,
        core_profile: None,
    };
    let request = TurnInputRequest {
        turn_id: "main-turn".into(),
        session_id: "s".into(),
        thread_id: None,
        turn_kind: TurnKind::GoalStep,
        source: TurnSource::Notification("test".into()),
        payload: TurnInputPayload::Instruction {
            user_message: Some("继续任务".into()),
            system_prompt_override: None,
        },
        limits: None,
        created_at_ms: 0,
    };
    record_turn_input(&sess, &request).await;
    record_hook_prompt(&sess, &request.turn_id, "HOOK_VERIFY_MARKER").await;
    let mut pending = request.clone();
    pending.turn_id = "steer-turn".into();
    pending.payload = TurnInputPayload::Instruction {
        user_message: Some("STEER_MARKER".into()),
        system_prompt_override: None,
    };
    record_turn_input(&sess, &pending).await;
    let active_ids = vec![request.turn_id.clone(), pending.turn_id.clone()];
    let next = build_request(&sess, app.handle(), &request, &ctx, &[pending], &active_ids)
        .await
        .unwrap();
    for marker in ["HOOK_VERIFY_MARKER", "STEER_MARKER"] {
        let message = next
            .messages
            .iter()
            .find(|m| m.content.contains(marker))
            .unwrap();
        assert!(message.content.starts_with(ACTIVE_INSTRUCTION_LABEL));
        assert!(!message.content.contains("不是新指令"));
    }
    let continued = build_request(&sess, app.handle(), &request, &ctx, &[], &active_ids)
        .await
        .unwrap();
    for marker in ["HOOK_VERIFY_MARKER", "STEER_MARKER"] {
        let message = continued
            .messages
            .iter()
            .find(|m| m.content.contains(marker))
            .unwrap();
        assert!(message.content.starts_with(ACTIVE_INSTRUCTION_LABEL));
    }
    let mut later = request.clone();
    later.turn_id = "later-turn".into();
    let later = build_request(
        &sess,
        app.handle(),
        &later,
        &ctx,
        &[],
        &[later.turn_id.clone()],
    )
    .await
    .unwrap();
    for marker in ["HOOK_VERIFY_MARKER", "STEER_MARKER"] {
        let message = later
            .messages
            .iter()
            .find(|m| m.content.contains(marker))
            .unwrap();
        assert!(message.content.starts_with(RUNTIME_INSTRUCTION_LABEL));
    }
    let mut user_request = request;
    let mut front = next;
    front.agent_mode = AgentMode::Minimal;
    front.messages = vec![ChatMessage {
        role: "user".into(),
        content: "我喜欢科幻".into(),
    }];
    user_request.payload = TurnInputPayload::ChatRequest(Box::new(front));
    assert_eq!(
        turn_input_item(&user_request.payload).unwrap().as_message(),
        Some(("user", "我喜欢科幻"))
    );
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

#[tokio::test]
async fn final_wire_keeps_persona_once_for_chat_im_and_reports() {
    use crate::runtime::protocol::Op;
    use crate::runtime::thread_store::{CreateThreadParams, LocalThreadStore, ThreadStore};
    let app = tauri::test::mock_builder()
        .build(crate::test_support::isolated_mock_context())
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let db_dir = app.path().app_data_dir().unwrap().join("data");
    std::fs::create_dir_all(&db_dir).unwrap();
    let conn = rusqlite::Connection::open(db_dir.join("yeli.db")).unwrap();
    crate::chat_history::ensure_chat_history_schema(&conn).unwrap();
    conn.execute_batch("INSERT INTO chat_history(session_id, turn_id, role, content, source, meta, created_at) VALUES
        ('previous', 'old-turn', 'user', 'RECENT_USER_MARKER', 'local', NULL, datetime('now', '-60 seconds')),
        ('previous', 'old-turn', 'assistant', 'RECENT_REPLY_MARKER', 'local', '{\"turn_kind\":\"normal\",\"status\":\"ok\"}', datetime('now', '-50 seconds'));").unwrap();
    let store = LocalThreadStore::new(dir.path().to_path_buf()).unwrap();
    let params = CreateThreadParams {
        thread_id: "persona-wire".into(),
        session_id: "persona".into(),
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
        workspace: dir.path().to_string_lossy().into(),
        persona: resolve_persona(app.handle()),
        env_block: build_env_block(""),
        limits: None,
        emotion_prefix_enabled: false,
        core_profile: None,
    };
    for mode in [AgentMode::Minimal, AgentMode::Full] {
        let front = ChatRequest {
            session_id: "persona".into(),
            provider: ctx.provider.clone(),
            messages: vec![
                ChatMessage {
                    role: "system".into(),
                    content: ctx.persona.clone(),
                },
                ChatMessage {
                    role: "user".into(),
                    content: "今天好累啊".into(),
                },
            ],
            system_prompt: "历史背景数据".into(),
            tools: vec![],
            workspace_path: ctx.workspace.clone(),
            temperature: None,
            round: 0,
            request_id: "wire".into(),
            turn_kind: TurnKind::Normal,
            tools_curated: false,
            agent_mode: mode,
            subject: String::new(),
        };
        for (kind, payload) in [
            (
                TurnKind::Normal,
                TurnInputPayload::ChatRequest(Box::new(front)),
            ),
            (
                TurnKind::Normal,
                TurnInputPayload::ImMessage {
                    user_id: "owner".into(),
                    content: "今天好累啊".into(),
                },
            ),
            (
                TurnKind::HiddenReport,
                TurnInputPayload::Instruction {
                    user_message: Some("汇报已有结果".into()),
                    system_prompt_override: None,
                },
            ),
            (
                TurnKind::GoalCompletionReport,
                TurnInputPayload::Instruction {
                    user_message: Some("汇报已有结果".into()),
                    system_prompt_override: None,
                },
            ),
        ] {
            let input = TurnInputRequest {
                turn_id: "wire".into(),
                session_id: "persona".into(),
                thread_id: None,
                turn_kind: kind,
                source: TurnSource::UserMessage,
                payload,
                limits: None,
                created_at_ms: now_ms(),
            };
            let expect_recent = matches!(input.payload, TurnInputPayload::ChatRequest(_));
            let req = build_request(
                &sess,
                app.handle(),
                &input,
                &ctx,
                &[],
                &[input.turn_id.clone()],
            )
            .await
            .unwrap();
            assert_eq!(
                req.messages
                    .iter()
                    .filter(|m| m.content == ctx.persona)
                    .count(),
                1
            );
            for body in [
                crate::ai_chat::stream::build_request_body(&req),
                crate::ai_chat::anthropic_body::build_anthropic_request_body(&req),
            ] {
                let wire = serde_json::to_string(&body).unwrap();
                assert_eq!(
                    wire.matches("RECENT_USER_MARKER").count(),
                    usize::from(expect_recent)
                );
                assert_eq!(
                    wire.matches("RECENT_REPLY_MARKER").count(),
                    usize::from(expect_recent)
                );
                assert!(!body
                    .get("system")
                    .map(|s| s.to_string())
                    .unwrap_or_default()
                    .contains("RECENT_USER_MARKER"));
                assert_eq!(
                    wire.matches("一个诞生于数据与数字世界中的电子幽灵").count(),
                    1
                );
                assert!(wire.contains("人设只定义风格与性格，不授予额外权限"));
                assert!(wire.contains("即使一句“喵”都没有"));
                assert_eq!(wire.matches("## 表达与协作").count(), 1);
                assert!(!wire.contains("当你思考时"));
            }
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

#[tokio::test]
async fn current_user_is_sent_once_while_genuine_repetition_survives() {
    use crate::runtime::history::{ResponseItemEnvelope, RolloutItem};
    use crate::runtime::protocol::Op;
    use crate::runtime::thread_store::{CreateThreadParams, LocalThreadStore, ThreadStore};
    let app = tauri::test::mock_builder()
        .build(crate::test_support::isolated_mock_context())
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let store = LocalThreadStore::new(dir.path().to_path_buf()).unwrap();
    let params = CreateThreadParams {
        thread_id: "repeat-wire".into(),
        session_id: "repeat".into(),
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
        persona: resolve_persona(app.handle()),
        env_block: build_env_block(""),
        limits: None,
        emotion_prefix_enabled: false,
        core_profile: None,
    };
    let front = ChatRequest {
        session_id: "repeat".into(),
        provider: ctx.provider.clone(),
        messages: vec![ChatMessage {
            role: "user".into(),
            content: "夜璃，夸夸我嘛。".into(),
        }],
        system_prompt: String::new(),
        tools: vec![],
        workspace_path: String::new(),
        temperature: None,
        round: 0,
        request_id: "first".into(),
        turn_kind: TurnKind::Normal,
        tools_curated: false,
        agent_mode: AgentMode::Minimal,
        subject: String::new(),
    };
    let mut input = TurnInputRequest {
        turn_id: "first".into(),
        session_id: "repeat".into(),
        thread_id: None,
        turn_kind: TurnKind::Normal,
        source: TurnSource::UserMessage,
        payload: TurnInputPayload::ChatRequest(Box::new(front)),
        limits: None,
        created_at_ms: now_ms(),
    };
    for (id, expected) in [("first", 1), ("second", 2)] {
        input.turn_id = id.into();
        record_turn_input(&sess, &input).await;
        let req = build_request(&sess, app.handle(), &input, &ctx, &[], &[id.into()])
            .await
            .unwrap();
        assert_eq!(
            req.messages
                .iter()
                .filter(|m| m.role == "user" && m.content == "夜璃，夸夸我嘛。")
                .count(),
            expected
        );
        for body in [
            crate::ai_chat::stream::build_request_body(&req),
            crate::ai_chat::anthropic_body::build_anthropic_request_body(&req),
        ] {
            assert_eq!(
                body.to_string().matches("夜璃，夸夸我嘛。").count(),
                expected
            );
        }
        sess.record_item(RolloutItem::ResponseItem(ResponseItemEnvelope {
            item: ResponseItem::message("assistant", "这份夸奖给主人。"),
            turn_id: Some(id.into()),
        }))
        .await;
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

/// 核心画像常驻块：位于稳定前缀（人设之后、历史之前），不进动态尾部，每个分支恰好一份，
/// 且两条线路上字节稳定（不被 Anthropic 当成动态块合并进末条 user）。
#[tokio::test]
async fn core_profile_sits_in_stable_prefix_before_history_on_every_branch() {
    use crate::runtime::history::{ResponseItemEnvelope, RolloutItem};
    use crate::runtime::protocol::Op;
    use crate::runtime::thread_store::{CreateThreadParams, LocalThreadStore, ThreadStore};
    const PROFILE: &str = "## 关于用户（核心画像）\n- 名字：小李";
    let app = tauri::test::mock_builder()
        .build(crate::test_support::isolated_mock_context())
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let store = LocalThreadStore::new(dir.path().to_path_buf()).unwrap();
    let params = CreateThreadParams {
        thread_id: "profile-wire".into(),
        session_id: "profile".into(),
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
    let mut ctx = TurnContext {
        provider: provider_with_secret(),
        workspace: String::new(),
        persona: "PERSONA_MARK".into(),
        env_block: build_env_block(""),
        limits: None,
        emotion_prefix_enabled: false,
        core_profile: Some(PROFILE.into()),
    };
    let (provider, persona) = (ctx.provider.clone(), ctx.persona.clone());
    let front = |text: &str| ChatRequest {
        session_id: "profile".into(),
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
        request_id: "p".into(),
        turn_kind: TurnKind::Normal,
        tools_curated: false,
        agent_mode: AgentMode::Minimal,
        subject: String::new(),
    };
    let turn = |id: &str, kind: TurnKind, payload: TurnInputPayload| TurnInputRequest {
        turn_id: id.into(),
        session_id: "profile".into(),
        thread_id: None,
        turn_kind: kind,
        source: TurnSource::UserMessage,
        payload,
        limits: None,
        created_at_ms: now_ms(),
    };
    // 先留一轮历史（用户 + 助手），再构造第二轮的请求
    let first = turn(
        "t1",
        TurnKind::Normal,
        TurnInputPayload::ChatRequest(Box::new(front("HISTORY_USER_MARK"))),
    );
    record_turn_input(&sess, &first).await;
    sess.record_item(RolloutItem::ResponseItem(ResponseItemEnvelope {
        item: ResponseItem::message("assistant", "HISTORY_REPLY_MARK"),
        turn_id: Some("t1".into()),
    }))
    .await;

    let cases = [
        TurnInputPayload::ChatRequest(Box::new(front("CURRENT_USER_MARK"))),
        TurnInputPayload::ImMessage {
            user_id: "owner".into(),
            content: "CURRENT_USER_MARK".into(),
        },
        TurnInputPayload::Instruction {
            user_message: Some("CURRENT_USER_MARK".into()),
            system_prompt_override: None,
        },
    ];
    for payload in cases {
        let is_front = matches!(payload, TurnInputPayload::ChatRequest(_));
        let kind = if matches!(payload, TurnInputPayload::Instruction { .. }) {
            TurnKind::HiddenReport
        } else {
            TurnKind::Normal
        };
        let input = turn("t2", kind, payload);
        record_turn_input(&sess, &input).await;
        let req = build_request(&sess, app.handle(), &input, &ctx, &[], &["t2".into()])
            .await
            .unwrap();
        let pos = |needle: &str| req.messages.iter().position(|m| m.content.contains(needle));
        let profile_at = pos("关于用户（核心画像）").expect("画像块必须注入");
        let persona_at = pos("PERSONA_MARK").expect("人设必须在");
        let history_at = pos("HISTORY_USER_MARK").expect("历史必须在");
        let current_at = req
            .messages
            .iter()
            .rposition(|m| m.content.contains("CURRENT_USER_MARK"))
            .unwrap();
        assert!(persona_at < profile_at, "画像在人设之后");
        assert!(profile_at < history_at, "画像在历史之前（稳定前缀）");
        assert!(history_at < current_at);
        assert_eq!(req.messages[profile_at].role, "system");
        assert_eq!(
            req.messages
                .iter()
                .filter(|m| m.content.contains("关于用户（核心画像）"))
                .count(),
            1,
            "每个分支恰好注入一份"
        );
        // 画像块之前不得有任何动态块（否则会作废之后整段缓存前缀）——
        // 2026-12-04 起这也包括 `<env>`（含分钟级「当前时间」）：IM / Instruction 分支不再把它放头部。
        for m in &req.messages[..profile_at] {
            assert!(
                !crate::ai_chat::anthropic_body::is_dynamic_system_block(&m.content),
                "画像之前出现动态块: {}",
                m.content
            );
        }
        // `<env>`（IM / Instruction 分支）：在历史之后、当前消息之前的动态尾部，且恰好一份
        let env_at: Vec<usize> = (0..req.messages.len())
            .filter(|&i| req.messages[i].content.starts_with("<env>"))
            .collect();
        // ChatRequest 分支：前端不送时间块，由 Rust 生成放进动态尾部（同样恰好一份）
        assert_eq!(env_at.len(), 1, "env 恰好一份: {env_at:?}");
        assert!(
            history_at < env_at[0] && env_at[0] < current_at,
            "env 在历史之后、当前消息之前"
        );
        if is_front {
            assert!(
                req.messages[env_at[0]]
                    .content
                    .starts_with("<env>\n当前时间: "),
                "ChatRequest 的时间块由 Rust 生成"
            );
        } else {
            // 缓存前缀稳定性：“过了一分钟”（env 文本变了）→ 历史之前（含历史）的消息与 OpenAI 字节前缀一字不差
            let mut later_ctx = ctx.clone();
            later_ctx.env_block =
                "<env>\n工作目录: \n当前时间: 2099-01-01 00:01 周五\n</env>".into();
            let later = build_request(&sess, app.handle(), &input, &later_ctx, &[], &["t2".into()])
                .await
                .unwrap();
            assert_ne!(
                req.messages[env_at[0]].content,
                later.messages[env_at[0]].content
            );
            assert_eq!(
                serde_json::to_string(&req.messages[..=history_at]).unwrap(),
                serde_json::to_string(&later.messages[..=history_at]).unwrap(),
                "env 变化不得波及历史之前的任何字节"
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
                "OpenAI 路径 env 之前的字节前缀必须稳定"
            );
            assert!(
                w1[..cut].contains("HISTORY_USER_MARK") && w1[..cut].contains("PERSONA_MARK"),
                "前缀覆盖人设 + 历史"
            );
        }
        // Anthropic：画像进顶层 system（稳定区），不被合并进末条 user 的 reminder
        let body = crate::ai_chat::anthropic_body::build_anthropic_request_body(&req);
        let sys = body["system"].as_array().unwrap();
        let sys_at = sys
            .iter()
            .position(|b| {
                b["text"]
                    .as_str()
                    .is_some_and(|t| t.contains("关于用户（核心画像）"))
            })
            .expect("画像块必须在顶层 system");
        assert!(sys_at > 0, "人设之前不应是画像");
        assert_eq!(body.to_string().matches("名字：小李").count(), 1);
        // OpenAI 兼容：画像在历史文本之前
        let wire = crate::ai_chat::stream::build_request_body(&req).to_string();
        assert!(wire.find("名字：小李").unwrap() < wire.find("HISTORY_USER_MARK").unwrap());
    }

    // 没有画像快照时不注入任何标题/空块
    ctx.core_profile = None;
    let input = turn(
        "t3",
        TurnKind::Normal,
        TurnInputPayload::ChatRequest(Box::new(front("CURRENT_USER_MARK"))),
    );
    record_turn_input(&sess, &input).await;
    let req = build_request(&sess, app.handle(), &input, &ctx, &[], &["t3".into()])
        .await
        .unwrap();
    assert!(!req
        .messages
        .iter()
        .any(|m| m.content.contains("关于用户（核心画像）")));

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

#[test]
fn persona_default_is_shared_and_customization_is_preserved() {
    let default = include_str!("../../../../../../src/core/persona/default.txt").trim();
    for saved in [None, Some(""), Some(" \n\t")] {
        assert_eq!(persona_prompt(saved), default);
    }
    // 任何非空的已存人设原样保留（不再有「旧内置版本自动升级」的匹配逻辑）
    for custom in [
        format!("{default}\n用户定制：称呼小明"),
        default.replace("夜璃", "小夜"),
        "自定义人设".to_owned(),
    ] {
        assert_eq!(persona_prompt(Some(&custom)), custom);
    }
    assert!(default.contains("电子幽灵") && default.contains("细长猫尾"));
    assert!(!default.contains("当你思考时"));
}

#[test]
fn internal_input_is_not_archived_as_user_speech() {
    for (user_message, system_prompt_override, expected) in [
        (Some("任务完成，整理结果"), None, Some("任务完成，整理结果")),
        (None, Some("目标步骤"), Some("目标步骤")),
        (Some("优先输入"), Some("后备模板"), Some("优先输入")),
        (Some(""), Some("不启用后备"), None),
        (None, None, None),
    ] {
        let item = turn_input_item(&TurnInputPayload::Instruction {
            user_message: user_message.map(str::to_owned),
            system_prompt_override: system_prompt_override.map(str::to_owned),
        });
        assert_eq!(
            item.as_ref().and_then(ResponseItem::as_runtime_instruction),
            expected
        );
        assert!(item.as_ref().and_then(ResponseItem::as_message).is_none());
        if let Some(item) = item {
            let wire = serde_json::to_string(&item).unwrap();
            assert_eq!(serde_json::from_str::<ResponseItem>(&wire).unwrap(), item);
        }
    }
    let real_user = turn_input_item(&TurnInputPayload::ImMessage {
        user_id: "owner".into(),
        content: "我喜欢科幻".into(),
    })
    .unwrap();
    assert_eq!(real_user.as_message(), Some(("user", "我喜欢科幻")));
    assert!(real_user.as_runtime_instruction().is_none());
}

/// 失败回合落库决策表（2026-09-23 裁决 D6-(a)）：
/// 有 partial → 落（状态区分失败/取消）；无内容 → 不落（不制造空行）。
#[test]
fn test_failure_chat_status_decision_table() {
    assert_eq!(failure_chat_status(false, false), None, "无内容不落库");
    assert_eq!(
        failure_chat_status(false, true),
        None,
        "无内容不落库（取消亦然）"
    );
    assert_eq!(failure_chat_status(true, false), Some("failed"));
    assert_eq!(failure_chat_status(true, true), Some("cancelled"));
}

pub(super) fn provider_with_secret() -> crate::ai_chat::types::ProviderConfig {
    crate::ai_chat::types::ProviderConfig {
        id: "deepseek-flash".into(),
        name: "DeepSeek Flash".into(),
        provider: "openai".into(),
        base_url: "https://api.deepseek.com/v1".into(),
        model_name: "deepseek-chat".into(),
        api_key: "sk-THIS-MUST-NEVER-BE-ARCHIVED".into(),
        temperature: None,
        thinking_level: None,
        max_tokens: None,
    }
}

/// 归档归因 JSON：字段齐、turn_kind 用稳定 snake_case、
/// **绝不包含 api_key**（`ProviderConfig` 就在手边，整体序列化会泄密）。
#[test]
fn test_chat_meta_json_is_whitelisted_and_never_leaks_api_key() {
    let json = chat_meta_json(
        &provider_with_secret(),
        &TurnKind::GoalCompletionReport,
        "failed",
    );
    assert!(
        !json.contains("sk-") && !json.contains("api_key") && !json.contains("apiKey"),
        "归档 meta 绝不能带密钥: {json}"
    );
    let v: serde_json::Value = serde_json::from_str(&json).expect("meta 必须是合法 JSON");
    assert_eq!(v["model"], "deepseek-chat");
    assert_eq!(v["provider"], "deepseek-flash");
    assert_eq!(v["provider_name"], "DeepSeek Flash");
    assert_eq!(v["turn_kind"], "goal_completion_report");
    assert_eq!(v["status"], "failed");
}

/// `turn_kind` 串必须稳定为 snake_case（改了会让既有归档的归因口径漂移）。
#[test]
fn test_turn_kind_slug_is_stable_snake_case() {
    for (kind, want) in [
        (TurnKind::Normal, "normal"),
        (TurnKind::HiddenReport, "hidden_report"),
        (TurnKind::GoalStep, "goal_step"),
        (TurnKind::GoalCompletionReport, "goal_completion_report"),
        (TurnKind::Perception, "perception"),
    ] {
        assert_eq!(turn_kind_slug(&kind), want, "{kind:?}");
    }
}

/// 关态：准则区**只有准则**，与历史版本逐字节相同（这是「默认关」的回归护栏——
/// 缓存前缀一字不改）。
#[test]
fn test_harness_region_off_is_harness_only() {
    let region = harness_region(&AgentMode::Minimal, &TurnKind::Normal, false);
    let expected =
        crate::ai_chat::harness_prompt::build_harness(&AgentMode::Minimal, &TurnKind::Normal)
            .expect("Minimal/Normal 必须产出准则");
    assert_eq!(region, vec![expected]);
}

/// 开态：情绪协议片段**紧随准则之后**（稳定区内顺序不得挪动）。
#[test]
fn test_harness_region_on_appends_fragment_after_harness() {
    let region = harness_region(&AgentMode::Minimal, &TurnKind::Normal, true);
    assert_eq!(region.len(), 2, "开态 = 准则 + 情绪片段");
    assert!(region[0].starts_with("## 运行环境") && region[1].contains("情绪前缀"));
}

/// 感知回合：准则与情绪片段**都不注入**（空工具单轮采样，无用户可见输出）。
#[test]
fn test_harness_region_perception_injects_nothing() {
    assert!(harness_region(&AgentMode::Minimal, &TurnKind::Perception, false).is_empty());
    assert!(
        harness_region(&AgentMode::Minimal, &TurnKind::Perception, true).is_empty(),
        "开关打开也不得给感知回合注入情绪协议"
    );
}

/// Full 用户回合：准则 → 目标提案协议 → 情绪片段；日常档与非用户回合无提案协议，两档准则块逐字节相同。
#[test]
fn test_harness_region_goal_proposal_order_and_scope() {
    let full = harness_region(&AgentMode::Full, &TurnKind::Normal, true);
    assert_eq!(full.len(), 3);
    assert!(full[0].starts_with("## 运行环境") && full[1].starts_with("## 目标提案协议"));
    assert!(full[2].contains("情绪前缀"));
    let mini = harness_region(&AgentMode::Minimal, &TurnKind::Normal, false);
    assert_eq!(
        mini,
        vec![full[0].clone()],
        "日常档只有准则，与 Full 逐字节相同"
    );
    for kind in [TurnKind::HiddenReport, TurnKind::GoalStep] {
        let r = harness_region(&AgentMode::Full, &kind, false);
        assert!(r.iter().all(|p| !p.contains("GOAL_PROPOSAL")), "{kind:?}");
    }
}

/// 时间块由 Rust 生成：日期 / 星期 / 工作日或周末 / HH:MM 齐全，且不含工作目录（那是稳定块）。
#[test]
fn test_time_block_has_date_weekday_and_clock() {
    let block = build_time_block();
    let line = block.lines().nth(1).unwrap();
    assert!(block.starts_with("<env>\n当前时间: ") && block.ends_with("\n</env>"));
    assert!(line.contains(" 周") && (line.contains("（工作日）") || line.contains("（周末）")));
    assert!(
        line.matches(':').count() == 2 && !block.contains("工作目录"),
        "{line}"
    );
}
