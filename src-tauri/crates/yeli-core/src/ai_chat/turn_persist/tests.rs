use super::*;

fn memory_request(kind: TurnKind, messages: &[(&str, &str)]) -> ChatRequest {
    ChatRequest {
        session_id: "automatic-memory-test".into(),
        messages: messages
            .iter()
            .map(|(role, content)| crate::ai_chat::types::ChatMessage {
                role: (*role).into(),
                content: (*content).into(),
            })
            .collect(),
        system_prompt: String::new(),
        provider: ProviderConfig {
            id: "automatic-memory-test".into(),
            name: "unused".into(),
            provider: "openai".into(),
            base_url: "http://127.0.0.1:1".into(),
            model_name: "test".into(),
            api_key: String::new(),
            temperature: None,
            thinking_level: None,
            max_tokens: None,
        },
        tools: vec![],
        workspace_path: String::new(),
        temperature: None,
        round: 0,
        request_id: "automatic-memory-test".into(),
        turn_kind: kind,
        tools_curated: false,
        subject: String::new(),
        agent_mode: Default::default(),
    }
}

#[test]
fn memory_source_kind_matrix() {
    let sources = [
        (TurnSource::UserMessage, true),
        (TurnSource::ImMessage, true),
        (TurnSource::Notification("task-test".into()), false),
        (TurnSource::GoalCompletion, false),
        (TurnSource::GoalStep, false),
        (TurnSource::Perception, false),
    ];
    let kinds = [
        (TurnKind::Normal, true),
        (TurnKind::HiddenReport, false),
        (TurnKind::GoalCompletionReport, false),
        (TurnKind::GoalStep, false),
        (TurnKind::Perception, false),
    ];
    for (source, user_source) in &sources {
        for (kind, normal) in &kinds {
            let request = memory_request(kind.clone(), &[("user", "我喜欢科幻")]);
            let expected = if *user_source && *normal {
                Some("我喜欢科幻")
            } else {
                None
            };
            assert_eq!(
                automatic_memory_input(&request, source),
                expected,
                "source={source:?}, kind={kind:?}"
            );
        }
    }
}

#[test]
fn memory_latest_user_im() {
    for source in [TurnSource::UserMessage, TurnSource::ImMessage] {
        let request = memory_request(
            TurnKind::Normal,
            &[
                ("user", "历史用户消息"),
                ("assistant", "历史回复"),
                ("user", "  我喜欢科幻  "),
                ("tool", "工具执行日志"),
                ("assistant", "当前回复"),
            ],
        );
        assert_eq!(
            automatic_memory_input(&request, &source),
            Some("  我喜欢科幻  "),
            "只取末条 user，保留原文；IM 不得被一并关闭"
        );
    }
}

#[test]
fn memory_blank_user() {
    for source in [TurnSource::UserMessage, TurnSource::ImMessage] {
        for messages in [
            vec![],
            vec![
                ("system", "系统信息"),
                ("assistant", "回复"),
                ("tool", "日志"),
            ],
        ] {
            let request = memory_request(TurnKind::Normal, &messages);
            assert_eq!(automatic_memory_input(&request, &source), None);
        }
        for blank in ["", " \t\n\u{3000}"] {
            let request = memory_request(
                TurnKind::Normal,
                &[
                    ("user", "不能回退提炼这条历史消息"),
                    ("user", blank),
                    ("assistant", "回复"),
                ],
            );
            assert_eq!(automatic_memory_input(&request, &source), None);
        }
    }
}

#[test]
fn memory_internal_input() {
    for source in [
        TurnSource::Notification("task-test".into()),
        TurnSource::GoalCompletion,
        TurnSource::GoalStep,
        TurnSource::Perception,
    ] {
        // 即使 kind 意外为 Normal，source 仍应阻断内部 user 模板和历史 user。
        for messages in [
            vec![
                ("user", "我喜欢科幻"),
                ("assistant", "历史回复"),
                ("user", "请向用户汇报：执行成功，日志显示用户喜欢当前方案"),
            ],
            vec![
                ("user", "我喜欢科幻"),
                ("assistant", "历史回复"),
                ("system", "本轮为内部观察，无新用户输入"),
            ],
        ] {
            let request = memory_request(TurnKind::Normal, &messages);
            assert_eq!(automatic_memory_input(&request, &source), None);
        }
    }
}

// situation 必须落 Episodic，否则梦境聚类会因无情景记忆而空转。
#[test]
fn test_memory_type_for_fact_situation_is_episodic() {
    use crate::anima::model::MemoryType;
    assert_eq!(memory_type_for_fact("situation"), MemoryType::Episodic);
    assert_eq!(memory_type_for_fact("fact"), MemoryType::Semantic);
    assert_eq!(memory_type_for_fact("preference"), MemoryType::Semantic);
    // 未知/空 kind 一律保守落 Semantic（不因 LLM 输出漂移把噪声灌成"经历"）
    assert_eq!(memory_type_for_fact(""), MemoryType::Semantic);
    assert_eq!(memory_type_for_fact("something_new"), MemoryType::Semantic);
}

