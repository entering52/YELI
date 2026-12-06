// Rust 任务终态 → 待办回填 → 原始线程隐藏汇报；公共事件仅用于展示。

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tauri::{Emitter, Manager};
use tokio::sync::mpsc;

use crate::ai_chat::types::TurnKind;
use crate::events::EVENT_TASK_STATUS;
use crate::orchestrator::worker::TaskStatusEvent;
use crate::runtime::protocol::Op;
use crate::session_loop::pending_queue::{
    PendingInput, PendingQueue, MAX_PENDING_ITEMS, PRIORITY_NOTIFICATION,
};
use crate::session_loop::types::{TurnInput, TurnLimits, TurnSource};

/// 隐藏回合默认限制：最多 3 轮工具反馈 + 180s 强制终止（终止守卫表）。
/// 2026-08-22 60s→180s：慢引擎（免费 opencode zen 实测）首 token 可超 60s，
/// 60s 强杀曾致委托完成后汇报黑洞（回合 cancelled=true。通知不重试不回补，
/// 用户侧即「完成了却永远收不到通知」）。180s 与 Normal 回合常规预算对齐。
const HIDDEN_TURN_MAX_ROUNDS: u32 = 3;
const HIDDEN_TURN_MAX_DURATION: Duration = Duration::from_secs(180);

/// D8 过滤：用户主动取消（CancelledByUser）不生成隐藏回合（仅写历史由前端既有监听做）。
/// 其余终态（completed/failed/timeout + cancelled[system/shutdown]）应汇报。
fn should_notify(status: &str, cancel_source: Option<&str>) -> bool {
    !(status == "cancelled" && cancel_source == Some("user"))
}

struct NotificationRoute {
    thread_id: String,
    running: Arc<AtomicBool>,
    drainer: NotificationDrainer,
    wake_sender: Option<mpsc::Sender<Op>>,
}

#[derive(Clone, Default)]
struct NotificationRoutes {
    sessions: Arc<Mutex<HashMap<String, BTreeMap<uuid::Uuid, NotificationRoute>>>>,
}

#[must_use = "dropping the registration unregisters the notification route"]
pub(crate) struct NotificationRegistration {
    routes: NotificationRoutes,
    session_id: String,
    token: uuid::Uuid,
    running: Arc<AtomicBool>,
}

impl NotificationRegistration {
    pub(crate) fn shutdown(&mut self) {
        let mut sessions = self
            .routes
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // 与入队/唤醒共用短锁，注销后旧投递不能继续工作。
        self.running.store(false, Ordering::SeqCst);
        if let Some(tokens) = sessions.get_mut(&self.session_id) {
            tokens.remove(&self.token);
            if tokens.is_empty() {
                sessions.remove(&self.session_id);
            }
        }
    }
}

impl Drop for NotificationRegistration {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// 隐藏回合 NotificationDrainer — 编排在 Session（原 SessionLoop 侧，D1）。
#[derive(Clone)]
pub struct NotificationDrainer {
    /// 已过滤 + 已合成模板的隐藏回合队列（复用 PendingQueue 的 5s 去重 + 上限 50 限流）。
    /// 发布路径与会话循环共用短锁，不跨 await。
    pending: Arc<Mutex<PendingQueue>>,
}

impl NotificationDrainer {
    pub fn new() -> Self {
        Self {
            pending: Arc::new(Mutex::new(PendingQueue::new())),
        }
    }

    pub(crate) fn register_route<R: tauri::Runtime>(
        &self,
        app: &tauri::AppHandle<R>,
        session_id: &str,
        thread_id: &str,
        running: Arc<AtomicBool>,
        wake_sender: Option<mpsc::Sender<Op>>,
    ) -> NotificationRegistration {
        app.manage(NotificationRoutes::default());
        let routes = app.state::<NotificationRoutes>().inner().clone();
        let token = uuid::Uuid::new_v4();
        routes
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(session_id.to_string())
            .or_default()
            .insert(
                token,
                NotificationRoute {
                    thread_id: thread_id.to_string(),
                    running: running.clone(),
                    drainer: self.clone(),
                    wake_sender,
                },
            );
        NotificationRegistration {
            routes,
            session_id: session_id.to_string(),
            token,
            running,
        }
    }

