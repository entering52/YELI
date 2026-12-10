// runtime 命令适配层 — Tauri commands → RuntimeState 提交面（2026-08-27 大爆炸重构）
// 对应 codex: app-server/src/message_processor.rs（turn/start / turn/interrupt /
//   thread/compact 提交面）——yeli 变体: Tauri command + State<RuntimeState>。
// 规则: R2.7.1（wire 类型成对）, R4.4.4（ACL 三件套：capabilities/*.json + build.rs AppManifest）
//
// 行为变更（对旧 SessionLoopState actor 投递）: 命令直连 RuntimeState——
// ensure_thread_for_session（活跃直连 / 冷线程 resume / 新建）后投 Op 进线程
// submission_loop 串行处理；不再经全局 EventBus channel。
//
// claim_turn 拒绝语义契约（前端 agent D/E 的双路径防御据此编写）：
//   - 预期拒绝（turn 不存在 / 已被认领【先到先得】/ 已过期）→
//     `Ok(TurnClaimResult { accepted: false, reason: Some(原因), mode: "", partial_text: None, full_text: None, context: None })`
//   - 成功 → `Ok(TurnClaimResult { accepted: true, mode: "live" | "retrofill", ... })`
//   - 硬错误（内部异常，如 RuntimeState 未管理）→ `Err(String)`
// 即：accepted:false 是业务拒绝而非异常；Err 只保留给内部故障。

use tauri::State;

use crate::ai_chat::tools::todo::TodoItem;
use crate::runtime::app_server::{GoalLifecycleOp, RuntimeState};
use crate::session_loop::goal_engine::GoalControlRequest;
use crate::session_loop::types::{TurnClaimResult, UnclaimedTurn};

/// 1c 渲染交接：认领一个 turn（未完成 → live + partial_text；已完成 → retrofill + full_text）。
///
/// 拒绝语义契约（详见文件头注释）：
/// - 预期拒绝（turn 不存在 / 已认领【先到先得】/ 已过期）→ `Ok(accepted: false, reason: Some(原因))`
/// - 成功 → `Ok(accepted: true, mode: "live" | "retrofill", ...)`
/// - 硬错误（内部异常，如 RuntimeState 未管理）→ `Err(String)`
///
/// 认领后标记该 turn 已认领（record.claimed_by = window_label），支持
/// `WindowEvent::Destroyed` 释放（lib.rs on_window_event → release_claims_for_window）。
#[tauri::command]
pub async fn claim_turn(
    state: State<'_, RuntimeState>,
    turn_id: String,
    window_label: String,
) -> Result<TurnClaimResult, String> {
    state.inner().claim_turn(&turn_id, &window_label).await
}

/// 1c 渲染交接：拉取该 session 未认领 turns（D3/D11 未认领兜底 + mount/切会话刷新）。
///
/// 无拒绝语义：返回空 `Vec` = 该 session 当前无未认领 turn；`Err` 仅表示内部硬错误。
/// 只返回未认领 + 已完成（full_text Some）的 turn——retrofill 由前端补渲染 + 写历史，
/// **不播 TTS**（D13）。
#[tauri::command]
pub async fn turn_poll(
    state: State<'_, RuntimeState>,
    session_id: String,
) -> Result<Vec<UnclaimedTurn>, String> {
    state.inner().turn_poll(&session_id).await
}

// IM 渠道用户消息不再有前端投递命令：阶段四起由 Rust `im::router` 经
// `RuntimeState::push_im_message` 直接投递（原 `push_im_message` Tauri 命令随之移除）。

/// L2 目标提案确认：触发拆解，返回 goal_id（有 Active 目标时自动暂停压栈，不拒绝）。
#[tauri::command]
pub async fn goal_confirm(
    app: tauri::AppHandle,
    state: State<'_, RuntimeState>,
    goal: String,
    session_id: String,
) -> Result<String, String> {
    if goal.trim().is_empty() {
        return Err("目标内容为空".into());
    }
    state.inner().goal_confirm(&app, &goal, &session_id).await
}

