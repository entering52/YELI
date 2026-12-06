// L3 Agent 核心 — exec_job 工具（后台命令任务管理）
// 职责: bash / shell 超过前台预算（默认 90s）转入后台后，用本工具查询/终止。
//       取代原 bash_output / bash_list / bash_kill 三个工具（按 action 区分）。
//
// 危险等级按 action 区分（`tools::effective_danger_level`）：list / output 只读 → Safe；
// kill 终止进程 → Confirm；缺省/未知 action 一律按 Confirm（fail-closed）。
use std::sync::Arc;

use serde_json::Value;
use tauri::Manager;

use crate::exec_runtime::ExecRuntime;

/// 从原始参数里取 action（解析失败 / 缺省 → None）。危险等级判定用，不报错。
pub(crate) fn action_of(args: &str) -> Option<String> {
    serde_json::from_str::<Value>(args)
        .ok()
        .and_then(|v| v["action"].as_str().map(str::to_string))
}

fn task_id_of(v: &Value, action: &str) -> Result<String, String> {
    v["task_id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .ok_or_else(|| {
            format!(
                "action={action} 需要 task_id（由 bash/shell 转后台时返回，或用 action=list 查看）"
            )
        })
}

/// exec_job 执行入口（execute_builtin_tool 路由）。
pub(crate) async fn execute_exec_job<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    args: &str,
) -> Result<String, String> {
    let v: Value = serde_json::from_str(args).map_err(|e| format!("参数解析失败: {e}"))?;
    let action = v["action"]
        .as_str()
        .ok_or("缺少 action 参数（list / output / kill）")?;
    let rt = app
        .try_state::<Arc<ExecRuntime>>()
        .ok_or("命令执行服务不可用")?;
    match action {
        "list" => Ok(rt.job_list().await),
        "output" => rt.job_output(&task_id_of(&v, action)?).await,
        "kill" => rt.job_kill(&task_id_of(&v, action)?).await,
        other => Err(format!("未知 action: {other}（支持 list / output / kill）")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_of_reads_action_and_tolerates_garbage() {
        assert_eq!(
            action_of(r#"{"action":"kill","task_id":"x"}"#).as_deref(),
            Some("kill")
        );
        assert_eq!(action_of("{}"), None);
        assert_eq!(action_of("not json"), None);
        assert_eq!(action_of(r#"{"action":3}"#), None);
    }

    #[test]
    fn task_id_required_for_output_and_kill() {
        let v: Value = serde_json::json!({"action":"output"});
        let err = task_id_of(&v, "output").unwrap_err();
        assert!(
            err.contains("task_id") && err.contains("action=output"),
            "{err}"
        );
        let v: Value = serde_json::json!({"action":"kill","task_id":"  "});
        assert!(task_id_of(&v, "kill").is_err(), "空白 task_id 等同缺省");
        let v: Value = serde_json::json!({"action":"kill","task_id":" t1 "});
        assert_eq!(task_id_of(&v, "kill").unwrap(), "t1");
    }
}
