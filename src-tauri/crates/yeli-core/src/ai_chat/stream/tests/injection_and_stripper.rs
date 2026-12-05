//! stream 单元测试 · injection_and_stripper（自原 `stream.rs` 内联 `mod tests` 迁出，测试体逐字未改）。

use super::*;

/// 测试用 Memory 构造（`Memory` 无 `Default`，27 个字段需逐个给值；
/// 形态照 `anima/retrieval.rs:605` 的既有样板）
fn test_memory(
    content: &str,
    fact_kind: &str,
    confidence: f32,
    tags: Vec<String>,
) -> crate::anima::model::Memory {
    crate::anima::model::Memory {
        id: format!("m-{content}"),
        content: content.into(),
        memory_type: crate::anima::model::MemoryType::Episodic,
        embedding: vec![0.1f32; 8],
        embedding_dim: 8,
        embedding_model: "hash".into(),
        valence: 0.0,
        arousal: 0.3,
        stability: 5.0,
        importance: 0.7,
        access_count: 0,
        created_at: 0,
        last_accessed: 0,
        source: "care".into(),
        tags,
        is_archived: false,
        base_stability: Some(5.0),
        fatigue_at_write: 0.0,
        fact_kind: fact_kind.into(),
        confidence,
        provenance: "[]".into(),
        supersedes_id: None,
        revision: 1,
        is_revoked: false,
        subject: "owner".into(),
        relation_id: None,
        expires_at: None,
    }
}

fn test_recalled(
    content: &str,
    fact_kind: &str,
    confidence: f32,
    tags: Vec<String>,
) -> crate::anima::model::RecalledMemory {
    crate::anima::model::RecalledMemory {
        memory: test_memory(content, fact_kind, confidence, tags),
        retention: 1.0,
        relevance: 0.9,
        final_score: 0.9,
        feeling: "平静".into(),
    }
}

/// ★ PR-10 验收项 `test_trace_memory_not_injected` 的**接线层**落点。
///
/// 判据本身早有测试（`immune.rs::test_trace_tag_is_never_injectable` 等三处），
/// 但那证明的是"谓词正确"，不是"注入路径真的过了这道闸"——此前 filter 内联在
/// `run_chat_stream` 里，规格点名的这条验收无法落到任何可测单元上。
#[test]
fn test_trace_memory_not_injected() {
    let cfg = crate::anima::immune::ConfidenceConfig::default();
    let trace_tags = vec!["care".to_string(), "trace".to_string()];
    let items = vec![
        // ① 痕量档：即便高置信、是"亲历"，也不得注入
        test_recalled("她刚才在写代码", "experienced", 0.9, trace_tags.clone()),
        // ② 低置信推断：会被下一轮当成"她记得的事实"，必须拦
        test_recalled("她可能心情不好", "inferred", 0.2, vec![]),
        // ③ 边界：confidence 恰等于阈值 ⇒ 可注入（含等于，别把闸门调过头）
        test_recalled("她说明天要早起", "inferred", cfg.inferred_min_conf, vec![]),
        // ④ 正常亲历记忆
        test_recalled("她喜欢美式咖啡", "experienced", 0.9, vec![]),
    ];

    let kept = filter_injectable_memories(items, &cfg);
    let kept_content: Vec<&str> = kept.iter().map(|r| r.memory.content.as_str()).collect();
    assert_eq!(
        kept_content,
        vec!["她说明天要早起", "她喜欢美式咖啡"],
        "痕量与低置信推断必须被筛掉，其余按原顺序保留"
    );
    assert!(
        !kept_content.contains(&"她刚才在写代码"),
        "带 trace tag 的操作日志进了 prompt = 长期记忆变成操作日志"
    );
}

/// 空输入与"全被筛掉"都要得到空集，而不是 panic / 保留原样。
/// （下游 `if !recalled.is_empty()` 据此跳过整个记忆块 —— 若这里漏进一条，
///  模型会收到一个空的「## 相关长期记忆」标题。）
#[test]
fn filter_injectable_handles_empty_and_all_rejected() {
    let cfg = crate::anima::immune::ConfidenceConfig::default();
    assert!(filter_injectable_memories(Vec::new(), &cfg).is_empty());
    let all_trace = vec![test_recalled(
        "痕量",
        "experienced",
        0.9,
        vec!["trace".to_string()],
    )];
    assert!(
        filter_injectable_memories(all_trace, &cfg).is_empty(),
        "全被筛掉时不能残留任何一条"
    );
}

