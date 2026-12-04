// L3 Agent 核心 — shell 会话工具集
// 职责: cmd 语义会话执行（持久 cwd/env）+ 后台任务查询/终止 + 会话 env 管理
// 规则: R4.4.4, B10
//
// 与 bash 工具的分工:
// - bash  = 白名单单程序直执行（无 shell 解释器，安全边界=白名单）
// - shell = 完整 cmd 语义（管道/&&/cd 持久），安全边界=Confirm 门
//           首次使用需用户批准；session grant（"始终允许"）可覆盖

use serde_json::Value;
use tauri::Manager;

fn parse_args(args: &str) -> Result<Value, String> {
    serde_json::from_str(args).map_err(|e| format!("参数解析失败: {}", e))
}

/// shell 工具参数校验（纯函数——测试无 app handle 也可覆盖）
fn parse_shell_params(v: &Value) -> Result<(String, Option<u64>), String> {
    let command = v["command"]
        .as_str()
        .ok_or("缺少 command 参数")?
        .trim()
        .to_string();
    if command.is_empty() {
        return Err("command 不能为空".into());
    }
    let timeout_secs = v["timeout_secs"].as_u64().filter(|t| *t > 0);
    Ok((command, timeout_secs))
}

/// shell 工具：cmd 语义会话执行。cwd 自动持久（cd 后续命令生效），
/// env 显式管理（shell_env 工具）。超时自动转后台返回 task_id。
pub(crate) async fn execute_shell_tool<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    args: &str,
    workspace: &str,
    session_id: &str,
) -> Result<String, String> {
    let v = parse_args(args)?;
    let (command, timeout_secs) = parse_shell_params(&v)?;
    let svc = app
        .try_state::<std::sync::Arc<crate::shell_env::ShellService>>()
        .ok_or("Shell 服务不可用")?;
    svc.run_session_line(session_id, &command, workspace, timeout_secs)
        .await
}

/// shell_env 工具：会话环境变量管理（显式 set/unset/list）
pub(crate) async fn execute_shell_env_tool<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    args: &str,
    workspace: &str,
    session_id: &str,
) -> Result<String, String> {
    let v = parse_args(args)?;
    let action = v["action"].as_str().ok_or("缺少 action 参数")?;
    let svc = app
        .try_state::<std::sync::Arc<crate::shell_env::ShellService>>()
        .ok_or("Shell 服务不可用")?;
    match action {
        "list" => {
            let env = svc.env_snapshot(session_id, workspace);
            let mut entries: Vec<String> = env
                .envs
                .iter()
                .map(|(k, val)| format!("{}={}", k, val))
                .collect();
            entries.sort();
            Ok(format!(
                "cwd: {}\n--- envs ---\n{}",
                env.cwd,
                entries.join("\n")
            ))
        }
        "set" => {
            let key = v["key"].as_str().ok_or("缺少 key 参数")?;
            let value = v["value"].as_str().ok_or("缺少 value 参数")?;
            svc.env_set(session_id, workspace, key, value)?;
            Ok(format!(
                "已设置 {}={}（后续 shell/bash 命令自动注入）",
                key, value
            ))
        }
        "unset" => {
            let key = v["key"].as_str().ok_or("缺少 key 参数")?;
            svc.env_unset(session_id, key)?;
            Ok(format!("已删除 {}", key))
        }
        _ => Err(format!("未知 action: {}（支持 list/set/unset）", action)),
    }
}

/// bash_output 工具：查询转后台任务的输出（尾部 32KB + 状态）
pub(crate) async fn execute_bash_output_tool<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    args: &str,
) -> Result<String, String> {
    let v = parse_args(args)?;
    let task_id = v["task_id"].as_str().ok_or("缺少 task_id 参数")?;
    let svc = app
        .try_state::<std::sync::Arc<crate::shell_env::ShellService>>()
        .ok_or("Shell 服务不可用")?;
    svc.background_output(task_id).await
}

/// bash_list 工具：列出全部后台任务（状态/命令/启动时间）
pub(crate) async fn execute_bash_list_tool<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
) -> Result<String, String> {
    let svc = app
        .try_state::<std::sync::Arc<crate::shell_env::ShellService>>()
        .ok_or("Shell 服务不可用")?;
    let tasks = svc.background_list().await;
    if tasks.is_empty() {
        return Ok("当前无后台任务".into());
    }
    let lines: Vec<String> = tasks
        .iter()
        .map(|t| {
            format!(
                "{}  {:?}  exit={:?}  started={}  {}",
                t.task_id,
                t.status,
                t.exit_code,
                t.started_at.format("%H:%M:%S"),
                truncate_cmd(&t.command)
            )
        })
        .collect();
    Ok(lines.join("\n"))
}

fn truncate_cmd(cmd: &str) -> String {
    crate::shell_env::truncate::truncate_str_with_marker(cmd, 80).into_owned()
}

/// bash_kill 工具：终止后台任务
pub(crate) async fn execute_bash_kill_tool<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    args: &str,
) -> Result<String, String> {
    let v = parse_args(args)?;
    let task_id = v["task_id"].as_str().ok_or("缺少 task_id 参数")?;
    let svc = app
        .try_state::<std::sync::Arc<crate::shell_env::ShellService>>()
        .ok_or("Shell 服务不可用")?;
    svc.background_kill(task_id).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_tool_requires_command() {
        // 参数校验纯函数路径（无需 app handle）
        let err = parse_shell_params(&serde_json::json!({})).unwrap_err();
        assert!(err.contains("缺少 command"));
        let err = parse_shell_params(&serde_json::json!({"command": "  "})).unwrap_err();
        assert!(err.contains("不能为空"));
        let (cmd, timeout) =
            parse_shell_params(&serde_json::json!({"command": " echo hi ", "timeout_secs": 30}))
                .unwrap();
        assert_eq!(cmd, "echo hi");
        assert_eq!(timeout, Some(30));
    }
}
