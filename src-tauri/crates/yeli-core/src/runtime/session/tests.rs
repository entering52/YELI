use super::*;

// ── 缺陷 H（realtest3）：Repair 回合硬超时与降级判定（纯函数） ──

/// Repair 回合必须拿到**不可暂停**的硬墙钟——旧值 (600s, exempt=true) 下
/// 修复回合可以靠 task_wait 等待无限续命，卡死整个回合队列（真机缺陷 H）。
#[test]
fn goal_step_turn_limits_repair_gets_hard_wall() {
    let repair = goal_step_turn_limits(InFlightKind::Repair);
    assert_eq!(
        repair.max_duration.map(|d| d.as_secs()),
        Some(300),
        "Repair：300s 硬墙钟"
    );
    assert!(
        !repair.task_wait_exempt,
        "Repair：task_wait 不得豁免计时（硬墙钟，等待也算时）"
    );

    let step = goal_step_turn_limits(InFlightKind::Step);
    assert_eq!(step.max_duration.map(|d| d.as_secs()), Some(600));
    assert!(
        step.task_wait_exempt,
        "Step：保持 Phase 0 语义（派生长工具等待不计时）"
    );
}

/// 只有 Repair 回合的 max_duration 超时才走降级挂起；Step 超时、其他错误、
/// 空错误都不触发（Step 超时仍走既有 classify → 3 连败熔断）。
#[test]
fn repair_timeout_degradation_only_for_repair_max_duration() {
    let timeout_err = Some("turn max_duration exceeded, preserving partial reply");
    assert!(
        repair_turn_timed_out(Some(InFlightKind::Repair), timeout_err),
        "Repair + 硬墙钟超时 → 降级挂起"
    );
    assert!(
        !repair_turn_timed_out(Some(InFlightKind::Step), timeout_err),
        "Step 超时走既有路径（classify → 熔断），不走降级"
    );
    assert!(
        !repair_turn_timed_out(Some(InFlightKind::Repair), Some("provider 5xx")),
        "Repair 的普通错误不走降级（走修复失败计数）"
    );
    assert!(
        !repair_turn_timed_out(Some(InFlightKind::Repair), None),
        "无错误不降级"
    );
    assert!(
        !repair_turn_timed_out(None, timeout_err),
        "非 GoalStep 回合不降级"
    );
}

/// 缺陷 N（realtest4）：Repair 回合不得采信 TodoStore 里**上次失败写入的**
/// 过期 failed 信号——真机表现：Repair 回合无失败日志却被判 failed，
/// AI 被迫再修一轮。Step 回合照旧采信（本回合动作亲手写的状态）。
#[test]
fn repair_turn_ignores_stale_todo_failed_signal() {
    assert_eq!(
        todo_signal_for_turn_kind(Some(InFlightKind::Repair), Some("failed".into())),
        None,
        "Repair：过期 failed 信号必须被丢弃"
    );
    assert_eq!(
        todo_signal_for_turn_kind(Some(InFlightKind::Step), Some("failed".into())),
        Some("failed".into()),
        "Step：failed 信号是本回合动作写的，照旧采信"
    );
    assert_eq!(
        todo_signal_for_turn_kind(Some(InFlightKind::Step), Some("completed".into())),
        Some("completed".into()),
        "Step：completed 正向信号照旧"
    );
    assert_eq!(
        todo_signal_for_turn_kind(None, Some("failed".into())),
        Some("failed".into()),
        "非 goal 回合（kind 未知）维持原语义透传"
    );
    assert_eq!(
        todo_signal_for_turn_kind(Some(InFlightKind::Repair), None),
        None,
        "None 透传"
    );
}

fn out(reply_text: &str, cancelled: bool, error: Option<&str>) -> TurnOutcome {
    TurnOutcome {
        reply_text: reply_text.to_string(),
        tool_calls: vec![],
        cancelled,
        error: error.map(str::to_string),
        warnings: vec![],
    }
}

