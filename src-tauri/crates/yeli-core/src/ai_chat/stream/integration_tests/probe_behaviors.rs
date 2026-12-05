//! stream 集成测试 · probe_behaviors（自原 `stream.rs` 内联 `mod integration_tests` 迁出，测试体逐字未改）。

use super::*;

/// ⑤ chunk 超时样本（第一段后永久静默）
const CHUNK_TIMEOUT_PROBE: &str = r#"data: {"choices":[{"delta":{"content":"超时前的文本"}}]}

"#;

/// ⑥ SSE chunk 错误样本（第一段后 body 报错）
const CHUNK_ERROR_PROBE: &str = r#"data: {"choices":[{"delta":{"content":"断流前的文本"}}]}

"#;

/// ⑦ 非法 JSON 行（`data: {oops`）夹在正常行之间 —— 覆盖"畸形行静默丢弃 + 正常行照常"
const INVALID_JSON_PROBE: &str = r#"data: {"choices":[{"delta":{"content":"前缀"}}]}

data: {oops

data: {"choices":[{"delta":{"content":"后缀"}}]}

data: [DONE]
"#;

/// ⑧ `[emotion:happy]` 跨 chunk 切开（`[emot` + `ion:happy]`）+ 流末未闭合 `[`
/// —— 覆盖 tag_buf 跨 chunk 缓冲与 `finish()` 的 tag_buf flush（TextDelta 分支）
const EMOTION_SPLIT_PROBE: &str = r#"data: {"choices":[{"delta":{"content":"[emot"}}]}

data: {"choices":[{"delta":{"content":"ion:happy] 早"}}]}

data: {"choices":[{"delta":{"content":"末尾["}}]}

data: [DONE]
"#;

/// ⑨ 工具 JSON dump 跨 delta（stripper 缓冲 + 剥离），正文前后保留
const TOOL_DUMP_PROBE: &str = r#"data: {"choices":[{"delta":{"content":"正文前["}}]}

data: {"choices":[{"delta":{"content":"{\"tool_calls\": [{\"name\": \"x\"}]}]"}}]}

data: {"choices":[{"delta":{"content":"正文后"}}]}

data: [DONE]
"#;

/// ⑩ 流末**未闭合**的 tool JSON dump：per-chunk 的 stripper 会一直缓冲，但
/// `finish()` 的 tag_buf flush 会把它作为 TextDelta 补发 —— 差异维 ⑤ 的
/// 「过不过 stripper」半边（主路径剥掉，反馈轮原样 emit）
const FINISH_TEXTDELTA_PROBE: &str = r#"data: {"choices":[{"delta":{"content":"可见正文[{\"tool_calls\": [{\"a\": 1"}}]}

data: [DONE]
"#;

/// 冻结 golden（`probe-05a`）：逐字节签名，由旧实现删除前的实测值固化而成。
/// 改这里等于改期望行为 —— 必须同时给出行为变更的理由。
const PROBE_05A_GOLDEN: &str = r#"ev stream|{"request_id":"probe-05a","type":"TextStart"}
ev stream|{"request_id":"probe-05a","type":"TextDelta","content":"超时前的文本"}
text|"超时前的文本"
partial|"超时前的文本"
parts.text_len|18
parts.reasoning|""
cancelled|false
early_exit|None
err|Transport|"SSE read timeout"
"#;

/// 冻结 golden（`probe-05b`）：逐字节签名，由旧实现删除前的实测值固化而成。
/// 改这里等于改期望行为 —— 必须同时给出行为变更的理由。
const PROBE_05B_GOLDEN: &str = r#"ev stream|{"request_id":"probe-05b","type":"TextStart"}
ev stream|{"request_id":"probe-05b","type":"TextDelta","content":"超时前的文本"}
text|"超时前的文本"
partial|""
parts.text_len|18
parts.reasoning|""
cancelled|false
early_exit|Some(true)
err|none
"#;

/// 冻结 golden（`probe-06`）：逐字节签名，由旧实现删除前的实测值固化而成。
/// 改这里等于改期望行为 —— 必须同时给出行为变更的理由。
const PROBE_06_GOLDEN: &str = r#"ev stream|{"request_id":"probe-06","type":"TextStart"}
ev stream|{"request_id":"probe-06","type":"TextDelta","content":"断流前的文本"}
text|"断流前的文本"
partial|"断流前的文本"
parts.text_len|18
parts.reasoning|""
cancelled|false
early_exit|None
err|Transport|"error decoding response body"
"#;

/// 冻结 golden（`probe-07`）：逐字节签名，由旧实现删除前的实测值固化而成。
/// 改这里等于改期望行为 —— 必须同时给出行为变更的理由。
const PROBE_07_GOLDEN: &str = r#"ev stream|{"request_id":"probe-07","type":"TextStart"}
ev stream|{"request_id":"probe-07","type":"TextDelta","content":"前缀"}
ev stream|{"request_id":"probe-07","type":"TextDelta","content":"后缀"}
ev stream|{"request_id":"probe-07","type":"TextEnd"}
text|"前缀后缀"
partial|"前缀后缀"
parts.text_len|12
parts.reasoning|""
cancelled|false
early_exit|Some(false)
err|none
"#;

/// 冻结 golden（`probe-08`）：逐字节签名，由旧实现删除前的实测值固化而成。
/// 改这里等于改期望行为 —— 必须同时给出行为变更的理由。
const PROBE_08_GOLDEN: &str = r#"ev stream|{"request_id":"probe-08","type":"TextStart"}
ev stream|{"request_id":"probe-08","type":"Emotion","emotion":"happy","intensity":1.0}
ev emotion|"happy"
ev stream|{"request_id":"probe-08","type":"TextDelta","content":"早"}
ev stream|{"request_id":"probe-08","type":"TextDelta","content":"末尾"}
ev stream|{"request_id":"probe-08","type":"TextDelta","content":"["}
ev stream|{"request_id":"probe-08","type":"TextEnd"}
text|"早末尾["
partial|"早末尾["
parts.text_len|10
parts.reasoning|""
cancelled|false
early_exit|Some(false)
err|none
"#;

/// 冻结 golden（`probe-09`）：逐字节签名，由旧实现删除前的实测值固化而成。
/// 改这里等于改期望行为 —— 必须同时给出行为变更的理由。
const PROBE_09_GOLDEN: &str = r#"ev stream|{"request_id":"probe-09","type":"TextStart"}
ev stream|{"request_id":"probe-09","type":"TextDelta","content":"正文前"}
ev stream|{"request_id":"probe-09","type":"TextDelta","content":"正文后"}
ev stream|{"request_id":"probe-09","type":"TextEnd"}
text|"正文前正文后"
partial|"正文前正文后"
parts.text_len|18
parts.reasoning|""
cancelled|false
early_exit|Some(false)
err|none
"#;

/// 冻结 golden（`probe-10`）：逐字节签名，由旧实现删除前的实测值固化而成。
/// 改这里等于改期望行为 —— 必须同时给出行为变更的理由。
const PROBE_10_GOLDEN: &str = r#"ev stream|{"request_id":"probe-10","type":"TextStart"}
ev stream|{"request_id":"probe-10","type":"TextDelta","content":"可见正文"}
ev stream|{"request_id":"probe-10","type":"TextEnd"}
text|"可见正文"
partial|"可见正文"
parts.text_len|12
parts.reasoning|""
cancelled|false
early_exit|Some(false)
err|none
"#;

/// 冻结 golden（`probe-11a`）：逐字节签名，由旧实现删除前的实测值固化而成。
/// 改这里等于改期望行为 —— 必须同时给出行为变更的理由。
const PROBE_11A_GOLDEN: &str = r#"ev stream|{"request_id":"probe-11a","type":"TextStart"}
ev stream|{"request_id":"probe-11a","type":"TextDelta","content":"断流前的文本"}
text|"断流前的文本"
partial|"断流前的文本"
parts.text_len|18
parts.reasoning|""
cancelled|true
early_exit|Some(true)
err|none
"#;

/// 冻结 golden（`probe-11b`，**生产现值**：反馈参数组；2026-09-19 刀 4 起 `CancelFirst`）。
/// 改这里等于改期望行为 —— 必须同时给出行为变更的理由。
const PROBE_11B_GOLDEN: &str = r#"ev stream|{"request_id":"probe-11b","type":"TextStart"}
ev stream|{"request_id":"probe-11b","type":"TextDelta","content":"断流前的文本"}
text|"断流前的文本"
partial|""
parts.text_len|18
parts.reasoning|""
cancelled|true
early_exit|Some(true)
err|none
"#;

/// 冻结 golden（`probe-11c`，**参数对照组** `ChunkFirst`：生产已无使用者）—— 由刀 4 之前
/// 反馈轮的实测值固化，用于钉住「③ 的两个取值确实给出不同结果」。
const PROBE_11C_CHUNK_FIRST_GOLDEN: &str = r#"ev stream|{"request_id":"probe-11c","type":"TextStart"}
ev stream|{"request_id":"probe-11c","type":"TextDelta","content":"断流前的文本"}
text|"断流前的文本"
partial|""
parts.text_len|18
parts.reasoning|""
cancelled|false
early_exit|Some(true)
err|none
"#;

fn probe_boom() -> ProbeItem {
    Err(std::io::Error::new(
        std::io::ErrorKind::ConnectionReset,
        "probe: body aborted",
    ))
}

/// 先吐 `head` 再**永久 pending** → 触发 chunk 超时分支
fn make_hanging_response(head: &str) -> reqwest::Response {
    wrap_body(
        futures_util::stream::iter(vec![probe_chunk(head)])
            .chain(futures_util::stream::pending::<ProbeItem>()),
    )
}

/// 先吐 `head` 再吐一个 body 错误 → 触发 SSE chunk 错误分支
fn make_error_response(head: &str) -> reqwest::Response {
    wrap_body(futures_util::stream::iter(vec![
        probe_chunk(head),
        probe_boom(),
    ]))
}

/// 分两段：第一段是文本，第二段是 body 错误 —— 钉「取消 vs chunk 错误」的顺序（维 ③）
fn make_gated_error_response(head: &str, gate: Arc<tokio::sync::Notify>) -> reqwest::Response {
    let h = probe_chunk(head);
    let s1 = futures_util::stream::once(async move { h });
    let s2 = futures_util::stream::once(async move {
        gate.notified().await;
        probe_boom()
    });
    wrap_body(s1.chain(s2))
}

/// 取 `Err`（不给 `ModelStepOutcome` derive Debug：它含 `YeliStreamEvent`，本项目未
/// 为其 derive Debug，加 derive 属越界改动）
fn expect_err_outcome(r: Result<ModelStepOutcome, YeliError>, msg: &str) -> YeliError {
    match r {
        Ok(_) => panic!("{msg}"),
        Err(e) => e,
    }
}

/// 事件流里的全部 `TextDelta` 内容（顺序敏感）——剥缓冲链路的断言用
fn probe_text_deltas(obs: &ProbeObs) -> Vec<String> {
    ProbeApp::stream_events(&obs.events)
        .into_iter()
        .filter_map(|e| match e {
            YeliStreamEvent::TextDelta { content } => Some(content),
            _ => None,
        })
        .collect()
}

/// 探针 11 的**参数对照组**专用：生产已无使用者的 `ChunkFirst` 配置（见 `CancelOrder` 文档）。
/// 与 `probe_params_feedback` 只差 `cancel_order` 一个字段 —— 这正是 ③ 的对照变量。
fn probe_params_feedback_chunk_first(round: u32) -> ModelStepParams<'static> {
    ModelStepParams {
        cancel_order: CancelOrder::ChunkFirst,
        ..probe_params_feedback(round)
    }
}

