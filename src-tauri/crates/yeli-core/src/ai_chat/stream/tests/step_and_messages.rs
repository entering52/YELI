//! stream 单元测试 · step_and_messages（自原 `stream.rs` 内联 `mod tests` 迁出，测试体逐字未改）。

use super::*;

// — StreamState.step() —

#[test]
fn test_step_text_delta() {
    let json = serde_json::json!({
        "choices": [{ "delta": { "content": "Hello" } }]
    });
    let mut state = StreamState::new();
    let events = state.step(&json);
    assert_eq!(events.len(), 2);
    assert!(matches!(events[0], YeliStreamEvent::TextStart));
    assert!(matches!(events[1], YeliStreamEvent::TextDelta { ref content } if content == "Hello"));
}

#[test]
fn test_step_reasoning_delta() {
    let json = serde_json::json!({
        "choices": [{ "delta": { "reasoning": "think..." } }]
    });
    let mut state = StreamState::new();
    let events = state.step(&json);
    assert_eq!(events.len(), 2);
    assert!(matches!(events[0], YeliStreamEvent::ReasoningStart));
    assert!(matches!(events[1], YeliStreamEvent::ReasoningDelta { .. }));
}

/// DeepSeek 等模型的思考字段是 `reasoning_content`——此前只解析 `reasoning`，
/// 思考过程从未 emit（前端「💭 思考中」块永不显示）。
#[test]
fn test_step_reasoning_content_field() {
    let json = serde_json::json!({
        "choices": [{ "delta": { "reasoning_content": "deepseek think..." } }]
    });
    let mut state = StreamState::new();
    let events = state.step(&json);
    assert_eq!(events.len(), 2);
    assert!(matches!(events[0], YeliStreamEvent::ReasoningStart));
    assert!(
        matches!(events[1], YeliStreamEvent::ReasoningDelta { ref content } if content == "deepseek think...")
    );
}

#[test]
fn test_step_reasoning_empty_content_deltas_stay_in_one_block() {
    let mut state = StreamState::new();
    let mut events = Vec::new();
    for reasoning in ["光", "问", "我"] {
        events.extend(state.step(&serde_json::json!({
            "choices": [{ "delta": { "content": "", "reasoning_content": reasoning } }]
        })));
    }

    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, YeliStreamEvent::ReasoningStart))
            .count(),
        1
    );
    assert!(!events.iter().any(|event| matches!(
        event,
        YeliStreamEvent::ReasoningEnd | YeliStreamEvent::TextStart
    )));
    let reasoning = events
        .iter()
        .filter_map(|event| match event {
            YeliStreamEvent::ReasoningDelta { content } => Some(content.as_str()),
            _ => None,
        })
        .collect::<String>();
    assert_eq!(reasoning, "光问我");

    let events = state.step(&serde_json::json!({
        "choices": [{ "delta": { "content": "正式回复", "reasoning_content": "" } }]
    }));
    assert_eq!(events.len(), 3);
    assert!(matches!(events[0], YeliStreamEvent::ReasoningEnd));
    assert!(matches!(events[1], YeliStreamEvent::TextStart));
    assert!(
        matches!(events[2], YeliStreamEvent::TextDelta { ref content } if content == "正式回复")
    );
}

#[test]
fn test_step_mixed_reasoning_and_content_orders_reasoning_first() {
    let mut state = StreamState::new();
    let events = state.step(&serde_json::json!({
        "choices": [{
            "delta": { "content": "正式回复", "reasoning_content": "先思考" }
        }]
    }));
    assert_eq!(events.len(), 5);
    assert!(matches!(events[0], YeliStreamEvent::ReasoningStart));
    assert!(
        matches!(events[1], YeliStreamEvent::ReasoningDelta { ref content } if content == "先思考")
    );
    assert!(matches!(events[2], YeliStreamEvent::ReasoningEnd));
    assert!(matches!(events[3], YeliStreamEvent::TextStart));
    assert!(
        matches!(events[4], YeliStreamEvent::TextDelta { ref content } if content == "正式回复")
    );
}

