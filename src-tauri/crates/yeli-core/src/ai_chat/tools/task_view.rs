//! `task` 工具的 `view` action：调出 Agent 空间窗口里指定任务的原生界面。
//! 工具定义与目录登记在 `task_tools`（8 个 `task_*` 合并为单一 `task`）；本文件只放窗口联动执行体。
//!
//! `open_task_view` 是主窗口（委托面板点击）与 LLM 工具共用的唯一入口：显示 + 聚焦 Agent 空间，
//! 发 `orchestrator://task-view`，等窗口回执。冷启动竞态：窗口刚建、前端监听尚未注册时事件会丢，
//! 故发事件前先把请求暂存到 `PENDING_TASK_VIEW`；`useAgentSpace` 订阅完成后调
//! `get_pending_task_view` 取走并执行（同一 request_id 前端去重，只处理一次）。
use crate::ai_chat::types::TurnKind;
use crate::events::{TaskViewRequest, TaskViewResult, EVENT_TASK_VIEW, EVENT_TASK_VIEW_RESULT};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{Emitter, Listener, Manager};

/// 暂存保鲜期：超过则丢弃（防 webview 异常重载后跳到早已过期的任务）。与回执等待上限一致。
const PENDING_FRESH: Duration = Duration::from_secs(15);

static PENDING_TASK_VIEW: Mutex<Option<(TaskViewRequest, Instant)>> = Mutex::new(None);

fn stash_pending(request: TaskViewRequest) {
    *PENDING_TASK_VIEW.lock().unwrap_or_else(|e| e.into_inner()) = Some((request, Instant::now()));
}

/// 只清自己那一条：并发的下一次请求已覆盖暂存时不得误删。
fn clear_pending(request_id: &str) {
    let mut slot = PENDING_TASK_VIEW.lock().unwrap_or_else(|e| e.into_inner());
    if slot
        .as_ref()
        .is_some_and(|(r, _)| r.request_id == request_id)
    {
        *slot = None;
    }
}

fn take_pending() -> Option<TaskViewRequest> {
    PENDING_TASK_VIEW
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
        .filter(|(_, at)| at.elapsed() < PENDING_FRESH)
        .map(|(request, _)| request)
}

/// Agent 空间挂载后拉取暂存的查看请求（拉取即取走）。前端只在已订阅 task-view 之后调用。
pub fn get_pending_task_view() -> Option<TaskViewRequest> {
    take_pending()
}

struct ViewListener<R: tauri::Runtime>(tauri::AppHandle<R>, tauri::EventId);
impl<R: tauri::Runtime> Drop for ViewListener<R> {
    fn drop(&mut self) {
        self.0.unlisten(self.1);
    }
}

pub async fn execute<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    args: &str,
    kind: &TurnKind,
) -> Result<String, String> {
    if !matches!(kind, TurnKind::Normal) {
        return Err("仅用户对话回合可以请求打开委托界面".into());
    }
    let value: serde_json::Value = serde_json::from_str(args).map_err(|e| e.to_string())?;
    let raw_id = value["task_id"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or("缺少 task_id")?;
    let view = value["view"].as_str().unwrap_or("native");
    if !matches!(view, "live" | "native") {
        return Err("view 只允许 live 或 native".into());
    }
    let snapshot = app.state::<super::todo::TodoStore>().snapshot().await;
    let task_id = super::task_tools::find_item(&snapshot, raw_id)
        .map(|item| item.exec_task_id.as_deref().unwrap_or(&item.id))
        .unwrap_or(raw_id)
        .to_owned();
    open_task_view(app, task_id, view).await
}

/// 显示并聚焦 Agent 空间，定位到指定任务（`live` 实时页 / `native` 原生界面），等窗口回执。
/// 窗口尚未创建时报错：主窗口先经 `useAuxWindows().agent.open()` 建窗再调本命令。
pub async fn open_task_view<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    task_id: String,
    view: &str,
) -> Result<String, String> {
    if !matches!(view, "live" | "native") {
        return Err("view 只允许 live 或 native".into());
    }
    crate::orchestrator::commands::orchestrator_get_record(
        app.clone(),
        app.state(),
        task_id.clone(),
    )
    .await?;
    let window = app
        .get_webview_window("agent-space")
        .ok_or("Agent 空间窗口尚未就绪，请先打开一次 Agent 空间；没有创建或重启委托")?;
    let request_id = uuid::Uuid::new_v4().to_string();
    let request_id_for_clear = request_id.clone();
    let request = TaskViewRequest {
        request_id: request_id.clone(),
        task_id,
        view: view.into(),
    };
    let (tx, rx) = tokio::sync::oneshot::channel();
    let sender = Arc::new(Mutex::new(Some(tx)));
    let listener = app.listen(EVENT_TASK_VIEW_RESULT, move |event| {
        let Ok(result) = serde_json::from_str::<TaskViewResult>(event.payload()) else {
            return;
        };
        if result.request_id != request_id {
            return;
        }
        if let Ok(mut slot) = sender.lock() {
            if let Some(tx) = slot.take() {
                let _ = tx.send(result);
            }
        }
    });
    let _guard = ViewListener(app.clone(), listener);
    // 先暂存再广播：窗口刚建、监听未就绪时事件丢失，挂载后经 get_pending_task_view 拉取
    stash_pending(request.clone());
    let outcome = show_and_wait(&window, app, request, rx).await;
    clear_pending(&request_id_for_clear);
    outcome
}