/// 新实现 + 反馈参数组运行一次并收敛为 `ProbeObs`
async fn run_new_feedback(
    app: &ProbeApp,
    rid: &str,
    response: reqwest::Response,
    cancel: &CancelToken,
    round: u32,
) -> ProbeObs {
    run_new_with_params(app, rid, response, cancel, probe_params_feedback(round)).await
}

/// 任意参数组运行一次（探针 11 的参数对照组用 —— 需要把 `cancel_order` 单独翻转）
async fn run_new_with_params(
    app: &ProbeApp,
    rid: &str,
    response: reqwest::Response,
    cancel: &CancelToken,
    params: ModelStepParams<'_>,
) -> ProbeObs {
    let request = probe_request(rid);
    let full_reply = String::new();
    let partial = Arc::new(Mutex::new(String::new()));
    let r = model_step_with_response::<tauri::test::MockRuntime>(
        &app.handle,
        &request,
        response,
        params,
        cancel,
        StepStrategy::OpenAI,
    )
    .await;
    obs_from(app, rid, r, full_reply, &partial)
}

// ── 样本 ⑤ chunk 超时（差异维 ②）──

/// 超时样本：旧消费者把 30s 硬编码在函数里，无法在秒级内跑差分 —— 故本样本用 120ms
/// 参数跑两侧各自的现状行为；**真 30s 差分**见
/// `test_model_step_probe_05b_chunk_timeout_matches_legacy_30s`（虚拟时钟，不 ignore）。
#[tokio::test]
async fn test_model_step_probe_05_chunk_timeout_both_policies() {
    let app = ProbeApp::new();

    // 主路径参数组（FailTurn）：整回合失败 + 已生成文本保留在 sinks 里
    let mut full_reply = String::new();
    let partial = Arc::new(Mutex::new(String::new()));
    let mut params = probe_params_initial(&mut full_reply, &partial);
    params.chunk_timeout = Duration::from_millis(120);
    let err = expect_err_outcome(
        model_step_with_response::<tauri::test::MockRuntime>(
            &app.handle,
            &probe_request("probe-05a"),
            make_hanging_response(CHUNK_TIMEOUT_PROBE),
            params,
            &CancelToken::new(),
            StepStrategy::OpenAI,
        )
        .await,
        "FailTurn 必须整回合失败",
    );
    assert_eq!(err.code, YeliErrorCode::Transport);
    assert_eq!(err.message, "SSE read timeout");
    assert_eq!(
        full_reply, "超时前的文本",
        "已生成文本必须仍在 full_reply（⑥ 增量落点）"
    );
    assert_eq!(
        partial.lock().map(|g| g.clone()).unwrap_or_default(),
        "超时前的文本",
        "partial_buf 必须已增量落点（max_duration 超时路径唯一读取口）"
    );
    let partial_a = partial.lock().map(|g| g.clone()).unwrap_or_default();
    let obs_a = ProbeObs {
        events: app.drain(),
        text: full_reply.clone(),
        partial: partial_a,
        tool_calls: Vec::new(),
        parts: snap_parts(&app.registry, "probe-05a"),
        cancelled: false,
        early_exit: None, // FailTurn 直接 Err：没有 outcome
        err: Some((err.code.clone(), err.message.clone())),
    };
    // 超时样本的事件序列是**精确**断言（不得退化为"有事件就算过"）
    assert_eq!(
        ProbeApp::stream_events(&obs_a.events).len(),
        2,
        "超时前只应有 TextStart + TextDelta（无 TextEnd——流未正常结束）: {:?}",
        obs_a.events
    );
    assert_golden("probe-05a", &obs_a, PROBE_05A_GOLDEN);

    // 反馈参数组（KeepPartial）：保留半截文本 + emit_log，不返回 Err
    let out = model_step_with_response::<tauri::test::MockRuntime>(
        &app.handle,
        &probe_request("probe-05b"),
        make_hanging_response(CHUNK_TIMEOUT_PROBE),
        ModelStepParams {
            chunk_timeout: Duration::from_millis(120),
            ..probe_params_feedback(1)
        },
        &CancelToken::new(),
        StepStrategy::OpenAI,
    )
    .await
    .expect("KeepPartial 不得返回 Err");
    assert!(!out.cancelled);
    assert!(out.early_exit, "超过 chunk 超时必须标 early_exit");
    assert_eq!(out.text, "超时前的文本", "必须保留半截文本");
    assert!(out.tool_calls.is_empty());
    let obs_b = ProbeObs {
        events: app.drain(),
        text: out.text.clone(),
        partial: String::new(),
        tool_calls: Vec::new(),
        parts: snap_parts(&app.registry, "probe-05b"),
        cancelled: out.cancelled,
        early_exit: Some(out.early_exit),
        err: None,
    };
    assert_eq!(
        ProbeApp::stream_events(&obs_b.events).len(),
        2,
        "KeepPartial 同样无 TextEnd: {:?}",
        obs_b.events
    );
    assert_golden("probe-05b", &obs_b, PROBE_05B_GOLDEN);
}