    /// 唯一性门后的私有入口：保持 D8、模板、PendingQueue 去重/限流。
    /// 返回入队后的长度；调用方在释放路由锁之后记日志。
    fn accept_task_status(&self, payload: &TaskStatusEvent) -> Option<usize> {
        let turn = Self::build_turn_input(payload)?;
        let mut guard = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let outcome = guard.enqueue(PendingInput::new(
            PRIORITY_NOTIFICATION,
            turn,
            Some(payload.task_id.clone()),
        ));
        if matches!(
            outcome,
            crate::session_loop::pending_queue::EnqueueOutcome::RejectedFull
        ) {
            return None;
        }
        Some(guard.len())
    }

    /// 按 turn_id 从待处理队列移除（取消事件：队列中已合成但未开始的隐藏回合）。
    pub fn cancel_by_turn_id(&self, turn_id: &str) -> usize {
        match self.pending.lock() {
            Ok(mut g) => g.cancel_by_turn_id(turn_id),
            Err(poisoned) => poisoned.into_inner().cancel_by_turn_id(turn_id),
        }
    }

    /// 心跳泵 `maybe_drain_notification`：弹出一条已合成的隐藏回合（队列空则 None）。
    pub fn next(&self) -> Option<TurnInput> {
        let mut guard = match self.pending.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.pop_front().map(|input| input.turn)
    }

    /// 待处理隐藏回合是否为空（emit_idle_if_idle 判定用）。
    pub fn is_empty(&self) -> bool {
        match self.pending.lock() {
            Ok(g) => g.is_empty(),
            Err(poisoned) => poisoned.into_inner().is_empty(),
        }
    }

    /// 内部队列长度（测试/日志用）。
    pub fn len(&self) -> usize {
        match self.pending.lock() {
            Ok(g) => g.len(),
            Err(poisoned) => poisoned.into_inner().len(),
        }
    }

