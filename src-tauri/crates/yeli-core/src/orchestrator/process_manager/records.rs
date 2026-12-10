//! 委托会话档案的构造与终态记账（自 process_manager.rs 拆出，行数棘轮腾位）：
//! 派发前校验、受理时的 running 档案、派发前失败档案、终态 → failure_stage 映射。

use std::path::PathBuf;

use tauri::{AppHandle, Emitter, Manager};
use yeli_protocol::DelegationSessionRecord;

use crate::events::EVENT_TASK_SESSION;
use crate::orchestrator::agent_registry::{resolved_executable, validate_agent, AgentEntry};
use crate::orchestrator::commands::validate_cwd;
use crate::orchestrator::delegation_report::redact_diagnostic;
use crate::orchestrator::session_store::{capped_errors, truncate_field, SessionStore};
use crate::orchestrator::worker::{DelegationStatus, TaskBriefing};

/// 派发前校验：agent 白名单 → 本机执行器 → 工作区根。任一失败都不会拉起进程。
///
/// 工作区根校验（L4-3，R4.4.4）：workspace_root 可能来自 LLM 工具参数（task action=create）
/// 或前端 TaskBriefing（orchestrator_spawn），两个入口都未经校验。与 run_project_command
/// 同款 validate_cwd：必须是存在的绝对路径目录，且不得指向系统关键目录（否则 AutoApprove
/// 策略下 prompt 注入 C:\Windows 即获写权限）。spawn 内统一校验，一次覆盖两个调用入口。
pub(super) async fn preflight(
    adapter_name: &str,
    briefing: &TaskBriefing,
) -> Result<(&'static AgentEntry, PathBuf), String> {
    let entry = validate_agent(adapter_name, briefing.adapter_cmd.as_deref())?;
    let executable = tokio::task::spawn_blocking(move || resolved_executable(entry))
        .await
        .map_err(|e| format!("检测本机执行器失败: {e}"))??;
    validate_cwd(&briefing.workspace_root.to_string_lossy())?;
    Ok((entry, executable))
}

/// 委托档案目录；app_data_dir 不可用只降级观测（返回 None），不阻断委托。
pub(super) fn delegation_store<R: tauri::Runtime>(app: &AppHandle<R>) -> Option<SessionStore> {
    app.path()
        .app_data_dir()
        .ok()
        .map(|dir| SessionStore::new(dir.join("delegations")))
}

/// 受理即落盘的 running 档案。
pub(super) fn accepted_record(
    briefing: &TaskBriefing,
    adapter_name: &str,
    origin_thread_id: Option<String>,
    started_at: u64,
) -> DelegationSessionRecord {
    DelegationSessionRecord {
        task_id: briefing.task_id.clone(),
        session_id: briefing.session_id.clone(),
        origin_thread_id,
        adapter_name: adapter_name.to_string(),
        objective: briefing.objective.trim().chars().take(200).collect(),
        workspace_root: briefing.workspace_root.to_string_lossy().into_owned(),
        status: "running".into(),
        started_at,
        finished_at: None,
        native_session_id: None,
        native_background_id: None,
        native_log_path: None,
        summary: None,
        transcript_path: None,
        errors: vec![],
        diagnostic: None,
        failure_stage: None,
    }
}

/// monitor 自然终态的 failure_stage（launch 失败另由 emit_launch_failure 标 `launch`）。
pub(super) fn failure_stage(status: &DelegationStatus) -> Option<&'static str> {
    match status {
        DelegationStatus::Success => None,
        DelegationStatus::Failure => Some("runtime"),
        DelegationStatus::Timeout => Some("timeout"),
        DelegationStatus::Cancelled => Some("cancelled"),
    }
}

/// 派发前失败的档案：`failure_stage = dispatch`，状态直接是 failed。报错文本一律先脱敏再落盘。
pub(super) fn dispatch_failure_record(
    briefing: &TaskBriefing,
    adapter_name: &str,
    origin_thread_id: Option<String>,
    error: &str,
    now: u64,
) -> DelegationSessionRecord {
    let redacted = redact_diagnostic(error);
    let mut record = accepted_record(briefing, adapter_name, origin_thread_id, now);
    record.status = "failed".into();
    record.finished_at = Some(now);
    record.summary = Some(truncate_field(&redacted));
    record.errors = capped_errors(std::slice::from_ref(&redacted));
    record.diagnostic = Some(redacted);
    record.failure_stage = Some("dispatch".into());
    record
}

