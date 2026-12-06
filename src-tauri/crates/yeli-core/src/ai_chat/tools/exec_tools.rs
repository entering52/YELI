// L3 Agent 核心 — bash / shell 命令行工具
// 职责: 解析参数 → 校验当前后端与工具名一致 → 免确认判定留痕 → 交 ExecRuntime 执行。
//
// 两个工具是**同一能力的两种后端**（见 exec_runtime/backend.rs）：
// - bash  = Git Bash（`exec.backend = git-bash`，默认）
// - shell = Windows PowerShell（`exec.backend = powershell`）
// 同一回合只暴露其一（注入侧互斥，见 `tools::select_exec_tool`）；执行侧再校验一次——
// 用户在回合中途切了后端、而模型手里还是旧回合的工具表时，给出明确的改用提示而不是错跑。
//
// 确认门在 `runtime::agent_loop::dispatch_tool`：危险等级 Confirm；单程序白名单快路径
// （`ExecPolicy::fast_path`）与用户「始终允许」命中 → 免确认；其余在确认模式弹窗、auto 模式直跑
// + info 留痕。本文件的「第二道门」只剩 fail-closed 兜底与 auto 留痕。
use std::path::Path;
use std::sync::Arc;

use serde_json::Value;
use tauri::Manager;

use crate::ai_chat::tools::resolve_confirm_writes;
use crate::emit_log;
use crate::exec_runtime::{resolve_backend_kind, ExecBackendKind, ExecPolicy, ExecRuntime};

/// 是否命令行工具（bash / shell）。
pub(crate) fn is_exec_tool(name: &str) -> bool {
    ExecBackendKind::from_tool_name(name).is_some()
}

/// 参数解析（纯函数——测试无 app handle 也可覆盖）：`{ command, timeout_secs? }`。
fn parse_exec_params(args: &str) -> Result<(String, Option<u64>), String> {
    let v: Value = serde_json::from_str(args).map_err(|e| format!("参数解析失败: {e}"))?;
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

/// 工具名与当前后端不一致时的提示。
fn backend_mismatch_msg(called: ExecBackendKind, configured: ExecBackendKind) -> String {
    format!(
        "当前命令行后端是 {}，请改用 `{}` 工具（`{}` 对应 {}，本回合不可用）",
        configured.as_config_str(),
        configured.tool_name(),
        called.tool_name(),
        called.as_config_str()
    )
}

/// 命令行工具执行入口（execute_builtin_tool 路由；Confirm 级）。
/// `pre_approved`：dispatch 门已批准（弹窗批准 / 免确认快路径命中）。
pub(crate) async fn execute_exec_tool<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    name: &str,
    args: &str,
    workspace: &str,
    session_id: &str,
    pre_approved: bool,
    app_data: &Path,
) -> Result<String, String> {
    let called =
        ExecBackendKind::from_tool_name(name).ok_or_else(|| format!("未知命令行工具: {name}"))?;
    let (command, timeout_secs) = parse_exec_params(args)?;
    let configured = resolve_backend_kind(app);
    if called != configured {
        return Err(backend_mismatch_msg(called, configured));
    }
    if !pre_approved && !ExecPolicy::fast_path(app, app_data, &command) {
        // dispatch 门是唯一确认入口；走到这里仍未获批有两种可能：
        // - 确认模式：门被绕过 → fail-closed 拒绝（弹窗只在 dispatch 门弹，这里不再弹第二次）
        // - auto 模式（用户决策 2026-09-12）：直执行 + info 留痕，便于事后把常用命令补进白名单
        if resolve_confirm_writes(app) {
            return Err(
                "命令未经确认（确认模式下需用户批准或命中命令白名单），已拒绝执行".to_string(),
            );
        }
        emit_log(
            app,
            "info",
            "AI_Tool",
            &format!(
                "未入白名单命令（auto 模式直执行）: {}",
                crate::runtime::history::truncate_str(
                    &crate::ai_chat::tools::command_allowlist::canonical_command_line(&command),
                    120
                )
            ),
        );
    }
    let rt = app
        .try_state::<Arc<ExecRuntime>>()
        .ok_or("命令执行服务不可用")?;
    rt.run(called, session_id, &command, workspace, timeout_secs)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn params_require_command_and_filter_zero_timeout() {
        assert!(parse_exec_params("{}")
            .unwrap_err()
            .contains("缺少 command"));
        assert!(parse_exec_params(r#"{"command":"  "}"#)
            .unwrap_err()
            .contains("不能为空"));
        assert!(parse_exec_params("{bad")
            .unwrap_err()
            .contains("参数解析失败"));
        let (cmd, t) = parse_exec_params(r#"{"command":" echo hi ","timeout_secs":30}"#).unwrap();
        assert_eq!((cmd.as_str(), t), ("echo hi", Some(30)));
        let (_, t) = parse_exec_params(r#"{"command":"x","timeout_secs":0}"#).unwrap();
        assert_eq!(t, None, "0 视为未指定，走默认 90s");
    }

    #[test]
    fn exec_tool_names_are_exactly_bash_and_shell() {
        assert!(is_exec_tool("bash") && is_exec_tool("shell"));
        for other in [
            "exec_job",
            "shell_env",
            "bash_output",
            "read",
            "delegate_to_x",
        ] {
            assert!(!is_exec_tool(other), "{other}");
        }
    }

    #[test]
    fn mismatch_message_names_the_tool_to_use() {
        let m = backend_mismatch_msg(ExecBackendKind::GitBash, ExecBackendKind::PowerShell);
        assert!(m.contains("`shell`") && m.contains("powershell"), "{m}");
        let m = backend_mismatch_msg(ExecBackendKind::PowerShell, ExecBackendKind::GitBash);
        assert!(m.contains("`bash`") && m.contains("git-bash"), "{m}");
    }
}