    /// D8 + cancel_source 过滤 + 终态模板合成隐藏回合 TurnInput。
    /// 返回 None = 该终态不生成隐藏回合（用户主动取消 / 非终态）。
    pub fn build_turn_input(payload: &TaskStatusEvent) -> Option<TurnInput> {
        let status = payload.status.as_str();
        if !should_notify(status, payload.cancel_source.as_deref()) {
            return None;
        }
        let template = match status {
            "completed" => {
                let result_summary = payload
                    .summary
                    .clone()
                    .or_else(|| payload.result.as_ref().map(|r| r.summary.clone()))
                    .unwrap_or_default();
                format!(
                    "你之前派发的委托任务（task_id: {}）已完成。结果摘要：{result_summary}。请审阅并向用户汇报结果；如需详情可用 task 工具（action=get）查询。",
                    payload.task_id
                )
            }
            "failed" => {
                let error = payload
                    .result
                    .as_ref()
                    .map(|r| r.errors.join(", "))
                    .filter(|s| !s.is_empty())
                    .or_else(|| payload.summary.clone())
                    .unwrap_or_default();
                format!(
                    "你之前派发的委托任务（task_id: {}）失败了。错误信息：{error}。请向用户说明情况，并给出建议；如需详情可用 task 工具（action=get）查询。",
                    payload.task_id
                )
            }
            "cancelled" => {
                // 已过滤 cancel_source=="user"；此处为系统/关机取消
                let reason = payload.summary.clone().unwrap_or_else(|| "系统取消".into());
                format!(
                    "你之前派发的委托任务（task_id: {}）已被系统取消。原因：{reason}。请告知用户。",
                    payload.task_id
                )
            }
            "timeout" => format!(
                "你之前派发的委托任务（task_id: {}）超时未完成。请告知用户，并询问是否继续。",
                payload.task_id
            ),
            _ => return None, // 非终态（started/running）不生成回合
        };

        Some(TurnInput {
            turn_id: uuid::Uuid::new_v4().to_string(),
            session_id: payload.session_id.clone(),
            turn_kind: TurnKind::HiddenReport,
            source: TurnSource::Notification(payload.task_id.clone()),
            user_message: None,
            system_prompt_override: Some(template),
            turn_limits: Some(TurnLimits::new(
                Some(HIDDEN_TURN_MAX_ROUNDS),
                Some(HIDDEN_TURN_MAX_DURATION),
                false,
            )),
            request: None,
        })
    }
}

impl NotificationRoutes {
    fn deliver(&self, payload: &TaskStatusEvent) -> Option<usize> {
        let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let origin = payload.origin_thread_id.as_deref()?;
        let tokens = sessions.get(&payload.session_id)?;
        let mut owners = tokens
            .values()
            .filter(|route| route.running.load(Ordering::SeqCst) && route.thread_id == origin);
        let route = owners.next()?;
        if owners.next().is_some() || route.wake_sender.as_ref().is_some_and(|tx| tx.is_closed()) {
            return None;
        }
        let len = route.drainer.accept_task_status(payload)?;
        if let Some(tx) = &route.wake_sender {
            // Full 时已有 Op 驱动泵；不留下可在注销后唤醒的异步 send。
            let _ = tx.try_send(Op::Pump);
        }
        Some(len)
    }
}

// 公共事件仅展示；状态回填和隐藏回合只能由 Rust 生产者通过此入口提交。
pub(crate) async fn publish_task_status<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    payload: TaskStatusEvent,
) {
    if matches!(
        payload.status.as_str(),
        "completed" | "failed" | "cancelled" | "timeout"
    ) {
        apply_terminal_status(app, &payload).await;
        if should_notify(&payload.status, payload.cancel_source.as_deref()) {
            let delivered = app
                .try_state::<NotificationRoutes>()
                .and_then(|routes| routes.deliver(&payload));
            if let Some(len) = delivered {
                crate::emit_log(
                    app,
                    "info",
                    "Runtime",
                    &format!(
                        "notification 已入队(task {}, status {})",
                        payload.task_id, payload.status
                    ),
                );
                if len >= MAX_PENDING_ITEMS {
                    crate::emit_log(app, "warn", "Runtime", "notification 队列达到上限");
                }
            } else {
                crate::emit_log(app, "warn", "Runtime", &format!(
                    "task-status 汇报已抑制：session {} 缺少原始线程、线程不可投递或队列拒收（task {}）；任务状态仍可查询（task still observable via task action=get/list）",
                    payload.session_id, payload.task_id
                ));
            }
        }
    }
    if let Err(error) = app.emit(EVENT_TASK_STATUS, &payload) {
        crate::emit_log(
            app,
            "warn",
            "Runtime",
            &format!("task-status 展示事件发射失败: {error}"),
        );
    }
}

