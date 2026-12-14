// CUA × GoalEngine 的 session actor 接线（CUA Phase 1 第一批）。
// 设计依据：docs/CUA电脑操作接入设计.md §3（多步托管挂在 GoalEngine 的步骤状态机上，
// 不另造状态机）、账本 §7.295（Phase 0 锁死：无条件门无 grant 形参 / 急停双检查 /
// 授权每周期重读 / 回读 fail-closed / 生产装配默认 FailClosed）。
//
// 调度模型：CUA 步骤 = GoalEngine 的一个 TodoItem 步骤；心跳 maybe_continue_goal
// 发现当前步骤登记过 CUA 计划时，不走 LLM 回合，而是启动一个「CUA 步骤回合」：
//   拍计划快照 → 生产依赖（UIA 感知 + 授权探测 + LLM 决策器）
//   → spawn_blocking 跑 run_atomic_step（一次原子四步）
//   → 结果映射回目标状态机（完成/失败/挂起/取消），TurnCompletion 照常回传。
// 每个回合只跑一个原子步骤——抢占、急停都发生在步骤边界；
// 引擎锁只在短临界区持有。电脑控制不弹确认窗，结果映射与
// goal_hook::drive_goal 保持一致。

use crate::ai_chat::types::{CancelToken, TurnKind};
use crate::embodiment::gui::action::{self, EmergencyHotkey};
use crate::embodiment::gui::deps::production_deps;
use crate::embodiment::gui::goal_hook::{policy_from_config, CuaDriveState};
use crate::embodiment::gui::model::TargetSpec;
use crate::embodiment::gui::step::{
    run_atomic_step, AtomicStepOutcome, EmergencyStop, SuspendReason,
};
use crate::emit_log;
use crate::events::GoalPauseReasonPayload;
use crate::runtime::history::now_ms;
use crate::runtime::protocol::{TurnInputPayload, TurnInputRequest};
use crate::runtime::session::{Session, TurnCompletion};
use crate::runtime::turn_begin::begin_turn;
use crate::session_loop::goal_engine::{GoalReport, GoalStatus as EngineGoalStatus, PauseReason};
use crate::session_loop::types::{TurnLimits, TurnOutcome, TurnSource};
use parking_lot::Mutex as StdMutex;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tauri::{AppHandle, Manager};
use tokio::sync::mpsc;

/// CUA 计划：goal_id → {目标窗口, 参与的步骤 ID, 驱动状态（预算+历史）}。
/// 生产者：下一批的 LLM 决策器/工具；本批提供注册 API + actor 消费接线 + 测试。
#[derive(Default)]
pub struct CuaPlanRegistry {
    inner: StdMutex<HashMap<String, CuaPlanEntry>>,
}

pub struct CuaPlanEntry {
    pub target: TargetSpec,
    pub step_ids: Vec<String>,
    pub drive: CuaDriveState,
}

/// 急停枢纽：Ctrl+Alt+F12 全局热键只注册一次，各 CUA 回合轮询它的触发位
/// （每回合另有自己的 EmergencyStop 承接抢占/取消令牌——
///  抢占只杀当前注入窗口，热键急停才是杀整个目标的硬停）。
pub struct CuaEmergencyHub {
    pub stop: Arc<EmergencyStop>,
    _hotkey: Option<EmergencyHotkey>,
    /// 急停热键健康状态（缺陷 I，realtest3）：None = 可用；Some(原因) = 注册失败
    /// ——设置面必须显示「急停不可用」警示。
    pub hotkey_error: StdMutex<Option<String>>,
}

impl CuaEmergencyHub {
    /// 急停热键健康状态（设置面轮询 / 壳层命令用）。
    pub fn hotkey_status(&self) -> Option<String> {
        self.hotkey_error.lock().clone().or_else(|| {
            self._hotkey
                .is_none()
                .then(|| "急停热键尚未注册".to_string())
        })
    }
}

