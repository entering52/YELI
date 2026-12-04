// L3 Agent 核心 — 工具注册表（deepseek-harness ctx.tools 角色等同物）
// 职责: 提供者注册/注销（disposer 模式）+ 工具名 ownership（跨提供者冲突 fail-closed）
//       + 注入用全量工具列表 + 分发用提供者解析。
// 设计参考:
//   - deepseek-harness: 注册返回守卫，dispose 即注销（"Registrations are effects"）
//   - QwenPaw: 工具名 ownership 真相源，同名冲突 fail-closed 抛错而非静默覆盖
// 规则: R3.3.1, R8.6.4
//
// 锁策略: std::sync::RwLock（注册/注销/解析均为同步短临界区，绝不跨 .await 持有，
// 符合 R2.7.1）。execute_tool 由调用方在锁外经 Arc 调用。
//
// 解析策略: 注册时快照 + 实时 claims() 双层——快照命中走快路径（零构造）；
// 动态提供者（插件装卸后工具集变化）由 claims() 实时判定。优先级序：数值小者先。

use std::sync::{Arc, RwLock};

use super::types::{ToolExecCtx, ToolProvider};
use crate::ai_chat::types::ToolDefinition;

/// 内置提供者的注册优先级（数值越小越先被解析）
pub const PRIORITY_BUILTIN: i32 = 0;
/// 插件提供者的注册优先级
pub const PRIORITY_PLUGIN: i32 = 100;
/// A2A 预留（2026-08-18）：远程 Agent 提供者的注册优先级。
/// 未来 A2A（Agent-to-Agent）通道上线时，实现 ToolProvider 的远程端点适配器
/// 以此优先级挂载（同名单冲突时本地 builtin/plugin 优先，fail-closed 不遮蔽）；
/// 配套授权位 permission::"a2a:connect"。v1 仅占位，不注册任何提供者。
pub const PRIORITY_REMOTE: i32 = 200;

struct ProviderEntry<R: tauri::Runtime> {
    id: String,
    priority: i32,
    provider: Arc<dyn ToolProvider<R>>,
    /// 本提供者注册时声明的工具名快照（ownership 冲突检测 + 快路径解析）
    tool_names: Vec<String>,
}

/// 工具注册表 —— 全部工具源的单一真相源。
/// stream.rs 注入读 `list_tools()`；tool_loop.rs 分发读 `resolve()`。
pub struct ToolRegistry<R: tauri::Runtime> {
    providers: RwLock<Vec<ProviderEntry<R>>>,
}

impl<R: tauri::Runtime> ToolRegistry<R> {
    pub fn new() -> Self {
        Self {
            providers: RwLock::new(Vec::new()),
        }
    }

    /// 注册提供者。注册时快照中工具名与已注册提供者冲突 → Err（fail-closed）。
    /// 动态提供者（注册时快照为空）的后续工具冲突由优先级序决定归属。
    pub fn register(
        &self,
        id: &str,
        priority: i32,
        provider: Arc<dyn ToolProvider<R>>,
    ) -> Result<(), String> {
        let tools = provider.list_tools();
        let mut guard = self
            .providers
            .write()
            .map_err(|e| format!("工具注册表锁中毒: {}", e))?;
        // 同 id 重复注册 = 幂等替换（热重载场景：先注销再注册亦安全）
        if let Some(pos) = guard.iter().position(|e| e.id == id) {
            guard.remove(pos);
        }
        // ownership 冲突检测（QwenPaw 模式：跨提供者同名 → 拒绝）
        let new_names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
        for existing in guard.iter() {
            if let Some(conflict) = existing
                .tool_names
                .iter()
                .find(|n| new_names.contains(&n.as_str()))
            {
                return Err(format!(
                    "工具名 '{}' 冲突：提供者 '{}' 已持有（新提供者 '{}' 被拒绝）",
                    conflict, existing.id, id
                ));
            }
        }
        guard.push(ProviderEntry {
            id: id.to_string(),
            priority,
            provider,
            tool_names: tools.iter().map(|t| t.name.clone()).collect(),
        });
        guard.sort_by_key(|e| e.priority);
        Ok(())
    }

