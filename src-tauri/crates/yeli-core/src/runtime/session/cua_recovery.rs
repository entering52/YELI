use super::*;

/// 恢复过的 CUA 永久闭锁；新建 CUA 只有专用计划覆盖其标记步骤时才可执行。
pub(super) fn cua_plan_unavailable<R: tauri::Runtime>(
    sess: &Session,
    app: &AppHandle<R>,
    goal: &GoalState,
) -> bool {
    if matches!(goal.status, GoalStatus::Completed | GoalStatus::Cancelled) {
        return false;
    }
    if sess
        .restored_cua_goal
        .as_ref()
        .is_some_and(|(id, _)| id == &goal.goal_id)
    {
        return true;
    }
    crate::session_loop::goal_checkpoint::legacy_cua_step_ids(&goal.goal_id, &goal.steps)
        .is_some_and(|ids| {
            ids.iter()
                .any(|id| !crate::runtime::cua_goal::is_cua_step(app, &goal.goal_id, id))
        })
}

/// 在改变进度/生成 next_turn_spec 之前拒绝继续，避免普通步骤及 Repair 旁路。
pub(super) async fn pause_unavailable_cua_goal<R: tauri::Runtime>(
    sess: &Arc<Session>,
    app: &AppHandle<R>,
    goal_id: &str,
) -> bool {
    {
        let mut ge = sess.goal_engine.lock().await;
        let blocked = ge
            .active
            .as_ref()
            .is_some_and(|goal| goal.goal_id == goal_id && cua_plan_unavailable(sess, app, goal));
        if !blocked {
            return false;
        }
        if let Err(e) = ge.pause(goal_id, PauseReason::FailureBlocked, CUA_PLAN_UNAVAILABLE) {
            crate::emit_log(app, "error", "CUA", &format!("CUA 安全暂停失败: {e}"));
            return true; // 即使状态更新失败也不能放行执行
        }
    }
    crate::emit_log(app, "warn", "CUA", CUA_PLAN_UNAVAILABLE);
    sync_goal_steps_to_todo(sess, app).await;
    emit_goal_state(
        sess,
        app,
        goal_id,
        GoalStatus::Paused,
        None,
        Some(GoalPauseReasonPayload {
            pause_reason: "FailureBlocked".into(),
            message: CUA_PLAN_UNAVAILABLE.into(),
        }),
    )
    .await;
    true
}

/// 两处保存入口共用：恢复闩锁 > 当前注册表 > 首次保存的专用步骤标记。
pub(super) fn goal_checkpoint_snapshot<R: tauri::Runtime>(
    sess: &Session,
    app: &AppHandle<R>,
    goal: &GoalState,
) -> Option<GoalCheckpoint> {
    let mut cp = GoalCheckpoint::from_goal_state(goal, &sess.thread_id)?;
    cp.cua_step_ids = sess
        .restored_cua_goal
        .as_ref()
        .filter(|(id, _)| id == &goal.goal_id)
        .map(|(_, ids)| ids.clone())
        .or_else(|| crate::runtime::cua_goal::plan_step_ids(app, &goal.goal_id))
        .or(cp.cua_step_ids);
    Some(cp)
}
