//! stream 单元测试 · classify_and_request_body（自原 `stream.rs` 内联 `mod tests` 迁出，测试体逐字未改）。

use super::*;

// — classify_error —

#[test]
fn test_classify_401_authentication() {
    let err = classify_error(
        reqwest::StatusCode::UNAUTHORIZED,
        r#"{"error":{"message":"bad key"}}"#,
    );
    assert!(matches!(err.code, YeliErrorCode::Authentication));
    assert!(!err.retryable);
}

#[test]
fn test_classify_429_rate_limit() {
    let err = classify_error(
        reqwest::StatusCode::TOO_MANY_REQUESTS,
        r#"{"error":{"message":"too fast"}}"#,
    );
    assert!(matches!(err.code, YeliErrorCode::RateLimit));
    assert!(err.retryable);
}

#[test]
fn test_classify_429_quota_exceeded() {
    let err = classify_error(
        reqwest::StatusCode::TOO_MANY_REQUESTS,
        r#"{"error":{"message":"quota exceeded"}}"#,
    );
    assert!(matches!(err.code, YeliErrorCode::QuotaExceeded));
}

#[test]
fn test_classify_500_provider_internal() {
    let err = classify_error(reqwest::StatusCode::INTERNAL_SERVER_ERROR, "server error");
    assert!(matches!(err.code, YeliErrorCode::ProviderInternal));
    assert!(err.retryable);
}

#[test]
fn test_classify_400_invalid_request() {
    let err = classify_error(
        reqwest::StatusCode::BAD_REQUEST,
        r#"{"error":{"message":"bad"}}"#,
    );
    assert!(matches!(err.code, YeliErrorCode::InvalidRequest));
}

#[test]
fn test_classify_404_invalid_request() {
    let err = classify_error(reqwest::StatusCode::NOT_FOUND, "not found");
    assert!(matches!(err.code, YeliErrorCode::InvalidRequest));
}

#[test]
fn test_classify_422_invalid_request() {
    let err = classify_error(reqwest::StatusCode::UNPROCESSABLE_ENTITY, "");
    assert!(matches!(err.code, YeliErrorCode::InvalidRequest));
}

#[test]
fn test_classify_unknown_status() {
    let err = classify_error(reqwest::StatusCode::from_u16(418).unwrap(), "teapot");
    assert!(matches!(err.code, YeliErrorCode::Unknown));
}

// — build_request_body —

#[test]
fn test_build_request_body_structure() {
    let msg = ChatMessage {
        role: "user".into(),
        content: "hi".into(),
    };
    let req = ChatRequest {
        session_id: "s-1".into(),
        messages: vec![msg],
        system_prompt: "".into(),
        provider: ProviderConfig {
            id: "p1".into(),
            name: "t".into(),
            provider: String::new(),
            base_url: "http://localhost".into(),
            model_name: "gpt-4".into(),
            api_key: "sk-x".into(),
            temperature: None,
            thinking_level: None,
            max_tokens: None,
        },
        tools: vec![],
        workspace_path: "".into(),
        temperature: Some(0.5),
        round: 0,
        request_id: String::new(),
        turn_kind: TurnKind::Normal,
        tools_curated: false,
        agent_mode: Default::default(),
        subject: String::new(),
    };
    let body = build_request_body(&req);
    assert_eq!(body["model"], "gpt-4");
    assert_eq!(body["stream"], true);
    assert_eq!(body["messages"][0]["role"], "user");
    assert_eq!(body["messages"][0]["content"], "hi");
    assert!(
        body.get("tools").is_none(),
        "tools should be omitted when empty"
    );
}

/// 最小 ChatRequest（两级温度可配），供 temperature 下发契约测试复用。
fn req_with_temperature(provider_t: Option<f32>, request_t: Option<f32>) -> ChatRequest {
    ChatRequest {
        session_id: "s-1".into(),
        messages: vec![ChatMessage {
            role: "user".into(),
            content: "hi".into(),
        }],
        system_prompt: String::new(),
        provider: ProviderConfig {
            id: "p1".into(),
            name: "t".into(),
            provider: String::new(),
            base_url: "http://localhost".into(),
            model_name: "gpt-4".into(),
            api_key: "sk-x".into(),
            temperature: provider_t,
            thinking_level: None,
            max_tokens: None,
        },
        tools: vec![],
        workspace_path: String::new(),
        temperature: request_t,
        round: 0,
        request_id: String::new(),
        turn_kind: TurnKind::Normal,
        tools_curated: false,
        agent_mode: Default::default(),
        subject: String::new(),
    }
}