/// 委托终态 → TodoStore 主动回填（2026-10-18，交付信任 eval 实测缺陷）。
///
/// 背景：任务项原先只在 `task action=get` / `task action=output` 被调用时**惰性回填**。但委托完成后的
/// 后台汇报回合经常只 `read` 产物文件、不查任务项 —— 于是文件已交付、终态事件已
/// `completed`，任务项却永远停在 `in_progress`，用户无法从工作区任务列表验收结果。
///
/// 口径：
/// - 只处理终态事件（started/running 不动）；
/// - 只把 `in_progress` 推到终态，不覆盖用户手动改过的 completed/cancelled/failed；
/// - output 仅在为空时写入，避免覆盖 `task action=output` 已回填的更详细结果。
async fn apply_terminal_status<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    payload: &TaskStatusEvent,
) {
    let status = match payload.status.as_str() {
        "completed" => "completed",
        // 与 task_tools::status_from_result 同一映射：Timeout 归并成 failed（原因行才有区分）
        "failed" | "timeout" => "failed",
        "cancelled" => "cancelled",
        _ => return,
    };
    let Some(store) = app.try_state::<crate::ai_chat::tools::todo::TodoStore>() else {
        return;
    };
    let output = payload
        .result
        .as_ref()
        .map(crate::ai_chat::tools::task_tools::summarize_result)
        .or_else(|| payload.summary.clone());
    let task_id = payload.task_id.clone();
    store
        .apply(app, move |s| {
            let Some(t) = s
                .todos
                .iter_mut()
                .chain(s.steps.iter_mut())
                .find(|t| t.exec_task_id.as_deref() == Some(task_id.as_str()))
            else {
                return;
            };
            if t.status == "in_progress" {
                t.status = status.to_string();
            }
            if t.output.is_none() {
                t.output = output.clone();
            }
        })
        .await;
}

impl Default for NotificationDrainer {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orchestrator::worker::DelegationResult;

    fn status_event(
        status: &str,
        cancel_source: Option<&str>,
        summary: Option<&str>,
        errors: Vec<&str>,
    ) -> TaskStatusEvent {
        let result = if status == "completed" {
            Some(DelegationResult::success(
                summary.unwrap_or("summary"),
                vec![],
            ))
        } else if status == "failed" {
            Some(DelegationResult::failure(
                "failure",
                errors.into_iter().map(|s| s.to_string()).collect(),
            ))
        } else if status == "timeout" {
            Some(DelegationResult::timeout("timed out"))
        } else {
            None
        };
        TaskStatusEvent {
            task_id: "T1".into(),
            adapter_name: "opencode".into(),
            session_id: "s1".into(),
            origin_thread_id: None,
            status: status.into(),
            summary: summary.map(|s| s.into()),
            result,
            cancel_source: cancel_source.map(|s| s.into()),
        }
    }

    #[test]
    fn should_notify_matrix_d8() {
        assert!(
            !should_notify("cancelled", Some("user")),
            "用户主动取消不汇报"
        );
        assert!(should_notify("cancelled", Some("system")));
        assert!(should_notify("cancelled", Some("shutdown")));
        assert!(should_notify("cancelled", None));
        assert!(should_notify("completed", None));
        assert!(should_notify("failed", None));
        assert!(should_notify("timeout", None));
    }

    #[test]
    fn build_success_template() {
        let ev = status_event("completed", None, Some("修复了登录页 flex 布局"), vec![]);
        let turn = NotificationDrainer::build_turn_input(&ev).expect("completed 应生成回合");
        assert_eq!(turn.turn_kind, TurnKind::HiddenReport);
        assert!(matches!(turn.source, TurnSource::Notification(ref t) if t == "T1"));
        assert_eq!(turn.session_id, "s1");
        assert_eq!(
            turn.turn_limits.as_ref().map(|l| l.max_rounds),
            Some(Some(3))
        );
        assert_eq!(
            turn.turn_limits.as_ref().map(|l| l.max_duration),
            Some(Some(HIDDEN_TURN_MAX_DURATION))
        );
        let tmpl = turn.system_prompt_override.unwrap();
        assert!(tmpl.contains("已完成"), "template: {tmpl}");
        assert!(
            tmpl.contains("task_id: T1"),
            "模板应带 task_id（LLM 可 task action=get 查询）: {tmpl}"
        );
        assert!(tmpl.contains("修复了登录页 flex 布局"), "含结果摘要");
    }

    #[test]
    fn build_failed_template_includes_errors() {
        let ev = status_event("failed", None, None, vec!["lint error", "test failed"]);
        let turn = NotificationDrainer::build_turn_input(&ev).expect("failed 应生成回合");
        let tmpl = turn.system_prompt_override.unwrap();
        assert!(tmpl.contains("失败"), "template: {tmpl}");
        assert!(tmpl.contains("task_id: T1"), "模板应带 task_id: {tmpl}");
        assert!(tmpl.contains("lint error, test failed"), "含错误信息");
    }

