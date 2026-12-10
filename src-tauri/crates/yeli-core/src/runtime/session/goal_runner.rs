// src-tauri/crates/yeli-core/src/runtime/session/goal_runner.rs
// 所属层级：L3 Agent 核心层（runtime 会话层子模块）
// 职责：GoalStep 回合完成 → 结果分类（StepOutcome 判定表、stationarity 输入过滤）→ 喂 GoalEngine 推进，
//       以及心跳泵调用的三个推进/恢复钩子（续下一步、抢占恢复、暂停目标自动恢复）。
//       自 runtime/session.rs 原样拆出（2026-12-09 大文件拆分 Step 1），无行为改动；
//       Session 字段与会话层共用辅助（start_turn / enqueue_goal_report / emit_goal_state 等）经 `super::` 取用。

use super::*;

/// 缺陷 H（realtest3）：GoalStep 回合的超时策略。
/// - Step：Phase 0 语义（600s，task action=wait 豁免——派生长工具合法等待）。
/// - Repair：**硬墙钟**（300s，豁免=false）——修复回合是纯 LLM 分析，不该有
///   长等待；真机上可暂停计时让修复回合卡死了整个回合队列 5 分钟+。
pub(super) fn goal_step_turn_limits(kind: InFlightKind) -> TurnLimits {
    match kind {
        InFlightKind::Repair => {
            TurnLimits::new(None, Some(std::time::Duration::from_secs(300)), false)
        }
        InFlightKind::Step => {
            TurnLimits::new(None, Some(std::time::Duration::from_secs(600)), true)
        }
    }
}

/// 缺陷 H 降级判定（纯函数，测试覆盖）：Repair 回合撞 max_duration 硬墙钟 →
/// 走「目标置为可恢复挂起态 + 释放队列」的降级路径；其余情况一律走既有
/// classify → 修复失败计数 / 3 连败熔断。
pub(super) fn repair_turn_timed_out(
    turn_kind: Option<InFlightKind>,
    outcome_error: Option<&str>,
) -> bool {
    matches!(turn_kind, Some(InFlightKind::Repair))
        && outcome_error.is_some_and(|e| e.contains("max_duration exceeded"))
}