/// 真 30s 差分（评审 §7.27）：两侧在**生产取值 30s** 下的超时行为必须一致。
///
/// 上一条样本只能用 120ms 参数跑，因为旧消费者 `parse_response_stream` 把 30s
/// **硬编码**在函数里 ⇒ 文件里两处注释长期写着"另见 `#[ignore]` 的真 30s 差分版"，
/// 而那条测试**从来不存在**。这里用 tokio 的 `start_paused` 虚拟时钟把 30s 变成瞬时，
/// 于是这笔欠账可以不进 `#[ignore]`、直接进常规门禁。
/// 除了错误身份，还差分**两侧实际等了多久**：旧侧的硬编码或 `SSE_CHUNK_TIMEOUT` 任一
/// 被改动都会红 —— 这是 120ms 参数版结构上看不见的（"两侧都超时"对任何超时值都成立）。
#[tokio::test(start_paused = true)]
async fn test_model_step_probe_05b_chunk_timeout_matches_legacy_30s() {
    const REAL_30S: Duration = Duration::from_secs(30);

    // ── 旧消费者（30s 硬编码）：超时 ⇒ Err ──
    let t0 = tokio::time::Instant::now();
    let legacy = parse_response_stream(
        make_hanging_response(CHUNK_TIMEOUT_PROBE),
        &CancelToken::new(),
        StepStrategy::OpenAI,
    )
    .await;
    let legacy_waited = t0.elapsed();
    let legacy_err = legacy.err().expect("旧消费者必须因 chunk 超时报错");

    // ── 新消费者（参数化，取生产默认值）──
    assert_eq!(SSE_CHUNK_TIMEOUT, REAL_30S, "两侧现状都应是 30s");
    let app = ProbeApp::new();
    let mut full_reply = String::new();
    let partial = Arc::new(Mutex::new(String::new()));
    let mut params = probe_params_initial(&mut full_reply, &partial);
    params.chunk_timeout = SSE_CHUNK_TIMEOUT;
    let t1 = tokio::time::Instant::now();
    let new = model_step_with_response::<tauri::test::MockRuntime>(
        &app.handle,
        &probe_request("probe-05c"),
        make_hanging_response(CHUNK_TIMEOUT_PROBE),
        params,
        &CancelToken::new(),
        StepStrategy::OpenAI,
    )
    .await;
    let new_waited = t1.elapsed();
    let new_err = expect_err_outcome(new, "FailTurn 必须整回合失败");

    // 差异维 ②：错误身份逐字相同
    assert_eq!(
        (legacy_err.code.clone(), legacy_err.message.clone()),
        (new_err.code.clone(), new_err.message.clone()),
        "chunk 超时在两侧必须报同一个错"
    );
    assert_eq!(new_err.code, YeliErrorCode::Transport);
    assert_eq!(new_err.message, "SSE read timeout");
    // 更强的一条：两侧**真的**各等了 30s（虚拟时钟），常量漂移即红
    assert_eq!(legacy_waited, REAL_30S, "旧消费者硬编码的 30s 变了");
    assert_eq!(
        new_waited, SSE_CHUNK_TIMEOUT,
        "新消费者的 chunk_timeout 变了"
    );
    // 超时不得吞掉已生成的文本（旧侧超时路径直接返回 Err，没有 sink）
    assert_eq!(full_reply, "超时前的文本", "⑥ 增量落点");
}