    #[test]
    fn build_cancelled_by_system_template() {
        let ev = status_event("cancelled", Some("system"), Some("资源限制"), vec![]);
        let turn = NotificationDrainer::build_turn_input(&ev).expect("system cancelled 应生成回合");
        let tmpl = turn.system_prompt_override.unwrap();
        assert!(tmpl.contains("已被系统取消"), "template: {tmpl}");
        assert!(tmpl.contains("task_id: T1"), "模板应带 task_id: {tmpl}");
        assert!(tmpl.contains("资源限制"), "含取消原因");
    }

    #[test]
    fn build_cancelled_by_user_returns_none() {
        let ev = status_event("cancelled", Some("user"), Some("用户取消"), vec![]);
        assert!(
            NotificationDrainer::build_turn_input(&ev).is_none(),
            "用户主动取消不生成隐藏回合"
        );
    }

    #[test]
    fn build_timeout_template() {
        let ev = status_event("timeout", None, None, vec![]);
        let turn = NotificationDrainer::build_turn_input(&ev).expect("timeout 应生成回合");
        assert!(turn
            .system_prompt_override
            .as_deref()
            .unwrap()
            .contains("超时未完成"));
    }

    #[test]
    fn build_non_terminal_returns_none() {
        let ev = status_event("started", None, Some("正在启动"), vec![]);
        assert!(
            NotificationDrainer::build_turn_input(&ev).is_none(),
            "非终态不生成回合"
        );
    }

    #[test]
    fn drainer_dedup_same_task_id() {
        let drainer = NotificationDrainer::new();
        let ev1 = status_event("failed", None, None, vec!["err1"]);
        let ev2 = status_event("completed", None, Some("新结果"), vec![]);
        {
            let mut guard = drainer.pending.lock().unwrap();
            let t1 = NotificationDrainer::build_turn_input(&ev1).unwrap();
            let _ = guard.enqueue(PendingInput::new(
                PRIORITY_NOTIFICATION,
                t1,
                Some("T1".into()),
            ));
            let t2 = NotificationDrainer::build_turn_input(&ev2).unwrap();
            let _ = guard.enqueue(PendingInput::new(
                PRIORITY_NOTIFICATION,
                t2,
                Some("T1".into()),
            ));
        }
        // 同 task_id 5s 窗口内 → 替换旧槽（同任务多终态以最后到达为准）
        assert_eq!(drainer.len(), 1);
        let popped = drainer.next().expect("有隐藏回合");
        assert!(
            popped
                .system_prompt_override
                .as_deref()
                .unwrap()
                .contains("已完成"),
            "最后到达的 completed 覆盖 failed"
        );
    }

    #[test]
    fn drainer_is_empty_and_len() {
        let drainer = NotificationDrainer::new();
        assert!(drainer.is_empty());
        let ev = status_event("failed", None, None, vec!["err"]);
        let turn = NotificationDrainer::build_turn_input(&ev).unwrap();
        {
            let mut guard = drainer.pending.lock().unwrap();
            let _ = guard.enqueue(PendingInput::new(
                PRIORITY_NOTIFICATION,
                turn,
                Some("T9".into()),
            ));
        }
        assert_eq!(drainer.len(), 1);
        assert!(!drainer.is_empty());
        assert!(drainer.next().is_some());
        assert!(drainer.is_empty());
    }

    // ── 委托终态 → TodoStore 主动回填（2026-10-18）────────────────────────