#[test]
fn test_parse_facts_valid_json() {
    let raw = r#"{"facts": ["用户喜欢猫", "用户在学 Rust"]}"#;
    let facts = parse_facts_from_llm_response(raw).unwrap();
    assert_eq!(facts.len(), 2);
    assert_eq!(facts[0], "用户喜欢猫");
    assert_eq!(facts[1], "用户在学 Rust");
}

#[test]
fn test_parse_facts_markdown_wrapped() {
    let raw = "```json\n{\"facts\": [\"用户住在北京\"]}\n```";
    let facts = parse_facts_from_llm_response(raw).unwrap();
    assert_eq!(facts.len(), 1);
    assert_eq!(facts[0], "用户住在北京");
}

#[test]
fn test_parse_facts_empty_facts_array() {
    let raw = r#"{"facts": []}"#;
    let result = parse_facts_from_llm_response(raw);
    assert!(result.is_err());
}

#[test]
fn test_parse_facts_missing_facts_key() {
    let raw = r#"{"other": "data"}"#;
    let result = parse_facts_from_llm_response(raw);
    assert!(result.is_err());
}

#[test]
fn test_parse_facts_invalid_json() {
    let raw = "not json at all";
    let result = parse_facts_from_llm_response(raw);
    assert!(result.is_err());
}

#[test]
fn test_parse_facts_non_string_elements_filtered() {
    let raw = r#"{"facts": ["有效", 123, null, "也有效"]}"#;
    let facts = parse_facts_from_llm_response(raw).unwrap();
    assert_eq!(facts.len(), 2);
    assert!(facts.contains(&"有效".to_string()));
    assert!(facts.contains(&"也有效".to_string()));
}

// ── parse_turn_analysis 单元测试（2026-08-19 回合分析器）──

#[test]
fn test_parse_turn_analysis_full() {
    let raw = r#"{"facts": [{"content": "用户父亲生病住院", "kind": "situation", "weight": 0.9}, {"content": "用户养了两只英短", "kind": "fact", "weight": 0.3}], "user_valence": -0.6, "user_arousal": 0.5, "confidence": 0.85}"#;
    let a = parse_turn_analysis(raw).expect("full analysis should parse");
    assert_eq!(a.facts.len(), 2);
    assert_eq!(a.facts[0].kind, "situation");
    assert!((a.facts[0].weight - 0.9).abs() < 1e-6);
    assert_eq!(a.facts[1].kind, "fact");
    let (v, _ar, c) = a.emotion.expect("emotion should be present");
    assert!((v - (-0.6)).abs() < 1e-6);
    assert!((c - 0.85).abs() < 1e-6);
}

#[test]
fn test_parse_turn_analysis_markdown_fenced() {
    let raw = "```json\n{\"facts\": [], \"user_valence\": 0.2, \"user_arousal\": 0.4, \"confidence\": 0.7}\n```";
    let a = parse_turn_analysis(raw).expect("fenced analysis should parse");
    assert!(a.facts.is_empty());
    assert!(a.emotion.is_some());
}

#[test]
fn test_parse_turn_analysis_chitchat_empty() {
    // 寒暄：合法 JSON 空 facts + confidence 0 → Ok 且无情感（词表降级）
    let raw = r#"{"facts": [], "user_valence": 0.0, "user_arousal": 0.3, "confidence": 0.0}"#;
    let a = parse_turn_analysis(raw).expect("empty analysis is valid");
    assert!(a.facts.is_empty());
    assert!(a.emotion.is_none(), "confidence=0 → emotion 不可采信");
}

#[test]
fn test_parse_turn_analysis_legacy_string_facts() {
    // 旧格式：facts 为裸字符串数组 → 兼容解析，kind 默认 fact，无情感
    let raw = r#"{"facts": ["用户住在上海", "用户喜欢跑步"]}"#;
    let a = parse_turn_analysis(raw).expect("legacy format should parse");
    assert_eq!(a.facts.len(), 2);
    assert_eq!(a.facts[0].kind, "fact");
    assert!(a.emotion.is_none());
}

#[test]
fn test_parse_turn_analysis_garbage_falls_back_to_lines() {
    // 非 JSON 多行文本 → 旧版逐行兜底
    let raw = "用户住在广州\n用户在准备考研\n以下是补充";
    let a = parse_turn_analysis(raw).expect("line fallback should parse");
    assert_eq!(a.facts.len(), 2);
    assert!(a.facts.iter().all(|f| f.kind == "fact"));
}

#[test]
fn test_parse_turn_analysis_invalid() {
    assert!(parse_turn_analysis("完全无法解析的单行").is_err());
}

#[test]
fn test_parse_turn_analysis_kind_clamped_to_known() {
    // 未知 kind → 归一为 fact；weight 越界 → clamp
    let raw = r#"{"facts": [{"content": "x", "kind": "emotion", "weight": 2.5}], "user_valence": 0.1, "user_arousal": 0.2, "confidence": 0.5}"#;
    let a = parse_turn_analysis(raw).expect("should parse with clamped kind/weight");
    assert_eq!(a.facts[0].kind, "fact");
    assert!(
        (a.facts[0].weight - 1.0).abs() < 1e-6,
        "weight clamped to 1.0"
    );
}

