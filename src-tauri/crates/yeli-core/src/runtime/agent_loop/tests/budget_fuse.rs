//! agent_loop/tests/budget_fuse.rs — 执行熔断（预算维度）契约测试。
//!
//! 2026-11-02 从 stream/agent_loop 接线时建立：前两个测试原在 agent_loop.rs
//! `mod tests` 内（搬出为接线腾 file-size 棘轮行数，调用点补 `budget_note` 参数），
//! 其后为 budget.rs 的新增契约。`use super::*` 共享 agent_loop 测试模块作用域
//! （make_request / tool_def / mock_app）。

use super::*;
use crate::runtime::budget;
// 账本在 cfg(test) 下是 thread-local：并行测试（含 probe 差分测试经
// model_step_with_response 的记账）天然隔离，无需跨测试锁。

/// 刀 2 锚①：反馈请求构造的轮次语义。
///
/// 原 `run_feedback_round` 的内联段（消息装配 + 轮次预算 + 收尾轮）抽出为**纯函数**
/// `build_feedback_request` 后，可直接断言——不必经真网络。
#[test]
fn test_build_feedback_request_round_and_exhaustion() {
    let mut req = make_request(vec![tool_def("read", DangerLevel::Safe)]);
    req.round = 3;
    let assistant = ChatMessage {
        role: "assistant".into(),
        content: "{}".into(),
    };
    let results = vec![("c1".to_string(), "read".to_string(), "ok".to_string())];

    // 正常轮：round 落到 next_request、工具保留、末条注入批完成提示 + doom 警告
    let next = build_feedback_request(
        &req,
        &assistant,
        &results,
        Some("⟨doom⟩"),
        4,
        5,
        false,
        None,
    );
    assert_eq!(next.round, 4, "round 必须由调用方传入并落到 next_request");
    assert!(!next.tools.is_empty(), "非收尾轮必须保留工具");
    assert_eq!(
        next.messages.len(),
        req.messages.len() + 2,
        "assistant + 1 条工具结果"
    );
    let last = next.messages.last().expect("应有工具结果消息");
    assert!(
        last.content.contains("本批 1 个工具全部执行完毕"),
        "末条应带批完成提示：{}",
        last.content
    );
    assert!(last.content.contains("⟨doom⟩"), "doom 警告应注入末条");
    assert!(
        !last.content.contains("已达最大工具轮次上限"),
        "非收尾轮不得注入收尾指令"
    );

    // 收尾轮：工具清空（模型无从调用）+ 收尾指令 + 不注入 doom（原语义）
    let exh = build_feedback_request(&req, &assistant, &results, Some("⟨doom⟩"), 6, 5, true, None);
    assert!(exh.tools.is_empty(), "收尾轮必须清空工具");
    let last = exh.messages.last().unwrap();
    assert!(
        last.content.contains("已达最大工具轮次上限（5 轮）"),
        "收尾轮应带收尾指令：{}",
        last.content
    );
    assert!(
        !last.content.contains("⟨doom⟩"),
        "收尾轮不注入 doom 警告（原语义）"
    );
}

/// 刀 3b 锚①：`build_feedback_request` **必须保持 `request_id` 不变**。
///
/// 为什么需要：刀 3b 去掉了 `feedback_step` 的 `original_request` 形参——旧实现把它单独
/// 传给消费者**只为取 `request_id`**（用于 emit 信封 `StreamEventEnvelope::with_request_id`
/// 与 `TurnPartsRegistry` 的键）。切换成 `next_request` 后，若 `build_feedback_request`
/// 哪天开始改写 `request_id`（比如改成"反馈轮以新 id 发出"），**所有反馈轮的流事件会
/// 挂到错误的 request_id 上**：前端按 turn_id 过滤会整段丢弃（限制#46），
/// `TurnPartsRegistry` 的落库素材也会写进错误的键。
/// 该行为在测试里**此前没有任何断言**（原测试只查 round/工具/末条文本）。
#[test]
fn test_build_feedback_request_preserves_request_id() {
    let mut req = make_request(vec![tool_def("read", DangerLevel::Safe)]);
    // 用一个可辨识的 id，避免"两边都空串"造成的假绿
    req.request_id = "rid-feedback-anchor".into();
    let assistant = ChatMessage {
        role: "assistant".into(),
        content: "{}".into(),
    };
    let results = vec![("c1".to_string(), "read".to_string(), "ok".to_string())];

    // 正常轮与收尾轮都必须保 id（收尾轮清了 tools，走的是另一条分支）
    let normal = build_feedback_request(&req, &assistant, &results, None, 4, 5, false, None);
    assert_eq!(
        normal.request_id, req.request_id,
        "反馈轮请求的 request_id 必须与原始请求逐字节相同——\
         它是 emit 信封与 TurnPartsRegistry 的键，改了会让反馈轮事件挂到错误回合"
    );
    let exhausted = build_feedback_request(&req, &assistant, &results, None, 6, 5, true, None);
    assert_eq!(
        exhausted.request_id, req.request_id,
        "收尾轮同样不得改写 request_id"
    );
    assert_eq!(normal.session_id, req.session_id, "session_id 亦不得改写");
}