// — Y13：连续工具失败汇报模板 —

#[test]
fn test_build_tool_error_report_contains_count_and_last_error() {
    let errors = vec![
        "读取失败".to_string(),
        "命令执行失败".to_string(),
        "权限不足".to_string(),
    ];
    let report = build_tool_error_report(&errors);
    assert!(report.contains("3 次"), "report={report}");
    assert!(report.contains("权限不足"), "最近一次错误应包含: {report}");
    assert!(report.contains("建议"), "应给出后续建议: {report}");
}

#[test]
fn test_build_tool_error_report_truncates_long_error() {
    let long = "x".repeat(1000);
    let report = build_tool_error_report(&[long]);
    assert!(!report.contains(&"x".repeat(600)), "超长错误应截断");
    assert!(report.contains('…'), "应有截断标记");
}

// — Utf8ChunkDecoder：跨 chunk 多字节字符边界 —

#[test]
fn test_utf8_chunk_decoder_split_boundary() {
    // "你好世界" = 12 字节；"你" 3 字节 (E4 BD A0)，故意把 "好" 的首字节切到下一 chunk
    let text = "你好世界";
    let bytes = text.as_bytes();
    assert_eq!(bytes.len(), 12);
    let mut dec = Utf8ChunkDecoder::new();
    assert_eq!(dec.push(&bytes[..4]), "你");
    assert_eq!(dec.push(&bytes[4..]), "好世界");
}

#[test]
fn test_utf8_chunk_decoder_single_byte_chunks() {
    // 极端：逐字节喂入，输出应与原文一致且无 U+FFFD
    let text = "夜璃ちゃん";
    let bytes = text.as_bytes();
    let mut dec = Utf8ChunkDecoder::new();
    let mut out = String::new();
    for b in bytes {
        out.push_str(&dec.push(&[*b]));
    }
    assert_eq!(out, text, "逐字节解码不得出现 �");
    assert!(!out.contains('\u{FFFD}'));
}

// — ToolJsonStripper：模型把 tool_calls/工具定义 JSON dump 成正文的剥离 —
// 用例镜像前端 useChatStream.test.ts 的 createToolJsonStripper 套件（两侧同构）。

/// 与前端测试同源的 tool_calls dump 样本
const TEST_TOOL_JSON: &str = r#"{"tool_calls":[{"function":{"arguments":"{\"command\": \"python3 fib.py\"}","name":"bash"},"id":"call_123","type":"function"}]}"#;

#[test]
fn test_stripper_plain_text_passthrough() {
    let mut s = ToolJsonStripper::new();
    assert_eq!(s.strip("你好，夜璃来写脚本"), "你好，夜璃来写脚本");
    assert_eq!(s.strip("然后运行它~"), "然后运行它~");
}

#[test]
fn test_stripper_tool_json_in_single_chunk() {
    let mut s = ToolJsonStripper::new();
    let input = format!("好的{TEST_TOOL_JSON}完成");
    assert_eq!(s.strip(&input), "好的完成");
}

#[test]
fn test_stripper_pure_tool_json_yields_empty() {
    let mut s = ToolJsonStripper::new();
    assert_eq!(s.strip(TEST_TOOL_JSON), "");
}

#[test]
fn test_stripper_tool_json_across_deltas() {
    let mut s = ToolJsonStripper::new();
    // 模拟 SSE 分片：JSON 被切碎到不同 delta（与前端跨片段用例同源）
    let fragments = [
            "{\"to".to_string(),
            "ol_cal".to_string(),
            "ls\":[{\"func".to_string(),
            "tion\":{\"arguments\":\"{\\\"command\\\": \\\"python3 fib.py\\\"}\",\"name\":\"bash\"},\"id\":\"call_123\",\"type\":\"function\"}]}".to_string(),
        ];
    let out: String = fragments.iter().map(|f| s.strip(f)).collect();
    assert_eq!(out, "", "跨片段 tool_calls 应全部剥离: {out}");
}

