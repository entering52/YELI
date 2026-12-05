//! stream 单元测试 · emotion_and_header（自原 `stream.rs` 内联 `mod tests` 迁出，测试体逐字未改）。

use super::*;

// — StreamState.finish() —

// — R3.5.4: 跨 chunk 标签缓冲 —

#[test]
fn test_cross_chunk_emotion_tag_no_leak_openai() {
    let mut state = StreamState::new();
    // chunk1: 半个标签 — 不得产生任何 TextDelta
    let e1 = state.step(&serde_json::json!({
        "choices": [{ "delta": { "content": "[emot" } }]
    }));
    assert!(
        e1.iter()
            .all(|e| !matches!(e, YeliStreamEvent::TextDelta { .. })),
        "半个标签不得泄漏"
    );
    // chunk2: 剩余一半闭合标签 + 正文
    let e2 = state.step(&serde_json::json!({
        "choices": [{ "delta": { "content": "ion:happy] 你好" } }]
    }));
    assert!(e2.iter().any(|e| matches!(
        e,
        YeliStreamEvent::Emotion { emotion, .. } if emotion == "happy"
    )));
    let text: String = e2
        .iter()
        .filter_map(|e| match e {
            YeliStreamEvent::TextDelta { content } => Some(content.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(text, "你好", "标签剥离后正文应干净");
    assert!(state.tag_buf.is_empty());
}

#[test]
fn test_cross_chunk_emotion_tag_no_leak_anthropic() {
    let mut state = StreamState::with_strategy(StepStrategy::Anthropic);
    let e1 = state.step(&serde_json::json!({
        "type": "content_block_delta",
        "index": 0,
        "delta": { "type": "text_delta", "text": "前半[emo" }
    }));
    let t1: String = e1
        .iter()
        .filter_map(|e| match e {
            YeliStreamEvent::TextDelta { content } => Some(content.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(t1, "前半", "正文前半正常输出，半个标签不泄漏");
    let e2 = state.step(&serde_json::json!({
        "type": "content_block_delta",
        "index": 0,
        "delta": { "type": "text_delta", "text": "tion:sad:0.5] 后半" }
    }));
    assert!(e2.iter().any(|e| matches!(
        e,
        YeliStreamEvent::Emotion { emotion, .. } if emotion == "sad"
    )));
    let text: String = e2
        .iter()
        .filter_map(|e| match e {
            YeliStreamEvent::TextDelta { content } => Some(content.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(text, "后半", "Anthropic 分支同样剥离完整标签");
    assert!(state.tag_buf.is_empty());
}

#[test]
fn test_cross_chunk_emotion_tag_intensity_and_multi_chunk() {
    let mut state = StreamState::new();
    // 三段切断: [emotion: → happy → :0.9]
    let _ = state.step(&serde_json::json!({
        "choices": [{ "delta": { "content": "看[emotion:" } }]
    }));
    let _ = state.step(&serde_json::json!({
        "choices": [{ "delta": { "content": "happy" } }]
    }));
    let e3 = state.step(&serde_json::json!({
        "choices": [{ "delta": { "content": ":0.9] 天" } }]
    }));
    assert!(e3.iter().any(|e| matches!(
        e,
        YeliStreamEvent::Emotion { emotion, intensity, .. }
            if emotion == "happy" && (*intensity - 0.9).abs() < 1e-6
    )));
    let text: String = e3
        .iter()
        .filter_map(|e| match e {
            YeliStreamEvent::TextDelta { content } => Some(content.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(text, "天");
    assert!(state.tag_buf.is_empty());
}

// — 回复开头 / 标签尾随空行清理 —

#[test]
fn test_strip_think_blocks_residue() {
    // 残渣（模型把 think 闭合标签 dump 进 content）
    assert_eq!(
        strip_think_blocks("好的！\n</think>\n继续"),
        "好的！\n\n继续"
    );
    // 完整 think 块（模型把思考内容整体输出到 content）
    assert_eq!(
        strip_think_blocks("开头\n<think>内部思考 1+1=2</think>\n结尾"),
        "开头\n\n结尾"
    );
    // 孤立标签（无配对）也剥除（标签是模型格式噪音）
    assert_eq!(
        strip_think_blocks("完全正常的文本 <think> 不是标签"),
        "完全正常的文本  不是标签"
    );
    assert_eq!(strip_think_blocks(""), "");
}

#[test]
fn test_process_text_chunk_strips_think_residue() {
    let mut state = StreamState::new();
    let e1 = state.step(&serde_json::json!({
        "choices": [{ "delta": { "content": "好的！\n</think>\n继续" } }]
    }));
    let t1: String = e1
        .iter()
        .filter_map(|e| match e {
            YeliStreamEvent::TextDelta { content } => Some(content.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(t1, "好的！\n\n继续", "think 残渣不得进入 TextDelta");
}

#[test]
fn test_first_text_leading_newlines_stripped_only_once() {
    let mut state = StreamState::new();
    // 回复开头模型习惯性前导空行 → 剥离（流式与完整输出共同修复）
    let e1 = state.step(&serde_json::json!({
        "choices": [{ "delta": { "content": "\n\n你好" } }]
    }));
    let t1: String = e1
        .iter()
        .filter_map(|e| match e {
            YeliStreamEvent::TextDelta { content } => Some(content.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(t1, "你好", "回复开头空行应剥离");
    // 中段空行保留（段落分隔语义，不能像开头一样清掉）
    let e2 = state.step(&serde_json::json!({
        "choices": [{ "delta": { "content": "\n\n接下来是第二段" } }]
    }));
    let t2: String = e2
        .iter()
        .filter_map(|e| match e {
            YeliStreamEvent::TextDelta { content } => Some(content.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(t2, "\n\n接下来是第二段", "中段空行必须保留");
}

#[test]
fn test_tag_only_chunk_newline_residue_stripped() {
    // [emotion:happy] 单独成 chunk（无正文）：紧随其后的 \n\n 是标签尾随空白
    // （R3.5.4 跨 chunk 场景，strip_emotion_tags 无法在同 chunk 内 trim）→ 剥离
    let mut state = StreamState::new();
    let _ = state.step(&serde_json::json!({
        "choices": [{ "delta": { "content": "[emotion:happy]" } }]
    }));
    let e2 = state.step(&serde_json::json!({
        "choices": [{ "delta": { "content": "\n\n好的主人" } }]
    }));
    let t2: String = e2
        .iter()
        .filter_map(|e| match e {
            YeliStreamEvent::TextDelta { content } => Some(content.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(t2, "好的主人", "纯标签 chunk 后的空行是标签尾随空白");
    // 标签后紧跟正文（无空行）：不误删任何字符
    let e3 = state.step(&serde_json::json!({
        "choices": [{ "delta": { "content": "[motion:wave]挥手" } }]
    }));
    let t3: String = e3
        .iter()
        .filter_map(|e| match e {
            YeliStreamEvent::TextDelta { content } => Some(content.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(t3, "挥手");
}

#[test]
fn test_tag_newline_whitespace_only_chunks_then_text() {
    // 标签 → 纯空行 chunk → 正文：空行 chunk 被清空，正文干净
    let mut state = StreamState::new();
    let _ = state.step(&serde_json::json!({
        "choices": [{ "delta": { "content": "[emotion:happy]" } }]
    }));
    let _ = state.step(&serde_json::json!({
        "choices": [{ "delta": { "content": "\n\n" } }]
    }));
    let e3 = state.step(&serde_json::json!({
        "choices": [{ "delta": { "content": "正文" } }]
    }));
    let t3: String = e3
        .iter()
        .filter_map(|e| match e {
            YeliStreamEvent::TextDelta { content } => Some(content.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(t3, "正文");
}

#[test]
fn test_anthropic_first_text_leading_newlines_stripped() {
    let mut state = StreamState::with_strategy(StepStrategy::Anthropic);
    let e1 = state.step(&serde_json::json!({
        "type": "content_block_delta",
        "index": 0,
        "delta": { "type": "text_delta", "text": "\n\n好的" }
    }));
    let t1: String = e1
        .iter()
        .filter_map(|e| match e {
            YeliStreamEvent::TextDelta { content } => Some(content.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(t1, "好的", "Anthropic 分支同样清理回复开头空行");
}

#[test]
fn test_unclosed_bracket_kept_on_finish() {
    // 非标签的未闭合 "["（如普通文本），finish 时按原样输出，不误删
    let mut state = StreamState::new();
    let _ = state.step(&serde_json::json!({
        "choices": [{ "delta": { "content": "参考 arr[" } }]
    }));
    assert_eq!(state.tag_buf, "[", "普通未闭合 [ 前缀进入缓冲");
    let events = state.finish();
    let text: String = events
        .iter()
        .filter_map(|e| match e {
            YeliStreamEvent::TextDelta { content } => Some(content.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(text, "[", "非标签未闭合 [ 在流结束时原样输出");
    assert!(state.tag_buf.is_empty());
}

#[test]
fn test_finish_closes_open_blocks() {
    let mut state = StreamState::new();
    state.in_text = true;
    state.in_reasoning = true;
    let events = state.finish();
    assert!(events.iter().any(|e| matches!(e, YeliStreamEvent::TextEnd)));
    assert!(events
        .iter()
        .any(|e| matches!(e, YeliStreamEvent::ReasoningEnd)));
    assert!(!state.in_text);
    assert!(!state.in_reasoning);
}

// — ToolAccumulator —

#[test]
fn test_tool_accumulator_append_or_start_and_finish_all() {
    let mut acc = ToolAccumulator::new();
    let e1 = acc.append_or_start(0, "call_1", Some("get_weather"), Some("{\"loc"));
    assert_eq!(e1.len(), 2);
    assert!(matches!(e1[0], YeliStreamEvent::ToolInputStart { .. }));
    assert!(matches!(e1[1], YeliStreamEvent::ToolInputDelta { .. }));
    let e2 = acc.append_or_start(0, "call_1", None, Some("ation\": \"NYC\"}"));
    assert_eq!(e2.len(), 1);
    assert!(matches!(e2[0], YeliStreamEvent::ToolInputDelta { .. }));
    let done = acc.finish_all();
    assert_eq!(done.len(), 1);
    assert!(
        matches!(&done[0], YeliStreamEvent::ToolCall { args, .. } if args == "{\"location\": \"NYC\"}")
    );
    assert!(acc.tools.is_empty());
}

/// 多工具并发时 `finish_all` 必须按 stream index 升序发出（评审 §7.25）。
///
/// 上一条测试只有**一个**工具调用 —— 与 §7.24 那个「bucket 里只有一项」是同一个盲区：
/// 单元素时 HashMap 顺序恒等于正确顺序，所以老套件对这个缺陷完全失明。
/// 这里用 8 个 index ⇒ 不排序却恰好撞上正确次序的概率是 1/8!，突变近乎确定性变红。
#[test]
fn test_finish_all_emits_tool_calls_in_index_order() {
    // 到达顺序刻意打乱：真实流里 parallel tool call 的分片是交错的，index 与到达次序无关。
    let arrival: [u32; 8] = [5, 0, 7, 2, 4, 1, 6, 3];
    let mut acc = ToolAccumulator::new();
    for idx in arrival {
        acc.append_or_start(
            idx,
            &format!("call_{idx}"),
            Some(&format!("tool_{idx}")),
            Some("{}"),
        );
    }
    let out = acc.finish_all();
    assert_eq!(out.len(), 8, "8 个累积器应发 8 个 ToolCall");
    let emitted: Vec<String> = out
        .iter()
        .map(|e| match e {
            YeliStreamEvent::ToolCall {
                tool_call_id, name, ..
            } => {
                // 顺序错了还不够糟：名字与 id 错位会把结果配到别的调用上 —— 一起钉住
                assert_eq!(
                    tool_call_id,
                    &format!("call_{}", name.trim_start_matches("tool_")),
                    "ToolCall 的 id 与 name 配对错位"
                );
                name.clone()
            }
            _ => String::from("<非 ToolCall>"),
        })
        .collect();
    let want: Vec<String> = (0..8).map(|i| format!("tool_{i}")).collect();
    assert_eq!(
        emitted, want,
        "finish_all 必须按 index 升序发出（该顺序即下游执行顺序）"
    );
    assert!(acc.tools.is_empty());
}

// — extract_emotion / strip_emotion_tags —

#[test]
fn test_extract_emotion_various_tags() {
    // 新格式 [emotion:name]
    assert_eq!(
        extract_emotion("[emotion:happy] Hello"),
        Some(("happy".into(), 1.0))
    );
    assert_eq!(
        extract_emotion("[emotion:sad] oh no"),
        Some(("sad".into(), 1.0))
    );
    assert_eq!(
        extract_emotion("[emotion:thinking] hmm"),
        Some(("thinking".into(), 1.0))
    );
    // 新格式 [emotion:name:intensity]
    assert_eq!(
        extract_emotion("[emotion:happy:0.9] Hi"),
        Some(("happy".into(), 0.9))
    );
    assert_eq!(
        extract_emotion("[emotion:sad:0.5] oh"),
        Some(("sad".into(), 0.5))
    );
    // 旧格式兼容 [name]
    assert_eq!(
        extract_emotion("[happy] Hello"),
        Some(("happy".into(), 1.0))
    );
    // 不提取动作标签
    assert_eq!(extract_emotion("[motion:wave] Hi"), None);
    assert_eq!(extract_emotion("plain text"), None);
    assert_eq!(extract_emotion(""), None);
}

#[test]
fn test_strip_emotion_tags_removes_brackets() {
    // 新格式
    assert_eq!(strip_emotion_tags("[emotion:happy] Hello"), "Hello");
    assert_eq!(strip_emotion_tags("[emotion:happy:0.9] Hello"), "Hello");
    // 旧格式
    assert_eq!(strip_emotion_tags("[happy] Hello"), "Hello");
    // 动作标签也剥离
    assert_eq!(strip_emotion_tags("[motion:wave] hello"), "hello");
    assert_eq!(strip_emotion_tags("Hello"), "Hello");
    // Y8: 未知 [bracket]（可能是代码/链接）不再剥离
    assert_eq!(strip_emotion_tags("[a][b] text"), "[a][b] text");
    assert_eq!(strip_emotion_tags("arr[i] + list[0]"), "arr[i] + list[0]");
    assert_eq!(
        strip_emotion_tags("[link](https://example.com)"),
        "[link](https://example.com)"
    );
    assert_eq!(strip_emotion_tags(""), "");
    // 真实场景混合
    assert_eq!(
        strip_emotion_tags("[emotion:happy]今天天气真好呀！[motion:wave]我们出去玩吧！"),
        "今天天气真好呀！我们出去玩吧！"
    );
}

// ────────── 情绪输出协议：正文前置结构头（2026-09-20）──────────
// 设计文档 docs/情绪信号协议改造设计.md 第 2 节 / 验收 A4–A10。

/// OpenAI 文本 delta 帧
fn hdr_openai(text: &str) -> serde_json::Value {
    serde_json::json!({ "choices": [{ "delta": { "content": text } }] })
}

/// 拼出所有 TextDelta 的可见正文
fn hdr_text(events: &[YeliStreamEvent]) -> String {
    events
        .iter()
        .filter_map(|e| match e {
            YeliStreamEvent::TextDelta { content } => Some(content.clone()),
            _ => None,
        })
        .collect()
}

/// 取第一个 Emotion 事件
fn hdr_emotion(events: &[YeliStreamEvent]) -> Option<(String, f32)> {
    events.iter().find_map(|e| match e {
        YeliStreamEvent::Emotion { emotion, intensity } => Some((emotion.clone(), *intensity)),
        _ => None,
    })
}

/// A4：合法头 + 正文；Emotion 必须先于首个 TextDelta，且头字节不进正文
#[test]
fn test_leading_header_basic() {
    let mut state = StreamState::new();
    let events = state.step(&hdr_openai("{\"e\":\"happy\",\"i\":0.8}\n今天天气真好呀！"));
    assert_eq!(hdr_emotion(&events), Some(("happy".to_string(), 0.8)));
    assert_eq!(hdr_text(&events), "今天天气真好呀！");
    // 顺序：Emotion 在 TextDelta 之前
    let idx_emotion = events
        .iter()
        .position(|e| matches!(e, YeliStreamEvent::Emotion { .. }))
        .expect("必须有 Emotion");
    let idx_text = events
        .iter()
        .position(|e| matches!(e, YeliStreamEvent::TextDelta { .. }))
        .expect("必须有 TextDelta");
    assert!(idx_emotion < idx_text, "Emotion 必须先于首个 TextDelta");
    assert!(!hdr_text(&events).contains('{'), "头字节不得进入正文");
}

/// 前导空行允许（头仍是"第一个非空内容"）
#[test]
fn test_leading_header_after_blank_lines() {
    let mut state = StreamState::new();
    let events = state.step(&hdr_openai("\n\n{\"e\":\"sad\"}\n今天有点难过"));
    assert_eq!(hdr_emotion(&events), Some(("sad".to_string(), 1.0)));
    assert_eq!(hdr_text(&events), "今天有点难过");
}

/// A5：头被 SSE 切在任意位置都不泄漏、不丢情绪（4 个切点）
#[test]
fn test_leading_header_split_at_brace() {
    let mut state = StreamState::new();
    let e1 = state.step(&hdr_openai("{"));
    assert_eq!(hdr_text(&e1), "", "半截头不得泄漏");
    assert!(hdr_emotion(&e1).is_none());
    let e2 = state.step(&hdr_openai("\"e\":\"shy\",\"i\":0.5}脸红"));
    assert_eq!(hdr_emotion(&e2), Some(("shy".to_string(), 0.5)));
    assert_eq!(hdr_text(&e2), "脸红");
}

#[test]
fn test_leading_header_split_at_quote() {
    let mut state = StreamState::new();
    let e1 = state.step(&hdr_openai("{\"e\":\"ha"));
    assert_eq!(hdr_text(&e1), "");
    let e2 = state.step(&hdr_openai("ppy\"}\n好开心"));
    assert_eq!(hdr_emotion(&e2), Some(("happy".to_string(), 1.0)));
    assert_eq!(hdr_text(&e2), "好开心");
}

#[test]
fn test_leading_header_split_at_value() {
    let mut state = StreamState::new();
    let e1 = state.step(&hdr_openai("{\"e\":\"angry\",\"i\":0."));
    assert_eq!(hdr_text(&e1), "");
    let e2 = state.step(&hdr_openai("9}\n生气了"));
    assert_eq!(hdr_emotion(&e2), Some(("angry".to_string(), 0.9)));
    assert_eq!(hdr_text(&e2), "生气了");
}

#[test]
fn test_leading_header_split_at_close() {
    let mut state = StreamState::new();
    let e1 = state.step(&hdr_openai("{\"e\":\"surprised\",\"i\":1}"));
    // 头完整但还没有换行 → 已可判定
    assert_eq!(hdr_emotion(&e1), Some(("surprised".to_string(), 1.0)));
    let e2 = state.step(&hdr_openai("\n哇！"));
    assert_eq!(hdr_text(&e2), "哇！");
}

/// A6：非法头零丢字——全部按正文输出（含被当成头的那部分）
#[test]
fn test_leading_header_invalid_json_keeps_all_bytes() {
    let mut state = StreamState::new();
    let input = "{\"foo\":1}你好";
    let events = state.step(&hdr_openai(input));
    assert!(hdr_emotion(&events).is_none(), "非法头不得产出情绪");
    assert_eq!(hdr_text(&events), input, "一个字节都不能丢");
}

/// A6：对象一直不闭合且超预算 → 放弃解析，原样输出
#[test]
fn test_leading_header_over_budget_gives_up() {
    let mut state = StreamState::new();
    let long = format!(
        "{{\"e\":\"happy\",\"pad\":\"{}\"",
        "x".repeat(EMOTION_HEADER_MAX_BYTES + 10)
    );
    let events = state.step(&hdr_openai(&long));
    assert!(hdr_emotion(&events).is_none());
    assert_eq!(hdr_text(&events), long, "超预算后必须原样放行");
}

/// A13：未知情绪沿用 R3.5.2 降级 neutral
#[test]
fn test_leading_header_unknown_emotion_degrades_neutral() {
    let mut state = StreamState::new();
    let events = state.step(&hdr_openai("{\"e\":\"furious\"}\n哼"));
    assert_eq!(hdr_emotion(&events), Some(("neutral".to_string(), 1.0)));
    assert_eq!(hdr_text(&events), "哼");
}

/// 强度越界 → 回落到 1.0（不因脏值丢情绪）
#[test]
fn test_leading_header_bad_intensity_falls_back_to_one() {
    let mut state = StreamState::new();
    let events = state.step(&hdr_openai("{\"e\":\"happy\",\"i\":9}\n嘿"));
    assert_eq!(hdr_emotion(&events), Some(("happy".to_string(), 1.0)));
}

/// A7：流末补齐——头完整但流在此结束（无尾换行/无正文）
#[test]
fn test_leading_header_flushed_on_finish() {
    let mut state = StreamState::new();
    let e1 = state.step(&hdr_openai("{\"e\":\"sleepy\"}"));
    assert_eq!(hdr_emotion(&e1), Some(("sleepy".to_string(), 1.0)));
    let fin = state.finish();
    assert!(hdr_text(&fin).is_empty(), "头已消费，finish 不该吐字节");
}

/// A7：未闭合对象在 finish 时按原文输出（绝不吞字）
#[test]
fn test_leading_header_unclosed_object_kept_on_finish() {
    let mut state = StreamState::new();
    let e1 = state.step(&hdr_openai("{\"e\":"));
    assert_eq!(hdr_text(&e1), "");
    let fin = state.finish();
    assert!(hdr_emotion(&fin).is_none());
    assert_eq!(hdr_text(&fin), "{\"e\":", "未闭合缓冲必须在 finish 落地");
}

/// Q7：头优先——同回合后续旧标签不再产出情绪（只发一次）
#[test]
fn test_leading_header_suppresses_later_legacy_tag() {
    let mut state = StreamState::new();
    let e1 = state.step(&hdr_openai("{\"e\":\"happy\"}\n好耶"));
    assert_eq!(hdr_emotion(&e1), Some(("happy".to_string(), 1.0)));
    let e2 = state.step(&hdr_openai("[emotion:sad]其实有点难过"));
    assert!(hdr_emotion(&e2).is_none(), "头已生效，旧标签不得再产出情绪");
    assert_eq!(hdr_text(&e2), "其实有点难过", "旧标签仍须剥离");
}

/// Q8：头必须是第一个非空内容——普通正文开头的花括号不当作头
#[test]
fn test_leading_header_not_recognized_midstream() {
    let mut state = StreamState::new();
    let _ = state.step(&hdr_openai("你好"));
    let e2 = state.step(&hdr_openai("{\"e\":\"happy\"}"));
    assert!(hdr_emotion(&e2).is_none(), "中段花括号不是头");
    assert_eq!(hdr_text(&e2), "{\"e\":\"happy\"}");
}

/// Q8：think 残渣出现在头之前 → 判定无头
#[test]
fn test_leading_header_after_think_residue_is_not_header() {
    let mut state = StreamState::new();
    let events = state.step(&hdr_openai("嗯…{\"e\":\"happy\"}\n好"));
    assert!(hdr_emotion(&events).is_none(), "头必须是第一个非空内容");
    assert!(hdr_text(&events).contains("{\"e\":\"happy\"}"));
}

/// R6：Anthropic `content_block_start` 的首帧文本也要经同一入口解析
#[test]
fn test_leading_header_in_anthropic_content_block_start() {
    let mut state = StreamState::with_strategy(StepStrategy::Anthropic);
    let events = state.step(&serde_json::json!({
        "type": "content_block_start",
        "index": 0,
        "content_block": { "type": "text", "text": "{\"e\":\"happy\"}\n你好呀" }
    }));
    assert_eq!(hdr_emotion(&events), Some(("happy".to_string(), 1.0)));
    assert_eq!(hdr_text(&events), "你好呀");
}

/// 回归护栏：关态等价——旧标签路径逐字节不变（头阶段对非 `{` 开头完全透明）
#[test]
fn test_leading_header_transparent_for_legacy_tag() {
    let mut state = StreamState::new();
    let events = state.step(&hdr_openai("[emotion:happy]今天天气真好呀！"));
    assert_eq!(hdr_emotion(&events), Some(("happy".to_string(), 1.0)));
    assert_eq!(hdr_text(&events), "今天天气真好呀！");
}