/// 派发前失败（agent 校验 / 执行器解析 / 工作区校验未通过，进程从未拉起）也落一份 failed
/// 档案并广播 task-session：Agent 空间与主窗口据此可见、可查看原因，不再只留在调用方的报错里。
/// 不发 TaskStatusEvent——调用方（task 工具 / orchestrator_spawn）已同步拿到 Err，
/// 再走通知链会让 NotificationDrainer 合成一次重复汇报。
pub(super) fn record_dispatch_failure<R: tauri::Runtime>(
    app: &AppHandle<R>,
    briefing: &TaskBriefing,
    adapter_name: &str,
    origin_thread_id: Option<String>,
    error: &str,
) {
    let Some(store) = delegation_store(app) else {
        return;
    };
    let record = dispatch_failure_record(
        briefing,
        adapter_name,
        origin_thread_id,
        error,
        super::now_millis(),
    );
    if let Some(recorder) = store.start(record) {
        if let Err(e) = app.emit(EVENT_TASK_SESSION, recorder.snapshot()) {
            crate::emit_log(app, "warn", "SDK", &format!("emit task-session 失败: {e}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn briefing(workspace: &str) -> TaskBriefing {
        TaskBriefing {
            task_id: "t-dispatch".into(),
            session_id: "s".into(),
            objective: "  整理依赖  ".into(),
            context_excerpt: String::new(),
            workspace_root: PathBuf::from(workspace),
            forbidden_paths: vec![],
            timeout_secs: 300,
            adapter_cmd: None,
            read_only: false,
        }
    }

    #[test]
    fn dispatch_failure_record_is_terminal_with_redacted_reason_and_stage() {
        let err = "cwd 不存在: D:/nope?token=not-a-real-value";
        let r =
            dispatch_failure_record(&briefing("D:/nope"), "deepseek", Some("th".into()), err, 7);
        assert_eq!(r.status, "failed");
        assert_eq!(r.failure_stage.as_deref(), Some("dispatch"));
        assert_eq!((r.started_at, r.finished_at), (7, Some(7)));
        assert_eq!(
            r.adapter_name, "deepseek",
            "写请求里的真实 agent，不替换成任何默认值"
        );
        assert_eq!(r.objective, "整理依赖");
        assert_eq!(r.origin_thread_id.as_deref(), Some("th"));
        let summary = r.summary.expect("派发前失败必须有原因");
        assert!(summary.starts_with("cwd 不存在: D:/nope"), "{summary}");
        for text in [
            summary.as_str(),
            r.errors[0].as_str(),
            r.diagnostic.as_deref().unwrap_or(""),
        ] {
            assert!(!text.contains("not-a-real-value"), "落盘前必须脱敏: {text}");
        }
        assert_eq!(r.errors.len(), 1);
    }

    #[test]
    fn accepted_record_starts_clean_and_stage_maps_each_terminal() {
        let r = accepted_record(&briefing("D:/w"), "claude", None, 1);
        assert_eq!(r.status, "running");
        assert!(r.errors.is_empty() && r.diagnostic.is_none() && r.failure_stage.is_none());
        assert_eq!(failure_stage(&DelegationStatus::Success), None);
        assert_eq!(failure_stage(&DelegationStatus::Failure), Some("runtime"));
        assert_eq!(failure_stage(&DelegationStatus::Timeout), Some("timeout"));
        assert_eq!(
            failure_stage(&DelegationStatus::Cancelled),
            Some("cancelled")
        );
    }

    #[tokio::test]
    async fn preflight_rejects_invalid_agent_names_before_probing() {
        let err = preflight("evil-agent", &briefing("D:/w"))
            .await
            .unwrap_err();
        assert!(!err.is_empty());
        let err = preflight("opencode/x", &briefing("D:/w"))
            .await
            .unwrap_err();
        assert!(err.contains("路径分隔符"), "{err}");
    }
}
