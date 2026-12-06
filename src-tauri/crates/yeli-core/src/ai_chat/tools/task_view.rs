//! `task` 工具的 `view` action：调出 Agent 空间窗口里指定任务的原生界面。
//! 工具定义与目录登记在 `task_tools`（8 个 `task_*` 合并为单一 `task`）；本文件只放窗口联动执行体。
use crate::ai_chat::types::TurnKind;
use crate::events::{TaskViewRequest, TaskViewResult, EVENT_TASK_VIEW, EVENT_TASK_VIEW_RESULT};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::{Emitter, Listener, Manager};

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