    /// 注销提供者（插件卸载）。返回是否存在。
    pub fn unregister(&self, id: &str) -> bool {
        match self.providers.write() {
            Ok(mut guard) => {
                let before = guard.len();
                guard.retain(|e| e.id != id);
                before != guard.len()
            }
            Err(_) => false,
        }
    }

    /// 全量工具定义（stream 注入用；按提供者优先级排序）。
    pub fn list_tools(&self) -> Vec<ToolDefinition> {
        match self.providers.read() {
            Ok(guard) => guard.iter().flat_map(|e| e.provider.list_tools()).collect(),
            Err(_) => Vec::new(),
        }
    }

    /// 指定提供者的工具定义（如 "plugin" 的工具供注入）。
    pub fn list_tools_by_provider(&self, provider_id: &str) -> Vec<ToolDefinition> {
        match self.providers.read() {
            Ok(guard) => guard
                .iter()
                .find(|e| e.id == provider_id)
                .map(|e| e.provider.list_tools())
                .unwrap_or_default(),
            Err(_) => Vec::new(),
        }
    }

    /// 按工具名解析提供者（tool_loop 分发用；按优先级取第一个持有者）。
    /// 快照未命中时对每提供者实时 claims()（插件动态工具集）。
    pub fn resolve(&self, tool_name: &str) -> Option<Arc<dyn ToolProvider<R>>> {
        let guard = self.providers.read().ok()?;
        for entry in guard.iter() {
            if entry.tool_names.iter().any(|n| n == tool_name) || entry.provider.claims(tool_name) {
                return Some(Arc::clone(&entry.provider));
            }
        }
        None
    }