/// Anthropic 思考块（thinking / thinking_delta / content_block_stop）→ 推理事件。
#[test]
fn test_step_anthropic_thinking_block() {
    let mut state = StreamState::with_strategy(StepStrategy::Anthropic);
    // 1. content_block_start type=thinking
    let start = serde_json::json!({
        "type": "content_block_start",
        "index": 0,
        "content_block": { "type": "thinking", "thinking": "第一段思考" }
    });
    let events = state.step(&start);
    assert!(matches!(events[0], YeliStreamEvent::ReasoningStart));
    assert!(
        matches!(events[1], YeliStreamEvent::ReasoningDelta { ref content } if content == "第一段思考")
    );
    // 2. thinking_delta 增量
    let delta = serde_json::json!({
        "type": "content_block_delta",
        "index": 0,
        "delta": { "type": "thinking_delta", "thinking": "继续思考" }
    });
    let events = state.step(&delta);
    assert!(
        matches!(events[0], YeliStreamEvent::ReasoningDelta { ref content } if content == "继续思考")
    );
    // 3. content_block_stop → ReasoningEnd
    let stop = serde_json::json!({ "type": "content_block_stop", "index": 0 });
    let events = state.step(&stop);
    assert!(matches!(events[0], YeliStreamEvent::ReasoningEnd));
    assert!(!state.in_reasoning);
}

#[test]
fn test_step_tool_calls_delta() {
    let json = serde_json::json!({
        "choices": [{
            "delta": {
                "content": null,
                "tool_calls": [{
                    "index": 0,
                    "id": "call_1",
                    "function": { "name": "get_weather", "arguments": "{\"loc" }
                }]
            }
        }]
    });
    let mut state = StreamState::new();
    let events = state.step(&json);
    assert!(events
        .iter()
        .any(|e| matches!(e, YeliStreamEvent::ToolInputStart { .. })));
    assert!(events
        .iter()
        .any(|e| matches!(e, YeliStreamEvent::ToolInputDelta { .. })));
}

#[test]
fn test_step_usage_frame_no_premature_tool_flush() {
    // 缺陷回归（2026-08-19 修复）：Modelscope 等 provider 流式每 chunk 携带 usage
    //（0/0 中间帧/累积帧）。usage 帧不得 flush 工具累加器——只有 finish_reason
    // 非空（消息完成信号）或流结束（finish() 兜底）才 flush。
    let mut state = StreamState::new();
    // chunk 1: 工具参数第一片 + 0/0 中间 usage 帧 → 不得产生 ToolCall
    let e1 = state.step(&serde_json::json!({
        "choices": [{
            "delta": {
                "content": null,
                "tool_calls": [{
                    "index": 0,
                    "id": "call_1",
                    "function": { "name": "bash", "arguments": "{\"comm" } }]
            }
        }],
        "usage": { "prompt_tokens": 0, "completion_tokens": 0 }
    }));
    assert!(
        !e1.iter()
            .any(|e| matches!(e, YeliStreamEvent::ToolCall { .. })),
        "usage 中间帧不得提前 flush 待定工具参数"
    );
    // chunk 2: 参数后续片 + 累积 usage 帧 → 仍不得产生 ToolCall
    let e2 = state.step(&serde_json::json!({
        "choices": [{
            "delta": {
                "tool_calls": [{
                    "index": 0,
                    "function": { "arguments": "and\": \"ls\"}" } }]
            }
        }],
        "usage": { "prompt_tokens": 100, "completion_tokens": 5 }
    }));
    assert!(
        !e2.iter()
            .any(|e| matches!(e, YeliStreamEvent::ToolCall { .. })),
        "usage 累积帧不得提前 flush 待定工具参数"
    );
    // chunk 3: finish_reason 帧完成消息 → 此处 flush，参数完整、id/name 正确
    let e3 = state.step(&serde_json::json!({
        "choices": [{ "delta": {}, "finish_reason": "tool_calls" }]
    }));
    let calls: Vec<&YeliStreamEvent> = e3
        .iter()
        .filter(|e| matches!(e, YeliStreamEvent::ToolCall { .. }))
        .collect();
    assert_eq!(
        calls.len(),
        1,
        "finish_reason 帧恰好 flush 一个完整 ToolCall"
    );
    assert!(
        matches!(
            calls[0],
            YeliStreamEvent::ToolCall { tool_call_id, name, args }
                if tool_call_id == "call_1" && name == "bash"
                    && args == "{\"command\": \"ls\"}"
        ),
        "flush 的 ToolCall 应携带完整 id/name/args"
    );
}

// — 缺陷3：反馈轮原生工具协议序列化 —

/// 构造与 tool_loop 反馈轮同形的 assistant(tool_calls) 消息
fn feedback_assistant_msg() -> ChatMessage {
    ChatMessage {
        role: "assistant".into(),
        content: serde_json::json!({
            "tool_calls": [{
                "id": "call_1",
                "type": "function",
                "function": { "name": "bash", "arguments": "{\"command\": \"ls\"}" }
            }]
        })
        .to_string(),
    }
}

