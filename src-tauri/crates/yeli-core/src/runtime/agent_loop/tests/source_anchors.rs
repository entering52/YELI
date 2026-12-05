//! agent_loop 测试 · source_anchors（自原 `agent_loop.rs` 内联 `mod tests` 迁出，测试体逐字未改）。

use super::*;

/// `prod_src` 的**反向自检**：它必须真的既"切得掉测试模块"又"切得进被隐藏的生产项"。
/// 缺了这条，`prod_src` 自己就可能变成一个永远绿的假锚——那比原来更糟（多一层假信心）。
#[test]
fn test_prod_src_actually_truncates() {
    let full = include_str!("../../agent_loop.rs");
    let own = prod_src(full);
    assert!(
        own.len() < full.len(),
        "prod_src 未切掉测试模块 ⇒ 切分逻辑失效（锚会把测试里的字面量一并扫进去）"
    );
    // 这几个生产项**必须**落在切片内——旧切法恰好把它们切掉了
    for sym in [
        "record_doom_signatures",
        "execute_anima_memory_tool",
        "extract_mcp_content",
    ] {
        assert!(
            own.contains(sym),
            "prod_src 切片未覆盖生产项 '{sym}' —— 切分点退化了，依赖它的锚全会变假"
        );
    }
    // 测试模块的独有内容不得在切片内（否则会被自己的字面量误伤）
    assert!(
        !own.contains("fn test_prod_src_actually_truncates"),
        "prod_src 把测试模块也包进来了"
    );
    // 对 stream.rs 同样验一次（那条链的判据①锚依赖它）
    let stream_full = include_str!("../../../ai_chat/stream.rs");
    let stream_prod = prod_src(stream_full);
    assert!(
        stream_prod.len() < stream_full.len(),
        "prod_src 对 stream.rs 未切掉测试模块"
    );
    assert!(
        stream_prod.contains("pub(crate) async fn model_step"),
        "prod_src 对 stream.rs 的切片必须覆盖 model_step —— 否则判据①锚是假的"
    );
}

/// P1-a 回归锚（2026-09-17，用户决策 (a)：接受修复）：**回合级注入必须只调用一次，
/// 且必须在 retry 循环之外**。
///
/// 为什么用源码自扫描而不是行为测试：要驱动「静默回合 + retryable 错误 + 重试」需要
/// 假的 provider 接缝（当前没有），而这条不变式的破坏方式恰恰是「有人在意料之外的
/// 地方又加了一次调用」——那种情况下 `cargo test` 全绿、记忆强化与心境扰动被静默放大
/// 2~4 倍，且偏向负面（mood 负面偏差 α=0.25 > 0.15）。自扫描能立刻拦下。
/// 同型先例：`tools/tool_sweep.rs` 的 `sweep_list_entries_are_actually_driven`。
#[test]
fn test_turn_context_injected_once_outside_retry_loop() {
    const CALL: &str = "prepare_turn_context(&app, &mut request).await";
    // ⚠️ 自扫描必须只扫**生产代码**：`include_str!` 会把本测试模块一并读入，
    // 而 CALL 这个字面量本身就在测试源码里 —— 不过滤就会匹配到自己（本测试首跑即踩）。
    let prod = prod_src;
    // ① 本模块（run_turn_body）内不得再有注入调用——它在每个采样调用上跑一次，
    //    静默回合的重试会重复注入。
    let own = prod(include_str!("../../agent_loop.rs"));
    let own_calls = own.matches(CALL).count();
    assert_eq!(
        own_calls, 0,
        "agent_loop.rs 内不得调用 {CALL}（应在 run_chat_stream_with_retry 内、retry 循环之外）"
    );
    // ② turn.rs 内（即 retry 包装层）恰有一处注入调用。
    let turn = prod(include_str!("../../turn.rs"));
    assert_eq!(
        turn.matches(CALL).count(),
        1,
        "turn.rs 内应恰有一处注入调用（run_chat_stream_with_retry、retry 循环之外）"
    );
    // ③ 上面那处必须出现在 retry 循环之前（`while let Err(e) = &result`）。
    let call_at = turn.find(CALL).expect("已断言存在");
    let loop_at = turn
        .find("while let Err(e) = &result")
        .expect("retry 循环应存在");
    assert!(
        call_at < loop_at,
        "注入必须在 retry 循环**之前**——否则每次重试都会重复注入"
    );
}

