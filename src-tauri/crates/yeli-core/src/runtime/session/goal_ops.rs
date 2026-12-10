// src-tauri/crates/yeli-core/src/runtime/session/goal_ops.rs
// 所属层级：L3 Agent 核心层（runtime 会话层子模块）
// 职责：Goal 用户控制面（Op::Goal 分发、确认/改步骤/取消/暂停/恢复/跳步、用户消息抢占）
//       + 任务拆解（非流式拆解请求构建、spawn、输出解析）。
//       自 runtime/session.rs 原样拆出（2026-12-09 大文件拆分 Step 1），无行为改动；
//       Session 字段与会话层共用辅助（emit_goal_state / sync_goal_steps_to_todo / start_turn 等）经 `super::` 取用。

use super::*;

// ──────────────────────────────────────────────
// L2 GoalEngine：命令处理 + 心跳钩子（迁移自旧 mod.rs，逻辑原样）
// ──────────────────────────────────────────────

/// Goal Op 分发（对应旧 handle_event 的 goal 变体臂）。
pub(super) async fn handle_goal_op<R: tauri::Runtime>(
    sess: &Arc<Session>,
    app: &AppHandle<R>,
    running_turn: &mut Option<RunningTurn>,
    goal_op: GoalOp,
) {
    match goal_op {
        GoalOp::Confirm {
            goal_id,
            goal,
            session_id,
        } => {
            handle_goal_confirm(sess, app, running_turn, &goal_id, &goal, &session_id, true).await;
        }
        GoalOp::ConfirmWithSteps {
            goal_id,
            goal,
            session_id,
            steps,
        } => {
            // 直建路径（desktop_task 工具，Phase 1 第二批）：跳过 LLM 拆解——
            // 步骤由调用方给定；确认后立即 auto_start（泵随回合结束驱动）。
            handle_goal_confirm(sess, app, running_turn, &goal_id, &goal, &session_id, false).await;
            handle_goal_confirm_steps(sess, app, &goal_id, Some(steps), true).await;
        }
        GoalOp::ConfirmSteps {
            goal_id,
            steps,
            auto_start,
        } => {
            handle_goal_confirm_steps(sess, app, &goal_id, steps, auto_start).await;
        }
        GoalOp::Cancel { goal_id } => {
            handle_goal_cancel(sess, app, running_turn, &goal_id).await;
        }
        GoalOp::Pause { goal_id } => {
            handle_goal_pause(sess, app, running_turn, &goal_id, None).await;
        }
        GoalOp::Resume { goal_id } => {
            handle_goal_resume(sess, app, &goal_id, None).await;
        }
        GoalOp::Control {
            action,
            goal_id,
            step_id: _step_id,
            reason,
        } => match action {
            GoalControlAction::Resume => {
                handle_goal_resume(sess, app, &goal_id, reason).await;
            }
            GoalControlAction::Pause => {
                handle_goal_pause(sess, app, running_turn, &goal_id, reason).await;
            }
            GoalControlAction::Cancel => {
                handle_goal_cancel(sess, app, running_turn, &goal_id).await;
            }
            GoalControlAction::SkipStep => {
                handle_goal_skip_step(sess, app, &goal_id).await;
            }
        },
        GoalOp::DecompositionReady { goal_id, steps } => {
            // 拆解成功：暂存待确认步骤 + 广播 goal://decomposition
            let emit = {
                let mut ge = sess.goal_engine.lock().await;
                match ge.apply_decomposition(&goal_id, steps) {
                    Ok(()) => {
                        let active = ge.active.as_ref();
                        let goal_text = active
                            .filter(|a| a.goal_id == goal_id)
                            .map(|a| a.description.clone())
                            .unwrap_or_default();
                        let steps_wire: Vec<GoalDecompStepWire> = active
                            .filter(|a| a.goal_id == goal_id)
                            .and_then(|a| a.pending_steps.as_ref())
                            .map(|s| {
                                s.iter()
                                    .map(|st| GoalDecompStepWire {
                                        id: st.id.clone(),
                                        title: st.title.clone(),
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        Some((goal_id.clone(), goal_text, steps_wire))
                    }
                    Err(e) => {
                        crate::emit_log(
                            app,
                            "warn",
                            "Runtime",
                            &format!("拆解结果被拒绝（goal_id={goal_id}）: {e}"),
                        );
                        None
                    }
                }
            };
            if let Some((goal_id, goal_text, steps_wire)) = emit {
                let _ = app.emit(
                    EVENT_GOAL_DECOMPOSITION,
                    GoalDecompositionPayload {
                        goal_id,
                        goal: goal_text,
                        steps: steps_wire,
                    },
                );
            }
        }
        GoalOp::DecompositionFailed { goal_id, error } => {
            crate::emit_log(
                app,
                "error",
                "Runtime",
                &format!("目标拆解失败（goal_id={goal_id}）: {error}"),
            );
            // 目标作废：仅当仍是最新活跃目标时取消（若已被新目标抢占则不动新目标）
            let should_cancel = {
                let mut ge = sess.goal_engine.lock().await;
                let matches = ge
                    .active
                    .as_ref()
                    .map(|a| a.goal_id == goal_id && a.status == GoalStatus::Active)
                    .unwrap_or(false);
                if matches {
                    let _ = ge.cancel(&goal_id);
                }
                matches
            };
            if should_cancel {
                emit_goal_state(sess, app, &goal_id, GoalStatus::Cancelled, None, None).await;
            }
        }
    }
}

/// goal_confirm：创建目标（有活跃目标则快照压栈 Preempted）→ 触发非流式拆解。
/// `decompose=false` 为直建路径（desktop_task 工具）：跳过 LLM 拆解，
/// 步骤由调用方随后经 ConfirmSteps 给定。
pub(super) async fn handle_goal_confirm<R: tauri::Runtime>(
    sess: &Arc<Session>,
    app: &AppHandle<R>,
    running_turn: &mut Option<RunningTurn>,
    goal_id: &str,
    goal: &str,
    session_id: &str,
    decompose: bool,
) {
    if pause_unavailable_cua_goal(sess, app, goal_id).await {
        return;
    }
    let current_steps = if let Some(store) = app.try_state::<TodoStore>() {
        store.snapshot().await.steps
    } else {
        Vec::new()
    };
    // 旧目标 goal_id（压栈前取——confirm_goal 之后 active 已切换）
    let old_goal_id = {
        let ge = sess.goal_engine.lock().await;
        ge.active.as_ref().map(|a| a.goal_id.clone())
    };
    let preempted = {
        let mut ge = sess.goal_engine.lock().await;
        ge.confirm_goal(goal_id, session_id, goal, goal, current_steps)
    };
    if let Some(rt) = running_turn.as_ref() {
        if let Some(old) = old_goal_id {
            if rt.goal_id.as_deref() == Some(old.as_str()) {
                rt.cancel.cancel();
                crate::emit_log(
                    app,
                    "info",
                    "Runtime",
                    &format!("新目标确认：已取消旧目标 {old} 的运行中步骤回合"),
                );
            }
        }
    }
    if preempted {
        crate::emit_log(
            app,
            "info",
            "Runtime",
            "新目标发起，旧目标自动暂停压栈（Preempted）",
        );
    }
    if decompose {
        crate::emit_log(
            app,
            "info",
            "Runtime",
            &format!("目标已确认（goal_id={goal_id}），触发拆解"),
        );
        emit_goal_state(sess, app, goal_id, GoalStatus::Active, None, None).await;
        spawn_decomposition(
            app.clone(),
            sess.op_sender(),
            goal_id.to_string(),
            goal.to_string(),
        );
    } else {
        // 直建路径：不拆解、不广播 Active（紧随其后的 ConfirmSteps 会
        // 广播 Running）；步骤由调用方给定。
        crate::emit_log(
            app,
            "info",
            "Runtime",
            &format!("目标已直建（goal_id={goal_id}，跳过 LLM 拆解）"),
        );
    }
}

/// goal_confirm_steps：校验 → 写 TodoStore plan → Active/Running。
pub(super) async fn handle_goal_confirm_steps<R: tauri::Runtime>(
    sess: &Arc<Session>,
    app: &AppHandle<R>,
    goal_id: &str,
    steps: Option<Vec<TodoItem>>,
    auto_start: bool,
) {
    if pause_unavailable_cua_goal(sess, app, goal_id).await {
        return;
    }
    let plan = {
        let mut ge = sess.goal_engine.lock().await;
        match ge.confirm_steps(goal_id, steps, auto_start) {
            Ok(final_steps) => {
                let (title, description) = ge
                    .active
                    .as_ref()
                    .map(|a| (a.title.clone(), a.description.clone()))
                    .unwrap_or_default();
                Some((final_steps, title, description))
            }
            Err(e) => {
                crate::emit_log(
                    app,
                    "warn",
                    "Runtime",
                    &format!("goal_confirm_steps 被拒绝（goal_id={goal_id}）: {e}"),
                );
                None
            }
        }
    };
    let Some((final_steps, title, description)) = plan else {
        return;
    };
    if let Some(store) = app.try_state::<TodoStore>() {
        store
            .apply(app, |s| {
                s.plan_title = Some(title);
                s.plan_goal = Some(description);
                s.steps = final_steps;
            })
            .await;
    }
    let status = if auto_start {
        GoalStatus::Running
    } else {
        GoalStatus::Active
    };
    crate::emit_log(
        app,
        "info",
        "Runtime",
        &format!("目标计划已写入 TodoStore（goal_id={goal_id} auto_start={auto_start}）"),
    );
    emit_goal_state(sess, app, goal_id, status, None, None).await;
}

/// goal_cancel：取消目标 + 中断运行中 GoalStep 回合（用户主动取消不生成汇报回合）。
pub(super) async fn handle_goal_cancel<R: tauri::Runtime>(
    sess: &Arc<Session>,
    app: &AppHandle<R>,
    running_turn: &mut Option<RunningTurn>,
    goal_id: &str,
) {
    let cancelled = {
        let mut ge = sess.goal_engine.lock().await;
        match ge.cancel(goal_id) {
            Ok(()) => true,
            Err(e) => {
                crate::emit_log(
                    app,
                    "warn",
                    "Runtime",
                    &format!("goal_cancel 失败（goal_id={goal_id}）: {e}"),
                );
                false
            }
        }
    };
    if cancelled {
        if let Some(rt) = running_turn.as_ref() {
            if rt.goal_id.as_deref() == Some(goal_id) {
                rt.cancel.cancel();
                crate::emit_log(
                    app,
                    "info",
                    "Runtime",
                    &format!("已中断运行中的 GoalStep 回合（goal_id={goal_id}）"),
                );
            }
        }
        sync_goal_steps_to_todo(sess, app).await;
        emit_goal_state(sess, app, goal_id, GoalStatus::Cancelled, None, None).await;
    }
}

/// 双 lane 抢占（迁移自旧 mod.rs，注释原样）:
/// GoalStep 长回合运行中（多次反馈轮 + task action=wait 最长 240s）用户消息只能排队，
/// 交互延迟无上界——单 actor 串行下唯一的吞吐瓶颈。本方法在入队前抢占：
/// ① `pause(Preempted)`：目标让位（当前步骤回退 pending，in-flight 清空）
/// ② `cancel.cancel()`：中断回合（tool_loop 批边界 / task action=wait 500ms 轮询感知）
/// ③ 用户回合结束后泵 `resume_preempted_active` 自动恢复，被中断步骤重跑。
/// 迟到的 cancelled 回合结果经 `step_turn_done` I2 短路丢弃。
/// 不抢占：用户/IM 回合（可显式 Interrupt）、隐藏汇报回合（短且防丢汇报）。
pub(super) async fn preempt_goal_step_for_user<R: tauri::Runtime>(
    sess: &Arc<Session>,
    app: &AppHandle<R>,
    running_turn: &Option<RunningTurn>,
) {
    let Some(rt) = running_turn.as_ref() else {
        return;
    };
    if !matches!(rt.source, TurnSource::GoalStep) {
        return;
    }
    let Some(goal_id) = rt.goal_id.clone() else {
        return;
    };
    let msg = "用户消息到达，目标让位（用户回合结束后自动恢复）";
    let paused = {
        let mut ge = sess.goal_engine.lock().await;
        ge.pause(&goal_id, PauseReason::Preempted, msg).is_ok()
    };
    if paused {
        rt.cancel.cancel();
        sync_goal_steps_to_todo(sess, app).await;
        emit_goal_state(
            sess,
            app,
            &goal_id,
            GoalStatus::Paused,
            None,
            Some(GoalPauseReasonPayload {
                pause_reason: "Preempted".into(),
                message: msg.to_string(),
            }),
        )
        .await;
        crate::emit_log(
            app,
            "info",
            "Runtime",
            &format!("用户消息抢占 GoalStep 回合（goal_id={goal_id}，回合已中断，目标待自动恢复）"),
        );
    }
}

/// goal_pause：UI / goal_control pause → UserPaused（中断运行中 GoalStep 回合）。
pub(super) async fn handle_goal_pause<R: tauri::Runtime>(
    sess: &Arc<Session>,
    app: &AppHandle<R>,
    running_turn: &mut Option<RunningTurn>,
    goal_id: &str,
    reason_text: Option<String>,
) {
    let msg = reason_text.unwrap_or_else(|| "用户手动暂停".to_string());
    let paused = {
        let mut ge = sess.goal_engine.lock().await;
        match ge.pause(goal_id, PauseReason::UserPaused, msg.clone()) {
            Ok(()) => true,
            Err(e) => {
                crate::emit_log(
                    app,
                    "warn",
                    "Runtime",
                    &format!("goal_pause 失败（goal_id={goal_id}）: {e}"),
                );
                false
            }
        }
    };
    if paused {
        if let Some(rt) = running_turn.as_ref() {
            if rt.goal_id.as_deref() == Some(goal_id) {
                rt.cancel.cancel();
            }
        }
        sync_goal_steps_to_todo(sess, app).await;
        emit_goal_state(
            sess,
            app,
            goal_id,
            GoalStatus::Paused,
            None,
            Some(GoalPauseReasonPayload {
                pause_reason: "UserPaused".into(),
                message: msg,
            }),
        )
        .await;
    }
}

/// goal_resume：UI / goal_control resume → Running（缺失专用计划的 CUA 除外）。
pub(super) async fn handle_goal_resume<R: tauri::Runtime>(
    sess: &Arc<Session>,
    app: &AppHandle<R>,
    goal_id: &str,
    _reason: Option<String>,
) {
    if pause_unavailable_cua_goal(sess, app, goal_id).await {
        return;
    }
    let resumed = {
        let mut ge = sess.goal_engine.lock().await;
        match ge.resume(goal_id) {
            Ok(()) => true,
            Err(e) => {
                crate::emit_log(
                    app,
                    "warn",
                    "Runtime",
                    &format!("goal_resume 失败（goal_id={goal_id}）: {e}"),
                );
                false
            }
        }
    };
    if resumed {
        crate::emit_log(
            app,
            "info",
            "Runtime",
            &format!("目标已恢复（goal_id={goal_id}）"),
        );
        emit_goal_state(sess, app, goal_id, GoalStatus::Running, None, None).await;
    }
}

/// goal_control skip_step：跳过当前步骤（标 cancelled 移除）→ 目标 Running 继续。
pub(super) async fn handle_goal_skip_step<R: tauri::Runtime>(
    sess: &Arc<Session>,
    app: &AppHandle<R>,
    goal_id: &str,
) {
    if pause_unavailable_cua_goal(sess, app, goal_id).await {
        return;
    }
    let status_after = {
        let mut ge = sess.goal_engine.lock().await;
        match ge.skip_step(goal_id) {
            Ok(()) => Some(
                ge.active
                    .as_ref()
                    .map(|a| a.status.clone())
                    .unwrap_or(GoalStatus::Cancelled),
            ),
            Err(e) => {
                crate::emit_log(
                    app,
                    "warn",
                    "Runtime",
                    &format!("goal_control skip_step 失败（goal_id={goal_id}）: {e}"),
                );
                None
            }
        }
    };
    if let Some(status) = status_after {
        sync_goal_steps_to_todo(sess, app).await;
        emit_goal_state(sess, app, goal_id, status, None, None).await;
    }
}

/// 触发非流式拆解（spawn 任务；结果经 Op::Goal(DecompositionReady/Failed) 回传，
/// submission_loop 串行处理）。重试 1 次（P1-4）。
pub(super) fn spawn_decomposition<R: tauri::Runtime>(
    app: AppHandle<R>,
    op_tx: mpsc::Sender<Op>,
    goal_id: String,
    goal: String,
) {
    tauri::async_runtime::spawn(async move {
        let mut attempt = 0u32;
        loop {
            attempt += 1;
            let retry_hint = if attempt > 1 {
                Some(
                    "注意：上一次拆解输出不是合法 JSON 或请求失败。请严格只输出 {\"steps\":[{\"title\":\"步骤标题\"},...]} 格式的 JSON，不要任何解释文字或代码围栏。",
                )
            } else {
                None
            };
            let request = match build_decomposition_request::<R>(&app, &goal, retry_hint).await {
                Ok(req) => req,
                Err(e) => {
                    let _ = op_tx
                        .send(Op::Goal(GoalOp::DecompositionFailed { goal_id, error: e }))
                        .await;
                    return;
                }
            };
            match crate::ai_chat::provider::send_non_stream_completion::<R>(&app, &request, 1500)
                .await
            {
                Ok(text) => match parse_decomposition_steps(&text) {
                    Ok(steps) => {
                        let _ = op_tx
                            .send(Op::Goal(GoalOp::DecompositionReady { goal_id, steps }))
                            .await;
                        return;
                    }
                    Err(e) if attempt < MAX_DECOMPOSITION_ATTEMPTS => {
                        crate::emit_log(
                            &app,
                            "warn",
                            "Runtime",
                            &format!("拆解输出解析失败（第 {attempt} 次），重试: {e}"),
                        );
                    }
                    Err(e) => {
                        let _ = op_tx
                            .send(Op::Goal(GoalOp::DecompositionFailed { goal_id, error: e }))
                            .await;
                        return;
                    }
                },
                Err(e) if attempt < MAX_DECOMPOSITION_ATTEMPTS => {
                    crate::emit_log(
                        &app,
                        "warn",
                        "Runtime",
                        &format!("拆解请求失败（第 {attempt} 次），重试: {}", e.message),
                    );
                }
                Err(e) => {
                    let _ = op_tx
                        .send(Op::Goal(GoalOp::DecompositionFailed {
                            goal_id,
                            error: e.message,
                        }))
                        .await;
                    return;
                }
            }
        }
    });
}

// ──────────────────────────────────────────────
// L2 拆解请求构建 + 结果解析（迁移自旧 mod.rs，纯函数）
// ──────────────────────────────────────────────

/// 拆解请求重试上限（P1-4）。
const MAX_DECOMPOSITION_ATTEMPTS: u32 = 2;

/// 构建拆解用 ChatRequest（provider/workspace/persona 解析走 runtime::turn）。
pub(super) async fn build_decomposition_request<R: tauri::Runtime>(
    app: &AppHandle<R>,
    goal: &str,
    retry_hint: Option<&str>,
) -> Result<ChatRequest, String> {
    let (provider, workspace) = crate::runtime::turn::resolve_provider_and_workspace(app).await?;
    let persona = crate::runtime::turn::resolve_persona(app);
    let mut system_parts = vec![crate::runtime::turn::build_env_block(&workspace)];
    if !persona.is_empty() {
        system_parts.push(persona);
    }
    system_parts.push("你是任务拆解引擎。只输出 JSON，不要任何解释文字。".to_string());
    let mut prompt = format!(
        "请把以下用户目标拆解为可执行的步骤列表。\n格式（严格 JSON）：{{\"steps\":[{{\"title\":\"步骤标题\"}},...]}}\n要求：步骤数 1-30；每个标题 10-20 字、简洁可执行、有顺序依赖。\n目标：{goal}"
    );
    if let Some(hint) = retry_hint {
        prompt.push('\n');
        prompt.push_str(hint);
    }
    let mut messages: Vec<ChatMessage> = system_parts
        .into_iter()
        .map(|c| ChatMessage {
            role: "system".into(),
            content: c,
        })
        .collect();
    messages.push(ChatMessage {
        role: "user".into(),
        content: prompt,
    });
    Ok(ChatRequest {
        session_id: "goal-decomposition".into(),
        messages,
        system_prompt: String::new(),
        provider,
        tools: vec![],
        workspace_path: workspace,
        temperature: Some(0.2),
        round: 0,
        request_id: uuid::Uuid::new_v4().to_string(),
        turn_kind: TurnKind::Normal,
        tools_curated: false,
        agent_mode: Default::default(),
        subject: String::new(),
    })
}

/// 解析拆解 LLM 输出（容错 markdown 代码围栏）→ TodoItem 步骤列表。
pub(super) fn parse_decomposition_steps(text: &str) -> Result<Vec<TodoItem>, String> {
    let cleaned = text.trim();
    let cleaned = cleaned
        .strip_prefix("```json")
        .or_else(|| cleaned.strip_prefix("```"))
        .unwrap_or(cleaned);
    let cleaned = cleaned.strip_suffix("```").unwrap_or(cleaned).trim();
    let v: serde_json::Value =
        serde_json::from_str(cleaned).map_err(|e| format!("拆解输出不是合法 JSON: {e}"))?;
    let arr = v
        .get("steps")
        .and_then(|s| s.as_array())
        .ok_or_else(|| "拆解输出缺少 steps 数组".to_string())?;
    let mut items = Vec::with_capacity(arr.len());
    for (i, s) in arr.iter().enumerate() {
        let title = s
            .get("title")
            .and_then(|t| t.as_str())
            .ok_or_else(|| format!("第 {} 个步骤缺少 title", i + 1))?;
        items.push(TodoItem {
            id: uuid::Uuid::new_v4().to_string(),
            title: title.to_string(),
            status: "pending".to_string(),
            order: i as u32,
            // 其余字段走 Default；计划步骤不设提醒（todo.rs：步骤是执行单元，不是闹钟）
            ..Default::default()
        });
    }
    GoalEngine::validate_steps(&items)?;
    Ok(items)
}
