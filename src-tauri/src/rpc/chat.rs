//! 聊天回合 / 工具确认 / MCP 工具 / 线程管理类命令的分发。
//!
//! 自 `rpc.rs` 原样拆出（零行为变更）：分支体逐字搬迁；路由见 `mod.rs`。

use super::FrontendCmd;
use crate::config::ConfigManager;
use crate::error::{AppError, ErrorPayload};
use serde_json::Value;
use tauri::Manager;

pub(super) async fn dispatch<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    cmd: FrontendCmd,
) -> Result<Value, ErrorPayload> {
    match cmd {
        FrontendCmd::StartChatStream { mut request } => {
            // Generate request_id for full-chain tracing if not set by frontend
            if request.request_id.is_empty() {
                request.request_id = uuid::Uuid::new_v4().to_string();
            }
            // §9.2/§9.3 用户消息交接（2026-08-27 大爆炸重构: codex 化 runtime）：
            // RuntimeState.submit_user_message → ensure_thread（活跃直连/冷线程 resume/
            // 新建）→ Op 提交线程 submission_loop。立即返回 task_id（turn_id = request_id）。
            // 流事件仍走 agent://stream + request_id=turn_id，前端 useChatStream 照旧过滤渲染。
            // 回合成功收尾（Anima 记忆 + 压缩 + chat_history）由 runtime/turn.rs 统一处理。
            let runtime = app.state::<crate::runtime::app_server::RuntimeState>();
            let turn_id = runtime
                .inner()
                .submit_user_message(&app, request)
                .await
                .map_err(|e| {
                    ErrorPayload::from(AppError::Internal(format!("提交回合失败: {e}")))
                })?;
            Ok(Value::String(turn_id))
        }
        FrontendCmd::CancelChatStream { task_id } => {
            // §9.2 交接（codex turn/interrupt 语义）: task_id = turn_id，
            // RuntimeState.cancel_turn 全线程扫描 interrupt（运行中 CancelToken 中断 +
            // 队列移除 + drainer 待处理移除；不持有该 turn 的线程为无害空操作）。
            if let Some(runtime) = app.try_state::<crate::runtime::app_server::RuntimeState>() {
                runtime.inner().cancel_turn(&app, &task_id).await;
            }
            Ok(Value::Null)
        }
        FrontendCmd::SubmitDelegationResult { task_id, result } => {
            app.state::<crate::ai_chat::types::DelegationWaiters>()
                .notify(&task_id, result)
                .await;
            Ok(Value::Null)
        }
        FrontendCmd::BroadcastEmotion { emotion } => {
            // 门禁：归一化在前端，此处只挡非法串（空白/超长/控制字符）——
            // 事件总线只接受短标签，避免被当作任意数据通道。
            let label = emotion.trim();
            if label.is_empty() || label.len() > 32 || label.chars().any(|c| c.is_control()) {
                return Err(ErrorPayload::from(AppError::Internal(
                    "情绪标签不合法".into(),
                )));
            }
            // 与 LLM 标签同一条事件（stream.rs 亦用 EVENT_EMOTION_TRIGGER）→ 全窗口落地
            let _ = tauri::Emitter::emit(
                &app,
                crate::events::EVENT_EMOTION_TRIGGER,
                label.to_string(),
            );
            Ok(Value::Null)
        }
        FrontendCmd::SubmitToolConfirmation {
            tool_call_id,
            approved,
            remember_command,
            answers,
        } => {
            app.state::<crate::ai_chat::types::ToolConfirmationWaiters>()
                .notify_full(
                    &tool_call_id,
                    approved,
                    remember_command,
                    answers.map(|v| v.to_string()),
                )
                .await;
            // 回播 resolved：confirm-required 是全窗口广播（hub/chat-room 弹窗同时出现），
            // 应答后其它窗口的弹窗需要该事件才能关闭（否则永远挂着，2026-08-15 实测）
            let _ = tauri::Emitter::emit(
                &app,
                crate::events::EVENT_TOOL_CONFIRM_RESOLVED,
                crate::events::ToolConfirmResolvedPayload {
                    tool_call_id,
                    approved,
                    reason: "answered".to_string(),
                },
            );
            Ok(Value::Null)
        }
        // GrantToolApproval：前端「会话始终允许」按钮写入内存 SessionGrants（纯写，读方在
        // tool_loop.rs dispatch Confirm 段 has_grant，已接线）。仅存不校验，session/tool 对齐
        // 由前端负责。
        FrontendCmd::GrantToolApproval {
            session_id,
            tool_name,
        } => {
            // 语义收敛（2026-09-12）：只接受「会话始终允许」对其有意义的工具。
            // ask/im_send（无条件确认门）与 bash（逐条命令白名单）都**不再读取** SessionGrants
            // ——收下这类 grant 也不会被任何读取点消费，静默接受等于让调用方误以为授权生效。
            // 策略单一真相源：yeli-core `tools::confirm_gate_policy`。
            if !crate::ai_chat::tools::is_session_grantable(&tool_name) {
                crate::emit_log(
                    &app,
                    "warn",
                    "AI_Tool",
                    &format!(
                        "拒绝会话级授权：工具 '{tool_name}' 不支持「会话始终允许」（命令类请用逐条白名单「始终允许此命令」）"
                    ),
                );
                return Err(AppError::Config(format!(
                    "GrantToolApproval: 工具 '{tool_name}' 不支持会话级授权（不受 SessionGrants 约束）"
                ))
                .into());
            }
            app.state::<crate::ai_chat::types::SessionGrants>()
                .add_grant(&session_id, &tool_name)
                .await;
            Ok(Value::Null)
        }

        // ── Config ──
        FrontendCmd::GetAllMcpTools { workspace_path } => {
            // B4: ConfigManager 不可用 → MCP 配置为空，跳过枚举（返回空工具列表）
            let cfg = match app.try_state::<ConfigManager<R>>() {
                Some(mgr) => mgr.get_mcp_configs(),
                None => {
                    crate::emit_log(
                        &app,
                        "warn",
                        "MCP",
                        "ConfigManager 不可用，跳过 MCP 工具枚举",
                    );
                    Vec::new()
                }
            };
            let cache = app.state::<crate::config::McpToolCache>();
            // 枚举逻辑抽公共函数 agent_loop::enumerate_mcp_tools（stream.rs 注入段共用的
            // 自驱动发现），逐 server 容错：坏 server 记日志跳过，不再使整命令失败。
            let all =
                crate::runtime::agent_loop::enumerate_mcp_tools(&app, &cfg, &workspace_path).await;
            let key = crate::runtime::agent_loop::mcp_cache_key(&workspace_path, &cfg);
            let result_str = serde_json::to_string(&all).unwrap_or_else(|_| "[]".into());
            cache.set(key, result_str.clone());
            Ok(Value::String(result_str))
        }
        FrontendCmd::ExecuteMcpTool {
            tool_name,
            tool_args,
            workspace_path,
        } => {
            // B4: ConfigManager 不可用 → 配置为空，run_mcp_tool 返回"找不到工具"（降级）
            let cfg = match app.try_state::<ConfigManager<R>>() {
                Some(cm) => cm.get_mcp_configs(),
                None => {
                    crate::emit_log(
                        &app,
                        "warn",
                        "MCP",
                        "ConfigManager 不可用，无法读取 MCP 配置",
                    );
                    Vec::new()
                }
            };
            let r = crate::runtime::agent_loop::run_mcp_tool(
                &app,
                &cfg,
                &tool_name,
                &tool_args,
                &workspace_path,
                None, // 前端手动调用（MCP 面板）：走完整握手 + tools/list 兜底
            )
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?;
            Ok(Value::String(r))
        }

        // ── System ──
        FrontendCmd::ListThreads { include_archived } => {
            let runtime = app
                .try_state::<crate::runtime::app_server::RuntimeState>()
                .ok_or_else(|| AppError::Internal("运行时未初始化".into()))?;
            let threads = runtime
                .inner()
                .list_threads(include_archived)
                .await
                .map_err(AppError::Internal)?;
            Ok(serde_json::to_value(threads).unwrap_or(Value::Array(vec![])))
        }
        // ThreadStatusSnapshot: 活跃线程状态观测（无活跃线程 → null，非错误）。
        FrontendCmd::ThreadStatusSnapshot { session_id } => {
            let runtime = app
                .try_state::<crate::runtime::app_server::RuntimeState>()
                .ok_or_else(|| AppError::Internal("运行时未初始化".into()))?;
            let snapshot = runtime.inner().thread_status_snapshot(&session_id).await;
            Ok(serde_json::to_value(snapshot).unwrap_or(Value::Null))
        }
        // ForkSessionThread: reference-backed 分叉（返回新 thread_id; codex thread/fork）。
        FrontendCmd::ForkSessionThread {
            source_session_id,
            new_session_id,
            boundary,
        } => {
            let runtime = app
                .try_state::<crate::runtime::app_server::RuntimeState>()
                .ok_or_else(|| AppError::Internal("运行时未初始化".into()))?;
            let thread_id = runtime
                .inner()
                .fork_session_thread(&app, &source_session_id, &new_session_id, boundary)
                .await
                .map_err(AppError::Internal)?;
            Ok(Value::String(thread_id))
        }

        // ── 聊天记录（阶段三 Commit 1：由 `src/core/Database.ts` 的 6 个导出函数调用）──
        // 统一经 `with_frontend_db`：spawn_blocking + `db_open` 收口（打不开 = 带原因的错误，
        // 不折叠成空结果）。错误经 `AppError::Internal` 进 `to_payload`：原因整句落日志层，
        // wire 上只有通用文案 INTERNAL_ERROR（R2.2.3）。响应形状见各臂。
        FrontendCmd::ChatHistoryFetch { session_id, limit } => {
            let rows = crate::chat_history::with_frontend_db(&app, move |conn| {
                crate::chat_history::fetch_history(conn, &session_id, limit)
            })
            .await
            .map_err(AppError::Internal)?;
            Ok(serde_json::to_value(rows).map_err(|e| AppError::Internal(e.to_string()))?)
        }
        FrontendCmd::ChatHistoryInsert {
            role,
            content,
            session_id,
            source,
            tool_entries,
            parts,
            turn_id,
        } => {
            let rowid = crate::chat_history::with_frontend_db(&app, move |conn| {
                crate::chat_history::insert_message(
                    conn,
                    &crate::chat_history::NewChatMessage {
                        role: &role,
                        content: &content,
                        session_id: &session_id,
                        source: &source,
                        tool_entries: tool_entries.as_deref(),
                        parts: parts.as_deref(),
                        turn_id: turn_id.as_deref(),
                    },
                )
            })
            .await
            .map_err(AppError::Internal)?;
            Ok(rowid.map_or(Value::Null, Value::from))
        }
        FrontendCmd::ChatHistoryCopySession {
            source_session_id,
            target_session_id,
            boundary,
        } => {
            use crate::runtime::thread_store::ForkBoundarySpec;
            let copied = crate::chat_history::with_frontend_db(&app, move |conn| {
                let b = match boundary.as_ref() {
                    None | Some(ForkBoundarySpec::Latest) => None,
                    Some(ForkBoundarySpec::ThroughTurn { turn_id }) => {
                        Some(crate::chat_history::HistoryBoundary::ThroughTurn(turn_id))
                    }
                    Some(ForkBoundarySpec::BeforeTurn { turn_id }) => {
                        Some(crate::chat_history::HistoryBoundary::BeforeTurn(turn_id))
                    }
                };
                crate::chat_history::copy_session_history(
                    conn,
                    &source_session_id,
                    &target_session_id,
                    b,
                )
            })
            .await
            .map_err(AppError::Internal)?;
            Ok(Value::from(copied))
        }
        FrontendCmd::ChatHistoryClear { session_id } => {
            crate::chat_history::with_frontend_db(&app, move |conn| {
                crate::chat_history::clear_history(conn, &session_id)
            })
            .await
            .map_err(AppError::Internal)?;
            Ok(Value::Null)
        }
        FrontendCmd::ChatHistoryStats => {
            let total = crate::chat_history::with_frontend_db(&app, |conn| {
                crate::chat_history::get_stats(conn)
            })
            .await
            .map_err(AppError::Internal)?;
            Ok(serde_json::json!({ "total": total }))
        }
        other => Err(super::unrouted(&other)),
    }
}