// ── 真实 LLM e2e（#[ignore]，需 YELI_API_KEY/BASE_URL/MODEL 环境变量）──

/// 测试 provider（真实 API e2e 用：YELI_API_KEY/BASE_URL/MODEL 环境变量注入；缺省占位符）。
fn test_provider() -> crate::ai_chat::types::ProviderConfig {
    crate::ai_chat::types::ProviderConfig {
        id: "p1".into(),
        name: "test".into(),
        provider: "openai".into(),
        base_url: std::env::var("YELI_BASE_URL").unwrap_or_else(|_| "http://127.0.0.1:1".into()),
        model_name: std::env::var("YELI_MODEL").unwrap_or_else(|_| "test".into()),
        api_key: std::env::var("YELI_API_KEY").unwrap_or_else(|_| "sk-placeholder".into()),
        temperature: None,
        thinking_level: None,
        max_tokens: None,
    }
}

/// 🧠 R63 E2E（真实 LLM，需要 YELI_API_KEY 环境变量）— 事实抽取成功并产出事实。
#[tokio::test]
#[ignore = "真实 LLM e2e：需 YELI_API_KEY/YELI_BASE_URL/YELI_MODEL；不设则以 http://127.0.0.1:1 快速失败（不外呼第三方）"]
async fn test_e2e_extract_facts_with_llm() {
    let provider = test_provider();

    let user_msg = "我喜欢猫，我有两只英短。我住在北京朝阳区。";
    let assistant_reply = "明白了，你喜欢猫，养了两只英短，住在北京朝阳区。我会记住这些信息。";

    let analysis = analyze_turn_with_llm(user_msg, assistant_reply, &provider)
        .await
        .expect("Turn analysis should succeed");

    assert!(
        !analysis.facts.is_empty(),
        "should extract at least one fact"
    );

    // The LLM should extract facts about cats, location, etc.
    let all_text = analysis
        .facts
        .iter()
        .map(|f| f.content.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    let lower = all_text.to_lowercase();
    let has_relevant = lower.contains("猫")
        || lower.contains("cat")
        || lower.contains("英短")
        || lower.contains("北京")
        || lower.contains("beijing")
        || lower.contains("宠物");
    assert!(
        has_relevant,
        "Extracted facts should mention user info. Got: {:?}",
        analysis.facts
    );

    eprintln!(
        "✅ Turn analysis E2E OK: {} facts, emotion: {:?}",
        analysis.facts.len(),
        analysis.emotion
    );
    for (i, f) in analysis.facts.iter().enumerate() {
        eprintln!("   {}: [{}] {}", i + 1, f.kind, f.content);
    }
}

/// 🧠 R63 E2E — verify dedup-relevant extraction (different conversation, should get different facts).
#[tokio::test]
#[ignore = "真实 LLM e2e：需 YELI_API_KEY/YELI_BASE_URL/YELI_MODEL；不设则以 http://127.0.0.1:1 快速失败（不外呼第三方）"]
async fn test_e2e_extract_facts_different_topic() {
    let provider = test_provider();

    let user_msg = "我最喜欢的编程语言是 Rust，我已经用了 3 年了。";
    let assistant_reply = "Rust 是个很好的选择！3 年的经验说明你已经很熟悉所有权系统和生命周期了。";

    let analysis = analyze_turn_with_llm(user_msg, assistant_reply, &provider)
        .await
        .expect("Turn analysis should succeed");

    assert!(
        !analysis.facts.is_empty(),
        "should extract at least one fact"
    );
    eprintln!("✅ Fact extraction (Rust topic) OK: {:?}", analysis.facts);
}

/// 🧠 R63 E2E — verify no facts extracted from chitchat.
#[tokio::test]
#[ignore = "真实 LLM e2e：需 YELI_API_KEY/YELI_BASE_URL/YELI_MODEL；不设则以 http://127.0.0.1:1 快速失败（不外呼第三方）"]
async fn test_e2e_extract_facts_from_chitchat() {
    let provider = test_provider();

    let user_msg = "你好呀";
    let assistant_reply = "你好！今天有什么可以帮你的吗？";

    let result = analyze_turn_with_llm(user_msg, assistant_reply, &provider).await;

    // For pure chitchat, either no facts or very generic ones are acceptable.
    // The key is that it doesn't crash.
    match result {
        Ok(analysis) => {
            eprintln!(
                "✅ Chitchat analysis OK: {} facts (all should be trivial), emotion: {:?}",
                analysis.facts.len(),
                analysis.emotion
            );
            // Chitchat should produce minimal facts
            assert!(
                analysis.facts.len() <= 2,
                "Chitchat should produce ≤2 facts, got {}",
                analysis.facts.len()
            );
        }
        Err(e) => {
            // "No facts extracted" is also valid for chitchat
            eprintln!("✅ Chitchat analysis correctly returned no facts: {}", e);
        }
    }
}
