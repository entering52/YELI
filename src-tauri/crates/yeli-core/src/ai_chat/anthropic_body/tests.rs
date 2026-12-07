use super::*;

#[test]
fn test_build_anthropic_request_body_dynamic_tail_merge_and_cache_control() {
    // 新布局（turn.rs 后置动态块）：前导稳定 system（env/persona）+ 历史 +
    // 中段动态 system（时间/WorldState）+ 当前 user 消息。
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
                content: "earlier question".into(),
            },
            ChatMessage {
                role: "assistant".into(),
                content: "earlier answer".into(),
            },
            ChatMessage {
                role: "system".into(),
                content: "<env>\n当前时间: 2026-08-11\n</env>".into(),
            },
            ChatMessage {
                role: "system".into(),
                content: "<world>mood: happy</world>".into(),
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
            provider: "anthropic".into(),
            base_url: "http://localhost".into(),
            model_name: "claude-opus-5".into(),
            api_key: "sk-ant-x".into(),
            temperature: None,
            thinking_level: None,
            max_tokens: None,
        },
        tools: vec![
            ToolDefinition {
                name: "get_weather".into(),
                description: "Get the current weather".into(),
                input_schema: serde_json::json!({ "type": "object" }),
                output_schema: None,
                danger_level: DangerLevel::Safe,
            },
            ToolDefinition {
                name: "read".into(),
                description: "Read a file".into(),
                input_schema: serde_json::json!({ "type": "object" }),
                output_schema: None,
                danger_level: DangerLevel::Safe,
            },
        ],
        workspace_path: "".into(),
        temperature: Some(0.5),
        round: 0,
        request_id: String::new(),
        turn_kind: TurnKind::Normal,
        tools_curated: false,
        agent_mode: Default::default(),
        subject: String::new(),
    };
    let body = build_anthropic_request_body(&req);
    // messages 无 system 角色，历史原样保留。
    let msgs = body["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 3);
    assert!(msgs.iter().all(|m| m["role"] != "system"));
    assert_eq!(msgs[0]["role"], "user");
    assert_eq!(msgs[0]["content"], "earlier question");
    assert_eq!(msgs[1]["role"], "assistant");
    // 顶层 system：仅前导稳定块（env + persona），动态块不进顶层。
    let sys = body["system"].as_array().unwrap();
    assert_eq!(sys.len(), 2);
    assert_eq!(sys[0]["text"], "<env>\n工作目录: /x\n</env>");
    assert_eq!(sys[1]["text"], "persona");
    // persona 块（第一个不含 <env>）带 cache_control；env 块不带。
    assert_eq!(
        sys[1]["cache_control"],
        serde_json::json!({ "type": "ephemeral" })
    );
    assert!(sys[0].get("cache_control").is_none());
    // 末条 user 消息：动态块（时间+WorldState）与 system_prompt（记忆）合并为
    // <system-reminder> 前置文本；该消息不带断点，content 保持字符串。
    let last = &msgs[2];
    assert_eq!(last["role"], "user");
    let text = last["content"].as_str().unwrap();
    assert!(
        text.contains("## 相关长期记忆\n- 记忆1\n</system-reminder>"),
        "记忆合并进末条 user 消息: {}",
        text
    );
    assert!(
        text.starts_with("<system-reminder>"),
        "记忆前置于末条 user 消息: {}",
        text
    );
    // 块首现为出处声明（REMINDER_PROVENANCE，2026-09-15），动态内容紧随其后
    assert!(
        text.starts_with("<system-reminder>\n以下内容由系统注入"),
        "块首应为出处声明: {}",
        text
    );
    assert!(
        text.contains(
            "<env>\n当前时间: 2026-08-11\n</env>\n\n<world>mood: happy</world>\n</system-reminder>"
        ),
        "时间/WorldState 合并进末条 user 消息: {}",
        text
    );
    assert!(text.ends_with("\n\nhi"));
    // 带提醒块的当前 user 消息自身**不带**断点（下一轮它以原文入历史，字节会变）；
    // 断点前移到历史末端（assistant "earlier answer"）。
    assert_eq!(
        count_breakpoints(last),
        0,
        "带提醒的当前 user 消息不得带 cache_control"
    );
    assert_eq!(
        msgs[1]["content"][0]["cache_control"],
        serde_json::json!({ "type": "ephemeral" }),
        "断点落历史末端"
    );
    // tools：仅最后一个带 cache_control（pi 对齐，4 断点上限）。
    let tools = body["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 2);
    assert!(
        tools[0].get("cache_control").is_none(),
        "非末工具不带 cache_control"
    );
    assert_eq!(
        tools[1]["cache_control"],
        serde_json::json!({ "type": "ephemeral" })
    );
}

#[test]
fn test_build_anthropic_request_body_leading_system_only() {
    // 全前导 system 布局（无中段动态块）：全部提取为顶层块，persona 断点。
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
            provider: "anthropic".into(),
            base_url: "http://localhost".into(),
            model_name: "claude-opus-5".into(),
            api_key: "sk-ant-x".into(),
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
    let body = build_anthropic_request_body(&req);
    let sys = body["system"].as_array().unwrap();
    assert_eq!(sys.len(), 2);
    assert_eq!(sys[1]["text"], "persona");
    assert_eq!(
        sys[1]["cache_control"],
        serde_json::json!({ "type": "ephemeral" })
    );
    // 无 system_prompt 时末条 user 消息文本原样（仍提升为 blocks 承载断点）。
    let msgs = body["messages"].as_array().unwrap();
    let blocks = msgs[0]["content"].as_array().unwrap();
    assert_eq!(blocks[0]["text"], "hi");
    assert_eq!(
        blocks[0]["cache_control"],
        serde_json::json!({ "type": "ephemeral" })
    );
}

#[test]
fn test_build_anthropic_request_body_no_env_persona_first_block() {
    // 无 <env> 块时，cache_control 落在第一块。
    let req = ChatRequest {
        session_id: "s-1".into(),
        messages: vec![
            ChatMessage {
                role: "system".into(),
                content: "persona".into(),
            },
            ChatMessage {
                role: "user".into(),
                content: "hi".into(),
            },
        ],
        system_prompt: "".into(),
        provider: ProviderConfig {
            id: "p1".into(),
            name: "t".into(),
            provider: "anthropic".into(),
            base_url: "http://localhost".into(),
            model_name: "claude-opus-5".into(),
            api_key: "sk-ant-x".into(),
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
    let body = build_anthropic_request_body(&req);
    let sys = body["system"].as_array().unwrap();
    assert_eq!(sys.len(), 1);
    assert_eq!(sys[0]["text"], "persona");
    assert_eq!(
        sys[0]["cache_control"],
        serde_json::json!({ "type": "ephemeral" })
    );
}

/// 回归锚（2026-09-15）：插入运行准则块后，Anthropic 缓存锚点必须落在
/// 稳定区**末块**（准则），不能被 position 命中 persona 而把准则漏出缓存。
/// 块序 [env, persona, 准则]：position → 索引 1（错，准则不计入缓存）；
/// rposition → 索引 2（对，env+persona+准则 全部命中）。
/// 准则约 3.5KB，漏出缓存的前缀失效代价远大于 persona 的几百字节。
#[test]
fn test_build_anthropic_request_body_anchor_lands_on_last_stable_block() {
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
                role: "system".into(),
                content: "# 运行准则\n夜璃同时是三种角色，缺一不可。".into(),
            },
            ChatMessage {
                role: "user".into(),
                content: "hi".into(),
            },
        ],
        system_prompt: "".into(),
        provider: ProviderConfig {
            id: "p1".into(),
            name: "t".into(),
            provider: "anthropic".into(),
            base_url: "http://localhost".into(),
            model_name: "claude-opus-5".into(),
            api_key: "sk-ant-x".into(),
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
    let body = build_anthropic_request_body(&req);
    let sys = body["system"].as_array().unwrap();
    assert_eq!(sys.len(), 3);
    assert!(sys[2]["text"].as_str().unwrap().starts_with("# 运行准则"));
    assert_eq!(
        sys[2]["cache_control"],
        serde_json::json!({ "type": "ephemeral" }),
        "缓存锚点必须落在稳定区末块（运行准则）上"
    );
    assert!(sys[0].get("cache_control").is_none(), "env 块不应带锚点");
    assert!(
        sys[1].get("cache_control").is_none(),
        "persona 块不应带锚点"
    );
}

// ───────────── 缓存前缀跨轮字节稳定（2026-10-14 审计修复） ─────────────

fn msg(role: &str, content: &str) -> ChatMessage {
    ChatMessage {
        role: role.into(),
        content: content.into(),
    }
}

fn mk_req(messages: Vec<ChatMessage>, system_prompt: &str) -> ChatRequest {
    ChatRequest {
        session_id: "s-1".into(),
        messages,
        system_prompt: system_prompt.into(),
        provider: ProviderConfig {
            id: "p1".into(),
            name: "t".into(),
            provider: "anthropic".into(),
            base_url: "http://localhost".into(),
            model_name: "claude-opus-5".into(),
            api_key: "sk-ant-x".into(),
            temperature: None,
            thinking_level: None,
            max_tokens: None,
        },
        tools: vec![ToolDefinition {
            name: "read".into(),
            description: "Read a file".into(),
            input_schema: serde_json::json!({ "type": "object" }),
            output_schema: None,
            danger_level: DangerLevel::Safe,
        }],
        workspace_path: "".into(),
        temperature: None,
        round: 0,
        request_id: String::new(),
        turn_kind: TurnKind::Normal,
        tools_curated: false,
        agent_mode: Default::default(),
        subject: String::new(),
    }
}

/// 稳定前缀（env/persona/准则）——两轮完全相同。
fn stable() -> Vec<ChatMessage> {
    vec![
        msg("system", "<env>\n工作目录: /x\n</env>"),
        msg("system", "persona"),
        msg("system", "# 运行准则\n稳定准则文本"),
    ]
}

/// 动态尾部（时间 / world / environment / `[meter]`）——每轮内容不同。
fn dynamic(n: u32) -> Vec<ChatMessage> {
    vec![
        msg(
            "system",
            &format!("<env>\n当前时间: 2026-10-14 10:0{n}\n</env>"),
        ),
        msg("system", &format!("<world>\nmood: m{n}\n</world>")),
        msg(
            "system",
            &format!("<environment>\nidle: {n}s\n</environment>"),
        ),
        msg(
            "system",
            &format!("[meter] context: ~{n}000/200000 ({n}%) | window_turns: {n}"),
        ),
    ]
}

const DYN_MARKERS: [&str; 6] = [
    "当前时间",
    "<world>",
    "<environment>",
    "[meter]",
    "system-reminder",
    "记忆",
];

fn strip_cc(v: &serde_json::Value) -> serde_json::Value {
    match v {
        serde_json::Value::Object(m) => serde_json::Value::Object(
            m.iter()
                .filter(|(k, _)| k.as_str() != "cache_control")
                .map(|(k, v)| (k.clone(), strip_cc(v)))
                .collect(),
        ),
        serde_json::Value::Array(a) => serde_json::Value::Array(a.iter().map(strip_cc).collect()),
        o => o.clone(),
    }
}

/// 全请求 cache_control 标记数（tools + system + messages）。
fn count_breakpoints(body: &serde_json::Value) -> usize {
    fn walk(v: &serde_json::Value) -> usize {
        match v {
            serde_json::Value::Object(m) => {
                usize::from(m.contains_key("cache_control")) + m.values().map(walk).sum::<usize>()
            }
            serde_json::Value::Array(a) => a.iter().map(walk).sum(),
            _ => 0,
        }
    }
    walk(body)
}

/// 不变量：任何带 cache_control 的块，其文本都不含动态内容标记。
fn assert_no_breakpoint_on_dynamic(body: &serde_json::Value) {
    fn walk(v: &serde_json::Value) {
        match v {
            serde_json::Value::Object(m) => {
                if m.contains_key("cache_control") {
                    let text = m.get("text").and_then(|t| t.as_str()).unwrap_or("");
                    for bad in DYN_MARKERS {
                        assert!(
                            !text.contains(bad),
                            "断点落在含动态内容 {bad:?} 的块上: {text}"
                        );
                    }
                }
                m.values().for_each(walk);
            }
            serde_json::Value::Array(a) => a.iter().for_each(walk),
            _ => {}
        }
    }
    walk(body);
    assert!(count_breakpoints(body) <= 4, "cache_control 断点超过 4 个");
}

/// messages 区带断点的下标。
fn message_breakpoints(body: &serde_json::Value) -> Vec<usize> {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .filter(|(_, m)| count_breakpoints(m) > 0)
        .map(|(i, _)| i)
        .collect()
}

/// 两轮真实布局（turn.rs build_request 产出形态）：断点之前的序列化前缀逐字节相同。
#[test]
fn test_anthropic_history_prefix_byte_identical_across_turns() {
    // 第 N 轮：历史 [u0,a0]，当前 u1
    let mut n = stable();
    n.extend([msg("user", "u0"), msg("assistant", "a0")]);
    n.extend(dynamic(1));
    n.push(msg("user", "u1"));
    let body_n = build_anthropic_request_body(&mk_req(n, "\n\n## 相关长期记忆\n- 记忆N"));

    // 第 N+1 轮：u1 以**原文**入历史（不带提醒），a1 追加，动态块与记忆全变
    let mut n1 = stable();
    n1.extend([
        msg("user", "u0"),
        msg("assistant", "a0"),
        msg("user", "u1"),
        msg("assistant", "a1"),
    ]);
    n1.extend(dynamic(2));
    n1.push(msg("user", "u2"));
    let body_n1 = build_anthropic_request_body(&mk_req(n1, "\n\n## 相关长期记忆\n- 记忆N1"));

    assert_no_breakpoint_on_dynamic(&body_n);
    assert_no_breakpoint_on_dynamic(&body_n1);

    // 第 N 轮的历史断点 = a0（下标 1）；当前 user 自身不带断点
    assert_eq!(message_breakpoints(&body_n), vec![1], "断点应在历史末端 a0");
    assert_eq!(
        message_breakpoints(&body_n1),
        vec![3],
        "断点应在历史末端 a1"
    );

    // 断点之前（含）的整段前缀：tools + system + messages[..=1]，去掉 cache_control 标记后
    // 逐字节相同——这正是 Anthropic 前缀缓存的命中条件。
    // 注：断点消息的 content 会被提升为 blocks（承载标记），下一轮同一条消息不再是断点、
    // 回到字符串形态——Anthropic 按渲染后的 prompt 匹配，二者等价；这里先规范化为 blocks 再比。
    let prefix = |b: &serde_json::Value, upto: usize| {
        let msgs: Vec<_> = b["messages"].as_array().unwrap()[..=upto]
            .iter()
            .map(|m| {
                let mut m = m.clone();
                if let Some(t) = m["content"].as_str().map(String::from) {
                    m["content"] = serde_json::json!([{ "type": "text", "text": t }]);
                }
                m
            })
            .collect();
        serde_json::to_string(&strip_cc(&serde_json::json!({
            "tools": b["tools"], "system": b["system"], "messages": msgs,
        })))
        .unwrap()
    };
    assert_eq!(
        prefix(&body_n, 1),
        prefix(&body_n1, 1),
        "历史前缀跨轮必须逐字节一致"
    );
    // tools / system 也各自一致（含各自断点标记位置）
    assert_eq!(body_n["tools"], body_n1["tools"]);
    assert_eq!(body_n["system"], body_n1["system"]);
}

/// 首轮（历史为空）：动态块不得进顶层 system；system 断点落最后一个稳定块。
#[test]
fn test_anthropic_first_turn_dynamic_blocks_not_in_system_and_anchor_stable() {
    let mut m = stable();
    m.extend(dynamic(1));
    m.push(msg("user", "hi"));
    let body = build_anthropic_request_body(&mk_req(m, ""));
    let sys = body["system"].as_array().unwrap();
    assert_eq!(sys.len(), 3, "只有 env/persona/准则 三个稳定块: {sys:?}");
    for b in sys {
        let t = b["text"].as_str().unwrap();
        assert!(
            !t.contains("当前时间")
                && !t.contains("<world>")
                && !t.contains("<environment>")
                && !t.contains("[meter]"),
            "动态块混进了顶层 system: {t}"
        );
    }
    assert!(sys[2]["text"].as_str().unwrap().starts_with("# 运行准则"));
    assert_eq!(
        sys[2]["cache_control"],
        serde_json::json!({ "type": "ephemeral" })
    );
    assert!(sys[0].get("cache_control").is_none() && sys[1].get("cache_control").is_none());
    // 动态内容全部进入当前 user 消息的提醒块，且 user 消息不带断点（无历史可缓存）
    let text = body["messages"][0]["content"].as_str().unwrap();
    for need in ["当前时间", "<world>", "<environment>", "[meter]"] {
        assert!(text.contains(need), "提醒块缺 {need}: {text}");
    }
    assert!(message_breakpoints(&body).is_empty());
    assert_no_breakpoint_on_dynamic(&body);
}

/// 工具循环：当前 user（带提醒）之后有 assistant/tool_result——历史末端 + 末条各一个断点，
/// 带提醒的 user 本身不带，总数 ≤ 4（tools + system + 2）。
#[test]
fn test_anthropic_tool_loop_breakpoints() {
    let mut m = stable();
    m.extend([msg("user", "u0"), msg("assistant", "a0")]);
    m.extend(dynamic(1));
    m.push(msg("user", "u1"));
    m.push(msg(
        "assistant",
        r#"{"tool_calls":[{"id":"t1","function":{"name":"read","arguments":"{}"}}]}"#,
    ));
    m.push(msg(
        "tool",
        r#"{"tool_call_id":"t1","tool_name":"read","content":"file body"}"#,
    ));
    let body = build_anthropic_request_body(&mk_req(m, "\n\n## 相关长期记忆\n- x"));
    assert_eq!(
        message_breakpoints(&body),
        vec![1, 4],
        "历史末端 a0 + 工具循环末端"
    );
    assert_eq!(count_breakpoints(&body), 4);
    assert_no_breakpoint_on_dynamic(&body);
    // 带提醒的当前 user（下标 2）不带断点
    assert!(body["messages"][2]["content"]
        .as_str()
        .unwrap()
        .contains("system-reminder"));
}

/// 无提醒注入（无动态块、无 system_prompt）：退回旧行为，断点落末条消息。
#[test]
fn test_anthropic_no_reminder_breakpoint_on_last_message() {
    let mut m = stable();
    m.extend([msg("user", "u0"), msg("assistant", "a0"), msg("user", "u1")]);
    let body = build_anthropic_request_body(&mk_req(m, ""));
    assert_eq!(message_breakpoints(&body), vec![2]);
}

/// OpenAI 兼容路径：两轮的历史前缀（稳定 system + 历史）逐字节相同，
/// 动态内容（时间/world/记忆 system 消息）只出现在历史之后。
#[test]
fn test_openai_history_prefix_byte_identical_across_turns() {
    use super::super::stream::build_request_body;
    let mut n = stable();
    n.extend([msg("user", "u0"), msg("assistant", "a0")]);
    n.extend(dynamic(1));
    n.push(msg("user", "u1"));
    let mut req_n = mk_req(n, "\n\n## 相关长期记忆\n- 记忆N");
    req_n.provider.provider = String::new();

    let mut n1 = stable();
    n1.extend([
        msg("user", "u0"),
        msg("assistant", "a0"),
        msg("user", "u1"),
        msg("assistant", "a1"),
    ]);
    n1.extend(dynamic(2));
    n1.push(msg("user", "u2"));
    let mut req_n1 = mk_req(n1, "\n\n## 相关长期记忆\n- 记忆N1");
    req_n1.provider.provider = String::new();

    let (bn, bn1) = (build_request_body(&req_n), build_request_body(&req_n1));
    let (mn, mn1) = (
        bn["messages"].as_array().unwrap(),
        bn1["messages"].as_array().unwrap(),
    );
    let hist_end = 5; // 3 稳定 system + u0 + a0
    assert_eq!(
        mn[..hist_end],
        mn1[..hist_end],
        "稳定前缀 + 历史必须逐字节一致"
    );
    for m in &mn[..hist_end] {
        let c = m["content"].as_str().unwrap();
        assert!(!c.contains("当前时间") && !c.contains("<world>") && !c.contains("记忆N"));
    }
}