/// 刀 2 锚②（**R1 回退判据**）：链② **只投喂首批** errors。
///
/// naive 单循环会把每一批 errors 都喂进 `failure_chain` → `GoalStep → Err` 的触发条件
/// 被静默**放宽**（更多"假失败"打断自主执行），而现有测试**不会红**。
/// 本锚钉死「赋值恰一次 + 在 `first_iteration` 守卫内 + 判定仍在循环结束后恰一次」。
#[test]
fn test_single_loop_records_only_first_batch_errors() {
    let prod = prod_src(include_str!("../../agent_loop.rs"));
    const ASSIGN: &str = "first_batch_tool_errors = tool_errors;";
    assert_eq!(
        prod.matches(ASSIGN).count(),
        1,
        "只应有一处把 tool_errors 交给链②——每批都投喂会静默放宽 GoalStep 失败判定"
    );
    let assign_at = prod.find(ASSIGN).expect("已断言存在");
    let guard_at = prod.find("if first_iteration {").expect("首轮守卫应存在");
    assert!(
        guard_at < assign_at,
        "赋值必须在 `if first_iteration` 守卫内"
    );
    assert_eq!(
        prod.matches("failure_chain.record(").count(),
        1,
        "链② 判定在循环结束后恰一次（勿改成每轮判定）"
    );
    let record_at = prod.find("failure_chain.record(").unwrap();
    let loop_at = prod.find("    loop {").expect("单循环应存在");
    assert!(
        loop_at < record_at,
        "链② 判定必须在单循环**之后**（与原实现同一判定时机）"
    );
}

/// 判据⑥（设计稿 §4.7，2026-09-19 改写）：**curated 回合不得注入任何工具**。
///
/// 原判据写的是「Pure 档下 `prepared.tools` 为空」，但代码里没有 `PreparedTurn`
/// （见设计稿 1b-3 形态裁定）→ 原判据**不可满足**。等价的真实锚点是 `tools_curated`
///（Pure 档落法 = 前端清空 tools + `tools_curated:true`，`ai_chat/types.rs:253`）。
///
/// ⚠️ **不能用行为断言**（这是硬约束，勿再尝试）：`run_turn_body` 之后必然进
/// `send_chat_request`（需真网络）；且 `_tool_router_slot` 的 Drop 守卫在函数结束时
/// 摘除注册表条目 → **curated 与非 curated 在测试里观测到的 `ToolRouterRegistry`
/// 状态相同**（都为空），行为断言区分不了。故只能源码自扫描。
#[test]
fn test_curated_turn_injects_no_tools() {
    let prod = prod_src(include_str!("../../agent_loop.rs"));
    const INJECT: &str = "request.tools.extend(router.model_visible_specs());";
    assert_eq!(
        prod.matches(INJECT).count(),
        1,
        "工具注入应恰有一处（自驱动注入段）"
    );
    let inject_at = prod.find(INJECT).expect("已断言存在");
    let guard_at = prod
        .find("if request.tools_curated")
        .expect("curated 守卫应存在");
    assert!(
        guard_at < inject_at,
        "注入必须在 curated 守卫**之后**（即 else 分支内）——否则 curated 回合会被注入工具"
    );
    // 守卫与注入之间必须恰好是 `{ None } else {`：证明注入落在 else 分支而非无条件执行
    let between = &prod[guard_at..inject_at];
    assert!(
        between.contains("} else {"),
        "注入必须落在 curated 守卫的 else 分支内，实际区间：{}",
        &between[..between.len().min(200)]
    );
}