// ── 样本 ⑥ SSE chunk 错误（差异维 ② 的另一半）──

#[tokio::test]
async fn test_model_step_probe_06_chunk_error_matches_frozen_golden() {
    let app = ProbeApp::new();
    let new = run_new_initial(
        &app,
        "probe-06",
        make_error_response(CHUNK_ERROR_PROBE),
        &CancelToken::new(),
    )
    .await;
    assert_golden("probe-06", &new, PROBE_06_GOLDEN);
    assert_eq!(
        new.err.as_ref().map(|e| &e.0),
        Some(&YeliErrorCode::Transport)
    );
    assert_eq!(
        new.text, "断流前的文本",
        "断流前的文本必须已落在 full_reply（② 初始侧整回合失败但半截保留）"
    );
}

// ── 样本 ⑦ 非法 JSON 行 ──

#[tokio::test]
async fn test_model_step_probe_07_invalid_json_matches_frozen_golden() {
    let app = ProbeApp::new();
    let new = run_new_initial(
        &app,
        "probe-07",
        make_response(INVALID_JSON_PROBE),
        &CancelToken::new(),
    )
    .await;
    assert_golden("probe-07", &new, PROBE_07_GOLDEN);
    assert_eq!(new.text, "前缀后缀", "畸形 data 行必须静默跳过、正常行照常");
}

