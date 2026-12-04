// L3 Agent 核心 — 内置工具提供者（BuiltinProvider）
// 职责: 把原 tool_loop::dispatch_tool 的内置 match 块（memory/history/delegate/builtin
//       原子工具）迁移包装为 ToolProvider，经 ToolRegistry 统一分发（R3.3.1）。
// 规则: R3.3.1, R8.6.4
//
// claims() 覆盖说明：memory（单一回忆入口，recall_tool_definitions 注入源在别处）、history（兼容别名）与
// delegate_to_*（前缀动态名，不可静态声明）不在 list_tools() 里，但由内置通道执行。

use std::marker::PhantomData;

use tauri::Manager;

use super::types::{ToolExecCtx, ToolProvider};
use crate::ai_chat::types::ToolDefinition;

/// 内置分发（原 tool_loop::dispatch_tool 的 match 块，一字不动的迁移）。
/// registry 未装配（单元测试/降级路径）时由 dispatch_tool 直调，行为一致。
pub async fn execute_builtin_dispatch<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    request: &crate::ai_chat::types::ChatRequest,
    name: &str,
    args: &str,
    pre_approved: bool,
) -> Result<String, String> {
    use crate::ai_chat::types::TurnKind;
    use tauri::Emitter;
    match name {
        "memory" => {
            // 单一回忆入口：语义记忆优先，命中不足 / exact / session 等自动并入对话原文
            crate::ai_chat::tools::recall_tool::execute_recall_tool(
                app,
                args,
                &request.subject,
                &request.session_id,
            )
            .await
        }
        // 兼容别名：不再注入给模型，但旧会话记录 / 模型沿用旧习惯的 history 调用仍能执行
        "history" => {
            crate::runtime::agent_loop::execute_anima_history_tool(app, args, &request.session_id)
                .await
        }
        n if n.starts_with("delegate_to_") => {
            // 非 Normal 回合拒绝：隐藏回合是「汇报结果」用途，若允许再派发委托会
            // 形成 派发→完成汇报→再派发 的循环；GoalStep 无前端流消费者。
            if !matches!(request.turn_kind, TurnKind::Normal) {
                return Err(format!(
                    "工具 '{}' 在步骤/隐藏回合中不可用。请改用 task_create 工具创建子代理任务",
                    n
                ));
            }
            // P0（2026-08-22）：ID 断裂修复 —— 此前本分支自生成 task_id A 发
            // DelegateRequest，前端 delegateTask 再创建前端任务（ID C）→ ProcessManager
            // 用 C 派发；LLM 持有的 A 与 TaskStatusEvent 的 C 永不一致，task_get 查
            // 任何一边都「任务不存在」。现在直连 task_create（TodoStore 登记 +
            // ProcessManager spawn，与 task_create 工具同一条代码路径）：
            // ack 的 task_id = TodoStore id = TaskStatusEvent id，全链路可查。
            let v: serde_json::Value =
                serde_json::from_str(args).map_err(|e| format!("参数解析失败: {e}"))?;
            let goal = v["goal"]
                .as_str()
                .or_else(|| v["objective"].as_str())
                .ok_or_else(|| "缺少 goal 参数".to_string())?
                .to_string();
            let adapter = n.strip_prefix("delegate_to_").unwrap_or("opencode");
            // 工作区：会话级优先，空则回退全局配置（旧前端路径用全局 workspace）
            let mut workspace = request.workspace_path.clone();
            if workspace.trim().is_empty() {
                if let Some(cm) = app.try_state::<crate::config::ConfigManager<R>>() {
                    workspace = cm.get_workspace_path();
                }
            }
            let mut instructions = goal.clone();
            for (key, heading) in [
                ("context", "背景"),
                ("scope", "范围与禁改项"),
                ("acceptance", "验收要求"),
            ] {
                if let Some(text) = v[key].as_str().filter(|s| !s.trim().is_empty()) {
                    instructions.push_str(&format!("\n\n## {heading}\n{text}"));
                }
            }
            let create_args = serde_json::json!({
                "title": v["title"].as_str().unwrap_or(&goal),
                "goal": instructions,
                "adapter": adapter,
                "exec": true,
            })
            .to_string();
            let out = crate::ai_chat::tools::task_tools::execute_task_tool(
                app,
                "task_create",
                &create_args,
                &request.session_id,
                &workspace,
            )
            .await?;
            let parsed: serde_json::Value =
                serde_json::from_str(&out).map_err(|e| format!("task_create 结果解析失败: {e}"))?;
            let task_id = parsed["task_id"]
                .as_str()
                .ok_or("task_create 缺少 task_id")?
                .to_string();
            if parsed["status"].as_str() == Some("failed") {
                return Err(format!(
                    "委托任务启动失败: {}",
                    parsed["error"].as_str().unwrap_or("未知错误")
                ));
            }
            // 事件仅用于前端本地委托卡登记（同一 task_id；前端不再 spawn）
            app.emit(
                crate::events::EVENT_STREAM,
                crate::ai_chat::types::StreamEventEnvelope::with_request_id(
                    &request.request_id,
                    &crate::ai_chat::types::YeliStreamEvent::DelegateRequest {
                        task_id: task_id.clone(),
                        name: n.to_string(),
                        args: args.to_string(),
                    },
                ),
            )
            .map_err(|e| format!("emit DelegateRequest failed: {}", e))?;
            // 异步委托（spec 2026-08-03）：不等待结果，回合立即结束；
            // 完成/失败由 orchestrator TaskStatusEvent 推送
            //（NotificationDrainer 合成隐藏汇报回合，task_get 可查详情）
            Ok(crate::runtime::agent_loop::delegation_ack_message(&task_id))
        }
        _ if crate::ai_chat::tools::is_builtin_tool(name) => {
            crate::ai_chat::tools::execute_builtin_tool(
                app,
                name,
                args,
                &request.session_id,
                &request.workspace_path,
                pre_approved,
                // 本路径（registry 未装配的降级/单测）不经 dispatch 的越界门 → 无授权
                // （fail-closed：越界仍走历史硬拒）
                &crate::ai_chat::tools::path_gate::PathGrant::none(),
                &request.turn_kind,
                None, // 降级/单测路径无调用 id；生产 send_sticker 经 agent_loop 直连并带 id
            )
            .await
        }
        _ => Err(format!("未知工具: {}", name)),
    }
}

