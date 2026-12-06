use super::{ToolMeta, TOOL_TIMEOUT_FAST_SECS};
use crate::ai_chat::types::{DangerLevel, ToolDefinition, TurnKind};
use crate::events::{TaskViewRequest, TaskViewResult, EVENT_TASK_VIEW, EVENT_TASK_VIEW_RESULT};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::{Emitter, Listener, Manager};

pub const META: ToolMeta = ToolMeta {
    name: "task_view",
    danger: DangerLevel::Safe,
    concurrent: false,
    report_safe: false,
    minimal: true,
    builtin: true,
    timeout_secs: TOOL_TIMEOUT_FAST_SECS,
    retry_on_timeout: false,
    irreversible: false,
};

pub fn tool_definition() -> ToolDefinition {
    ToolDefinition {
        name: "task_view".into(),
        description: "用户要求查看具体执行时，直接调出指定任务的原生 Agent 界面（默认 view=native），不让用户先去 Agent 空间找标签。不支持同会话实时附着时如实说明，绝不另起任务冒充；仅明确要求查看日志时用 view=live；不重新派发任务；收到打开回执才能说已打开。只问进度用 task_get。".into(),
        input_schema: serde_json::json!({"type":"object","properties":{
            "task_id":{"type":"string","description":"task_list 中的完整或短任务 ID"},
            "view":{"type":"string","enum":["live","native"],"default":"native"}
        },"required":["task_id"]}),
        output_schema: None, danger_level: DangerLevel::Safe,
    }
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
    #[test]
    fn view_is_not_a_background_report_action_or_retryable_operation() {
        assert!(!META.report_safe && !META.retry_on_timeout && !META.concurrent);
        assert_eq!(
            tool_definition().input_schema["properties"]["view"]["default"],
            "native"
        );
        assert_eq!(
            tool_definition().input_schema["properties"]["view"]["enum"],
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
