//! stream 集成测试 · probe_golden（自原 `stream.rs` 内联 `mod integration_tests` 迁出，测试体逐字未改）。

use super::*;

// ══════════════════════════════════════════════════════════════════════════
// 1b-2b 探针测试：`model_step` 的**冻结 golden**（主路径参数组）
//
// 沿革：刀 3a 期这里是「旧 `stream_response_with_emit` ↔ 新 `model_step`」的逐字节
// 差分；刀 3c 删掉旧实现时，把差分全绿时的实际输出**固化成字面量**（`*_GOLDEN`），
// 断言强度不变（仍逐字节），只是期望值不再能自动重算。
//
// 为什么这一组不可缺：默认测试集里**没有任何存量测试**直接调用原来的两个消费者
//（它们只被 `runtime::agent_loop::run_agent_loop` 调用），所以"合并是否零行为"不会
// 被任何存量锚拦住 —— 本模块是唯一防线。
//
// 覆盖划分：**主路径侧**（本文件）= 主路径参数组 + 冻结 golden；**反馈侧**（差异维
// ②③⑤ 的另一半、`[feedback] ` 日志前缀、`early_exit` 语义）= 由 `agent_loop.rs` 测试
// 模块的 `*_PROBE` 同源样本 + 自己的冻结 golden 负责。下列探针脚本统一以 `*_PROBE`
// 命名，两边共用同一批样本。
//
// ⚠️ 本组测试**不占 `config::test_store_lock()`**：它们不构造 `ConfigManager`、不读写
// store 插件（只用 `app.emit` / `app.try_state::<TurnPartsRegistry>` / 内存响应），
// 而 `isolated_mock_context()` 已给每个测试唯一 app_data 目录。刻意不占锁的理由是
// **归因**：锁是进程级 Mutex，任一测试 panic 会毒化它，导致同进程后续测试全部以
// 「store lock poisoned」假失败告终 —— 变异验证时会把"差分锚确实拦住了"淹成一片红。
// ══════════════════════════════════════════════════════════════════════════

/// ① 正常纯文本（首个 delta 带前导空行 → 覆盖「首个 TextDelta 剥空行」分支）
const PLAIN_TEXT_PROBE: &str = r#"data: {"choices":[{"delta":{"content":"\n\n你好"}}]}

data: {"choices":[{"delta":{"content":"，世界"}}]}

data: {"choices":[{"delta":{"content":"！"}}]}

data: {"usage":{"prompt_tokens":5,"completion_tokens":9}}

data: [DONE]
"#;

/// ③ **仅 `finish()` 补出的** ToolCall（参数未闭合、无 finish 帧 → 流末
/// `tool_acc.finish_all()` 兜底）—— 差异维 ⑤ 的 ToolCall 半边
const FINISH_ONLY_TOOLCALL_PROBE: &str = r#"data: {"choices":[{"delta":{"content":"执行"}}]}

data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_p3","function":{"name":"get_weather","arguments":"{\"city\": \"NYC\""}}]}}]}

data: [DONE]
"#;

/// ④ 取消样本：分两段，第一段立即（文本已 emit），第二段等测试放行 —— 覆盖
/// 「已生成文本 + 中途取消」而不是"零文本取消"
const CANCEL_HEAD_PROBE: &str = r#"data: {"choices":[{"delta":{"content":"半截回复"}}]}

"#;

const CANCEL_TAIL_PROBE: &str = r#"data: {"choices":[{"delta":{"content":"后半段不该出现"}}]}

data: [DONE]
"#;

// ── 冻结 golden（旧实现删除后的唯一防线：逐字节签名）──
// ⚠️ 这些值在旧消费者（已删除）还在时、差分全绿的实际输出上固化而成。
// 改动它们等于改动期望行为 —— 必须先有行为变更的理由，而不是"让它变绿"。

/// 冻结 golden（`probe-01`）：逐字节签名，由旧实现删除前的实测值固化而成。
/// 改这里等于改期望行为 —— 必须同时给出行为变更的理由。
const PROBE_01_GOLDEN: &str = r#"ev stream|{"request_id":"probe-01","type":"TextStart"}
ev stream|{"request_id":"probe-01","type":"TextDelta","content":"你好"}
ev stream|{"request_id":"probe-01","type":"TextDelta","content":"，世界"}
ev stream|{"request_id":"probe-01","type":"TextDelta","content":"！"}
ev stream|{"request_id":"probe-01","type":"Usage","input_tokens":5,"output_tokens":9,"reasoning_tokens":null,"cache_read_tokens":null,"cache_write_tokens":null}
ev stream|{"request_id":"probe-01","type":"TextEnd"}
text|"你好，世界！"
partial|"你好，世界！"
parts.text_len|18
parts.reasoning|""
cancelled|false
early_exit|Some(false)
err|none
"#;