fn failure(o: TurnOutcome, signal: Option<&str>) -> (String, String) {
    match classify_step_outcome(&o, signal) {
        StepOutcome::Failure { tool_name, error } => (tool_name, error),
        StepOutcome::Success { output } => {
            panic!("期望 Failure，实际 Success({output:?})")
        }
    }
}

fn success(o: TurnOutcome, signal: Option<&str>) -> String {
    match classify_step_outcome(&o, signal) {
        StepOutcome::Success { output } => output,
        StepOutcome::Failure { tool_name, error } => {
            panic!("期望 Success，实际 Failure({tool_name}: {error})")
        }
    }
}

/// 分类表第 1 条：回合级 error 压过一切（包括 agent 已把步骤标 completed、
/// 总结写着「无法完成」）。**未被取消**的那一支必须单独覆盖——
/// provider/网络失败正是生产上最常见的一支，只测 cancelled=true 会漏掉
/// 「条件从 `error.is_some() || cancelled` 被改成只剩 cancelled」这类退化。
#[test]
fn classify_turn_error_beats_every_other_signal() {
    let (tool, err) = failure(
        out("无法完成：目录不存在", false, Some("provider 502")),
        Some("completed"),
    );
    assert_eq!(tool, "turn_error");
    // error 文案原样带上，不被兜底文案替换
    assert_eq!(err, "provider 502");
    // 同时被取消 + 有 error：仍取 error 文案（诊断价值高于兜底文案）
    let (tool2, err2) = failure(
        out("随便什么总结", true, Some("Connection reset by peer")),
        Some("failed"),
    );
    assert_eq!(tool2, "turn_error");
    assert_eq!(err2, "Connection reset by peer");
}

/// 取消路径不产生 error → 给固定兜底文案（drainer 与前端卡片都按这段字展示）。
#[test]
fn classify_cancelled_without_error_uses_fallback_text() {
    let (tool, err) = failure(out("写到一半的回答", true, None), None);
    assert_eq!(tool, "turn_error");
    assert_eq!(err, "步骤回合被取消或超时");
}

/// 第 2 条：TodoStore 的 `failed` 反向信号优先于总结措辞（tool_name 区分来源，
/// 目标 sidecar 的失败指纹按它分桶）。
#[test]
fn classify_todo_failed_signal_beats_llm_wording() {
    let (tool, _) = failure(out("无法完成：缺少依赖", false, None), Some("failed"));
    assert_eq!(tool, "todo_signal");
}

/// 第 3 条：显式 `completed` 标记胜过总结里的失败措辞。
/// 顺序若被重排（先查 llm_reported），本测试立刻红——这是有意钉住的判定优先级。
#[test]
fn classify_todo_completed_beats_failure_wording() {
    let reply = "无法完成：旧路径不存在，已改用新路径完成任务";
    assert_eq!(success(out(reply, false, None), Some("completed")), reply);
}

/// 第 4 条：没有反向信号时，「无法完成」前缀才算失败；`pending`/`in_progress`/None
/// 一律按「无信号」处理（读不到 ≠ 失败，也 ≠ 成功标记）。
#[test]
fn classify_llm_reported_only_without_todo_signal() {
    for signal in [None, Some("pending"), Some("in_progress"), Some("")] {
        let (tool, err) = failure(out("无法完成：目标文件被占用", false, None), signal);
        assert_eq!(tool, "llm_reported", "signal={signal:?}");
        assert_eq!(err, "无法完成：目标文件被占用");
    }
}

/// llm_reported 的 error 进 sidecar/弹窗，截断按 char 取（中文按字节切会 panic）。
#[test]
fn classify_llm_reported_error_truncates_on_char_boundary() {
    let reply = format!("无法完成：{}", "中".repeat(600));
    let (_, err) = failure(out(&reply, false, None), None);
    assert_eq!(err.chars().count(), 500);
    assert_eq!(err, format!("无法完成：{}", "中".repeat(495)));
}

