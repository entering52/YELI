// src-tauri/crates/yeli-core/src/orchestrator/acp/permission_asker.rs
// 所属层级：L3 Agent 核心层
// 职责：SDK 权限请求的弹窗裁决器（AskUser 模式的生产实现）——自 process_manager.rs
//       迁入（2026-11-02 债 D 接线批：process_manager 停在行数棘轮上限，为 MCP 透传
//       接线腾行数；函数体逐字未改，仅可见性调整为 pub(crate)）。
// 对应规则：限制.md #73（文件头注释）、#12（禁 unwrap/expect/panic）

use crate::ai_chat::tools::approval::CONFIRM_TIMEOUT_SECS;
use crate::ai_chat::types::ToolConfirmationWaiters;

/// SDK 权限请求的**弹窗裁决器**（AskUser 模式的生产实现）。
///
/// 复用既有确认链路：`ToolConfirmationWaiters` 注册 → emit `tool://confirm-required`
/// → 等 30s（fail-closed）。**与工具确认门的差异**：`session_grantable: false` ——
/// 子代理的权限请求没有"会话始终允许"语义（既不是本会话工具、也无 grant 读取点，
/// 前端据此不渲染该按钮，避免产生死授权）。
pub struct ConfirmPopupPermissionAsker<R: tauri::Runtime> {
    pub app: tauri::AppHandle<R>,
    pub session_id: String,
}

#[async_trait::async_trait]
impl<R: tauri::Runtime> crate::orchestrator::acp::PermissionAsker
    for ConfirmPopupPermissionAsker<R>
{
    async fn ask(&self, tool_call_id: &str, title: &str) -> bool {
        use tauri::{Emitter, Manager};
        if tool_call_id.is_empty() {
            return false; // 无键可等 → fail-closed
        }
        let Some(waiters) = self.app.try_state::<ToolConfirmationWaiters>() else {
            crate::emit_log(
                &self.app,
                "warn",
                "SDK",
                "权限弹窗等待器未装配（ToolConfirmationWaiters 缺失）→ 按拒绝处理（fail-closed）",
            );
            return false;
        };
        let rx = waiters.register(tool_call_id.to_string()).await;
        let emitted = self.app.emit(
            crate::events::EVENT_TOOL_CONFIRM_REQUIRED,
            crate::events::ToolConfirmRequiredPayload {
                tool_call_id: tool_call_id.to_string(),
                name: "subagent".to_string(),
                args: title.to_string(),
                risk_tier: "confirm".to_string(),
                // 子代理权限请求无"会话始终允许"语义（见类型注释）
                session_grantable: false,
                canonical_command: None,
                ask_form: None,
                timeout_secs: CONFIRM_TIMEOUT_SECS,
            },
        );
        if let Err(e) = emitted {
            crate::emit_log(
                &self.app,
                "warn",
                "SDK",
                &format!("发出权限弹窗失败（按拒绝处理）: {e}"),
            );
            waiters.cleanup(tool_call_id).await;
            return false;
        }
        crate::emit_log(
            &self.app,
            "info",
            "SDK",
            &format!(
                "子代理请求权限，已弹窗等待用户裁决（{CONFIRM_TIMEOUT_SECS}s 超时按拒绝）: task_session={} title={title}",
                self.session_id
            ),
        );
        match tokio::time::timeout(std::time::Duration::from_secs(CONFIRM_TIMEOUT_SECS), rx).await {
            Ok(Ok(reply)) => reply.approved,
            _ => {
                waiters.cleanup(tool_call_id).await;
                let _ = self.app.emit(
                    crate::events::EVENT_TOOL_CONFIRM_RESOLVED,
                    crate::events::ToolConfirmResolvedPayload {
                        tool_call_id: tool_call_id.to_string(),
                        approved: false,
                        reason: "timeout".to_string(),
                    },
                );
                crate::emit_log(
                    &self.app,
                    "warn",
                    "SDK",
                    &format!(
                        "子代理权限请求 {CONFIRM_TIMEOUT_SECS}s 未确认 → 按拒绝处理（fail-closed）"
                    ),
                );
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orchestrator::acp::PermissionAsker;
    use tauri::{Listener, Manager};

    /// 子代理权限弹窗：载荷带真实等待上限（与 approval 的二值确认门同一常量），
    /// 无「会话始终允许」；用户批准 → ask 返回 true。
    #[tokio::test]
    async fn subagent_permission_payload_carries_real_timeout() {
        let app = tauri::test::mock_builder()
            .build(crate::test_support::isolated_mock_context())
            .unwrap();
        app.manage(ToolConfirmationWaiters::new());
        let handle = app.handle().clone();
        let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(4);
        let _l = app.listen(crate::events::EVENT_TOOL_CONFIRM_REQUIRED, move |ev| {
            let _ = tx.try_send(ev.payload().to_string());
        });
        let asker = ConfirmPopupPermissionAsker {
            app: handle.clone(),
            session_id: "s".into(),
        };
        let run = tokio::spawn(async move { asker.ask("perm-1", "写入 a.txt").await });

        let payload = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .expect("应广播确认请求")
            .expect("channel closed");
        let parsed: serde_json::Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(parsed["timeoutSecs"], CONFIRM_TIMEOUT_SECS, "{payload}");
        assert_eq!(parsed["sessionGrantable"], false);
        assert_eq!(parsed["name"], "subagent");
        handle
            .state::<ToolConfirmationWaiters>()
            .notify("perm-1", true)
            .await;
        assert!(run.await.unwrap());
    }
}