#[test]
fn test_stripper_text_around_json_preserved_across_deltas() {
    let mut s = ToolJsonStripper::new();
    let parts = [
            "前面文本".to_string(),
            "{\"tool_c".to_string(),
            "alls\":[{\"function\":{\"arguments\":\"{}\",\"name\":\"bash\"},\"id\":\"c1\",\"type\":\"function\"}]}".to_string(),
            "后面文本".to_string(),
        ];
    let out: String = parts.iter().map(|p| s.strip(p)).collect();
    assert_eq!(out, "前面文本后面文本");
}

#[test]
fn test_stripper_non_tool_json_preserved() {
    let mut s = ToolJsonStripper::new();
    assert_eq!(
        s.strip("结果：{\"count\": 5} 完成"),
        "结果：{\"count\": 5} 完成"
    );
    // 含 type 字段但非 function 的 JSON 保留
    assert_eq!(
        s.strip("{\"type\": \"text\", \"content\": \"x\"}"),
        "{\"type\": \"text\", \"content\": \"x\"}"
    );
}

#[test]
fn test_stripper_multiple_tool_json_all_stripped() {
    let mut s = ToolJsonStripper::new();
    let a = r#"{"tool_calls":[{"function":{"arguments":"{}","name":"bash"},"id":"a","type":"function"}]}"#;
    let b = r#"{"tool_calls":[{"function":{"arguments":"{}","name":"bash"},"id":"b","type":"function"}]}"#;
    let input = format!("start{a}mid{b}end");
    assert_eq!(s.strip(&input), "startmidend");
}

#[test]
fn test_stripper_tool_definitions_array_dump() {
    // 2026-08-15 实测模型行为：模型把内置工具 schema 数组当正文输出
    let dump = r#"[{"type": "function", "function": {"description": "委托给 opencode 执行", "name": "delegate_to_opencode", "parameters": {"properties": {"goal": {"type": "string"}}, "required": ["goal"], "type": "object"}, "strict": false}, "defer_loading": null}]"#;
    // 单 chunk：数组 + 前后文本
    let mut s = ToolJsonStripper::new();
    let input = format!("好的喵~\n\n{dump}\n\n继续");
    assert_eq!(s.strip(&input), "好的喵~\n\n\n\n继续");
    // 跨 delta 分片（dump 含中文——切片点收敛到字符边界防 panic）
    let mut s2 = ToolJsonStripper::new();
    let cb = |n: usize| -> usize {
        let mut i = n.min(dump.len());
        while i > 0 && !dump.is_char_boundary(i) {
            i -= 1;
        }
        i
    };
    let (a, b) = (cb(40), cb(120));
    let parts = [
        dump[..a].to_string(),
        dump[a..b].to_string(),
        dump[b..].to_string(),
    ];
    let out: String = parts.iter().map(|p| s2.strip(p)).collect();
    assert_eq!(out, "", "跨片段工具定义数组应全部剥离: {out}");
}

#[test]
fn test_stripper_unclosed_json_overflow_released() {
    let mut s = ToolJsonStripper::new();
    let big = format!("{}{}", "{", "a".repeat(9000)); // 超过 BUF_MAX=8192
    let out = s.strip(&big);
    assert!(!out.is_empty(), "未闭合超限应兜底吐回，不得悬挂");
}

// — run_chat_stream turn_limits 解构（I-1：三字段在 max_rounds 提取后仍可读，turn_limits 未被消费）—

#[test]
fn test_turn_limits_decompose_keeps_all_fields() {
    let turn_limits = Some(TurnLimits::new(
        Some(3),
        Some(Duration::from_secs(60)),
        true,
    ));
    let (max_rounds_override, max_duration, task_wait_exempt) = turn_limits
        .as_ref()
        .map(|tl| (tl.max_rounds, tl.max_duration, tl.task_wait_exempt))
        .unwrap_or((None, None, false));
    assert_eq!(max_rounds_override, Some(3));
    assert_eq!(max_duration, Some(Duration::from_secs(60)));
    assert!(task_wait_exempt);
    // turn_limits 未被所有权消费：解构后仍可整值访问（agent A/B 依赖这一点）
    assert_eq!(turn_limits.as_ref().and_then(|tl| tl.max_rounds), Some(3));
    assert!(turn_limits.is_some());

    // None 分支（日常调用点 rpc/e2e 均传 None）
    let (mr, md, twe): (Option<u32>, Option<Duration>, bool) = None
        .as_ref()
        .map(|tl: &TurnLimits| (tl.max_rounds, tl.max_duration, tl.task_wait_exempt))
        .unwrap_or((None, None, false));
    assert_eq!((mr, md, twe), (None, None, false));
}