// ── 样本 ⑧ `[emotion:x]` 跨 chunk 切开 + 流末未闭合 `[` ──

#[tokio::test]
async fn test_model_step_probe_08_emotion_split_across_chunks_matches_frozen_golden() {
    let app = ProbeApp::new();
    let new = run_new_initial(
        &app,
        "probe-08",
        make_response(EMOTION_SPLIT_PROBE),
        &CancelToken::new(),
    )
    .await;
    assert_golden("probe-08", &new, PROBE_08_GOLDEN);
    let evs = ProbeApp::stream_events(&new.events);
    assert!(
        evs.iter().any(|e| matches!(
            e,
            YeliStreamEvent::Emotion { emotion, .. } if emotion == "happy"
        )),
        "跨 chunk 缓冲的 [emotion:happy] 必须完整解析"
    );
    assert_eq!(new.text, "早末尾[", "标签剥离后的可见文本逐字节相同");
    // 洞：`EVENT_EMOTION_TRIGGER` 补发（finish 段）也在差分范围内
    assert!(
        new.events.iter().any(|e| e.kind == "emotion"),
        "情绪触发事件必须与旧实现同样发出"
    );
}

// ── 样本 ⑨ 工具 JSON dump 跨 delta（stripper）──

#[tokio::test]
async fn test_model_step_probe_09_tool_json_dump_stripped_matches_frozen_golden() {
    let app = ProbeApp::new();
    let new = run_new_initial(
        &app,
        "probe-09",
        make_response(TOOL_DUMP_PROBE),
        &CancelToken::new(),
    )
    .await;
    assert_golden("probe-09", &new, PROBE_09_GOLDEN);
    assert!(
        !new.text.contains("tool_calls"),
        "跨 delta 的工具 dump 必须被剥离: {:?}",
        new.text
    );
    assert!(new.text.contains("正文前") && new.text.contains("正文后"));
}