    fn mock_app_with_todo() -> (
        tauri::App<tauri::test::MockRuntime>,
        tauri::AppHandle<tauri::test::MockRuntime>,
        crate::config::TestStoreGuard,
    ) {
        use tauri::Manager;
        let lock = crate::config::test_store_lock();
        let app = tauri::test::mock_builder()
            .build(crate::test_support::isolated_mock_context())
            .expect("mock app build failed");
        let handle = app.handle().clone();
        handle.manage(crate::ai_chat::tools::todo::TodoStore::new());
        (app, handle, lock)
    }

    async fn seed_bound_task(
        handle: &tauri::AppHandle<tauri::test::MockRuntime>,
        exec_id: &str,
        status: &str,
    ) {
        use tauri::Manager;
        let id = uuid::Uuid::new_v4().to_string();
        let exec = exec_id.to_string();
        let status = status.to_string();
        handle
            .state::<crate::ai_chat::tools::todo::TodoStore>()
            .apply(handle, move |s| {
                s.todos.push(crate::ai_chat::tools::todo::TodoItem {
                    id,
                    title: "委托任务".into(),
                    status,
                    order: 0,
                    exec_task_id: Some(exec),
                    output: None,
                    remind_at: None,
                    reminded_at: None,
                });
            })
            .await;
    }

    fn terminal_event(task_id: &str, status: &str, summary: &str) -> TaskStatusEvent {
        TaskStatusEvent {
            task_id: task_id.into(),
            adapter_name: "opencode".into(),
            session_id: "s-1".into(),
            origin_thread_id: None,
            status: status.into(),
            summary: Some(summary.into()),
            result: None,
            cancel_source: None,
        }
    }

    async fn todo_of(
        handle: &tauri::AppHandle<tauri::test::MockRuntime>,
        exec_id: &str,
    ) -> crate::ai_chat::tools::todo::TodoItem {
        use tauri::Manager;
        let snap = handle
            .state::<crate::ai_chat::tools::todo::TodoStore>()
            .snapshot()
            .await;
        snap.todos
            .into_iter()
            .find(|t| t.exec_task_id.as_deref() == Some(exec_id))
            .expect("task item")
    }

    /// 后台汇报回合不一定调 task action=get/output —— 终态必须自己落任务项，
    /// 否则文件已交付、任务列表却永远停在 in_progress（用户无法验收）。
    #[tokio::test]
    async fn terminal_status_backfills_in_progress_item() {
        let (_app, handle, _lock) = mock_app_with_todo();
        seed_bound_task(&handle, "exec-1", "in_progress").await;

        apply_terminal_status(&handle, &terminal_event("exec-1", "completed", "创建成功")).await;

        let t = todo_of(&handle, "exec-1").await;
        assert_eq!(t.status, "completed");
        assert!(t.output.as_deref().unwrap_or("").contains("创建成功"));
    }

    #[tokio::test]
    async fn terminal_status_timeout_maps_to_failed() {
        let (_app, handle, _lock) = mock_app_with_todo();
        seed_bound_task(&handle, "exec-2", "in_progress").await;

        apply_terminal_status(&handle, &terminal_event("exec-2", "timeout", "超时")).await;

        assert_eq!(todo_of(&handle, "exec-2").await.status, "failed");
    }

    #[tokio::test]
    async fn terminal_status_does_not_override_manual_state() {
        let (_app, handle, _lock) = mock_app_with_todo();
        seed_bound_task(&handle, "exec-3", "completed").await;

        apply_terminal_status(&handle, &terminal_event("exec-3", "failed", "失败")).await;

        assert_eq!(
            todo_of(&handle, "exec-3").await.status,
            "completed",
            "手动状态不得被终态事件覆盖"
        );
    }

    #[tokio::test]
    async fn non_terminal_status_ignored() {
        let (_app, handle, _lock) = mock_app_with_todo();
        seed_bound_task(&handle, "exec-4", "in_progress").await;

        apply_terminal_status(&handle, &terminal_event("exec-4", "started", "启动")).await;

        let t = todo_of(&handle, "exec-4").await;
        assert_eq!(t.status, "in_progress");
        assert!(t.output.is_none());
    }
}