    /// 已注册提供者清单（调试 / 插件管理 UI 用）：(id, 注册时工具名快照)
    pub fn providers_snapshot(&self) -> Vec<(String, Vec<String>)> {
        match self.providers.read() {
            Ok(guard) => guard
                .iter()
                .map(|e| (e.id.clone(), e.tool_names.clone()))
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    /// 分发执行（便捷入口：解析 + 调用一步完成）。None = 无提供者认领。
    pub async fn execute(
        &self,
        tool_name: &str,
        args: &str,
        ctx: &ToolExecCtx<'_, R>,
    ) -> Option<Result<String, String>> {
        let provider = self.resolve(tool_name)?;
        Some(provider.execute_tool(tool_name, args, ctx).await)
    }
}

impl<R: tauri::Runtime> Default for ToolRegistry<R> {
    fn default() -> Self {
        Self::new()
    }
}

/// 注册守卫（disposer）：drop 时自动注销提供者。
/// deepseek 模式「注册即效果」：宿主把守卫存进生命周期对象，卸载即回收。
pub struct RegistrationGuard<R: tauri::Runtime> {
    registry: Arc<ToolRegistry<R>>,
    provider_id: String,
    _marker: std::marker::PhantomData<fn() -> R>,
}

impl<R: tauri::Runtime> RegistrationGuard<R> {
    pub fn new(registry: Arc<ToolRegistry<R>>, provider_id: impl Into<String>) -> Self {
        Self {
            registry,
            provider_id: provider_id.into(),
            _marker: std::marker::PhantomData,
        }
    }
}

impl<R: tauri::Runtime> Drop for RegistrationGuard<R> {
    fn drop(&mut self) {
        self.registry.unregister(&self.provider_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai_chat::types::DangerLevel;
    use std::marker::PhantomData;

    type MockR = tauri::test::MockRuntime;

    struct FixedProvider {
        id: &'static str,
        names: Vec<&'static str>,
        _marker: PhantomData<fn() -> MockR>,
    }

    #[async_trait::async_trait]
    impl ToolProvider<MockR> for FixedProvider {
        fn provider_id(&self) -> &str {
            self.id
        }
        fn list_tools(&self) -> Vec<ToolDefinition> {
            self.names
                .iter()
                .map(|n| ToolDefinition {
                    name: n.to_string(),
                    description: String::new(),
                    input_schema: serde_json::json!({}),
                    output_schema: None,
                    danger_level: DangerLevel::Safe,
                })
                .collect()
        }
        async fn execute_tool(
            &self,
            name: &str,
            _args: &str,
            _ctx: &ToolExecCtx<'_, MockR>,
        ) -> Result<String, String> {
            Ok(format!("{}:{}", self.id, name))
        }
    }

    fn fixed(id: &'static str, names: Vec<&'static str>) -> Arc<FixedProvider> {
        Arc::new(FixedProvider {
            id,
            names,
            _marker: PhantomData,
        })
    }

    #[tokio::test]
    async fn register_resolve() {
        let reg = ToolRegistry::<MockR>::new();
        reg.register(
            "builtin",
            PRIORITY_BUILTIN,
            fixed("builtin", vec!["read", "write"]),
        )
        .unwrap();
        assert!(reg.resolve("read").is_some());
        assert!(reg.resolve("nope").is_none());
        // execute 全路径（含 ToolExecCtx）在 plugins/builtin.rs 集成测试覆盖（需 mock app）
    }

    #[test]
    fn name_conflict_fail_closed() {
        let reg = ToolRegistry::<MockR>::new();
        reg.register("a", PRIORITY_BUILTIN, fixed("a", vec!["read"]))
            .unwrap();
        let err = reg.register("b", PRIORITY_PLUGIN, fixed("b", vec!["read", "other"]));
        assert!(err.is_err(), "同名工具必须 fail-closed 拒绝注册");
        assert!(reg.resolve("other").is_none(), "被拒提供者的工具不可见");
    }

    #[test]
    fn guard_drop_unregisters() {
        let reg = Arc::new(ToolRegistry::<MockR>::new());
        {
            let _guard = RegistrationGuard::<MockR>::new(reg.clone(), "p1");
            reg.register("p1", PRIORITY_PLUGIN, fixed("p1", vec!["tool_x"]))
                .unwrap();
            assert!(reg.resolve("tool_x").is_some());
        }
        assert!(reg.resolve("tool_x").is_none(), "守卫 drop 后应自动注销");
    }

    #[test]
    fn providers_snapshot_lists_all() {
        let reg = ToolRegistry::<MockR>::new();
        reg.register("builtin", PRIORITY_BUILTIN, fixed("builtin", vec!["a1"]))
            .unwrap();
        let snap = reg.providers_snapshot();
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0].1, vec!["a1".to_string()]);
    }

    #[test]
    fn reregister_same_id_replaces() {
        let reg = ToolRegistry::<MockR>::new();
        reg.register("p", PRIORITY_PLUGIN, fixed("p", vec!["t1"]))
            .unwrap();
        // 同 id 重注册（热重载）不报冲突，替换旧条目
        reg.register("p", PRIORITY_PLUGIN, fixed("p", vec!["t1", "t2"]))
            .unwrap();
        let snap = reg.providers_snapshot();
        assert_eq!(snap.len(), 1);
        assert_eq!(snap[0].1.len(), 2);
    }

    #[test]
    fn priority_orders_resolution() {
        let reg = ToolRegistry::<MockR>::new();
        // 低优先级先注册、高优先级后注册 → 解析仍按 priority 数值序
        reg.register("plugin", PRIORITY_PLUGIN, fixed("plugin", vec!["x"]))
            .unwrap();
        reg.register("builtin", PRIORITY_BUILTIN, fixed("builtin", vec!["y"]))
            .unwrap();
        let snap = reg.providers_snapshot();
        assert_eq!(snap[0].0, "builtin", "快照按优先级排序，builtin 在前");
    }
}
