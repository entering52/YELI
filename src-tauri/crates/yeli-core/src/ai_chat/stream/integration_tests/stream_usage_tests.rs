//! stream_usage_tests.rs — usage 事件契约 + budget 熔断记账钩子（2026-11-02 从
//! stream.rs `mod tests` 搬出（前两个测试逐字未改），并补 model_step 记账端到端；
//! 经 `use super::*` 共享 integration_tests 模块作用域）。

use super::*;

#[test]
fn test_step_usage() {
    let json = serde_json::json!({
        "choices": [{ "delta": {} }],
        "usage": {
            "prompt_tokens": 10,
            "completion_tokens": 20,
            "reasoning_tokens": 5,
            "cache_read_input_tokens": 0,
            "cache_creation_input_tokens": 0
        }
    });
    let mut state = StreamState::new();
    let events = state.step(&json);
    assert!(events.iter().any(|e| matches!(
        e,
        YeliStreamEvent::Usage {
            input_tokens: 10,
            output_tokens: 20,
            ..
        }
    )));
}

#[test]
fn test_step_usage_dedup_storm() {
    // Modelscope 等 provider 流式每 chunk 携带 usage：中间 0/0 帧 + 重复累积帧，
    // 仅最终真值帧应发射 → 事件风暴消除
    let mut state = StreamState::new();
    let count_usage = |events: &[YeliStreamEvent]| {
        events
            .iter()
            .filter(|e| matches!(e, YeliStreamEvent::Usage { .. }))
            .count()
    };
    let chunk = |p: u64, c: u64| {
        serde_json::json!({
            "choices": [{ "delta": { "content": "hi" } }],
            "usage": { "prompt_tokens": p, "completion_tokens": c }
        })
    };

    // 0/0 中间帧 ×100 → 全部静默
    for _ in 0..100 {
        assert_eq!(count_usage(&state.step(&chunk(0, 0))), 0, "0/0 帧必须跳过");
    }
    // 重复累积帧 → 跳过（仅首帧发射）
    let e1 = state.step(&chunk(100, 5));
    assert_eq!(count_usage(&e1), 1, "首帧真实值发射");
    let e2 = state.step(&chunk(100, 5));
    assert_eq!(count_usage(&e2), 0, "相同累积值跳过");
    // 最终真值帧 → 发射
    let e3 = state.step(&chunk(2973, 312));
    let u = e3
        .iter()
        .find_map(|e| match e {
            YeliStreamEvent::Usage {
                input_tokens,
                output_tokens,
                ..
            } => Some((*input_tokens, *output_tokens)),
            _ => None,
        })
        .expect("最终真值帧必须发射");
    assert_eq!(u, (2973, 312));
}

/// budget 熔断记账钩子端到端（2026-11-02 接线新增）：`model_step_with_response`
/// 入口记一步迭代；usage 累积帧只入账**最终帧**——(0,0) 静默帧与中间累积帧
/// (100,5) 不得重复计入 token 账本。
#[tokio::test]
async fn test_model_step_records_budget_ledger() {
    // 账本在 cfg(test) 下是 thread-local（并行 probe 测试的记账互不干扰）
    crate::runtime::budget::test_support::reset_ledger();

    let app = ProbeApp::new();
    let cancel = CancelToken::new();
    let sse_body = concat!(
        r#"data: {"choices":[{"delta":{"content":"hi"}}]}"#,
        "\n\n",
        r#"data: {"usage":{"prompt_tokens":0,"completion_tokens":0}}"#,
        "\n\n",
        r#"data: {"usage":{"prompt_tokens":100,"completion_tokens":5}}"#,
        "\n\n",
        r#"data: {"usage":{"prompt_tokens":2973,"completion_tokens":312}}"#,
        "\n\n",
        "data: [DONE]\n",
    );
    let mut full_reply = String::new();
    let partial = Arc::new(Mutex::new(String::new()));
    let out = model_step_with_response::<tauri::test::MockRuntime>(
        &app.handle,
        &probe_request("rid-budget-ledger"),
        make_response(sse_body),
        probe_params_initial(&mut full_reply, &partial),
        &cancel,
        StepStrategy::OpenAI,
    )
    .await
    .expect("model_step 应成功");
    assert_eq!(out.text, "hi", "前置：正文正常消费");

    let (steps, tokens_in, tokens_out) = crate::runtime::budget::test_support::ledger_snapshot();
    assert_eq!(steps, 1, "一次 model_step 恰好记一步迭代");
    assert_eq!(
        (tokens_in, tokens_out),
        (2973, 312),
        "token 维度只入账最终帧——0/0 静默帧与中间累积帧 (100,5) 不得重复计入"
    );
    crate::runtime::budget::test_support::reset_ledger();
}