/// L2 目标步骤确认：写 TodoStore plan → Active（steps 为编辑后数组，auto_start 直启）。
/// 前端 wire 只带 goal_id（api/goal.ts 无 sessionId）——RuntimeState 按 goal_id
/// 全线程定位持有线程；空 session_id 锚 = 目标不存在时幂等 Ok（旧行为对齐）。
#[tauri::command]
pub async fn goal_confirm_steps(
    app: tauri::AppHandle,
    state: State<'_, RuntimeState>,
    goal_id: String,
    steps: Option<Vec<TodoItem>>,
    auto_start: Option<bool>,
) -> Result<(), String> {
    if goal_id.trim().is_empty() {
        return Err("goal_id 为空".into());
    }
    state
        .inner()
        .goal_confirm_steps(&app, "", &goal_id, steps, auto_start.unwrap_or(false))
        .await
}

/// L2 目标取消（CancelToken 中断 + 未执行步骤标 cancelled；用户主动取消不汇报）。
#[tauri::command]
pub async fn goal_cancel(
    app: tauri::AppHandle,
    state: State<'_, RuntimeState>,
    goal_id: String,
) -> Result<(), String> {
    if goal_id.trim().is_empty() {
        return Err("goal_id 为空".into());
    }
    state
        .inner()
        .goal_lifecycle(&app, "", &goal_id, GoalLifecycleOp::Cancel)
        .await
}

/// L2 目标手动暂停（UI 或 goal_control pause）。
#[tauri::command]
pub async fn goal_pause(
    app: tauri::AppHandle,
    state: State<'_, RuntimeState>,
    goal_id: String,
) -> Result<(), String> {
    if goal_id.trim().is_empty() {
        return Err("goal_id 为空".into());
    }
    state
        .inner()
        .goal_lifecycle(&app, "", &goal_id, GoalLifecycleOp::Pause)
        .await
}

/// L2 目标手动恢复（编辑后步骤亦可在此生效）。
#[tauri::command]
pub async fn goal_resume(
    app: tauri::AppHandle,
    state: State<'_, RuntimeState>,
    goal_id: String,
) -> Result<(), String> {
    if goal_id.trim().is_empty() {
        return Err("goal_id 为空".into());
    }
    state
        .inner()
        .goal_lifecycle(&app, "", &goal_id, GoalLifecycleOp::Resume)
        .await
}

/// goal_control 工具内部入口（execute_builtin_tool 路由；Safe 级）。
/// self-控制防护：GoalStep 回合内禁自行 pause/cancel/skip 当前目标（§5）——
/// 由 RuntimeState::try_goal_control 内部判定（线程持有目标引擎后才可判）。
/// 白名单：Normal / GoalStep 放行；HiddenReport / GoalCompletionReport 由
/// report_safe 清单（TOOL_CATALOG）收窄在 dispatch_tool 层拦截。
pub(crate) async fn try_goal_control<R: tauri::Runtime>(
    state: &RuntimeState,
    app: &tauri::AppHandle<R>,
    req: GoalControlRequest,
) -> Result<(), String> {
    if req.goal_id.trim().is_empty() {
        return Err("goal_id 为空".into());
    }
    state.try_goal_control(app, req).await
}

/// 只读：全线程中正在执行的目标数（`active` 槽且状态为 Active / Running）。
/// 暂停栈里的目标不计——它们没有正在跑的回合。退出前二次确认用：不创建线程、不改任何状态。
pub async fn active_goal_count(state: &RuntimeState) -> usize {
    use crate::session_loop::goal_engine::GoalStatus;
    let manager = state.manager();
    let mut count = 0;
    for thread_id in manager.list_thread_ids().await {
        let Ok(thread) = manager.get_thread(&thread_id).await else {
            continue;
        };
        let ge = thread.session().goal_engine.lock().await;
        if ge
            .active
            .as_ref()
            .is_some_and(|g| matches!(g.status, GoalStatus::Active | GoalStatus::Running))
        {
            count += 1;
        }
    }
    count
}