// — L1-1b（A1/A2）：静默回合判定 + 汇报型工具注入过滤矩阵 —

#[test]
fn test_is_silent_turn_kind_matrix() {
    // 四值矩阵：HiddenReport / GoalCompletionReport / GoalStep 静默（B' 抑制 agent://state）；
    // Normal 不静默。SelfInitiatedReport 是 L3 变体，本次不加第 5 值。
    assert!(is_silent_turn_kind(&TurnKind::HiddenReport));
    assert!(is_silent_turn_kind(&TurnKind::GoalCompletionReport));
    assert!(is_silent_turn_kind(&TurnKind::GoalStep));
    assert!(!is_silent_turn_kind(&TurnKind::Normal));
}

#[test]
fn test_is_report_turn_kind_matrix() {
    // 四值矩阵：HiddenReport / GoalCompletionReport 汇报型（工具注入过滤 + dispatch 收窄）；
    // GoalStep 是执行回合（普通权限），Normal 用户回合，均非汇报型。
    assert!(is_report_turn_kind(&TurnKind::HiddenReport));
    assert!(is_report_turn_kind(&TurnKind::GoalCompletionReport));
    assert!(!is_report_turn_kind(&TurnKind::GoalStep));
    assert!(!is_report_turn_kind(&TurnKind::Normal));
}

#[test]
fn test_filter_builtin_tools_for_turn_matrix() {
    let all = crate::ai_chat::tools::builtin_tool_definitions();
    assert_eq!(all.len(), 50, "新增或删除工具时同步注入矩阵与工具巡检");

    // Normal / GoalStep → 全量注入
    for kind in [TurnKind::Normal, TurnKind::GoalStep] {
        let filtered = filter_builtin_tools_for_turn(all.clone(), &kind);
        assert_eq!(filtered.len(), all.len(), "{kind:?} 应注入全量内置工具");
    }

    // HiddenReport / GoalCompletionReport → 只保留 Safe 子集
    for kind in [TurnKind::HiddenReport, TurnKind::GoalCompletionReport] {
        let filtered = filter_builtin_tools_for_turn(all.clone(), &kind);
        let names: Vec<&str> = filtered.iter().map(|t| t.name.as_str()).collect();
        // Safe 子集中存在于 builtin_tool_definitions 的工具（memory/history 不在其中）
        for safe in [
            "read",
            "grep",
            "glob",
            "websearch",
            "task_list",
            "task_get",
            "task_output",
            "task_wait",
            "skill",
            "memory_write",
        ] {
            assert!(names.contains(&safe), "{kind:?} 应注入 {safe}: {names:?}");
        }
        // 写/执行/委托/ask/webfetch/任务写操作/im_send 全部过滤
        for blocked in [
            "write",
            "edit",
            "bash",
            "webfetch",
            "todo",
            "plan",
            "task_create",
            "task_stop",
            "task_update",
            "ask",
            "apply_patch",
            "im_send",
        ] {
            assert!(
                !names.contains(&blocked),
                "{kind:?} 不应注入 {blocked}: {names:?}"
            );
        }
    }
}

/// L2 goal_control 白名单矩阵：Normal / GoalStep 放行（注入全量含 goal_control）；
/// HiddenReport / GoalCompletionReport 禁用（Safe 子集不含 goal_control）。
#[test]
fn test_goal_control_injection_matrix() {
    let all = crate::ai_chat::tools::builtin_tool_definitions();
    assert!(
        all.iter().any(|t| t.name == "goal_control"),
        "goal_control 应在内置工具定义中"
    );
    for kind in [TurnKind::Normal, TurnKind::GoalStep] {
        let filtered = filter_builtin_tools_for_turn(all.clone(), &kind);
        assert!(
            filtered.iter().any(|t| t.name == "goal_control"),
            "{kind:?} 应放行 goal_control"
        );
    }
    for kind in [TurnKind::HiddenReport, TurnKind::GoalCompletionReport] {
        let filtered = filter_builtin_tools_for_turn(all.clone(), &kind);
        assert!(
            !filtered.iter().any(|t| t.name == "goal_control"),
            "{kind:?} 应禁用 goal_control"
        );
    }
}