/// GoalStep 回合完成：喂结果给 GoalEngine（迁移自旧 mod.rs，逻辑原样）。
pub(super) async fn handle_goal_step_completed<R: tauri::Runtime>(
    sess: &Arc<Session>,
    app: &AppHandle<R>,
    _turn_id: &str,
    outcome: &TurnOutcome,
    turn_goal_id: Option<&str>,
    turn_kind: Option<InFlightKind>,
) {
    // P0 归属校验：active 已切换 → 丢弃迟到回合结果
    if let Some(turn_goal) = turn_goal_id {
        let active_goal_id = {
            let ge = sess.goal_engine.lock().await;
            ge.active.as_ref().map(|a| a.goal_id.clone())
        };
        if let Some(active_goal) = active_goal_id {
            if turn_goal != active_goal {
                crate::emit_log(
                    app,
                    "warn",
                    "Runtime",
                    &format!(
                        "旧目标 {turn_goal} 的步骤回合结果已丢弃（active 已切换为 {active_goal}）"
                    ),
                );
                return;
            }
        }
    }
    // 缺陷 H（realtest3）降级路径：Repair 分析回合撞 300s 硬墙钟 →
    // 把目标置为**可恢复的挂起态**（FailureBlocked：需要用户指示才能继续，但
    // goal_control resume / UI 可恢复）并立即释放回合队列——绝不无限等待、
    // 也绝不连烧 3 次 300s 修复轮。仅在目标仍处于 Running（未被抢占/取消）
    // 时降级；抢占路径（Preempted）由既有 I2 短路接管。
    if repair_turn_timed_out(turn_kind, outcome.error.as_deref()) {
        if let Some(goal_id) = turn_goal_id.map(|s| s.to_string()) {
            let still_active_running = {
                let ge = sess.goal_engine.lock().await;
                ge.active.as_ref().is_some_and(|a| {
                    a.goal_id == goal_id && matches!(a.status, GoalStatus::Running)
                })
            };
            if still_active_running {
                let msg = "修复回合超时（300 秒硬上限：修复分析不得无限占用回合队列）。\
                           目标已挂起——数据完整，可随时用 goal_control resume 恢复执行。";
                {
                    let mut ge = sess.goal_engine.lock().await;
                    let _ = ge.pause(
                        &goal_id,
                        PauseReason::FailureBlocked,
                        "修复回合超时（Repair timeout，硬墙钟触发）".to_string(),
                    );
                }
                sync_goal_steps_to_todo(sess, app).await;
                emit_goal_state(
                    sess,
                    app,
                    &goal_id,
                    GoalStatus::Paused,
                    None,
                    Some(GoalPauseReasonPayload {
                        pause_reason: "FailureBlocked".into(),
                        message: msg.to_string(),
                    }),
                )
                .await;
                return;
            }
        }
    }
    let todo_signal =
        todo_signal_for_turn_kind(turn_kind, current_step_todo_status(sess, app).await);
    let step_outcome = classify_step_outcome(outcome, todo_signal.as_deref());

    // I1：先记录工具序列（目标 Running 才记录；只读工具不计入）。
    let stationarity = {
        let mut ge = sess.goal_engine.lock().await;
        if outcome.tool_calls.is_empty() {
            None
        } else {
            match ge.active.as_ref() {
                Some(a) if matches!(a.status, GoalStatus::Running) => {
                    let gid = a.goal_id.clone();
                    let mutative = non_readonly_tool_names(&outcome.tool_calls);
                    if mutative.is_empty() {
                        None
                    } else {
                        let hash = hash_tool_sequence(&mutative);
                        Some(ge.record_tool_sequence(&gid, hash))
                    }
                }
                _ => None,
            }
        }
    };
    if let Some(action) = stationarity {
        match action {
            StationarityAction::Stop => {
                sync_goal_steps_to_todo(sess, app).await;
                let (goal_id, title, msg) = {
                    let ge = sess.goal_engine.lock().await;
                    match ge.active.as_ref() {
                        Some(a) => (
                            a.goal_id.clone(),
                            a.title.clone(),
                            a.pause_message.clone().unwrap_or_default(),
                        ),
                        None => return,
                    }
                };
                emit_goal_state(
                    sess,
                    app,
                    &goal_id,
                    GoalStatus::Paused,
                    None,
                    Some(GoalPauseReasonPayload {
                        pause_reason: "FailureBlocked".into(),
                        message: msg.clone(),
                    }),
                )
                .await;
                let result_summary = format!(
                    "目标「{title}」暂停。暂停原因：{msg}\n请向用户汇报暂停情况，并说明可以如何继续（继续重试 / 跳过该步骤 / 调整步骤 / 取消目标）。"
                );
                enqueue_goal_report(
                    sess,
                    app,
                    &GoalReport {
                        goal_id: goal_id.clone(),
                        title,
                        result_summary,
                        pause_reason: Some(PauseReason::FailureBlocked),
                        last_error: None,
                        pause_message: Some(msg),
                    },
                )
                .await;
                return;
            }
            StationarityAction::HardStop => {
                sync_goal_steps_to_todo(sess, app).await;
                let goal_id = {
                    let ge = sess.goal_engine.lock().await;
                    match ge.active.as_ref() {
                        Some(a) => a.goal_id.clone(),
                        None => return,
                    }
                };
                crate::emit_log(
                    app,
                    "error",
                    "Runtime",
                    &format!("stationarity 硬停：目标 {goal_id} 已取消（同工具序列重复 16 次）"),
                );
                emit_goal_state(sess, app, &goal_id, GoalStatus::Cancelled, None, None).await;
                return;
            }
            StationarityAction::Remind => {
                crate::emit_log(
                    app,
                    "warn",
                    "Runtime",
                    "stationarity 提醒：同工具序列重复 8 次，目标可能原地打转",
                );
            }
            StationarityAction::Continue => {}
        }
    }

    let result = {
        let mut ge = sess.goal_engine.lock().await;
        ge.step_turn_done(step_outcome)
    };
    handle_step_result(sess, app, result).await;
}

