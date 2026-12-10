//! 多 Agent 委托（orchestrator）/ 写入者协调 / 项目命令执行。
//!
//! 自 `rpc.rs` 原样拆出（零行为变更）：分支体逐字搬迁；路由见 `mod.rs`。

use super::FrontendCmd;
use crate::error::{AppError, ErrorPayload};
use serde_json::Value;
use tauri::Manager;
use tokio::sync::Mutex;

pub(super) async fn dispatch<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    cmd: FrontendCmd,
) -> Result<Value, ErrorPayload> {
    match cmd {
        FrontendCmd::OrchestratorSpawn {
            adapter_name,
            briefing,
        } => {
            use crate::orchestrator::commands::orchestrator_spawn;
            let app_for_pm = app.clone();
            let pm = app_for_pm.state::<crate::orchestrator::process_manager::ProcessManager>();
            let r = orchestrator_spawn(app, pm, adapter_name, briefing)
                .await
                .map_err(AppError::Internal)?;
            Ok(serde_json::to_value(r).map_err(AppError::Serde)?)
        }
        FrontendCmd::OrchestratorCancel { task_id } => {
            use crate::orchestrator::commands::orchestrator_cancel;
            orchestrator_cancel(
                app.state::<crate::orchestrator::process_manager::ProcessManager>(),
                task_id,
            )
            .await
            .map_err(AppError::Internal)?;
            Ok(Value::Null)
        }
        FrontendCmd::OrchestratorCollectResult {
            task_id,
            wait_timeout_secs,
        } => {
            use crate::orchestrator::commands::orchestrator_collect_result;
            let r = orchestrator_collect_result(
                app.state::<crate::orchestrator::process_manager::ProcessManager>(),
                task_id,
                wait_timeout_secs,
            )
            .await
            .map_err(AppError::Internal)?;
            Ok(serde_json::to_value(r).map_err(AppError::Serde)?)
        }
        FrontendCmd::OrchestratorListActive => {
            use crate::orchestrator::commands::orchestrator_list_active;
            let r = orchestrator_list_active(
                app.state::<crate::orchestrator::process_manager::ProcessManager>(),
            )
            .await
            .map_err(AppError::Internal)?;
            Ok(serde_json::to_value(r).map_err(AppError::Serde)?)
        }
        FrontendCmd::OrchestratorCleanupFinished => {
            use crate::orchestrator::commands::orchestrator_cleanup_finished;
            let n = orchestrator_cleanup_finished(
                app.state::<crate::orchestrator::process_manager::ProcessManager>(),
            )
            .await
            .map_err(AppError::Internal)?;
            Ok(Value::Number(n.into()))
        }
        FrontendCmd::OrchestratorListAgents => {
            let r = crate::orchestrator::commands::orchestrator_list_agents(
                app.clone(),
                app.state::<crate::orchestrator::process_manager::ProcessManager>(),
            )
            .await
            .map_err(AppError::Internal)?;
            Ok(serde_json::to_value(r).map_err(AppError::Serde)?)
        }
        FrontendCmd::OrchestratorGetRecord { task_id } => {
            let r = crate::orchestrator::commands::orchestrator_get_record(
                app.clone(),
                app.state::<crate::orchestrator::process_manager::ProcessManager>(),
                task_id,
            )
            .await
            .map_err(AppError::Internal)?;
            Ok(serde_json::to_value(r).map_err(AppError::Serde)?)
        }
        FrontendCmd::OrchestratorListRecords { limit } => {
            let r = crate::orchestrator::commands::orchestrator_list_records(app.clone(), limit)
                .await
                .map_err(AppError::Internal)?;
            Ok(serde_json::to_value(r).map_err(AppError::Serde)?)
        }
        FrontendCmd::OrchestratorReadTranscript { task_id, max_bytes } => {
            let r = crate::orchestrator::commands::orchestrator_read_transcript(
                app.clone(),
                task_id,
                max_bytes,
            )
            .await
            .map_err(AppError::Internal)?;
            Ok(Value::String(r))
        }
        FrontendCmd::OrchestratorOpenNative { task_id } => {
            let r = crate::orchestrator::commands::orchestrator_open_native(
                app.clone(),
                app.state::<crate::orchestrator::process_manager::ProcessManager>(),
                task_id,
            )
            .await
            .map_err(AppError::Internal)?;
            Ok(serde_json::to_value(r).map_err(AppError::Serde)?)
        }
        FrontendCmd::OpenTaskView { task_id, view } => {
            let note = crate::ai_chat::tools::task_view::open_task_view(
                &app,
                task_id,
                view.as_deref().unwrap_or("live"),
            )
            .await
            .map_err(AppError::Internal)?;
            Ok(Value::String(note))
        }
        FrontendCmd::GetPendingTaskView => {
            let pending = crate::ai_chat::tools::task_view::get_pending_task_view();
            Ok(serde_json::to_value(pending).map_err(AppError::Serde)?)
        }
        // 退出前二次确认：只读计数，不创建线程、不动任何任务。状态未装配就报错，由前端按「无法确认」弹窗，
        // 绝不回 0 冒充「没有任务在跑」。
        FrontendCmd::RunningWorkSummary => {
            let pm = app
                .try_state::<crate::orchestrator::process_manager::ProcessManager>()
                .ok_or_else(|| AppError::Internal("委托管理器未就绪".into()))?;
            let runtime = app
                .try_state::<crate::runtime::app_server::RuntimeState>()
                .ok_or_else(|| AppError::Internal("会话运行时未就绪".into()))?;
            let running_delegations = pm.list_active().await.len();
            let active_goals =
                crate::session_loop::commands::active_goal_count(runtime.inner()).await;
            Ok(serde_json::json!({
                "runningDelegations": running_delegations,
                "activeGoals": active_goals,
            }))
        }
        FrontendCmd::TryAcquireWriter { session_id } => {
            use crate::orchestrator::writer_coordinator::try_acquire_writer;
            let r = try_acquire_writer(
                app.state::<Mutex<crate::orchestrator::writer_coordinator::WriterCoordinator>>(),
                session_id,
            )
            .await
            .map_err(AppError::Internal)?;
            Ok(Value::String(r))
        }
        FrontendCmd::SetPending {
            session_id,
            payload,
        } => {
            use crate::orchestrator::writer_coordinator::set_pending;
            // B9: IPC 边界强类型校验后转回 Value 交 writer_coordinator（其内部只搬运，
            // release_writer 原样回传前端，故序列化保持 wire 零变化）
            let payload_value = serde_json::to_value(&payload).map_err(AppError::Serde)?;
            set_pending(
                app.state::<Mutex<crate::orchestrator::writer_coordinator::WriterCoordinator>>(),
                session_id,
                payload_value,
            )
            .await
            .map_err(AppError::Internal)?;
            Ok(Value::Null)
        }
        FrontendCmd::ReleaseWriter { session_id } => {
            use crate::orchestrator::writer_coordinator::release_writer;
            let r = release_writer(
                app.state::<Mutex<crate::orchestrator::writer_coordinator::WriterCoordinator>>(),
                session_id,
            )
            .await
            .map_err(AppError::Internal)?;
            Ok(serde_json::to_value(r).map_err(AppError::Serde)?)
        }
        FrontendCmd::ActiveWriterCount => {
            use crate::orchestrator::writer_coordinator::active_writer_count;
            let n = active_writer_count(
                app.state::<Mutex<crate::orchestrator::writer_coordinator::WriterCoordinator>>(),
            )
            .await
            .map_err(AppError::Internal)?;
            Ok(Value::Number(n.into()))
        }
        FrontendCmd::RunProjectCommand {
            cmd,
            cwd,
            timeout_secs,
        } => {
            use crate::orchestrator::commands::run_project_command;
            let r = run_project_command(cmd, cwd, timeout_secs)
                .await
                .map_err(AppError::Internal)?;
            Ok(r)
        }
        FrontendCmd::RunSimpleCommand {
            program,
            args,
            cwd,
            timeout_secs,
        } => {
            use crate::orchestrator::commands::run_simple_command;
            let r = run_simple_command(program, args, cwd, timeout_secs)
                .await
                .map_err(AppError::Internal)?;
            Ok(r)
        }

        // ── 任务树（阶段三 Commit 2：由 `src/core/task/tree.ts` 的 4 个导出函数调用）──
        // 统一经 `with_frontend_db`：spawn_blocking + `db_open` 收口（打不开 = 带原因的错误，不折叠成空结果）。
        // 错误经 `AppError::Internal` 进 `to_payload`：原因整句落日志层，wire 上只有通用文案（R2.2.3）。
        // 时间戳由这里取（对齐前端原来的 `Date.now()`），`task_store` 本身是纯函数、便于单测。
        FrontendCmd::TaskList { session_id } => {
            let rows = crate::chat_history::with_frontend_db(&app, move |conn| {
                crate::orchestrator::task_store::list_tasks(conn, &session_id)
            })
            .await
            .map_err(AppError::Internal)?;
            Ok(serde_json::to_value(rows).map_err(AppError::Serde)?)
        }
        FrontendCmd::TaskCreate {
            session_id,
            parent_task_id,
            summary,
            owner,
        } => {
            let row = crate::chat_history::with_frontend_db(&app, move |conn| {
                crate::orchestrator::task_store::create_task(
                    conn,
                    &session_id,
                    parent_task_id.as_deref(),
                    &summary,
                    owner.as_deref(),
                    crate::orchestrator::task_store::now_ms(),
                )
            })
            .await
            .map_err(AppError::Internal)?;
            Ok(serde_json::to_value(row).map_err(AppError::Serde)?)
        }
        FrontendCmd::TaskTransition {
            session_id,
            task_id,
            kind,
            summary,
        } => {
            let row = crate::chat_history::with_frontend_db(&app, move |conn| {
                crate::orchestrator::task_store::transition_task(
                    conn,
                    &session_id,
                    &task_id,
                    kind,
                    summary.as_deref(),
                    crate::orchestrator::task_store::now_ms(),
                )
            })
            .await
            .map_err(AppError::Internal)?;
            Ok(serde_json::to_value(row).map_err(AppError::Serde)?)
        }
        FrontendCmd::TaskDelete {
            session_id,
            task_id,
        } => {
            let n = crate::chat_history::with_frontend_db(&app, move |conn| {
                crate::orchestrator::task_store::delete_task(conn, &session_id, &task_id)
            })
            .await
            .map_err(AppError::Internal)?;
            Ok(Value::from(n))
        }

        // ── 委托校验记录（阶段三 Commit 2：由 `src/core/delegation/verification.ts` 与
        //    `orchestrator/delegation.ts::countChainRetries` 调用）──
        FrontendCmd::DelegationVerificationCreate {
            session_id,
            task_id,
            target_agent,
            risk_tier,
            declared_scope,
            snapshot_ref,
        } => {
            let id = crate::chat_history::with_frontend_db(&app, move |conn| {
                crate::orchestrator::task_store::create_verification_record(
                    conn,
                    &crate::orchestrator::task_store::NewVerification {
                        session_id: &session_id,
                        task_id: &task_id,
                        target_agent: &target_agent,
                        risk_tier,
                        declared_scope: &declared_scope,
                        snapshot_ref: snapshot_ref.as_deref(),
                    },
                    crate::orchestrator::task_store::now_ms(),
                )
            })
            .await
            .map_err(AppError::Internal)?;
            Ok(Value::from(id))
        }
        FrontendCmd::DelegationVerificationUpdate {
            id,
            verification_result,
            details,
            final_action,
        } => {
            crate::chat_history::with_frontend_db(&app, move |conn| {
                crate::orchestrator::task_store::update_verification_result(
                    conn,
                    id,
                    verification_result,
                    &details,
                    final_action,
                    crate::orchestrator::task_store::now_ms(),
                )
            })
            .await
            .map_err(AppError::Internal)?;
            Ok(Value::Null)
        }
        FrontendCmd::DelegationVerificationList { session_id } => {
            let rows = crate::chat_history::with_frontend_db(&app, move |conn| {
                crate::orchestrator::task_store::list_verifications(conn, &session_id)
            })
            .await
            .map_err(AppError::Internal)?;
            Ok(serde_json::to_value(rows).map_err(AppError::Serde)?)
        }
        FrontendCmd::DelegationVerificationIncrementRetry { id } => {
            crate::chat_history::with_frontend_db(&app, move |conn| {
                crate::orchestrator::task_store::increment_retry_count(conn, id)
            })
            .await
            .map_err(AppError::Internal)?;
            Ok(Value::Null)
        }
        FrontendCmd::DelegationVerificationCountChainRetries {
            session_id,
            task_id,
        } => {
            let total = crate::chat_history::with_frontend_db(&app, move |conn| {
                crate::orchestrator::task_store::count_chain_retries(conn, &session_id, &task_id)
            })
            .await
            .map_err(AppError::Internal)?;
            Ok(Value::from(total))
        }

        // ── MCP ──
        other => Err(super::unrouted(&other)),
    }
}