// ── 样本 ⑩ 流末未闭合 dump：`finish()` 段过不过 stripper（差异维 ⑤）──

#[tokio::test]
async fn test_model_step_probe_10_finish_textdelta_strip_matches_frozen_golden() {
    let app = ProbeApp::new();
    let new = run_new_initial(
        &app,
        "probe-10",
        make_response(FINISH_TEXTDELTA_PROBE),
        &CancelToken::new(),
    )
    .await;
    assert_golden("probe-10", &new, PROBE_10_GOLDEN);
    // 主路径（CollectAndStrip）：finish() 补发的 TextDelta 也必须过 stripper → 不泄漏
    assert!(
        !new.text.contains("tool_calls"),
        "finish() 段未闭合的 dump 不得泄漏进 full_reply: {:?}",
        new.text
    );
    assert!(new.text.starts_with("可见正文"));
    // 该脚本的 dump 会被**两个独立缓冲**先后吃掉：`StreamState.tag_buf`（未闭合 `[` 前缀）
    // 把 `[{"a": 1` 留到 finish() 才 flush；per-chunk 的 `ToolJsonStripper` 把
    // `[{"tool_calls": ` 吃进自己的缓冲。故差异维 ⑤ 的可见形态不是「有没有 dump」而是
    // 「finish() 段那条 TextDelta 出不出现在事件流里」：
    assert_eq!(
        probe_text_deltas(&new),
        vec!["可见正文".to_string()],
        "CollectAndStrip：finish() 段 TextDelta 过 stripper 后为空 → **不得 emit**"
    );

    // 反馈参数组（EmitAllRaw）：同一脚本，finish() 段 TextDelta **原样 emit**（不过 stripper、
    // 也不累计）—— 与旧反馈轮一致。⚠️ 断言只能落在**事件流**上：旧反馈轮的 finish 段
    // 只 emit 不累计，dump 不会进 `text`。
    let fb = run_new_feedback(
        &app,
        "probe-10f",
        make_response(FINISH_TEXTDELTA_PROBE),
        &CancelToken::new(),
        1,
    )
    .await;
    assert_eq!(
        probe_text_deltas(&fb),
        vec!["可见正文".to_string(), "[{\"a\": 1".to_string()],
        "EmitAllRaw：finish() 段 TextDelta 必须原样 emit（不过 stripper）"
    );
    assert!(
        !fb.text.contains("[{"),
        "反馈轮 finish 段不累计文本（与旧实现一致）: {:?}",
        fb.text
    );
}