/// 前缀窗口是 30 字（goal_engine::llm_reported_failure 的约定）——
/// 长开场白之后才出现「无法完成」不算失败信号。
#[test]
fn classify_failure_wording_beyond_prefix_window_is_success() {
    let reply = format!("{}无法完成", "先".repeat(40));
    assert_eq!(success(out(&reply, false, None), None), reply);
}

/// 正常总结 → 成功，output 原样回喂（不裁剪、不加前缀）。
#[test]
fn classify_plain_summary_is_success_verbatim() {
    let reply = "已完成：为 3 个视图补齐了亮色变量并跑通 test:db。";
    assert_eq!(success(out(reply, false, None), Some("completed")), reply);
}

// ── stationarity 输入 ──

fn names(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

/// 只读/查询类工具不构成「打转」证据；写与执行类必须计入。
#[test]
fn stationarity_excludes_readonly_and_keeps_mutative() {
    let mixed = names(&[
        "read",
        "grep",
        "glob",
        "websearch",
        "task_list",
        "task_get",
        "task_output",
        "skill",
        "memory",
        "write",
        "bash",
    ]);
    assert_eq!(non_readonly_tool_names(&mixed), names(&["write", "bash"]));
    // 全只读 → 空 → 上层不记录本次序列（stationarity 的 None 分支）
    assert!(non_readonly_tool_names(&names(&["read", "glob"])).is_empty());
}

/// 清单按名字**精确**匹配：MCP/别名前缀（`fs_read`）会被当成改动型工具。
/// 钉住这个已知取向，避免有人「顺手」改成前缀匹配而静默放宽打转判定。
#[test]
fn stationarity_readonly_list_matches_exact_names_only() {
    let kept = non_readonly_tool_names(&names(&["fs_read", "Read", "read_file"]));
    assert_eq!(kept.len(), 3);
}

/// 指纹只看过滤后的序列：只读工具多少不影响判定，顺序影响判定。
#[test]
fn stationarity_hash_ignores_readonly_prefix_but_not_order() {
    let bare = hash_tool_sequence(&names(&["write", "bash"]));
    let padded = hash_tool_sequence(&non_readonly_tool_names(&names(&[
        "read", "write", "grep", "bash",
    ])));
    assert_eq!(bare, padded);
    let reordered = hash_tool_sequence(&names(&["bash", "write"]));
    assert_ne!(bare, reordered, "同一组工具的顺序变化应视为不同序列");
    assert_ne!(bare, hash_tool_sequence(&names(&["write"])));
}

// ── 拆解输出解析 ──

/// 容错范围**只有** markdown 代码围栏（```json 与裸 ```）以及首尾空白。
#[test]
fn decomposition_parses_plain_and_both_fence_shapes() {
    let body = r#"{"steps":[{"title":"盘点现有事件名"},{"title":"补契约锚"}]}"#;
    for text in [
        body.to_string(),
        format!("```json\n{body}\n```"),
        format!("```\n  {body}\n```"),
    ] {
        let steps = parse_decomposition_steps(&text)
            .unwrap_or_else(|e| panic!("{text:?} 应解析成功，得到: {e}"));
        assert_eq!(steps.len(), 2);
    }
}

/// 围栏前带散文（「好的，步骤如下：」）不在容错范围内 → 明确报错而非静默截取。
#[test]
fn decomposition_rejects_prose_before_the_fence() {
    let e =
        parse_decomposition_steps("好的，步骤如下：\n```json\n{\"steps\":[]}\n```").unwrap_err();
    assert!(e.contains("不是合法 JSON"), "报错应说明解析失败: {e}");
}

/// order 从 0 递增、status 恒 pending、id 互不相同（TodoStore 与 sidecar 都按 id 寻址）。
#[test]
fn decomposition_assigns_order_pending_and_unique_ids() {
    let steps =
        parse_decomposition_steps(r#"{"steps":[{"title":"甲"},{"title":"乙"},{"title":"丙"}]}"#)
            .unwrap();
    let orders: Vec<u32> = steps.iter().map(|s| s.order).collect();
    assert_eq!(orders, vec![0, 1, 2]);
    assert!(steps.iter().all(|s| s.status == "pending"));
    assert!(steps
        .iter()
        .all(|s| s.exec_task_id.is_none() && s.output.is_none()));
    let mut ids: Vec<&str> = steps.iter().map(|s| s.id.as_str()).collect();
    ids.sort_unstable();
    let before = ids.len();
    ids.dedup();
    assert_eq!(ids.len(), before, "步骤 id 必须唯一");
}

/// 畸形输出都要给出**可回喂给拆解模型**的中文错误（重试提示直接拼这些字）。
#[test]
fn decomposition_rejects_missing_or_malformed_steps() {
    let too_many = format!(
        "{{\"steps\":[{}]}}",
        (0..=crate::session_loop::goal_engine::MAX_GOAL_STEPS)
            .map(|i| format!("{{\"title\":\"步骤{i}\"}}"))
            .collect::<Vec<_>>()
            .join(",")
    );
    let cases: &[(&str, &str)] = &[
        (r#"{"plan":[]}"#, "steps"),
        (r#"{"steps":{}}"#, "steps"),
        (r#"{"steps":[{"name":"缺 title"}]}"#, "第 1 个"),
        (r#"{"steps":[]}"#, "没有步骤"),
        (r#"{"steps":[{"title":"   "}]}"#, "标题为空"),
        (&too_many, "超过上限"),
    ];
    for (text, needle) in cases {
        let e = parse_decomposition_steps(text).unwrap_err();
        assert!(
            e.contains(needle),
            "{text} 的错误应包含 {needle:?}，实际: {e}"
        );
    }
}

// ── 输入队列 ──

fn input(turn_id: &str) -> TurnInputRequest {
    TurnInputRequest {
        turn_id: turn_id.to_string(),
        session_id: "s-1".to_string(),
        thread_id: Some("t-1".to_string()),
        turn_kind: TurnKind::Normal,
        source: TurnSource::UserMessage,
        payload: TurnInputPayload::Instruction {
            user_message: Some(turn_id.to_string()),
            system_prompt_override: None,
        },
        limits: None,
        created_at_ms: 0,
    }
}

fn ids(q: &InputQueue) -> Vec<String> {
    q.queue.iter().map(|i| i.request.turn_id.clone()).collect()
}

/// 高优先插队、同优先 FIFO；pop_front 的出队序即调度序。
#[test]
fn queue_orders_by_priority_then_fifo() {
    let mut q = InputQueue::default();
    assert!(q.is_empty());
    q.enqueue(PRIORITY_NOTIFICATION, input("n-1"));
    q.enqueue(PRIORITY_USER, input("u-1"));
    q.enqueue(PRIORITY_GOAL_REPORT, input("g-1"));
    q.enqueue(PRIORITY_NOTIFICATION, input("n-2"));
    assert!(!q.is_empty());
    let order: Vec<String> = std::iter::from_fn(|| q.pop_front().map(|r| r.turn_id)).collect();
    assert_eq!(order, ["u-1", "g-1", "n-1", "n-2"]);
}

/// 队满且全是 priority 0（用户消息**与 goal 汇报同层**）→ 拒绝入队，
/// 而不是悄悄丢掉一条汇报（`PRIORITY_GOAL_REPORT == PRIORITY_USER` 的连带后果）。
#[test]
fn queue_refuses_overflow_when_only_priority_zero_items() {
    let mut q = InputQueue::default();
    for i in 0..MAX_INPUT_ITEMS {
        let p = if i % 2 == 0 {
            PRIORITY_USER
        } else {
            PRIORITY_GOAL_REPORT
        };
        assert!(q.enqueue(p, input(&format!("i-{i}"))));
    }
    assert!(
        !q.enqueue(PRIORITY_NOTIFICATION, input("late")),
        "全 0 级时不得挤出任何项"
    );
    assert_eq!(q.queue.len(), MAX_INPUT_ITEMS);
}

/// 溢出只牺牲非用户项，且牺牲的是**最早入队**的那一条通知。
#[test]
fn queue_overflow_evicts_oldest_low_priority_not_user() {
    let mut q = InputQueue::default();
    for i in 0..45 {
        q.enqueue(PRIORITY_USER, input(&format!("u-{i}")));
    }
    for i in 0..5 {
        q.enqueue(PRIORITY_NOTIFICATION, input(&format!("n-{i}")));
    }
    assert_eq!(q.queue.len(), MAX_INPUT_ITEMS);
    assert!(q.enqueue(PRIORITY_NOTIFICATION, input("n-new")));
    assert_eq!(q.queue.len(), MAX_INPUT_ITEMS, "入队后仍受上限约束");
    let got = ids(&q);
    assert!(!got.contains(&"n-0".to_string()), "最老的通知应被牺牲");
    assert!(got.contains(&"n-new".to_string()));
    assert_eq!(
        got.iter().filter(|id| id.starts_with("u-")).count(),
        45,
        "用户消息一条不少"
    );
}

/// 按 turn_id 取消：返回命中数、去重全清、其余保持原序（双 lane 抢占路径依赖此语义）。
#[test]
fn queue_cancel_by_turn_id_is_targeted() {
    let mut q = InputQueue::default();
    q.enqueue(PRIORITY_USER, input("u-1"));
    q.enqueue(PRIORITY_USER, input("dup"));
    q.enqueue(PRIORITY_NOTIFICATION, input("n-1"));
    q.enqueue(PRIORITY_USER, input("dup"));
    assert_eq!(q.cancel_by_turn_id("dup"), 2);
    assert_eq!(q.cancel_by_turn_id("nope"), 0);
    let order: Vec<String> = std::iter::from_fn(|| q.pop_front().map(|r| r.turn_id)).collect();
    assert_eq!(order, ["u-1", "n-1"]);
}

/// 旧 `TurnInput` → `TurnInputRequest`：thread_id 由 Session 注入、limits 原样搬运、
/// 无 ChatRequest 时走 Instruction 分支（隐藏汇报 / 目标回合的合成输入）。
#[test]
fn legacy_turn_maps_to_instruction_payload() {
    let limits = TurnLimits::new(Some(3), Some(Duration::from_secs(60)), false);
    let legacy = TurnInput {
        turn_id: "t-9".into(),
        session_id: "s-9".into(),
        turn_kind: TurnKind::GoalCompletionReport,
        source: TurnSource::GoalCompletion,
        user_message: Some("用户原话".into()),
        system_prompt_override: Some("模板".into()),
        turn_limits: Some(limits.clone()),
        request: None,
    };
    let req = from_legacy_turn(legacy, &"thread-1".to_string());
    assert_eq!(req.turn_id, "t-9");
    assert_eq!(req.session_id, "s-9");
    assert_eq!(req.thread_id.as_deref(), Some("thread-1"));
    assert_eq!(req.turn_kind, TurnKind::GoalCompletionReport);
    assert_eq!(req.limits, Some(limits));
    match req.payload {
        TurnInputPayload::Instruction {
            user_message,
            system_prompt_override,
        } => {
            assert_eq!(user_message.as_deref(), Some("用户原话"));
            assert_eq!(system_prompt_override.as_deref(), Some("模板"));
        }
        other => panic!("期望 Instruction 分支，实际 {other:?}"),
    }
    assert!(req.created_at_ms > 0, "created_at_ms 由 now_ms() 填充");
}