/// 预算熔断：budget_note 完整替换轮次收尾文案（同格式但说明迭代/token 维度），
/// 工具照旧清空（收敛语义不因熔断维度不同而变）。
#[test]
fn test_build_feedback_request_budget_note_replaces_round_text() {
    let mut req = make_request(vec![tool_def("read", DangerLevel::Safe)]);
    req.round = 3;
    let assistant = ChatMessage {
        role: "assistant".into(),
        content: "{}".into(),
    };
    let results = vec![("c1".to_string(), "read".to_string(), "ok".to_string())];
    let stop = budget::BudgetStop {
        kind: budget::BudgetStopKind::Tokens,
        used: 12_345,
        limit: 10_000,
    };
    let note = budget::summary_instruction(&stop);

    let exh = build_feedback_request(&req, &assistant, &results, None, 4, 500, true, Some(&note));
    assert!(exh.tools.is_empty(), "预算熔断收尾轮必须清空工具");
    let last = exh.messages.last().unwrap();
    assert!(
        last.content.contains("已达 token 预算上限"),
        "budget_note 应替换轮次文案：{}",
        last.content
    );
    assert!(
        last.content.contains("①目前已完成的工作"),
        "budget_note 必须保留 ①②③ 总结指令格式"
    );
    assert!(
        !last.content.contains("已达最大工具轮次上限"),
        "预算维度耗尽时不得再出现轮次文案（两者并存会互相矛盾）"
    );
}

/// 纯函数：0 / 未配置 = 不设限（0 是误配不是"立即熔断"）。
#[test]
fn test_resolve_limits_zero_means_unlimited() {
    let none = budget::resolve_limits(None, None);
    assert!(none.max_iterations.is_none() && none.token_budget.is_none());

    let zero = budget::resolve_limits(Some(0), Some(0));
    assert!(
        zero.max_iterations.is_none() && zero.token_budget.is_none(),
        "0 必须视为未配置——否则一次误配把助手永久打死"
    );

    let ok = budget::resolve_limits(Some(100), Some(50_000));
    assert_eq!(ok.max_iterations, Some(100));
    assert_eq!(ok.token_budget, Some(50_000));
}

/// 账本累计语义：record_step / record_usage 累加，reset 归零。
#[test]
fn test_ledger_accumulates_and_resets() {
    budget::test_support::reset_ledger();
    budget::record_step();
    budget::record_step();
    budget::record_usage(100, 5);
    // Modelscope 类多帧累积：同一请求只应入账**最终帧**一次（由调用方保证，
    // 这里验证的是账本侧「多次入账即多次累加」的基础语义）
    budget::record_usage(2973, 312);
    assert_eq!(
        budget::test_support::ledger_snapshot(),
        (2, 100 + 2973, 5 + 312),
        "steps 与 tokens 必须各自累加"
    );
    budget::test_support::reset_ledger();
    assert_eq!(budget::test_support::ledger_snapshot(), (0, 0, 0));
}