pub fn desktop_safety_status<R: tauri::Runtime>(app: &AppHandle<R>) -> serde_json::Value {
    let reason = app
        .try_state::<CuaEmergencyHub>()
        .map(|hub| hub.hotkey_status())
        .unwrap_or_else(|| Some("急停服务尚未装配".to_string()));
    let enabled = app
        .try_state::<crate::config::ConfigManager<R>>()
        .map(|config| {
            config
                .get::<bool>(crate::embodiment::gui::CFG_ENABLED)
                .unwrap_or(true)
        })
        .unwrap_or(false);
    let mut targets = app
        .try_state::<CuaPlanRegistry>()
        .map(|registry| {
            registry
                .inner
                .lock()
                .iter()
                .map(|(goal_id, entry)| (goal_id.clone(), entry.target.process_name.clone()))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    targets.sort_by(|a, b| a.0.cmp(&b.0));
    serde_json::json!({
        "available": reason.is_none(),
        "reason": reason,
        "enabled": enabled,
        "targets": targets.into_iter().map(|(goal_id, app)|
            serde_json::json!({"goalId": goal_id, "app": app})
        ).collect::<Vec<_>>()
    })
}

fn emit_hotkey_status<R: tauri::Runtime>(app: &AppHandle<R>, reason: Option<String>) {
    use tauri::Emitter;
    let _ = app.emit(
        crate::events::EVENT_CUA_HOTKEY_STATUS,
        serde_json::json!({ "available": reason.is_none(), "reason": reason }),
    );
}

/// 装配 CUA 托管状态（幂等）。`start_hotkey=false` 供测试与降级环境。
pub fn install<R: tauri::Runtime>(app: &AppHandle<R>, start_hotkey: bool) {
    if app.try_state::<CuaPlanRegistry>().is_none() {
        app.manage(CuaPlanRegistry::default());
    }
    if app.try_state::<CuaEmergencyHub>().is_none() {
        let stop = EmergencyStop::shared();
        let mut hotkey_error = None;
        let hotkey = if start_hotkey {
            // 缺陷 I（realtest3）：热键真正触发时必须广播事件 + 落日志——
            // 旧版只置标志，用户按下后系统毫无感知（无 cua://emergency 事件）。
            let app_for_trigger = app.clone();
            match action::start_emergency_hotkey(
                stop.clone(),
                "CUA 急停（Ctrl+Alt+F12）",
                move || {
                    use tauri::Emitter;
                    emit_log(
                        &app_for_trigger,
                        "warn",
                        "CUA",
                        "急停热键已触发（Ctrl+Alt+F12）：所有 CUA 目标将在下一个检查点硬停",
                    );
                    let _ = app_for_trigger.emit(crate::events::EVENT_CUA_EMERGENCY, "hotkey");
                },
            ) {
                Ok(h) => Some(h),
                Err(e) => {
                    // 注册失败必须三处留痕：文件日志（emit_log）+ hub 状态（设置面
                    // 显示「急停不可用」）+ 广播事件。急停标志仍可被其他路径触发
                    // （撤销授权/取消目标兜底），但热键这条腿断了必须让用户看见。
                    emit_log(
                        app,
                        "warn",
                        "CUA",
                        &format!("急停热键注册失败（急停仍可用：撤销授权 + 取消目标）: {e}"),
                    );
                    hotkey_error = Some(e);
                    None
                }
            }
        } else {
            hotkey_error = Some("急停热键尚未注册".to_string());
            None
        };
        app.manage(CuaEmergencyHub {
            stop,
            _hotkey: hotkey,
            hotkey_error: StdMutex::new(hotkey_error.clone()),
        });
        emit_hotkey_status(app, hotkey_error);
    }
}

/// 登记一个 CUA 目标计划（幂等：同 goal_id 覆盖，预算按配置重建）。
/// 步骤 ID 由调用方从 GoalEngine 的步骤表里选——只有登记过的步骤走 CUA 回合，
/// 其余步骤（含 repair 分析回合）仍是 LLM 回合。
pub fn register_cua_plan<R: tauri::Runtime>(
    app: &AppHandle<R>,
    goal_id: &str,
    target: TargetSpec,
    step_ids: Vec<String>,
) -> bool {
    install(app, true);
    let Some(reg) = app.try_state::<CuaPlanRegistry>() else {
        emit_log(app, "warn", "CUA", "计划注册失败：注册表未装配");
        return false;
    };
    let max_actions = policy_from_config(app).max_actions_per_task;
    let mut map = reg.inner.lock();
    map.insert(
        goal_id.to_string(),
        CuaPlanEntry {
            target,
            step_ids,
            drive: CuaDriveState::new(max_actions),
        },
    );
    emit_log(
        app,
        "info",
        "CUA",
        &format!("CUA 计划已登记（goal_id={goal_id}）"),
    );
    true
}

/// 注销计划（目标完成/取消后由驱动器调用，也可手动清；幂等）。
pub fn remove_cua_plan<R: tauri::Runtime>(app: &AppHandle<R>, goal_id: &str) {
    if let Some(reg) = app.try_state::<CuaPlanRegistry>() {
        let mut map = reg.inner.lock();
        if map.remove(goal_id).is_some() {
            emit_log(
                app,
                "info",
                "CUA",
                &format!("CUA 计划已注销（goal_id={goal_id}）"),
            );
        }
    }
}

/// 检查点只持久化步骤归属，绝不据此重建 CuaDriveState（会重置预算/历史）。
pub(crate) fn plan_step_ids<R: tauri::Runtime>(
    app: &AppHandle<R>,
    goal_id: &str,
) -> Option<Vec<String>> {
    let reg = app.try_state::<CuaPlanRegistry>()?;
    let map = reg.inner.lock();
    map.get(goal_id).map(|entry| entry.step_ids.clone())
}

/// 当前引擎步骤是否登记为 CUA 步骤（session actor 分支判定）。
pub fn is_cua_step<R: tauri::Runtime>(app: &AppHandle<R>, goal_id: &str, step_id: &str) -> bool {
    let Some(reg) = app.try_state::<CuaPlanRegistry>() else {
        return false;
    };
    let map = reg.inner.lock();
    map.get(goal_id)
        .map(|e| e.step_ids.iter().any(|s| s == step_id))
        .unwrap_or(false)
}

/// CUA 原子步骤结果 → 目标状态机动作（纯函数，测试锚）。
/// 映射表（除注明外与 goal_hook::drive_goal 一致）：
///   Completed → 步骤成功；Failed → 失败（烧 3 连败计数，同指纹熔断）
///   Refused   → 失败（拒绝面命中）；Suspended → 挂起（UserPaused 可恢复）
///   Aborted   → 急停/抢占：热键急停杀整个目标；抢占/取消交还给 actor 已做的状态
#[derive(Debug)]
pub(crate) enum CuaTurnVerdict {
    Success {
        reply_text: String,
    },
    Failure {
        error: String,
    },
    PauseGoal {
        message: String,
        summary: String,
    },
    CancelGoal {
        reason: String,
    },
    /// 引擎已被 actor（抢占/取消）改状态——驱动器不再动引擎，只回传取消
    NoEngineAction,
}

pub(crate) fn verdict_for(
    outcome: &AtomicStepOutcome,
    engine_status: Option<EngineGoalStatus>,
    hotkey_fired: bool,
) -> CuaTurnVerdict {
    match outcome {
        AtomicStepOutcome::Completed { summary } => CuaTurnVerdict::Success {
            reply_text: summary.clone(),
        },
        AtomicStepOutcome::Refused { reason } => CuaTurnVerdict::Failure {
            error: format!("拒绝面命中: {}", reason.message()),
        },
        AtomicStepOutcome::Failed { error } => CuaTurnVerdict::Failure { error: error.clone() },
        AtomicStepOutcome::Suspended {
            reason: SuspendReason::Takeover { .. },
        } => CuaTurnVerdict::PauseGoal {
            message: "CUA 请求用户接管。目标已暂停，可随时恢复。".into(),
            summary: "桌面操作需要你接管当前窗口；她已挂起该目标等你处理完恢复。".into(),
        },
        AtomicStepOutcome::Suspended {
            reason: SuspendReason::AuthorizationRevoked,
        } => CuaTurnVerdict::PauseGoal {
            message: "电脑操作授权已撤销。目标已暂停；重新授权后可恢复继续。".into(),
            summary: "电脑操作授权（embodiment.gui.enabled）已关闭，动作在门内被拒；目标挂起等待重新授权。"
                .into(),
        },
        AtomicStepOutcome::Suspended {
            reason: SuspendReason::ExternalPaused,
        } => CuaTurnVerdict::PauseGoal {
            message: "外部请求暂停 CUA。目标已暂停，可随时恢复。".into(),
            summary: "外部暂停请求；她已停下等你处理完恢复。".into(),
        },
        AtomicStepOutcome::Aborted { reason } => {
            if hotkey_fired {
                return CuaTurnVerdict::CancelGoal {
                    reason: format!("急停热键触发：{reason}"),
                };
            }
            match engine_status {
                Some(EngineGoalStatus::Active | EngineGoalStatus::Running) => {
                    CuaTurnVerdict::CancelGoal { reason: reason.clone() }
                }
                // 抢占（Preempted）/ 已取消 / 已不在册：actor 已改状态，交给现有流转
                _ => CuaTurnVerdict::NoEngineAction,
            }
        }
    }
}

/// session actor 的 CUA 分支：把一个 CUA 步骤作为 GoalStep 回合启动。
/// 簿记与 LLM 回合共用（turn_begin::begin_turn）；回合体换成 CUA 驱动器。
pub(crate) async fn start_cua_step_turn<R: tauri::Runtime>(
    sess: &Arc<Session>,
    app: &AppHandle<R>,
    turn_done_tx: &mpsc::Sender<TurnCompletion>,
    running_turn: &mut Option<crate::runtime::session::RunningTurn>,
    session_id: String,
    instruction: String,
    goal_id: String,
    step_id: String,
) {
    let request = TurnInputRequest {
        turn_id: uuid::Uuid::new_v4().to_string(),
        session_id,
        thread_id: Some(sess.thread_id.clone()),
        turn_kind: TurnKind::GoalStep,
        source: TurnSource::GoalStep,
        payload: TurnInputPayload::Instruction {
            user_message: Some(instruction),
            system_prompt_override: None,
        },
        // 每个回合 = 一次原子四步；UIA 动作与回读都在预算内
        limits: Some(TurnLimits::new(None, Some(Duration::from_secs(120)), true)),
        created_at_ms: now_ms(),
    };
    let spawner: crate::runtime::turn_begin::TurnSpawner<R> = {
        let goal_id = goal_id.clone();
        let step_id = step_id.clone();
        Box::new(move |executor_sess, executor_app, req, cancel, done_tx| {
            // TurnCompletion 必须带 begin_turn 登记的 turn_id——自己另生成会导致
            // running_turn 对不上号，completion 被当作迟到旧回合丢弃（引擎收不到结果）。
            let turn_id = req.turn_id;
            tauri::async_runtime::spawn(async move {
                cua_step_turn_body(
                    executor_sess,
                    executor_app,
                    turn_id,
                    goal_id,
                    step_id,
                    cancel,
                    done_tx,
                )
                .await;
            })
        })
    };
    begin_turn(
        sess,
        app,
        turn_done_tx,
        running_turn,
        request,
        Some(goal_id),
        spawner,
    )
    .await;
}

/// 缺陷 K（realtest4）：回合开始时消费历史急停触发——急停只对**按下时刻
/// 在跑**的目标生效，绝不许一次按键永久禁用后续所有桌面任务（真机观察：
/// 触发后 ≥8 分钟、跨 2 个新目标仍被秒取消）。hub 未安装（老壳层）时静默跳过。
pub(crate) fn consume_stale_hotkey_latch<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    use tauri::Manager;
    if let Some(hub) = app.try_state::<CuaEmergencyHub>() {
        if hub.stop.consume_triggered() {
            emit_log(
                app,
                "info",
                "CUA",
                "消费了一次历史急停触发（无运行中回合时按下）——新回合不受影响",
            );
        }
    }
}

/// CUA 步骤回合体：跑一次原子四步，把结果落回目标状态机。
/// turn_id 由 begin_turn 的 request 携带（回合登记与完成回执必须同号）。
async fn cua_step_turn_body<R: tauri::Runtime>(
    sess: Arc<Session>,
    app: AppHandle<R>,
    turn_id: String,
    goal_id: String,
    step_id: String,
    cancel: CancelToken,
    done_tx: mpsc::Sender<TurnCompletion>,
) {
    // 1. 会话/步骤标题（决策上下文 + 日志归属；先取——早退路径也要带 session_id）
    let (session_id, step_title) = {
        let ge = sess.goal_engine.lock().await;
        let active = ge.active.as_ref();
        (
            active.map(|a| a.session_id.clone()).unwrap_or_default(),
            active
                .and_then(|a| a.steps.iter().find(|s| s.id == step_id))
                .map(|s| s.title.clone())
                .unwrap_or_else(|| step_id.clone()),
        )
    };

    // 2. 计划快照（注册表锁只在此短临界区持有）
    let snapshot = {
        let Some(reg) = app.try_state::<CuaPlanRegistry>() else {
            send_completion(
                &done_tx,
                &turn_id,
                session_id,
                failure_outcome("CUA 计划注册表缺失"),
            )
            .await;
            return;
        };
        let map = reg.inner.lock();
        map.get(&goal_id).map(|e| {
            (
                e.target.clone(),
                CuaDriveState {
                    budget: e.drive.budget.clone(),
                    history: e.drive.history.clone(),
                },
            )
        })
    };
    let Some((target, drive)) = snapshot else {
        send_completion(
            &done_tx,
            &turn_id,
            session_id,
            failure_outcome("CUA 计划已不存在（步骤回落失败）"),
        )
        .await;
        return;
    };

    // 3. 本回合急停令 + 两路观察者（抢占令牌 / 全局热键）
    let emergency = EmergencyStop::shared();
    let hotkey_fired = Arc::new(AtomicBool::new(false));
    let mut watchers = vec![];
    // 缺陷 K（realtest4）：急停闩锁不清除——热键按下后 hub.stop 永久保持触发态，
    // 后续所有新建目标在首个检查点被秒取消（真机观察 ≥8 分钟、跨 2 个新目标未解除），
    // 一次急停等于永久禁用桌面任务。消费语义（钉死）：急停只对**按下时刻在跑**
    // 的目标生效——回合开始瞬间把上次遗留的触发位原子消费掉；本回合开始之后
    // 的触发才由下方 watcher 捕获。必须放在 spawn watcher 之前的**主线程同步**
    // 执行，与「第一个检查点之前」的判定窗口对齐。
    consume_stale_hotkey_latch(&app);
    {
        let w_cancel = cancel.clone();
        let w_stop = emergency.clone();
        watchers.push(tauri::async_runtime::spawn(async move {
            w_cancel.cancelled().await;
            w_stop.trigger("回合被抢占/取消，CUA 注入中止");
        }));
    }
    if let Some(hub) = app.try_state::<CuaEmergencyHub>() {
        let hub_stop = hub.stop.clone();
        let local = emergency.clone();
        let flag = hotkey_fired.clone();
        watchers.push(tauri::async_runtime::spawn(async move {
            loop {
                if hub_stop.is_triggered() {
                    local.trigger("急停热键（Ctrl+Alt+F12）");
                    flag.store(true, Ordering::SeqCst);
                    return;
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }));
    }

    // 4. 生产依赖 + 阻塞执行一个原子四步（Phase 1 第二批起决策器为 LLM 决策器）
    let step_ctx = format!("执行目标步骤「{step_title}」——这是你交给她的桌面任务的当前一步");
    let deps = production_deps(&app, &emergency, &step_ctx);
    let exec_emergency = emergency.clone();
    let blocking = tauri::async_runtime::spawn_blocking(move || {
        let mut budget = drive.budget;
        let mut history = drive.history;
        let out = run_atomic_step(&deps, &exec_emergency, &target, &mut budget, &mut history);
        (out, budget, history)
    });
    let (outcome, budget, history) = match blocking.await {
        Ok(triple) => triple,
        Err(join_err) => (
            AtomicStepOutcome::Failed {
                error: format!("CUA 步骤任务 panic: {join_err}"),
            },
            crate::embodiment::gui::safety::ActionBudget::new(0),
            vec![],
        ),
    };
    for w in watchers {
        w.abort();
    }

    // 5. 驱动状态写回（预算/历史推进；哪怕回合被拒也保留——历史用于决策与审计）
    if let Some(reg) = app.try_state::<CuaPlanRegistry>() {
        let mut map = reg.inner.lock();
        if let Some(entry) = map.get_mut(&goal_id) {
            entry.drive = CuaDriveState { budget, history };
        }
    }

    // 6. 结果 → 引擎动作 + TurnCompletion（引擎锁只做短临界区操作）
    let engine_status = {
        let ge = sess.goal_engine.lock().await;
        ge.active.as_ref().map(|a| a.status.clone())
    };
    let verdict = verdict_for(&outcome, engine_status, hotkey_fired.load(Ordering::SeqCst));
    let completion_outcome = match verdict {
        CuaTurnVerdict::Success { reply_text } => TurnOutcome {
            reply_text,
            tool_calls: vec![],
            cancelled: false,
            error: None,
            warnings: vec![],
        },
        CuaTurnVerdict::Failure { error } => TurnOutcome {
            reply_text: String::new(),
            tool_calls: vec![],
            cancelled: false,
            error: Some(error),
            warnings: vec![],
        },
        CuaTurnVerdict::PauseGoal { message, summary } => {
            let (paused, report) = {
                let mut ge = sess.goal_engine.lock().await;
                let title = ge
                    .active
                    .as_ref()
                    .map(|a| a.title.clone())
                    .unwrap_or_default();
                let paused = ge
                    .pause(&goal_id, PauseReason::UserPaused, message.clone())
                    .is_ok();
                (
                    paused,
                    GoalReport {
                        goal_id: goal_id.clone(),
                        title,
                        result_summary: summary,
                        pause_reason: Some(PauseReason::UserPaused),
                        last_error: None,
                        pause_message: Some(message.clone()),
                    },
                )
            };
            if paused {
                crate::runtime::session::emit_goal_state(
                    &sess,
                    &app,
                    &goal_id,
                    EngineGoalStatus::Paused,
                    None,
                    Some(GoalPauseReasonPayload {
                        pause_reason: "UserPaused".into(),
                        message,
                    }),
                )
                .await;
                crate::runtime::session::enqueue_goal_report(&sess, &app, &report).await;
                sync_and_checkpoint(&sess, &app).await;
            }
            TurnOutcome {
                reply_text: String::new(),
                tool_calls: vec![],
                cancelled: false,
                error: Some(
                    report
                        .pause_message
                        .clone()
                        .unwrap_or_else(|| "CUA 挂起".into()),
                ),
                warnings: vec![],
            }
        }
        CuaTurnVerdict::CancelGoal { reason } => {
            {
                let mut ge = sess.goal_engine.lock().await;
                let _ = ge.cancel(&goal_id);
            }
            crate::runtime::session::emit_goal_state(
                &sess,
                &app,
                &goal_id,
                EngineGoalStatus::Cancelled,
                None,
                None,
            )
            .await;
            sync_and_checkpoint(&sess, &app).await;
            remove_cua_plan(&app, &goal_id);
            emit_log(&app, "warn", "CUA", &format!("CUA 目标已取消：{reason}"));
            TurnOutcome {
                reply_text: String::new(),
                tool_calls: vec![],
                cancelled: true,
                error: None,
                warnings: vec![],
            }
        }
        CuaTurnVerdict::NoEngineAction => TurnOutcome {
            reply_text: String::new(),
            tool_calls: vec![],
            cancelled: true,
            error: None,
            warnings: vec![],
        },
    };

    // 7. 目标已完成/已终止 → 计划随之注销（防注册表长草）
    if matches!(outcome, AtomicStepOutcome::Completed { .. }) {
        let done = {
            let ge = sess.goal_engine.lock().await;
            ge.active
                .as_ref()
                .map(|a| a.status == EngineGoalStatus::Completed || a.goal_id != goal_id)
                .unwrap_or(true)
        };
        if done {
            remove_cua_plan(&app, &goal_id);
        }
    }

    send_completion(&done_tx, &turn_id, session_id, completion_outcome).await;
}

async fn send_completion(
    done_tx: &mpsc::Sender<TurnCompletion>,
    turn_id: &str,
    session_id: String,
    outcome: TurnOutcome,
) {
    let _ = done_tx
        .send(TurnCompletion {
            turn_id: turn_id.to_string(),
            session_id,
            outcome,
        })
        .await;
}

fn failure_outcome(msg: &str) -> TurnOutcome {
    TurnOutcome {
        reply_text: String::new(),
        tool_calls: vec![],
        cancelled: false,
        error: Some(msg.to_string()),
        warnings: vec![],
    }
}

/// 暂停/取消后把引擎步骤同步回 TodoStore + 落检查点（照 handle_step_result 的口径）。
async fn sync_and_checkpoint<R: tauri::Runtime>(sess: &Arc<Session>, app: &AppHandle<R>) {
    crate::runtime::session::sync_goal_steps_to_todo(sess, app).await;
    crate::runtime::session::save_goal_checkpoint(sess, app).await;
}

// ══════════════════════════════════════════════════════════════════════════
// 测试锚（撤销授权→立刻被拒 / Aborted 归属 / 回合取消与急停）
// ══════════════════════════════════════════════════════════════════════════
#[cfg(test)]
mod tests;

// ──────────────────────────────────────────────
// 缺陷 R（realtest5）门禁：Tauri ACL 一致性静态校验。
//
// 背景：`cua_emergency_status` 已注册进 invoke_handler，但全工程没有它的
// 权限定义（permissions/autogenerated 缺 TOML），settings capability 也没
// 包含——前端 invoke 被 ACL 拒（"not allowed. Command not found"），
// `hotkeyAvailable` 永远 null，急停热键注册失败的红色警示永不渲染。
// 上轮"注册失败要警示"的修复在真机等于没生效，且没有任何门禁能发现
// "命令注册了但前端不可达"。这里用**静态文件校验**做四道门禁（不构建壳层）：
//   ① invoke_handler 注册的每个命令都有 permissions/autogenerated/<cmd>.toml；
//   ② 前端 invoke 的每个命令都被注册、有 TOML、且至少被一个 capability 放行；
//   ③ capability 里的 allow-* 权限都有对应 TOML（无悬空引用）；
//   ④ settings capability 明确放行 cua_emergency_status（R 的回归锚）。
// ──────────────────────────────────────────────
#[cfg(test)]
mod acl_gate_tests;