/// GoalStep 回合结果 → `StepOutcome` 的分类表（纯函数：`handle_goal_step_completed` 的唯一判定）。
///
/// **顺序即语义，勿重排**：
/// 1. 回合级 `error`（provider/网络失败）**或** 被取消/超时 → `turn_error` 失败；
///    error 为 None 时给兜底文案（取消路径不产生 error）。
/// 2. TodoStore 反向信号 `failed` → `todo_signal` 失败（agent 自己 `task action=update` 标的）。
/// 3. TodoStore 正向信号 `completed` → 成功。**先于** llm_reported：显式标记胜过总结措辞。
/// 4. 总结前缀命中「无法完成」类约定 → `llm_reported` 失败（截断 500 字，按 char 取，
///    中文不切半字）。
/// 5. 其余 → 成功（`output` = 整段总结）。
///
/// 缺陷 N（realtest4）：Repair 回合的产出是「修复分析」，不是步骤执行——
/// TodoStore 里当前步骤的 `failed` 是**上一次失败写入的过期信号**，采信它会把
/// 刚跑完的 Repair 回合误判为失败（真机：无失败日志但 verdict 落 failed，
/// AI 被迫再多修一轮）。Step 回合照旧采信（那是本回合动作亲手写的状态）。
/// 纯函数：None 透传（无 todo 查询结果时维持原语义）。
pub(super) fn todo_signal_for_turn_kind(
    turn_kind: Option<InFlightKind>,
    signal: Option<String>,
) -> Option<String> {
    if matches!(turn_kind, Some(InFlightKind::Repair)) {
        return None; // Repair：不采信过期 todo 信号
    }
    signal
}

/// `todo_signal` 为 `None` 的两种情形（TodoStore 未注册 / 当前步骤不在快照里）都按
/// 「无反向信号」处理，落到第 4/5 条——**不得**把「读不到」当成失败或成功标记。
pub(super) fn classify_step_outcome(
    outcome: &TurnOutcome,
    todo_signal: Option<&str>,
) -> StepOutcome {
    if outcome.error.is_some() || outcome.cancelled {
        let msg = outcome
            .error
            .clone()
            .unwrap_or_else(|| "步骤回合被取消或超时".to_string());
        StepOutcome::Failure {
            tool_name: "turn_error".into(),
            error: msg,
        }
    } else if matches!(todo_signal, Some("failed")) {
        StepOutcome::Failure {
            tool_name: "todo_signal".into(),
            error: "agent 在回合内将步骤标记为失败（task action=update status=failed）".into(),
        }
    } else if matches!(todo_signal, Some("completed")) {
        StepOutcome::Success {
            output: outcome.reply_text.clone(),
        }
    } else if crate::session_loop::goal_engine::llm_reported_failure(&outcome.reply_text) {
        StepOutcome::Failure {
            tool_name: "llm_reported".into(),
            error: outcome.reply_text.chars().take(500).collect::<String>(),
        }
    } else {
        StepOutcome::Success {
            output: outcome.reply_text.clone(),
        }
    }
}

/// P0-1 ①：读 TodoStore 当前步骤的 status（agent 回合内 task action=update 反向信号）。
pub(super) async fn current_step_todo_status<R: tauri::Runtime>(
    sess: &Arc<Session>,
    app: &AppHandle<R>,
) -> Option<String> {
    let step_id = {
        let ge = sess.goal_engine.lock().await;
        ge.active
            .as_ref()
            .and_then(|a| a.steps.get(a.current_step_index))
            .map(|s| s.id.clone())
    };
    let step_id = step_id?;
    let store = app.try_state::<TodoStore>()?;
    let snap = store.snapshot().await;
    snap.steps
        .iter()
        .find(|s| s.id == step_id)
        .map(|s| s.status.clone())
}

/// 处理 `step_turn_done` 结果：同步 TodoStore + 完成/暂停时发 goal://state + 入队汇报回合。
pub(super) async fn handle_step_result<R: tauri::Runtime>(
    sess: &Arc<Session>,
    app: &AppHandle<R>,
    result: StepTurnResult,
) {
    match result {
        StepTurnResult::StepDone
        | StepTurnResult::RetryStep { .. }
        | StepTurnResult::RepairNeeded { .. }
        | StepTurnResult::NoProgress => {
            sync_goal_steps_to_todo(sess, app).await;
            // C3 修复：步骤边界落检查点——目标连续跑多步期间崩溃时，
            // 从最近完成的步骤边界续跑，而非回退到上一个 goal 级转移点（idx=0 全重跑）。
            save_goal_checkpoint(sess, app).await;
        }
        StepTurnResult::GoalCompleted { report } => {
            sync_goal_steps_to_todo(sess, app).await;
            let goal_id = report.goal_id.clone();
            emit_goal_state(sess, app, &goal_id, GoalStatus::Completed, None, None).await;
            enqueue_goal_report(sess, app, &report).await;
        }
        StepTurnResult::GoalPaused { report } => {
            sync_goal_steps_to_todo(sess, app).await;
            let goal_id = report.goal_id.clone();
            emit_goal_state(
                sess,
                app,
                &goal_id,
                GoalStatus::Paused,
                None,
                Some(GoalPauseReasonPayload {
                    pause_reason: "FailureBlocked".into(),
                    message: report.pause_message.clone().unwrap_or_default(),
                }),
            )
            .await;
            enqueue_goal_report(sess, app, &report).await;
        }
    }
}