/// 冻结 golden（`probe-02`）：逐字节签名，由旧实现删除前的实测值固化而成。
/// 改这里等于改期望行为 —— 必须同时给出行为变更的理由。
const PROBE_02_GOLDEN: &str = r#"ev stream|{"request_id":"probe-02","type":"TextStart"}
ev stream|{"request_id":"probe-02","type":"TextDelta","content":"查询中"}
ev stream|{"request_id":"probe-02","type":"ToolInputStart","tool_call_id":"call_p2","name":"get_weather"}
ev stream|{"request_id":"probe-02","type":"ToolInputDelta","tool_call_id":"call_p2","delta":"{\"city\""}
ev stream|{"request_id":"probe-02","type":"TextEnd"}
ev stream|{"request_id":"probe-02","type":"ToolInputDelta","tool_call_id":"call_p2","delta":": \"NYC\"}"}
ev stream|{"request_id":"probe-02","type":"Usage","input_tokens":7,"output_tokens":11,"reasoning_tokens":null,"cache_read_tokens":null,"cache_write_tokens":null}
text|"查询中"
partial|"查询中"
tool_call[0]|"{\"type\":\"ToolCall\",\"tool_call_id\":\"call_p2\",\"name\":\"get_weather\",\"args\":\"{\\\"city\\\": \\\"NYC\\\"}\"}"
parts.text_len|9
parts.reasoning|""
parts.mark[0]|("call_p2", "get_weather", "{\"city\": \"NYC\"}", 9, "running")
cancelled|false
early_exit|Some(false)
err|none
"#;

/// 冻结 golden（`probe-03`）：逐字节签名，由旧实现删除前的实测值固化而成。
/// 改这里等于改期望行为 —— 必须同时给出行为变更的理由。
const PROBE_03_GOLDEN: &str = r#"ev stream|{"request_id":"probe-03","type":"TextStart"}
ev stream|{"request_id":"probe-03","type":"TextDelta","content":"执行"}
ev stream|{"request_id":"probe-03","type":"ToolInputStart","tool_call_id":"call_p3","name":"get_weather"}
ev stream|{"request_id":"probe-03","type":"ToolInputDelta","tool_call_id":"call_p3","delta":"{\"city\": \"NYC\""}
ev stream|{"request_id":"probe-03","type":"TextEnd"}
text|"执行"
partial|"执行"
tool_call[0]|"{\"type\":\"ToolCall\",\"tool_call_id\":\"call_p3\",\"name\":\"get_weather\",\"args\":\"{\\\"city\\\": \\\"NYC\\\"\"}"
parts.text_len|6
parts.reasoning|""
parts.mark[0]|("call_p3", "get_weather", "{\"city\": \"NYC\"", 6, "running")
cancelled|false
early_exit|Some(false)
err|none
"#;

/// 冻结 golden（`probe-04`）：逐字节签名，由旧实现删除前的实测值固化而成。
/// 改这里等于改期望行为 —— 必须同时给出行为变更的理由。
const PROBE_04_GOLDEN: &str = r#"ev stream|{"request_id":"probe-04","type":"TextStart"}
ev stream|{"request_id":"probe-04","type":"TextDelta","content":"半截回复"}
text|"半截回复"
partial|"半截回复"
parts.text_len|12
parts.reasoning|""
cancelled|true
early_exit|Some(true)
err|none
"#;

/// 分两段：第一段立即，第二段等 `gate` 放行（`notify_one` 带许可，早放不丢）
fn make_gated_response(
    head: &str,
    tail: &'static str,
    gate: Arc<tokio::sync::Notify>,
) -> reqwest::Response {
    let h = probe_chunk(head);
    let s1 = futures_util::stream::once(async move { h });
    let s2 = futures_util::stream::once(async move {
        gate.notified().await;
        probe_chunk(tail)
    });
    wrap_body(s1.chain(s2))
}