/// 内置工具提供者 —— ToolRegistry 的 "builtin" 提供者。
pub struct BuiltinProvider<R> {
    _marker: PhantomData<fn() -> R>,
}

impl<R> BuiltinProvider<R> {
    pub fn new() -> Self {
        Self {
            _marker: PhantomData,
        }
    }
}

impl<R> Default for BuiltinProvider<R> {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait::async_trait]
impl<R: tauri::Runtime> ToolProvider<R> for BuiltinProvider<R> {
    fn provider_id(&self) -> &str {
        "builtin"
    }

    fn list_tools(&self) -> Vec<ToolDefinition> {
        crate::ai_chat::tools::builtin_tool_definitions()
    }

    fn claims(&self, name: &str) -> bool {
        name == "memory"
            || name == "history"
            || name.starts_with("delegate_to_")
            || crate::ai_chat::tools::is_builtin_tool(name)
    }

    async fn execute_tool(
        &self,
        name: &str,
        args: &str,
        ctx: &ToolExecCtx<'_, R>,
    ) -> Result<String, String> {
        execute_builtin_dispatch(ctx.app, ctx.request, name, args, ctx.pre_approved).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claims_covers_hidden_routes() {
        let p = BuiltinProvider::<tauri::test::MockRuntime>::new();
        // 注入集内
        assert!(p.claims("read"));
        assert!(p.claims("bash"));
        // 可执行但不可注入（claims 覆盖）
        assert!(p.claims("memory"));
        assert!(p.claims("history"));
        assert!(p.claims("delegate_to_researcher"));
        // 未知
        assert!(!p.claims("nope"));
        assert!(!p.claims("weather__lookup"), "插件工具不归内置认领");
    }

    #[test]
    fn list_tools_matches_builtin_definitions() {
        let p = BuiltinProvider::<tauri::test::MockRuntime>::new();
        let tools = p.list_tools();
        assert!(!tools.is_empty());
        assert!(tools.iter().any(|t| t.name == "read"));
        // 注入集不含 memory/history（由 recall_tool_definitions 单独注入）
        assert!(!tools.iter().any(|t| t.name == "memory"));
    }
}