/// 构造与 tool_loop 反馈轮同形的 role="tool" 结果消息
fn feedback_tool_msg() -> ChatMessage {
    ChatMessage {
        role: "tool".into(),
        content: serde_json::json!({
            "tool_call_id": "call_1",
            "tool_name": "bash",
            "content": "file_a.rs\nfile_b.rs",
        })
        .to_string(),
    }
}

#[test]
fn test_messages_openai_native_tool_protocol() {
    let msgs = vec![feedback_assistant_msg(), feedback_tool_msg()];
    let wire = messages_to_openai_values(&msgs);
    // assistant → 顶层 tool_calls 字段 + content null（OpenAI wire 规范）
    assert_eq!(wire[0]["role"], "assistant");
    assert!(
        wire[0]["content"].is_null(),
        "content 应为 null 而非 JSON dump 文本"
    );
    assert_eq!(wire[0]["tool_calls"][0]["id"], "call_1");
    assert_eq!(wire[0]["tool_calls"][0]["function"]["name"], "bash");
    assert_eq!(
        wire[0]["tool_calls"][0]["function"]["arguments"],
        "{\"command\": \"ls\"}"
    );
    // tool 结果 → {role:"tool", tool_call_id, content}
    assert_eq!(wire[1]["role"], "tool");
    assert_eq!(wire[1]["tool_call_id"], "call_1");
    assert_eq!(wire[1]["content"], "file_a.rs\nfile_b.rs");
}

#[test]
fn test_messages_anthropic_native_tool_protocol() {
    let msgs = vec![feedback_assistant_msg(), feedback_tool_msg()];
    let wire = messages_to_anthropic_values(&msgs);
    // assistant → content 内 tool_use 块（arguments 解析为 input 对象）
    assert_eq!(wire[0]["role"], "assistant");
    let tu = &wire[0]["content"][0];
    assert_eq!(tu["type"], "tool_use");
    assert_eq!(tu["id"], "call_1");
    assert_eq!(tu["name"], "bash");
    assert_eq!(
        tu["input"]["command"], "ls",
        "arguments JSON 应解析为 input 对象"
    );
    // tool 结果 → user 消息内 tool_result 块（按 tool_use_id 关联）
    assert_eq!(wire[1]["role"], "user");
    let tr = &wire[1]["content"][0];
    assert_eq!(tr["type"], "tool_result");
    assert_eq!(tr["tool_use_id"], "call_1");
    assert_eq!(tr["content"], "file_a.rs\nfile_b.rs");
}

#[test]
fn test_messages_normal_text_not_sniffed_as_tool_wire() {
    // 嗅探防误伤：普通 assistant 文本（即使碰巧是 JSON 对象）不满足
    // tool_calls/tool_call_id 形状约束 → 走原样透传路径
    let msgs = vec![
        ChatMessage {
            role: "user".into(),
            content: "帮我看看天气".into(),
        },
        ChatMessage {
            role: "assistant".into(),
            content: "好的，稍等".into(),
        },
        ChatMessage {
            role: "assistant".into(),
            content: "{\"foo\": 1}".into(),
        },
    ];
    for wire in messages_to_openai_values(&msgs) {
        assert!(
            wire.get("tool_calls").is_none(),
            "普通消息不得映射为 tool_calls"
        );
        assert!(wire.get("tool_call_id").is_none());
    }
    for wire in messages_to_anthropic_values(&msgs) {
        assert!(wire["content"].is_string(), "普通消息 content 保持字符串");
    }
    // 透传形状不变
    let openai = messages_to_openai_values(&msgs);
    assert_eq!(openai[0]["content"], "帮我看看天气");
}

// — 图片标记展开 + 请求预算（2026-08-22，image_store 持久层） —

/// 测试环境装配：串行锁 + 独立存储根
fn image_test_setup() -> (
    tempfile::TempDir,
    crate::ai_chat::tools::image_store::TestLockGuard,
) {
    let lock = crate::ai_chat::tools::image_store::test_lock();
    let tmp = tempfile::tempdir().unwrap();
    crate::ai_chat::tools::image_store::init_root(tmp.path());
    crate::ai_chat::tools::image_store::mem_clear();
    (tmp, lock)
}

