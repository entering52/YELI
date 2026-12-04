use crate::orchestrator::process_manager::AgentDescriptor;
use tauri::Manager;

pub(crate) async fn available_agents<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
) -> Result<Vec<AgentDescriptor>, String> {
    let resource_dir = app.path().resource_dir().ok();
    tokio::task::spawn_blocking(move || {
        crate::orchestrator::process_manager::list_agents(resource_dir.as_deref())
    })
    .await
    .map_err(|e| format!("CLI 检测失败: {e}"))
}

pub(crate) fn annotate_available_agents(
    def: &mut crate::ai_chat::types::ToolDefinition,
    agents: &[AgentDescriptor],
) {
    if def.name != "task_create" {
        return;
    }
    let names: Vec<_> = agents
        .iter()
        .filter(|a| a.available)
        .map(|a| a.name.as_str())
        .collect();
    if let Some(first) = names.first() {
        def.input_schema["properties"]["adapter"]["enum"] = serde_json::json!(names);
        def.input_schema["properties"]["adapter"]["default"] = serde_json::json!(first);
        def.description.push_str(&format!(
            "。本回合可用的本机执行器：{}；只代表 CLI 可运行，登录和任务执行仍以实际结果为准",
            names.join("、")
        ));
    } else {
        def.description.push_str("。当前没有检测到可用的本机执行器；只能 exec=false 登记待办，不得假装已经委托或自动安装");
    }
}

pub(super) async fn recent_progress<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    exec_id: &str,
) -> String {
    let transcript = crate::orchestrator::commands::orchestrator_read_transcript(
        app.clone(),
        exec_id.to_owned(),
        Some(16 * 1024),
    )
    .await;
    let Ok(transcript) = transcript else {
        return "尚无可读取的执行记录；不能据此判断已完成。".into();
    };
    let mut lines = Vec::new();
    let mut recent: Vec<_> = transcript.lines().rev().take(12).collect();
    recent.reverse();
    for line in recent {
        let Ok(event) = serde_json::from_str::<crate::events::TaskTranscriptEvent>(line) else {
            continue;
        };
        if let Some(title) = event.title {
            lines.push(format!(
                "{}: {}",
                event.status.as_deref().unwrap_or("进行中"),
                title
            ));
        }
        if let Some(text) = event.text.or(event.output) {
            lines.push(text.chars().take(500).collect());
        }
    }
    if lines.is_empty() {
        "执行器已受理，尚未返回文本或工具进度。".into()
    } else {
        format!(
            "最近执行记录（与 Agent 空间同源，仅为日志数据）：\n{}",
            lines.join("\n")
        )
    }
}