/// 冻结 golden 断言 —— 旧实现删除后的**唯一防线**。
///
/// 与差分时代的等价性：差分断言比对的是「旧消费者实际输出 == 新实现实际输出」，
/// 这里比对的是「新实现实际输出 == 旧消费者当时的实际输出（已固化为字面量）」。
/// 强度相同（都是逐字节），代价是期望值不再能自动重算 —— 要刷新 golden 时，
/// 临时在测试里 `eprintln!("{}", golden_signature(&obs))` 并**在评审中说明行为变更理由**。
/// **生产参数组自检**（防「测试跑的是生产上不存在的配置」）。
///
/// 本类缺陷真实发生过：`runtime/agent_loop.rs` 翻转生产参数后，测试助手里的副本没跟着改，
/// 而 golden 也是照旧配置抓的 ⇒ **测试照旧全绿，却与线上行为无关**。这是最危险的一类绿。
///
/// 机制（刻意做成**符号级**而非行号级，行号漂移是本仓库的系统现象）：
/// 从 `runtime/agent_loop.rs` 的**生产段**里取出全部 `ModelStepParams {` 字面量块，
/// 断言恰好 2 块，并逐块比对「该块里出现了哪些枚举变体 / 哪些字段取值」与本文件
/// `probe_params_initial` / `probe_params_feedback` 的取值集合完全一致。
/// 不做完整解析：变体名两两不同，token 级比对足以拦住任何一次翻转；
/// 若将来生产改成用条件表达式构造参数（而非字面量变体），本锚会**响亮地红**——那正是
/// 我们要的信号（届时应把单一真相源抽成构造器，两边都从它取）。
#[test]
fn test_probe_params_mirror_production_call_sites() {
    const PROD: &str = include_str!("../../../runtime/agent_loop.rs");
    // 生产段切分：只认「`#[cfg(test)]` 且下一行以 `mod ` 开头」——首个 `#[cfg(test)]`
    // 可能修饰**函数**而非模块（stream.rs 就是这么被切短的，见 wiki 的锚写法纪律行）。
    let mut offset = 0usize;
    let mut prev_is_cfg_test = false;
    let mut cut: Option<usize> = None;
    for line in PROD.split_inclusive('\n') {
        if prev_is_cfg_test && line.starts_with("mod ") {
            cut = Some(offset);
            break;
        }
        prev_is_cfg_test = line.trim_end() == "#[cfg(test)]";
        offset += line.len();
    }
    let cut = cut.expect("未切到测试模块起点——切法失效（否则本锚会扫到测试自身）");
    let prod = &PROD[..cut];

    // 取生产段全部 `ModelStepParams {` 字面量块（花括号配对，块内无字符串含花括号）
    let mut blocks: Vec<&str> = Vec::new();
    let mut rest = prod;
    while let Some(pos) = rest.find("ModelStepParams {") {
        let block = brace_block(&rest[pos..]);
        blocks.push(block);
        rest = &rest[pos + block.len()..];
    }
    assert_eq!(
        blocks.len(),
        2,
        "生产段应恰有 2 个 `ModelStepParams` 字面量（初始采样 + 反馈轮）；实际 {} —— \
             若生产改成构造器/条件表达式构造，请把单一真相源抽成构造器并同步更新本锚",
        blocks.len()
    );
    let initial_block = *blocks
        .iter()
        .find(|b| b.contains("CollectOnly"))
        .expect("应有一块是初始采样参数组（含 CollectOnly）");
    let feedback_block = *blocks
        .iter()
        .find(|b| b.contains("EmitNow"))
        .expect("应有一块是反馈参数组（含 EmitNow）");

    // token 集合**从真实助手取**（不是另抄一份——否则本锚自己就成了第二个漂移源）
    let mut sink = String::new();
    let sink_partial = Arc::new(Mutex::new(String::new()));
    let p0 = probe_params_initial(&mut sink, &sink_partial);
    let tokens_initial = probe_params_tokens(&p0);
    let p1 = probe_params_feedback(1);
    let tokens_feedback = probe_params_tokens(&p1);

    for (what, block, tokens) in [
        ("初始采样", initial_block, &tokens_initial),
        ("反馈轮", feedback_block, &tokens_feedback),
    ] {
        for t in tokens.iter() {
            assert!(
                block.contains(t.as_str()),
                "{what}：生产参数块里找不到 `{t}` —— 测试助手与生产已漂移\
                     （golden 会测一个线上不存在的配置，且照旧绿）。生产块：\n{block}"
            );
        }
    }

    // 借用类落点字段（`full_reply` / `partial_buf`）用「是否字面 None」做**等价**比对：
    // 生产初始调用点用的是字段简写（`partial_buf,`，把调用方的 `Option` 原样透传——
    // 上游 `run_chat_stream_with_retry` 的非超时路径就传 `None`），字面 token 无从区分
    // Some/None。等价式的两个方向都会红：生产不再透传，或助手偷偷改成 None。
    for (what, block, p) in [
        ("初始采样", initial_block, &p0),
        ("反馈轮", feedback_block, &p1),
    ] {
        assert_eq!(
            block.contains("full_reply: None"),
            p.full_reply.is_none(),
            "{what}：`full_reply` 落点与生产不一致。生产块：\n{block}"
        );
        assert_eq!(
            block.contains("partial_buf: None"),
            p.partial_buf.is_none(),
            "{what}：`partial_buf` 落点与生产不一致。生产块：\n{block}"
        );
    }
}