#[test]
fn test_expand_message_images_openai_and_anthropic_wire() {
    let (_tmp, _lock) = image_test_setup();
    let png = crate::ai_chat::tools::image_store::test_png_bytes(2, 2, [9, 9, 9]);
    let r = crate::ai_chat::tools::image_store::admit(&png).expect("admit");
    let msgs = vec![ChatMessage {
        role: "user".into(),
        content: format!("看这张 [image:{}]", r.id),
    }];
    // OpenAI：text 块 + image_url 块（data URL）
    let wire = messages_to_openai_values(&msgs);
    assert_eq!(wire[0]["content"][0]["type"], "text");
    assert_eq!(wire[0]["content"][0]["text"], "看这张 （图片见下方）");
    assert_eq!(wire[0]["content"][1]["type"], "image_url");
    let url = wire[0]["content"][1]["image_url"]["url"].as_str().unwrap();
    assert!(
        url.starts_with("data:image/png;base64,"),
        "data URL 前缀: {url}"
    );
    // Anthropic：text 块 + image source 块
    let wire = messages_to_anthropic_values(&msgs);
    assert_eq!(wire[0]["content"][0]["type"], "text");
    assert_eq!(wire[0]["content"][1]["type"], "image");
    assert_eq!(wire[0]["content"][1]["source"]["media_type"], "image/png");
    assert_eq!(wire[0]["content"][1]["source"]["type"], "base64");
    // 失效引用 → 占位文本（content 退化为单 text 块数组）
    let bad = format!("[image:sha256:{}]", "c".repeat(64));
    let msgs2 = vec![ChatMessage {
        role: "user".into(),
        content: format!("旧图 {bad}"),
    }];
    let wire2 = messages_to_openai_values(&msgs2);
    assert_eq!(wire2[0]["content"][0]["text"], "旧图 [图片已失效]");
}

#[test]
fn test_image_budget_offloads_oldest_first() {
    let (_tmp, _lock) = image_test_setup();
    let mut ids = Vec::new();
    for i in 0..3u8 {
        let png = crate::ai_chat::tools::image_store::test_png_bytes(2, 2, [i, i, i]);
        ids.push(
            crate::ai_chat::tools::image_store::admit(&png)
                .expect("admit")
                .id,
        );
    }
    let sizes: Vec<u64> = ids
        .iter()
        .map(|id| crate::ai_chat::tools::image_store::lookup_bytes(id).unwrap())
        .collect();
    // 预算只够最新 2 张 + 半张 → 最旧的省略（首个放不下之后全部省略的语义下
    // 实际会省略第 1 张；交错半张不足以放进第 3 新的）
    let budget = sizes[1] + sizes[2] + sizes[0] / 2;
    let msgs: Vec<ChatMessage> = ids
        .iter()
        .map(|id| ChatMessage {
            role: "user".into(),
            content: format!("[image:{id}]"),
        })
        .collect();
    let offload = plan_image_offload_with(&msgs, budget);
    assert!(offload.contains(&ids[0]), "最旧应被省略");
    assert!(!offload.contains(&ids[1]), "较新保留");
    assert!(!offload.contains(&ids[2]), "最新保留");
    // 展开断言：被省略的消息出占位文本，其余出 image 块
    let v = expand_message_images(
        &msgs[0],
        &offload,
        |mt, _| serde_json::json!({ "type": "image", "mt": mt }),
    )
    .expect("仍需多模态形状");
    assert_eq!(v["content"][0]["text"], "（早期图片已省略）");
    let v2 = expand_message_images(
        &msgs[2],
        &offload,
        |mt, _| serde_json::json!({ "type": "image", "mt": mt }),
    )
    .expect("仍需多模态形状");
    assert_eq!(v2["content"][1]["type"], "image");
    // 默认预算（10MiB）下三张小图全保留
    let default_offload = plan_image_offload(&msgs);
    assert!(default_offload.is_empty(), "小图不应触发裁剪");
}

#[test]
fn test_step_text_with_emotion() {
    let json = serde_json::json!({
        "choices": [{ "delta": { "content": "[emotion:happy] Hello" } }]
    });
    let mut state = StreamState::new();
    let events = state.step(&json);
    assert_eq!(events.len(), 3);
    assert!(matches!(events[0], YeliStreamEvent::TextStart));
    assert!(
        matches!(events[1], YeliStreamEvent::Emotion { ref emotion, .. } if emotion == "happy")
    );
    assert!(matches!(events[2], YeliStreamEvent::TextDelta { ref content } if content == "Hello"));
}