// ── 差异维 ③ 单独钉：取消 vs chunk 错误同时到达 ──

#[tokio::test]
async fn test_model_step_probe_11_cancel_vs_chunk_error_order_is_param_controlled() {
    let app = ProbeApp::new();

    // 主路径参数组（CancelFirst + FailTurn）：取消胜 → cancelled，且**不**返回 Err
    let gate_a = Arc::new(tokio::sync::Notify::new());
    let cancel_a = CancelToken::new();
    app.cancel_on_first_text_delta(cancel_a.clone(), gate_a.clone());
    let a = run_new_initial(
        &app,
        "probe-11a",
        make_gated_error_response(CHUNK_ERROR_PROBE, gate_a),
        &cancel_a,
    )
    .await;
    assert!(a.cancelled, "CancelFirst：取消必须先于 chunk 错误被判定");
    assert!(a.err.is_none(), "CancelFirst：不得把该情形判成回合失败");
    assert_eq!(a.text, "断流前的文本");
    assert_golden("probe-11a", &a, PROBE_11A_GOLDEN);

    // 反馈参数组（生产现值，2026-09-19 刀 4 起也是 CancelFirst + KeepPartial）：
    // 同一次迭代里取消先被判定 → cancelled，且不返回 Err（不落库为成功收尾）
    let gate_b = Arc::new(tokio::sync::Notify::new());
    let cancel_b = CancelToken::new();
    app.cancel_on_first_text_delta(cancel_b.clone(), gate_b.clone());
    let b = run_new_feedback(
        &app,
        "probe-11b",
        make_gated_error_response(CHUNK_ERROR_PROBE, gate_b),
        &cancel_b,
        1,
    )
    .await;
    assert!(
        b.cancelled,
        "反馈侧现值的 CancelFirst：取消必须先于流错误被判定"
    );
    assert!(b.err.is_none(), "KeepPartial：不得把该情形判成回合失败");
    assert_golden("probe-11b", &b, PROBE_11B_GOLDEN);

    // **参数对照组**：`ChunkFirst`（生产已无使用者，见 `CancelOrder` 文档）——
    // 同一段字节流、同一 cancel 时序，只翻转这一个字段 → 流错误胜、cancelled=false。
    // ③ 的"参数化确实改变了行为"由此被钉住（否则两个变体可以静默等价）。
    let gate_c = Arc::new(tokio::sync::Notify::new());
    let cancel_c = CancelToken::new();
    app.cancel_on_first_text_delta(cancel_c.clone(), gate_c.clone());
    let c = run_new_with_params(
        &app,
        "probe-11c",
        make_gated_error_response(CHUNK_ERROR_PROBE, gate_c),
        &cancel_c,
        probe_params_feedback_chunk_first(1),
    )
    .await;
    assert!(!c.cancelled, "ChunkFirst：流错误必须先于取消被判定");
    assert!(c.err.is_none(), "KeepPartial：不得把该情形判成回合失败");
    assert_eq!(c.text, "断流前的文本", "KeepPartial 必须保留半截文本");
    assert_golden("probe-11c", &c, PROBE_11C_CHUNK_FIRST_GOLDEN);
    // 对照必须真的不同（否则说明参数被静默忽略 —— 那才是真正的回归）
    assert_ne!(
        (a.cancelled, a.early_exit),
        (c.cancelled, c.early_exit),
        "③ 对照组必须与取消优先组给出不同结果"
    );
}