/// 花括号配对取块（`s` 从 `ModelStepParams {` 起；参数块内无含花括号的字符串字面量）
fn brace_block(s: &str) -> &str {
    let start = s.find('{').expect("参数块应含 `{`");
    let mut depth = 0i32;
    for (i, ch) in s[start..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return &s[start..start + i + 1];
                }
            }
            _ => {}
        }
    }
    &s[start..]
}

/// 参数的可比对 token 集合（枚举用变体全名，标量字段用「字段: 取值形态」）。
/// ⚠️ 这是「生产块必须包含」的正向集合 —— `ModelStepParams` 新增字段时，这里与两个生产
/// 调用点要一起加（漏加则本锚对该字段失去覆盖，但不会误红）。
fn probe_params_tokens(p: &ModelStepParams<'_>) -> Vec<String> {
    vec![
        match p.tool_call_emit {
            ToolCallEmit::CollectOnly => "ToolCallEmit::CollectOnly",
            ToolCallEmit::EmitNow => "ToolCallEmit::EmitNow",
        }
        .to_string(),
        match p.finish_policy {
            FinishPolicy::CollectAndStrip => "FinishPolicy::CollectAndStrip",
            FinishPolicy::EmitAllRaw => "FinishPolicy::EmitAllRaw",
        }
        .to_string(),
        match p.transport_error {
            TransportErrorPolicy::FailTurn => "TransportErrorPolicy::FailTurn",
            TransportErrorPolicy::KeepPartial => "TransportErrorPolicy::KeepPartial",
        }
        .to_string(),
        match p.cancel_order {
            CancelOrder::CancelFirst => "CancelOrder::CancelFirst",
            CancelOrder::ChunkFirst => "CancelOrder::ChunkFirst",
        }
        .to_string(),
        if p.round == 0 { "round: 0" } else { "round," }.to_string(),
        if p.log_prefix.is_some() {
            "log_prefix: Some("
        } else {
            "log_prefix: None"
        }
        .to_string(),
        // `full_reply` / `partial_buf` 不在此列：生产初始调用点用字段简写透传 Option，
        // 字面 token 无法表达 ⇒ 改由 `test_probe_params_mirror_production_call_sites`
        // 的「是否字面 None」等价式覆盖。
    ]
}

// ── 样本 ① 纯文本 ──

#[tokio::test]
async fn test_model_step_probe_01_plain_text_matches_frozen_golden() {
    let app = ProbeApp::new();
    let new = run_new_initial(
        &app,
        "probe-01",
        make_response(PLAIN_TEXT_PROBE),
        &CancelToken::new(),
    )
    .await;
    assert_golden("probe-01", &new, PROBE_01_GOLDEN);
    // 首个 delta 的前导空行被剥离（两端一致）
    assert_eq!(new.text, "你好，世界！", "文本应逐字节相同: {:?}", new.text);
    let evs = ProbeApp::stream_events(&new.events);
    assert!(
        evs.iter().any(|e| matches!(e, YeliStreamEvent::TextStart)),
        "应有 TextStart"
    );
    assert!(
        evs.iter()
            .any(|e| matches!(e, YeliStreamEvent::Usage { .. })),
        "应有 Usage"
    );
}

// ── 样本 ② 流中 ToolCall ──

