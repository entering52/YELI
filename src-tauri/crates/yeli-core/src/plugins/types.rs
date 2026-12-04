// L3 Agent 核心 — 工具提供者契约（capability seam，参考 deepseek-harness 结构）
// 职责: 定义 ToolProvider 服务契约 + 工具执行上下文；BuiltinProvider/PluginProvider
//       是服务提供者，tool_loop（分发）/stream（注入）是消费者。
// 规则: R3.3.1（工具必须通过注册表统一管理）, R8.6.4
//
// 泛型 R: 提供者需要 AppHandle 访问 Tauri state（ConfigManager/TurnPartsRegistry 等），
// 与 rpc.rs 命令同模式按 Runtime 泛化——测试可用 MockRuntime，生产为 Wry。

use crate::ai_chat::types::{ChatRequest, ToolDefinition};

/// 工具执行上下文（消费者 → 提供者的请求侧数据）。
/// deepseek 的 ToolExecutionInput 等同物：身份字段不可变，只携带分发必需信息。
pub struct ToolExecCtx<'a, R: tauri::Runtime> {
    pub app: &'a tauri::AppHandle<R>,
    /// 完整回合请求（session_id/workspace_path/turn_kind/subject 等由此取）
    pub request: &'a ChatRequest,
    /// Confirm 门已批准（或会话级 grant 覆盖）时为 true——bash 第二道门复用
    pub pre_approved: bool,
}

/// 工具提供者（Service Definition）。
/// 实现方：
/// - `builtin::BuiltinProvider` —— 现有内置工具（tools/mod.rs 的 match 迁移包装）
/// - `manager::PluginProvider` —— 插件后端进程声明/实现的工具聚合
/// - A2A 预留：远程 Agent 端点适配器（未来，registry::PRIORITY_REMOTE 挂载，
///   授权位 "a2a:connect"；工具名建议 `a2a_<endpoint>_<tool>` 防冲突）
/// 未识别的工具名返回 Err，由注册表继续路由到下一优先级提供者。
#[async_trait::async_trait]
pub trait ToolProvider<R: tauri::Runtime>: Send + Sync {
    /// 提供者唯一标识（"builtin" / "plugin"）
    fn provider_id(&self) -> &str;
    /// 声明提供的工具（含 schema 与危险等级；注入 stream 用）
    fn list_tools(&self) -> Vec<ToolDefinition>;
    /// 工具名是否由本提供者执行（dispatch 路由依据）。
    /// 缺省 = list_tools 声明集；BuiltinProvider 覆盖以额外认领
    /// memory/history/delegate_to_*（可执行但不在注入集中）。
    /// 动态提供者（插件装卸）实时生效。
    fn claims(&self, name: &str) -> bool {
        self.list_tools().iter().any(|t| t.name == name)
    }
    /// 执行工具；名字不属于本提供者时返回 Err
    async fn execute_tool(
        &self,
        name: &str,
        args: &str,
        ctx: &ToolExecCtx<'_, R>,
    ) -> Result<String, String>;
}