/// 判据③（设计稿 §4.7）：旧壳函数**不得复现**。
///
/// 判据原文是 `grep -rn "run_feedback_round" src/` → 0 命中。注释里的历史性提及
///（"此前是 X ↔ Y 互递归"、"刀 1 从 X 抽出"）是**有价值的考古信息**，不该为凑
/// grep 计数而删——故收紧为「不得有**定义或调用**」：带括号的 `X(` 只可能是调用，
/// 裸名只出现在反引号包裹的叙述里。若有人把死代码加回来，本锚即红。
#[test]
fn test_deleted_shell_functions_have_no_def_or_call() {
    // ⚠️ 必须用 `prod_src`：旧的 `split("#[cfg(test)]").next()` 在**两个文件上都切错**，
    // 切片只剩前半段（stream.rs 更极端——只剩前 1178 行），锚会变成假绿。
    let sources: [&str; 2] = [
        prod_src(include_str!("../../agent_loop.rs")),
        prod_src(include_str!("../../../ai_chat/stream.rs")),
    ];
    for dead in ["execute_tool_loop", "run_feedback_round"] {
        for s in sources {
            assert!(
                !s.contains(&format!("fn {dead}")),
                "{dead} 不应再有定义（A6 已删除）"
            );
            assert!(
                !s.contains(&format!("{dead}(")),
                "{dead} 不应再有调用（A6 已删除；注释中的历史提及请用反引号包裹的裸名）"
            );
        }
    }
}

/// **判据①（设计稿 §4.7）**：`send_chat_request` 的生产调用点**收敛为 1 处**，
/// 且该处就在 `model_step` 内 —— 这是刀 3（1b-2b）的全部意义。
/// 收敛前是 2 处（初始采样 `run_agent_loop` + 反馈 `feedback_step`）。
///
/// ⚠️ **必须用 `prod_src`**：旧切法（`split("#[cfg(test)]").next()`）在 `stream.rs` 上
/// 只剩**前 1178 行**，而 `send_chat_request` / `stream_response_with_emit` / `model_step`
/// **全在被切掉的那一段里** ⇒ 用旧切法写本锚，**无论有多少调用点都会绿**——
/// 那正是本锚要防的东西，却是它自己的实现方式。已在注释里写死，勿改回。
#[test]
fn test_single_send_chat_request_call_site() {
    let stream_prod = prod_src(include_str!("../../../ai_chat/stream.rs"));
    let agent_prod = prod_src(include_str!("../../agent_loop.rs"));

    // 定义行是 `pub(crate) async fn send_chat_request<R…>`，不含 `send_chat_request(`
    // ⇒ 命中数即调用点数，无需特判
    let hits = stream_prod.matches("send_chat_request(").count();
    assert_eq!(
        hits, 1,
        "stream.rs 生产段应**恰有 1 处** send_chat_request 调用（在 model_step 内）；实为 {hits}"
    );
    assert_eq!(
        agent_prod.matches("send_chat_request(").count(),
        0,
        "agent_loop.rs 生产段不得再直接调用 send_chat_request（应经 model_step）——\
             刀 3 之前此处有 2 处"
    );

    // 那唯一一处必须属于 model_step：取它之前最近的函数定义名
    let at = stream_prod.find("send_chat_request(").expect("已断言存在");
    let owner = stream_prod[..at]
        .rfind("pub(crate) async fn ")
        .expect("调用点之前应有函数定义");
    let name: String = stream_prod[owner + "pub(crate) async fn ".len()..]
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect();
    assert_eq!(
        name, "model_step",
        "唯一那处 send_chat_request 调用必须属于 model_step，实际属于 '{name}'"
    );
}

/// 刀 2 锚③（**R3 回退判据**）：`_tool_router_slot` 的 Drop 守卫必须覆盖整个循环。
///
/// 守卫住在 `run_turn_body`（循环在 `run_agent_loop`）。若有人把守卫挪进更小作用域，
/// **测试不会红**——只会表现为「工具路由失败 / MCP 工具不可见」（请求级 ToolRouter
/// 被提前摘除 → 工具退回旧三级路由）。故用源码扫描钉住位置关系。
#[test]
fn test_tool_router_slot_outlives_loop() {
    let prod = prod_src(include_str!("../../agent_loop.rs"));
    let decl = prod.find("let _tool_router_slot").expect("Drop 守卫应存在");
    let call = prod.find("run_agent_loop(").expect("循环调用应存在");
    assert!(
        decl < call,
        "守卫必须在调用 run_agent_loop **之前**声明，否则不覆盖循环"
    );
    assert!(
            !prod[decl..call].contains("\n}\n"),
            "守卫与循环调用之间不得出现函数结束——否则守卫不覆盖循环（工具会退回旧三级路由，且测试不会红）"
        );
}