/// 判定边界：used == limit 即熔断（最后一次调用允许发生，下一次被拦）；
/// tokens 维度按 in+out 合计；迭代维度优先上报。
#[test]
fn test_stop_reason_pure_boundaries() {
    let limits = budget::resolve_limits(Some(3), Some(1_000));

    // 未达限
    assert!(budget::test_support::stop_reason_pure(&limits, (2, 400, 400)).is_none());
    // 迭代恰好达限（==）→ 熔断
    let stop = budget::test_support::stop_reason_pure(&limits, (3, 0, 0))
        .expect("steps == limit 必须熔断");
    assert_eq!(stop.kind, budget::BudgetStopKind::Iterations);
    assert_eq!((stop.used, stop.limit), (3, 3));
    // token 合计恰好达限 → 熔断（in+out 分开都不够）
    let stop = budget::test_support::stop_reason_pure(&limits, (1, 600, 400))
        .expect("in+out == limit 必须熔断");
    assert_eq!(stop.kind, budget::BudgetStopKind::Tokens);
    assert_eq!((stop.used, stop.limit), (1_000, 1_000));
    // 双维度同时达限 → 迭代优先（确定性上报）
    let stop = budget::test_support::stop_reason_pure(&limits, (3, 600, 400)).unwrap();
    assert_eq!(stop.kind, budget::BudgetStopKind::Iterations);
    // 单维度配置
    let tokens_only = budget::resolve_limits(None, Some(10));
    assert!(budget::test_support::stop_reason_pure(&tokens_only, (9_999, 5, 0)).is_none());
    assert!(budget::test_support::stop_reason_pure(&tokens_only, (0, 5, 5)).is_some());
}

/// 全链路：stop_reason 经 ConfigManager 读配置（ai.tool.maxIterations / tokenBudget）
/// 对照进程级账本。mock_app 注册了真实 ConfigManager（store 每次清空 → 无键 = 不设限）。
#[test]
fn test_stop_reason_reads_config() {
    let (_app, handle, _store_lock) = mock_app();
    budget::test_support::reset_ledger();

    // 无配置（mock store 清空）→ 不熔断
    budget::test_support::force_ledger(1_000_000, 1_000_000, 1_000_000);
    assert!(
        budget::stop_reason(&handle).is_none(),
        "未配置预算时账本再大也不得熔断"
    );

    // 迭代维度经配置生效
    handle
        .state::<crate::config::ConfigManager<tauri::test::MockRuntime>>()
        .set("ai.tool.maxIterations", 42u32)
        .unwrap();
    budget::test_support::force_ledger(42, 0, 0);
    let stop = budget::stop_reason(&handle).expect("配置 42 步、账本 42 步必须熔断");
    assert_eq!(stop.kind, budget::BudgetStopKind::Iterations);
    assert_eq!((stop.used, stop.limit), (42, 42));
    budget::test_support::force_ledger(41, 0, 0);
    assert!(budget::stop_reason(&handle).is_none(), "41 < 42 不得熔断");

    // token 维度经配置生效（in+out 合计）
    handle
        .state::<crate::config::ConfigManager<tauri::test::MockRuntime>>()
        .set("ai.tool.tokenBudget", 100u32)
        .unwrap();
    budget::test_support::force_ledger(0, 60, 40);
    let stop = budget::stop_reason(&handle).expect("60+40 = 100 必须熔断");
    assert_eq!(stop.kind, budget::BudgetStopKind::Tokens);

    // 0 = 误配 = 不设限
    handle
        .state::<crate::config::ConfigManager<tauri::test::MockRuntime>>()
        .set("ai.tool.maxIterations", 0u32)
        .unwrap();
    handle
        .state::<crate::config::ConfigManager<tauri::test::MockRuntime>>()
        .set("ai.tool.tokenBudget", 0u32)
        .unwrap();
    budget::test_support::force_ledger(1_000_000, 1_000_000, 1_000_000);
    assert!(
        budget::stop_reason(&handle).is_none(),
        "0 必须视为未配置，不得把助手打死"
    );
    budget::test_support::reset_ledger();
}

/// 收尾指令文案：必须包含「为什么停」与「怎么恢复」（可操作的调整指引）。
#[test]
fn test_summary_instruction_is_actionable() {
    for (kind, needle) in [
        (budget::BudgetStopKind::Iterations, "迭代上限"),
        (budget::BudgetStopKind::Tokens, "token 预算上限"),
    ] {
        let stop = budget::BudgetStop {
            kind,
            used: 7,
            limit: 5,
        };
        let text = budget::summary_instruction(&stop);
        assert!(
            text.starts_with("\n\n【系统提示】"),
            "与轮次文案同格式（前缀）"
        );
        assert!(text.contains(needle), "必须说明维度：{text}");
        assert!(
            text.contains("所有工具现已禁用"),
            "必须告知工具已禁用：{text}"
        );
        assert!(text.contains("①"), "必须带 ①②③ 总结指令：{text}");
        assert!(text.contains("调高"), "必须给可操作的恢复指引：{text}");
    }
}