/// 心跳钩子：Active/Running 目标有下一步时发起 GoalStep 回合。
pub(super) async fn maybe_continue_goal<R: tauri::Runtime>(
    sess: &Arc<Session>,
    app: &AppHandle<R>,
    turn_done_tx: &mpsc::Sender<TurnCompletion>,
    running_turn: &mut Option<RunningTurn>,
) -> bool {
    if running_turn.is_some() {
        return false;
    }
    let runnable_goal_id = {
        let ge = sess.goal_engine.lock().await;
        ge.active
            .as_ref()
            .filter(|goal| matches!(goal.status, GoalStatus::Active | GoalStatus::Running))
            .map(|goal| goal.goal_id.clone())
    };
    if let Some(goal_id) = runnable_goal_id {
        if pause_unavailable_cua_goal(sess, app, &goal_id).await {
            return false;
        }
    }
    let spec = {
        let mut ge = sess.goal_engine.lock().await;
        ge.next_turn_spec()
    };
    let Some(spec) = spec else {
        return false;
    };
    let (goal_id, session_id, step_id) = {
        let ge = sess.goal_engine.lock().await;
        match ge.active.as_ref() {
            Some(a) => (
                a.goal_id.clone(),
                a.session_id.clone(),
                // CUA 分支判定用：当前步骤 ID（repair 回合 step_id 恒空 → 不拦截）
                if matches!(spec.kind, InFlightKind::Step) {
                    a.steps
                        .get(a.current_step_index.min(a.steps.len().saturating_sub(1)))
                        .map(|s| s.id.clone())
                } else {
                    None
                },
            ),
            None => return false,
        }
    };
    // CUA 步骤回合：登记过 CUA 计划的步骤不走 LLM，直接驱动桌面操作原子四步
    // （runtime/cua_goal.rs——设计 §3：多步托管挂在 GoalEngine，不另造状态机）。
    if let Some(step_id) = step_id {
        if crate::runtime::cua_goal::is_cua_step(app, &goal_id, &step_id) {
            crate::runtime::cua_goal::start_cua_step_turn(
                sess,
                app,
                turn_done_tx,
                running_turn,
                session_id,
                format!("[CUA] {instruction}", instruction = spec.instruction),
                goal_id,
                step_id,
            )
            .await;
            crate::emit_log(
                app,
                "info",
                "Runtime",
                "CUA GoalStep 回合已启动（驱动器：UIA 感知 + 弹窗确认门）",
            );
            return true;
        }
    }
    // progress：正在执行步骤 N/M（agent-space 面板进度区）
    {
        let progress = {
            let ge = sess.goal_engine.lock().await;
            ge.active.as_ref().map(|a| {
                let idx = a.current_step_index.min(a.steps.len().saturating_sub(1));
                let step_title = a.steps.get(idx).map(|s| s.title.clone());
                let step_title = match spec.kind {
                    InFlightKind::Repair => {
                        Some(format!("[修复] {}", step_title.unwrap_or_default()))
                    }
                    InFlightKind::Step => step_title,
                };
                AgentProgressPayload {
                    kind: "goal_step_start".into(),
                    step_index: Some(idx as u32),
                    step_total: Some(a.steps.len() as u32),
                    step_title,
                    tool_name: None,
                    tool_args: None,
                    goal_title: Some(a.title.clone()),
                    session_id: a.session_id.clone(),
                }
            })
        };
        if let Some(p) = progress {
            let _ = app.emit(EVENT_AGENT_PROGRESS, p);
        }
    }
    let request = TurnInputRequest {
        turn_id: uuid::Uuid::new_v4().to_string(),
        session_id,
        thread_id: Some(sess.thread_id.clone()),
        turn_kind: TurnKind::GoalStep,
        source: TurnSource::GoalStep,
        payload: TurnInputPayload::Instruction {
            user_message: Some(spec.instruction),
            system_prompt_override: None,
        },
        // GoalStep 普通步骤：10min 时长 + task action=wait 等待不计时（派生长工具合法）。
        //
        // 缺陷 H（realtest3）：Repair 分析回合**不得**沿用可暂停计时——真机上
        // 修复回合曾卡死整个回合队列 5 分钟+（用户消息永远排不进来，只能杀进程）。
        // 修复分析是纯 LLM 推理，不派生长等待；给它 300s **硬墙钟**
        //（task_wait_exempt=false，tokio::time::timeout 直接兜底整个回合 future），
        // 超时走 handle_goal_step_completed 的降级路径：目标置为可恢复挂起态
        // 并释放队列，绝不无限等待。决策纯函数化（goal_step_turn_limits），测试覆盖。
        limits: Some(goal_step_turn_limits(spec.kind)),
        created_at_ms: now_ms(),
    };
    start_turn(
        sess,
        app,
        turn_done_tx,
        running_turn,
        request,
        Some(goal_id),
    )
    .await;
    // 标记回合种类（完成侧用于 Repair 超时降级判定；见 handle_goal_step_completed）
    if let Some(rt) = running_turn.as_mut() {
        rt.goal_kind = Some(spec.kind);
    }
    crate::emit_log(
        app,
        "info",
        "Runtime",
        &format!("GoalStep 回合已启动（kind={:?}）", spec.kind),
    );
    true
}