#[test]
fn test_build_request_body_temperature_omitted_when_unset() {
    // 2026-09-11：两级温度都留空 = **不下发** temperature，由引擎自身默认值决定。
    // 此前写死 unwrap_or(0.5)，把「未指定」静默改写成 0.5。与 Anthropic 路径
    // build_anthropic_request_body 的 `if let Some` 行为对齐。
    let body = build_request_body(&req_with_temperature(None, None));
    assert!(
        body.get("temperature").is_none(),
        "两级温度都未设置时不应下发 temperature，实际 body: {}",
        body
    );
}

#[test]
fn test_build_request_body_temperature_request_level_when_provider_unset() {
    let body = build_request_body(&req_with_temperature(None, Some(0.9)));
    // 经 f32 比较：json! 里是 f32→f64 的二进制扩展（0.9f32 打印为 0.8999999761581421）
    assert_eq!(body["temperature"].as_f64().unwrap() as f32, 0.9);
}

#[test]
fn test_build_request_body_temperature_provider_overrides_request() {
    // provider 级（AI 引擎设置）优先于请求级（人格）
    let body = build_request_body(&req_with_temperature(Some(0.2), Some(0.9)));
    assert_eq!(body["temperature"].as_f64().unwrap() as f32, 0.2);
}

#[test]
fn test_build_request_body_inserts_system_prompt_before_last_user() {
    // Frontend-style request: env/time/persona as system messages.
    // system_prompt 非空 → 在最后一个 user 之前插入独立 system 消息，
    // persona 不被污染（前缀稳定性），messages 长度 +1。
    let req = ChatRequest {
        session_id: "s-1".into(),
        messages: vec![
            ChatMessage {
                role: "system".into(),
                content: "<env>\n工作目录: /x\n</env>".into(),
            },
            ChatMessage {
                role: "system".into(),
                content: "persona".into(),
            },
            ChatMessage {
                role: "user".into(),
                content: "hi".into(),
            },
        ],
        system_prompt: "\n\n## 相关长期记忆\n- 记忆1".into(),
        provider: ProviderConfig {
            id: "p1".into(),
            name: "t".into(),
            provider: String::new(),
            base_url: "http://localhost".into(),
            model_name: "gpt-4".into(),
            api_key: "sk-x".into(),
            temperature: None,
            thinking_level: None,
            max_tokens: None,
        },
        tools: vec![],
        workspace_path: "".into(),
        temperature: None,
        round: 0,
        request_id: String::new(),
        turn_kind: TurnKind::Normal,
        tools_curated: false,
        agent_mode: Default::default(),
        subject: String::new(),
    };
    let body = build_request_body(&req);
    // 长度 +1：独立 system 消息插在最后一个 user 之前。
    let msgs = body["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 4);
    // 前缀稳定：persona 未被污染。
    assert_eq!(msgs[0]["content"], "<env>\n工作目录: /x\n</env>");
    assert_eq!(msgs[1]["content"], "persona");
    // 注入的 system_prompt 独立成条，位于 user 之前，且**前置出处声明**
    // （REMINDER_PROVENANCE，2026-09-15 与 Anthropic 路径对称）。
    assert_eq!(msgs[2]["role"], "system");
    let injected = msgs[2]["content"].as_str().unwrap();
    assert!(
        injected.starts_with("以下内容由系统注入"),
        "system_prompt 前应前置出处声明: {}",
        injected
    );
    assert!(
        injected.ends_with("\n\n## 相关长期记忆\n- 记忆1"),
        "出处声明之后应紧随 system_prompt 原文: {}",
        injected
    );
    assert_eq!(msgs[3]["role"], "user");
}

#[test]
fn test_build_request_body_persona_single_occurrence_when_system_prompt_empty() {
    // 2026-08-03 修复 persona 双发：前端 system_prompt 置空后，人设只存在于 messages，
    // build_request_body 不应再向任何 system 消息追加重复内容
    let req = ChatRequest {
        session_id: "s-1".into(),
        messages: vec![
            ChatMessage {
                role: "system".into(),
                content: "<env>\n工作目录: /x\n</env>".into(),
            },
            ChatMessage {
                role: "system".into(),
                content: "persona".into(),
            },
            ChatMessage {
                role: "user".into(),
                content: "hi".into(),
            },
        ],
        system_prompt: String::new(),
        provider: ProviderConfig {
            id: "p1".into(),
            name: "t".into(),
            provider: String::new(),
            base_url: "http://localhost".into(),
            model_name: "gpt-4".into(),
            api_key: "sk-x".into(),
            temperature: None,
            thinking_level: None,
            max_tokens: None,
        },
        tools: vec![],
        workspace_path: "".into(),
        temperature: None,
        round: 0,
        request_id: String::new(),
        turn_kind: TurnKind::Normal,
        tools_curated: false,
        agent_mode: Default::default(),
        subject: String::new(),
    };
    let body = build_request_body(&req);
    // 人设文本在整份 payload 中恰好出现一次（env/time 不含该文本）
    let serialized = serde_json::to_string(&body).unwrap();
    assert_eq!(
        serialized.matches("persona").count(),
        1,
        "persona 应恰好出现一次，实际 payload: {}",
        serialized
    );
    // 结构原样保留：env/time/persona/user 三条消息
    let msgs = body["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 3);
    assert_eq!(msgs[1]["content"], "persona");
    assert_eq!(msgs[2]["role"], "user");
}

#[test]
fn test_build_request_body_inserts_system_when_absent() {
    // 只有 user 消息时，独立 system 插在 user 之前（即数组开头）——原样等价。
    let req = ChatRequest {
        session_id: "s-1".into(),
        messages: vec![ChatMessage {
            role: "user".into(),
            content: "hi".into(),
        }],
        system_prompt: "injected".into(),
        provider: ProviderConfig {
            id: "p1".into(),
            name: "t".into(),
            provider: String::new(),
            base_url: "http://localhost".into(),
            model_name: "gpt-4".into(),
            api_key: "sk-x".into(),
            temperature: None,
            thinking_level: None,
            max_tokens: None,
        },
        tools: vec![],
        workspace_path: "".into(),
        temperature: None,
        round: 0,
        request_id: String::new(),
        turn_kind: TurnKind::Normal,
        tools_curated: false,
        agent_mode: Default::default(),
        subject: String::new(),
    };
    let body = build_request_body(&req);
    assert_eq!(body["messages"][0]["role"], "system");
    assert_eq!(
        body["messages"][0]["content"],
        format!("{}\n\ninjected", REMINDER_PROVENANCE)
    );
    assert_eq!(body["messages"][1]["role"], "user");
}

#[test]
fn test_build_request_body_no_user_append_to_end() {
    // 异常：无 user 消息（全 system/assistant）→ append 到末尾。
    let req = ChatRequest {
        session_id: "s-1".into(),
        messages: vec![
            ChatMessage {
                role: "system".into(),
                content: "persona".into(),
            },
            ChatMessage {
                role: "assistant".into(),
                content: "hello".into(),
            },
        ],
        system_prompt: "injected".into(),
        provider: ProviderConfig {
            id: "p1".into(),
            name: "t".into(),
            provider: String::new(),
            base_url: "http://localhost".into(),
            model_name: "gpt-4".into(),
            api_key: "sk-x".into(),
            temperature: None,
            thinking_level: None,
            max_tokens: None,
        },
        tools: vec![],
        workspace_path: "".into(),
        temperature: None,
        round: 0,
        request_id: String::new(),
        turn_kind: TurnKind::Normal,
        tools_curated: false,
        agent_mode: Default::default(),
        subject: String::new(),
    };
    let body = build_request_body(&req);
    let msgs = body["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 3);
    assert_eq!(msgs[2]["role"], "system");
    assert_eq!(
        msgs[2]["content"],
        format!("{}\n\ninjected", REMINDER_PROVENANCE)
    );
}

// — build_anthropic_request_body / tool_to_anthropic —

#[test]
fn test_tool_to_anthropic_no_cache_control() {
    // cache_control 由 build_anthropic_request_body 仅标最后一个工具，
    // 函数本身不再携带（逐工具标记会爆 4 断点上限）。
    let t = ToolDefinition {
        name: "get_weather".into(),
        description: "Get the current weather for a city".into(),
        input_schema: serde_json::json!({ "type": "object" }),
        output_schema: None,
        danger_level: DangerLevel::Safe,
    };
    let v = tool_to_anthropic(&t);
    assert_eq!(v["name"], "get_weather");
    assert_eq!(v["input_schema"], serde_json::json!({ "type": "object" }));
    assert!(v.get("cache_control").is_none());
}