// ── 差异维 ⑩：send 失败日志前缀参数化 ──

#[tokio::test]
async fn test_model_step_probe_12_send_failure_log_prefix_is_param_controlled() {
    let app = ProbeApp::new();

    // 无 api key + 非本地 endpoint → `resolve_api_key` 立即 Err（无网络、无重试）
    let mk_request = |rid: &str| {
        let mut r = probe_request(rid);
        r.provider.api_key = String::new();
        r.provider.base_url = "https://probe.invalid/v1".into();
        r
    };

    // 主路径参数组（log_prefix=None）：send 失败**不记日志**
    let logs_a = app.watch_logs();
    let mut full_a = String::new();
    let partial_a = Arc::new(Mutex::new(String::new()));
    let err_a = expect_err_outcome(
        model_step::<tauri::test::MockRuntime>(
            &app.handle,
            &mk_request("probe-12a"),
            probe_params_initial(&mut full_a, &partial_a),
            &CancelToken::new(),
            StepStrategy::OpenAI,
        )
        .await,
        "缺 key 必须 Err",
    );
    assert_eq!(err_a.code, YeliErrorCode::Authentication);
    assert!(
        logs_a.lock().map(|g| g.is_empty()).unwrap_or(false),
        "log_prefix=None 时 send 失败不得记日志（初始采样现状）: {:?}",
        logs_a.lock().map(|g| g.clone()).unwrap_or_default()
    );

    // 反馈参数组（log_prefix=Some("[feedback] ")）：send 失败**记日志**且带前缀
    let logs_b = app.watch_logs();
    let err_b = expect_err_outcome(
        model_step::<tauri::test::MockRuntime>(
            &app.handle,
            &mk_request("probe-12b"),
            probe_params_feedback(1),
            &CancelToken::new(),
            StepStrategy::OpenAI,
        )
        .await,
        "缺 key 必须 Err",
    );
    assert_eq!(err_b.code, YeliErrorCode::Authentication);
    let logs = logs_b.lock().map(|g| g.clone()).unwrap_or_default();
    assert!(
        logs.iter().any(|l| l.contains("[feedback] ")),
        "log_prefix=Some 时必须记带前缀的日志: {logs:?}"
    );
}

// ── 差异维 ⑨：未 manage 注册表时安全降级 ──

#[tokio::test]
async fn test_model_step_probe_13_registry_unmanaged_degrades_safely() {
    // 不用 ProbeApp（它 manage 了注册表）——这里只需一个裸 mock app
    let app = tauri::test::mock_builder()
        .plugin(tauri_plugin_store::Builder::new().build())
        .build(crate::test_support::isolated_mock_context())
        .expect("mock app build failed");
    let handle = app.handle().clone();

    let mut full_reply = String::new();
    let partial = Arc::new(Mutex::new(String::new()));
    let out = model_step_with_response::<tauri::test::MockRuntime>(
        &handle,
        &probe_request("probe-13"),
        make_response(MIDSTREAM_TOOLCALL_PROBE),
        probe_params_initial(&mut full_reply, &partial),
        &CancelToken::new(),
        StepStrategy::OpenAI,
    )
    .await
    .expect("注册表缺失不得影响流消费（安全降级）");
    assert_eq!(out.text, "查询中");
    assert_eq!(out.tool_calls.len(), 1);
    assert_eq!(full_reply, "查询中");
}