async fn show_and_wait<R: tauri::Runtime>(
    window: &tauri::WebviewWindow<R>,
    app: &tauri::AppHandle<R>,
    request: TaskViewRequest,
    rx: tokio::sync::oneshot::Receiver<TaskViewResult>,
) -> Result<String, String> {
    window
        .unminimize()
        .map_err(|e| format!("恢复 Agent 空间失败: {e}"))?;
    window
        .show()
        .map_err(|e| format!("显示 Agent 空间失败: {e}"))?;
    window
        .set_focus()
        .map_err(|e| format!("聚焦 Agent 空间失败: {e}"))?;
    app.emit_to("agent-space", EVENT_TASK_VIEW, request)
        .map_err(|e| format!("请求查看失败: {e}"))?;
    match tokio::time::timeout(Duration::from_secs(15), rx).await {
        Ok(Ok(result)) if result.opened => Ok(result.note),
        Ok(Ok(result)) => Err(result.note),
        _ => Err(
            "已请求显示 Agent 空间，但未收到界面确认；不能声称原生界面已打开，请查看窗口状态"
                .into(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai_chat::tools::task_tools::{tool_definition, META};

    #[test]
    fn view_schema_defaults_to_native_and_view_is_not_a_report_action() {
        // 合并后的 `task` 不整体并行 / 超时重试；汇报回合只放行只读 action，且 `view`（弹窗口）不在其中
        assert!(!META.retry_on_timeout && !META.concurrent);
        let report_actions = crate::ai_chat::tools::report_safe_actions("task").unwrap();
        assert!(!report_actions.contains(&"view"));
        assert!(!crate::ai_chat::tools::is_report_turn_call_safe(
            "task",
            r#"{"action":"view","task_id":"x"}"#
        ));
        let def = tool_definition();
        assert_eq!(def.input_schema["properties"]["view"]["default"], "native");
        assert_eq!(
            def.input_schema["properties"]["view"]["enum"],
            serde_json::json!(["live", "native"])
        );
    }
    #[test]
    fn pending_view_is_taken_once_and_only_cleared_by_its_own_request() {
        // 同一个静态槽：全部断言放在一个测试里，避免并行测试互相覆盖
        let req = |id: &str| TaskViewRequest {
            request_id: id.into(),
            task_id: format!("task-{id}"),
            view: "live".into(),
        };
        stash_pending(req("a"));
        let taken = get_pending_task_view().expect("暂存应可取走");
        assert_eq!(taken.task_id, "task-a");
        assert!(get_pending_task_view().is_none(), "取走即清空，不会双执行");

        stash_pending(req("b"));
        clear_pending("a");
        assert_eq!(
            get_pending_task_view().map(|r| r.request_id),
            Some("b".into()),
            "旧请求收尾不得删掉新请求的暂存"
        );

        stash_pending(req("c"));
        clear_pending("c");
        assert!(get_pending_task_view().is_none());

        *PENDING_TASK_VIEW.lock().unwrap() = Some((
            req("old"),
            Instant::now() - PENDING_FRESH - Duration::from_secs(1),
        ));
        assert!(get_pending_task_view().is_none(), "过期暂存丢弃");
    }

    #[tokio::test]
    async fn open_task_view_rejects_unknown_view() {
        let app = tauri::test::mock_builder()
            .build(crate::test_support::isolated_mock_context())
            .unwrap();
        assert!(open_task_view(app.handle(), "t".into(), "terminal")
            .await
            .unwrap_err()
            .contains("live 或 native"));
    }

    #[tokio::test]
    async fn internal_turns_cannot_open_windows() {
        let app = tauri::test::mock_builder()
            .build(crate::test_support::isolated_mock_context())
            .unwrap();
        for kind in [
            TurnKind::HiddenReport,
            TurnKind::GoalStep,
            TurnKind::GoalCompletionReport,
        ] {
            assert!(execute(app.handle(), "{}", &kind)
                .await
                .unwrap_err()
                .contains("仅用户对话回合"));
        }
    }
}
