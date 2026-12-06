// 回合启动簿记（2026-11-02 从 session.rs start_turn 抽取；行数棘轮 2870 → 回退）。
// LLM 回合（run_turn）与 CUA 步骤回合（cua_goal::start_cua_step_turn）共用同一套簿记：
// 取消令牌注册（turn_tokens + TurnCancelRegistry RAII guard）、1c 渲染交接
// （report/user 回合登记 + turn://available 广播）、TurnStarted 事件、活动回合观测槽、
// running_turn 占位。两者唯一差异 = 回合体怎么跑（spawn_executor 注入）。
// 对应规则：限制.md #12（禁 unwrap/expect/panic）。

use std::sync::Arc;

use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::mpsc;

use crate::ai_chat::stream::is_report_turn_kind;
use crate::ai_chat::types::CancelToken;
use crate::events::{TurnAvailablePayload, EVENT_TURN_AVAILABLE};
use crate::runtime::history::now_ms;
use crate::runtime::protocol::{ActiveTurnSnapshot, TurnInputPayload, TurnInputRequest};
use crate::runtime::session::{RunningTurn, Session, TurnCompletion};
use crate::session_loop::types::TurnSource;

/// 回合体工厂：接收 (Session, AppHandle, request, cancel, done_tx)，
/// 返回已 spawn 的回合任务句柄。LLM 回合传 run_turn 包装；CUA 回合传驱动器包装。
/// 回合任务**自己负责**发 TurnCompletion（panic 时由守卫兜底构造 cancelled outcome）。
pub(crate) type TurnSpawner<R> = Box<
    dyn FnOnce(
            Arc<Session>,
            AppHandle<R>,
            TurnInputRequest,
            CancelToken,
            mpsc::Sender<TurnCompletion>,
        ) -> tauri::async_runtime::JoinHandle<()>
        + Send
        + 'static,
>;

/// 启动一个回合的公共簿记（start_turn 与 CUA 步骤回合共用）。
pub(crate) async fn begin_turn<R: tauri::Runtime>(
    sess: &Arc<Session>,
    app: &AppHandle<R>,
    turn_done_tx: &mpsc::Sender<TurnCompletion>,
    running_turn: &mut Option<RunningTurn>,
    request: TurnInputRequest,
    goal_id: Option<String>,
    spawn_executor: TurnSpawner<R>,
) {
    let turn_id = request.turn_id.clone();
    let session_id = request.session_id.clone();
    let source = request.source.clone();
    let turn_kind = request.turn_kind.clone();

    let cancel = CancelToken::new();
    sess.turn_tokens
        .lock()
        .await
        .insert(turn_id.clone(), cancel.clone());

    // 取消令牌注册（task action=wait 感知抢占用）。
    // M1 修复：register_with_guard —— RAII guard 随回合任务 Drop 自动注销，
    // 覆盖 run_turn 早退路径（TurnContext::build / build_request 失败）与 panic 路径，
    // 且注册/注销键统一为 (turn_id, request.session_id)。
    let cancel_guard = app
        .try_state::<crate::session_loop::types::TurnCancelRegistry>()
        .map(|reg| reg.register_with_guard(turn_id.clone(), session_id.clone(), cancel.clone()));

    // 1c 渲染交接（登记 + 广播 turn://available；累积起点——必须在回合 emit 前登记）。
    if is_report_turn_kind(&turn_kind) || matches!(source, TurnSource::UserMessage) {
        let context = match &request.payload {
            TurnInputPayload::Instruction {
                system_prompt_override,
                ..
            } => system_prompt_override.clone(),
            _ => None,
        };
        sess.register_unclaimed_turn(&turn_id, &session_id, context.clone());
        let _ = app.emit(
            EVENT_TURN_AVAILABLE,
            TurnAvailablePayload {
                turn_id: turn_id.clone(),
                session_id: session_id.clone(),
                source: source.as_wire_str(),
                context,
                created_at: now_ms(),
            },
        );
    }

    crate::emit_log(
        app,
        "info",
        "Runtime",
        &format!(
            "启动回合 turn_id={turn_id} session={session_id} kind={turn_kind:?} source={}",
            source.as_wire_str()
        ),
    );
    sess.send_event(crate::runtime::protocol::ThreadEvent::TurnStarted {
        thread_id: sess.thread_id.clone(),
        turn_id: turn_id.clone(),
        session_id: session_id.clone(),
        source: source.clone(),
    });

    let rt_turn_id = turn_id.clone();
    let rt_source = source.clone();
    let rt_cancel = cancel.clone();

    let executor_sess = sess.clone();
    let executor_app = app.clone();
    let done_tx = turn_done_tx.clone();
    let join_handle = tauri::async_runtime::spawn(async move {
        // M1 修复：guard 随回合任务 Drop 自动注销（覆盖早退/panic 路径）。
        let _cancel_guard = cancel_guard;
        // I-2：inner spawn + JoinHandle await —— 回合任务 panic 不传播，构造失败
        // outcome 照常回传 TurnCompletion → handle_turn_end 复位 running_turn。
        // （JoinHandle 的 Err = panic 已由守卫构造 cancelled outcome，此处只回收。）
        let _ = spawn_executor(executor_sess, executor_app, request, cancel, done_tx).await;
    });

    // 活动回合观测槽（status_snapshot 数据源；与 running_turn 同生命周期）。
    if let Ok(mut slot) = sess.active_turn.lock() {
        *slot = Some(ActiveTurnSnapshot {
            turn_id: rt_turn_id.clone(),
            session_id: session_id.clone(),
            turn_kind: turn_kind.clone(),
            source: rt_source.as_wire_str(),
            started_at_ms: now_ms(),
        });
    }

    *running_turn = Some(RunningTurn {
        turn_id: rt_turn_id,
        source: rt_source,
        cancel: rt_cancel,
        goal_id,         // GoalStep 回合由 maybe_continue_goal 传入归属
        goal_kind: None, // 由 maybe_continue_goal 在启动后按 spec.kind 标记（缺陷 H）
        join_handle,
    });
}

/// 回合体 panic 守卫（I-2）：inner spawn 的回合任务 panic → 构造 cancelled outcome
/// 照常回传，running_turn 不至于卡死。
pub(crate) async fn run_turn_guarded<R: tauri::Runtime>(
    log_app: AppHandle<R>,
    turn_id: String,
    session_id: String,
    done_tx: mpsc::Sender<TurnCompletion>,
    run_fut: impl std::future::Future<Output = crate::session_loop::types::TurnOutcome> + Send + 'static,
) {
    let inner = tauri::async_runtime::spawn(run_fut);
    let outcome = match inner.await {
        Ok(outcome) => outcome,
        Err(join_err) => {
            crate::emit_log(
                &log_app,
                "error",
                "Runtime",
                &format!("回合任务 panic（turn_id={turn_id}）: {join_err}"),
            );
            crate::session_loop::types::TurnOutcome {
                reply_text: String::new(),
                tool_calls: vec![],
                cancelled: true,
                error: Some(format!("回合任务 panic: {join_err}")),
                // 回合任务 panic ⇒ 拿不到它内部算出的观测警告。**不得**在此伪造一条
                //（观测信号的诚实性：编造的警告比缺失的警告更糟）
                warnings: vec![],
            }
        }
    };
    let _ = done_tx
        .send(TurnCompletion {
            turn_id,
            session_id,
            outcome,
        })
        .await;
}