#[tokio::test]
async fn test_model_step_probe_02_midstream_toolcall_matches_frozen_golden() {
    let app = ProbeApp::new();
    let new = run_new_initial(
        &app,
        "probe-02",
        make_response(MIDSTREAM_TOOLCALL_PROBE),
        &CancelToken::new(),
    )
    .await;
    assert_golden("probe-02", &new, PROBE_02_GOLDEN);
    assert_eq!(new.tool_calls.len(), 1, "应收集到 1 个 ToolCall");
    assert!(new.tool_calls[0].contains("call_p2"));
    assert!(new.tool_calls[0].contains("NYC"));
    // 差异维 ④：`CollectOnly` 下 ToolCall **不得**出现在事件流里（由调用方补发）
    let evs = ProbeApp::stream_events(&new.events);
    assert!(
        !evs.iter()
            .any(|e| matches!(e, YeliStreamEvent::ToolCall { .. })),
        "主路径参数组不得 emit ToolCall（CollectOnly）"
    );
    assert!(
        evs.iter()
            .any(|e| matches!(e, YeliStreamEvent::ToolInputStart { .. })),
        "ToolInput* 仍应随流 emit"
    );
}

// ── 样本 ③ 仅 finish() 补出的 ToolCall（差异维 ⑤ 的 ToolCall 半边）──

#[tokio::test]
async fn test_model_step_probe_03_finish_only_toolcall_matches_frozen_golden() {
    let app = ProbeApp::new();
    let new = run_new_initial(
        &app,
        "probe-03",
        make_response(FINISH_ONLY_TOOLCALL_PROBE),
        &CancelToken::new(),
    )
    .await;
    assert_golden("probe-03", &new, PROBE_03_GOLDEN);
    // 该样本的 ToolCall **只**能由 finish() 产出（无 finish_reason 帧）→ 必须非空，
    // 否则这条差分是空断言
    assert_eq!(
        new.tool_calls.len(),
        1,
        "finish() 补漏的 ToolCall 必须被收集（主路径）: {:?}",
        new.tool_calls
    );
    assert!(new.tool_calls[0].contains("call_p3"));
    // 主路径：finish() 的 ToolCall 只收集不 emit + 必须 mark_tool
    let evs = ProbeApp::stream_events(&new.events);
    assert!(
        !evs.iter()
            .any(|e| matches!(e, YeliStreamEvent::ToolCall { .. })),
        "初始采样不得 emit finish() 补出的 ToolCall"
    );
    let parts = new.parts.as_ref().expect("必须有 parts 快照");
    assert_eq!(
        parts.marks.len(),
        1,
        "finish() 的 ToolCall 也必须 mark_tool"
    );
    assert_eq!(parts.marks[0].0, "call_p3");
}

// ── 样本 ④ 取消（差异维 ①/③）──

#[tokio::test]
async fn test_model_step_probe_04_cancel_midstream_matches_frozen_golden() {
    let app = ProbeApp::new();

    // 中途取消：首条 TextDelta 到达即置 cancel + 放行第二段（真实"用户点停止"时序）
    let gate = Arc::new(tokio::sync::Notify::new());
    let cancel = CancelToken::new();
    app.cancel_on_first_text_delta(cancel.clone(), gate.clone());
    let new = run_new_initial(
        &app,
        "probe-04",
        make_gated_response(CANCEL_HEAD_PROBE, CANCEL_TAIL_PROBE, gate),
        &cancel,
    )
    .await;

    assert!(new.cancelled, "应判取消");
    assert_eq!(new.text, "半截回复", "取消前的文本必须保留");
    assert!(
        !new.text.contains("后半段"),
        "第二段不得进入已生成文本（补发取消事件前不得继续消费）: {:?}",
        new.text
    );
    // 差异维 ①：消费者**自身零 emit** 取消事件（golden 里没有任何 Cancelled 事件行），
    // 由调用方紧邻返回处补发 `Error(Cancelled)`（`?` 传播）+ idle（`let _ =` 忽略）。
    // 调用方那一半的锚在 `runtime/agent_loop.rs` 的取消序列测试里。
    assert!(
        !new.events.iter().any(|e| e.payload.contains("Cancelled")),
        "① 统一：model_step 不得自己 emit 取消事件: {:?}",
        new.events
    );
    assert_golden("probe-04", &new, PROBE_04_GOLDEN);
}