/// 心跳钩子：双 lane 恢复——被用户消息抢占（Preempted，仍在 active 槽）的目标自动恢复。
pub(super) async fn maybe_resume_preempted_active<R: tauri::Runtime>(
    sess: &Arc<Session>,
    app: &AppHandle<R>,
) -> bool {
    let goal_id = {
        let mut ge = sess.goal_engine.lock().await;
        ge.resume_preempted_active()
    };
    let Some(goal_id) = goal_id else {
        return false;
    };
    crate::emit_log(
        app,
        "info",
        "Runtime",
        &format!("被用户消息抢占的目标自动恢复（goal_id={goal_id}）"),
    );
    emit_goal_state(sess, app, &goal_id, GoalStatus::Running, None, None).await;
    true
}

/// 心跳钩子：自动恢复最近暂停的 Preempted 目标（重写 TodoStore plan）。
pub(super) async fn maybe_auto_resume_paused_goal<R: tauri::Runtime>(
    sess: &Arc<Session>,
    app: &AppHandle<R>,
) -> bool {
    let restored = {
        let mut ge = sess.goal_engine.lock().await;
        ge.auto_resume_paused()
    };
    let Some((snapshot, steps)) = restored else {
        return false;
    };
    if let Some(store) = app.try_state::<TodoStore>() {
        store
            .apply(app, |s| {
                s.plan_title = Some(snapshot.title.clone());
                s.plan_goal = Some(snapshot.description.clone());
                s.steps = steps;
            })
            .await;
    }
    crate::emit_log(
        app,
        "info",
        "Runtime",
        &format!("自动恢复被抢占目标（goal_id={}）", snapshot.goal_id),
    );
    emit_goal_state(
        sess,
        app,
        &snapshot.goal_id,
        GoalStatus::Running,
        None,
        None,
    )
    .await;
    true
}

/// 工具名序列指纹（goal 级 stationarity；只哈希工具名）。
pub(super) fn hash_tool_sequence(tool_names: &[String]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for name in tool_names {
        name.hash(&mut hasher);
    }
    hasher.finish()
}

/// P1-3：stationarity 只读工具清单——读/查询类工具不计入「打转」判定。
const STATIONARITY_READONLY_TOOLS: &[&str] =
    &["read", "grep", "glob", "websearch", "skill", "memory"];

/// 过滤只读工具后的工具名序列。
pub(super) fn non_readonly_tool_names(calls: &[String]) -> Vec<String> {
    calls
        .iter()
        .filter(|n| !STATIONARITY_READONLY_TOOLS.contains(&n.as_str()))
        .cloned()
        .collect()
}
