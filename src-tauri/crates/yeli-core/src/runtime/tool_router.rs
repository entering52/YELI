// tool_router — 动态工具路由（对应 codex core/src/tools/{router,registry,spec_plan}.rs，
// 2026-08-28）
// codex: ToolRouter{ registry: ToolRegistry, model_visible_specs } —— registry 是
//   dispatch 真相（ToolName → CoreToolRuntime），model_visible_specs 是进请求的
//   Direct 暴露子集（ToolExposure: Direct/Deferred/Hidden/…）；构建 = 静态核心目录 +
//   MCP + 扩展 + dynamic_tools（build_tool_router），dispatch = registry.tool(name)。
// yeli 适配: registry 单项 = ToolRoute{ spec, exposure, executor }；executor 分四路
//   （Builtin 静态 match / Plugin 提供者 / MCP server 直连 / Dynamic 回调——动态注册
//   能力，未来 A2A 远程工具/插件后端按 a2a_<endpoint>_<tool> 命名挂载）。
//   构建点 = stream.rs 请求注入段（每采样请求一个 router，经 ToolRouterRegistry 按
//   request_id 登记，Drop 守卫随请求结束摘除）；dispatch = tool_loop dispatch_tool
//   先查 router（MCP 直连 server 免名称反查 / Dynamic 唯一执行路径），miss 走旧路径。
// 裁剪: ToolName 结构体与默认 "functions" 命名空间（yeli 工具名扁平）、ToolSearch/
//   CodeMode/hosted specs、CoreToolRuntime trait 对象体系（yeli builtin = 静态 match）。

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use crate::ai_chat::types::ToolDefinition;

/// 工具暴露策略（codex ToolExposure 裁剪版——裁掉 DirectModelOnly/CodeModeOnly）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolExposure {
    /// 进 model_visible_specs——模型可见、可调用。
    Direct,
    /// 不进 specs 但 registry 可 dispatch（延迟发现 / namespace 展开的挂载位）。
    Deferred,
    /// 不可见不可调用（登记占位防重名，如未来 Forbidden 工具的目录化）。
    Hidden,
}

/// 动态工具执行器（codex DynamicToolHandler 的回调等价物）。
/// registry 侧经 ToolExecutor::Dynamic 注册，dispatch 时直调——不经过
/// builtin match / 插件 registry / MCP 通道的第四条执行路。
#[async_trait::async_trait]
pub trait DynamicToolExecutor: Send + Sync {
    async fn execute(&self, name: &str, args: &str) -> Result<String, String>;
}

/// registry 单项的执行路由。
#[derive(Clone)]
pub enum ToolExecutor {
    /// 内置原子工具 → tools::execute_builtin_tool 静态 match。
    Builtin,
    /// 插件提供者工具 → plugins ToolRegistry 按 provider 分发（provider_id 为
    /// 观测/namespace 标注；实际执行仍走插件注册表——它是插件工具的权威路由）。
    Plugin { provider_id: String },
    /// MCP 工具 → run_mcp_tool 直连 server（替代 dispatch 侧按名反查缓存——
    /// 修复多 server 同名工具时反查命错 server 的歧义）。
    Mcp { server: String },
    /// 动态注册工具 → 回调执行。
    Dynamic(Arc<dyn DynamicToolExecutor>),
}

/// registry 单项: 一个工具的 spec + 暴露策略 + 执行路由。
#[derive(Clone)]
pub struct ToolRoute {
    pub name: String,
    /// 命名空间（MCP server 名 / 插件 provider id）——deferred_namespaces 聚合轴。
    pub namespace: Option<String>,
    pub spec: ToolDefinition,
    pub exposure: ToolExposure,
    pub executor: ToolExecutor,
}

/// 工具路由表（codex ToolRouter/ToolRegistry 合体——yeli 单一结构足够）。
/// BTreeMap 键序即 model_visible_specs 顺序（确定性输出；codex merge_into_namespaces
/// 的排序语义等价）。
#[derive(Default)]
pub struct ToolRouter {
    routes: BTreeMap<String, ToolRoute>,
}

impl ToolRouter {
    pub fn new() -> Self {
        Self::default()
    }

    /// 动态注册（codex register_external 语义）: 重名返回 false（先注册者胜——
    /// MCP 多 server 同名工具的确定性去重，替代旧的重复 push）。
    pub fn register(&mut self, route: ToolRoute) -> bool {
        match self.routes.entry(route.name.clone()) {
            std::collections::btree_map::Entry::Vacant(v) => {
                v.insert(route);
                true
            }
            std::collections::btree_map::Entry::Occupied(_) => false,
        }
    }

    /// dispatch 查找（codex registry.tool(name)）。
    pub fn route(&self, name: &str) -> Option<&ToolRoute> {
        self.routes.get(name)
    }

    /// 移除登记（codex registry.remove——暴露策略翻转/code-mode 让位等场景）。
    pub fn remove(&mut self, name: &str) -> Option<ToolRoute> {
        self.routes.remove(name)
    }

    /// 模型可见 spec 集（codex model_visible_specs）: Direct 暴露子集，
    /// 请求注入侧的唯一取用口。
    pub fn model_visible_specs(&self) -> Vec<ToolDefinition> {
        self.routes
            .values()
            .filter(|r| r.exposure == ToolExposure::Direct)
            .map(|r| r.spec.clone())
            .collect()
    }

    /// Deferred 工具的命名空间索引（codex deferred_tool_namespaces）:
    /// namespace → 该 namespace 首个 spec 的 description。未来 tool-search /
    /// namespace 展开的挂载缝；MCP server 命名空间由 register_mcp 登记。
    pub fn deferred_namespaces(&self) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        for route in self.routes.values() {
            if route.exposure != ToolExposure::Deferred {
                continue;
            }
            if let Some(ns) = &route.namespace {
                out.entry(ns.clone())
                    .or_insert_with(|| route.spec.description.clone());
            }
        }
        out
    }

    pub fn len(&self) -> usize {
        self.routes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.routes.is_empty()
    }

    /// 注册内置工具（Direct 暴露 + Builtin 执行）。
    pub fn register_builtin(&mut self, spec: ToolDefinition) -> bool {
        self.register(ToolRoute {
            name: spec.name.clone(),
            namespace: None,
            spec,
            exposure: ToolExposure::Direct,
            executor: ToolExecutor::Builtin,
        })
    }

    /// 注册 MCP 工具（Direct 暴露 + server 直连执行 + server 命名空间）。
    pub fn register_mcp(
        &mut self,
        server: &str,
        spec: ToolDefinition,
        exposure: ToolExposure,
    ) -> bool {
        self.register(ToolRoute {
            name: spec.name.clone(),
            namespace: Some(server.to_string()),
            spec,
            exposure,
            executor: ToolExecutor::Mcp {
                server: server.to_string(),
            },
        })
    }

    /// 注册插件工具（Direct 暴露 + Plugin 执行 + provider 命名空间）。
    pub fn register_plugin(&mut self, provider_id: &str, spec: ToolDefinition) -> bool {
        self.register(ToolRoute {
            name: spec.name.clone(),
            namespace: Some(provider_id.to_string()),
            spec,
            exposure: ToolExposure::Direct,
            executor: ToolExecutor::Plugin {
                provider_id: provider_id.to_string(),
            },
        })
    }

    /// 注册动态工具（codex append_dynamic_tool_runtimes 的注册面）。
    pub fn register_dynamic(
        &mut self,
        spec: ToolDefinition,
        handler: Arc<dyn DynamicToolExecutor>,
    ) -> bool {
        self.register(ToolRoute {
            name: spec.name.clone(),
            namespace: None,
            spec,
            exposure: ToolExposure::Direct,
            executor: ToolExecutor::Dynamic(handler),
        })
    }
}

/// 请求级路由索引（request_id → router）。stream 注入段经 [`ToolRouterRegistry::insert`]
/// 写入并持有 Drop 守卫（[`ToolRouterSlot`]），dispatch 侧 O(1) 查找；
/// 守卫随 run_chat_stream_inner 作用域结束自动摘除——早 return / panic 路径不泄漏。
/// 以 `Arc<ToolRouterRegistry>` 形式 manage（对齐 plugins ToolRegistry 模式——
/// 守卫持 Arc 而非借用，避免与 AppHandle 生命周期耦合）。
#[derive(Default)]
pub struct ToolRouterRegistry {
    inner: Mutex<HashMap<String, Arc<ToolRouter>>>,
}

impl ToolRouterRegistry {
    pub fn get(&self, request_id: &str) -> Option<Arc<ToolRouter>> {
        self.inner
            .lock()
            .map(|m| m.get(request_id).cloned())
            .ok()
            .flatten()
    }

    /// 登记并返回请求作用域守卫（Drop 时自动 remove）。
    pub fn insert(self: &Arc<Self>, request_id: &str, router: ToolRouter) -> ToolRouterSlot {
        if let Ok(mut m) = self.inner.lock() {
            m.insert(request_id.to_string(), Arc::new(router));
        }
        ToolRouterSlot {
            registry: Arc::clone(self),
            request_id: request_id.to_string(),
        }
    }

    fn remove(&self, request_id: &str) {
        if let Ok(mut m) = self.inner.lock() {
            m.remove(request_id);
        }
    }
}

/// 请求作用域守卫: Drop 时从 registry 摘除本请求的路由表。
pub struct ToolRouterSlot {
    registry: Arc<ToolRouterRegistry>,
    request_id: String,
}

impl Drop for ToolRouterSlot {
    fn drop(&mut self) {
        self.registry.remove(&self.request_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai_chat::types::DangerLevel;

    fn spec(name: &str, desc: &str) -> ToolDefinition {
        ToolDefinition {
            name: name.into(),
            description: desc.into(),
            input_schema: serde_json::json!({"type": "object"}),
            output_schema: None,
            danger_level: DangerLevel::Safe,
        }
    }

    struct EchoExecutor;
    #[async_trait::async_trait]
    impl DynamicToolExecutor for EchoExecutor {
        async fn execute(&self, name: &str, args: &str) -> Result<String, String> {
            Ok(format!("{name}:{args}"))
        }
    }

    // 重名先注册者胜（register_external 冲突语义）——MCP 多 server 同名去重。
    #[test]
    fn register_rejects_duplicate_names() {
        let mut router = ToolRouter::new();
        assert!(router.register_mcp("server_a", spec("search", "A"), ToolExposure::Direct));
        assert!(!router.register_mcp("server_b", spec("search", "B"), ToolExposure::Direct));
        assert_eq!(router.len(), 1);
        assert!(matches!(
            router.route("search").map(|r| &r.executor),
            Some(ToolExecutor::Mcp { server }) if server == "server_a"
        ));
    }

    // model_visible_specs = Direct 子集；Deferred/Hidden 不进请求但保留 dispatch 路由。
    #[test]
    fn model_visible_specs_filters_by_exposure() {
        let mut router = ToolRouter::new();
        router.register_builtin(spec("read", "内置"));
        router.register_mcp("srv", spec("deferred_tool", "延迟"), ToolExposure::Deferred);
        router.register_mcp("srv", spec("hidden_tool", "隐藏"), ToolExposure::Hidden);

        let visible = router.model_visible_specs();
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].name, "read");

        // Deferred/Hidden 仍可 dispatch（暴露策略 ≠ 执行权限——权限在 dispatch 危险等级层）
        assert!(router.route("deferred_tool").is_some());
        assert!(router.route("hidden_tool").is_some());
    }

    // deferred_namespaces: namespace → 首个 spec description。
    #[test]
    fn deferred_namespaces_aggregates_by_namespace() {
        let mut router = ToolRouter::new();
        router.register_mcp("fs", spec("read_file", "读文件"), ToolExposure::Deferred);
        router.register_mcp("fs", spec("write_file", "写文件"), ToolExposure::Deferred);
        router.register_mcp("web", spec("fetch", "抓取"), ToolExposure::Deferred);
        router.register_builtin(spec("read", "内置"));

        let ns = router.deferred_namespaces();
        assert_eq!(ns.len(), 2);
        assert_eq!(ns.get("fs").unwrap(), "读文件");
        assert_eq!(ns.get("web").unwrap(), "抓取");
    }

    // 动态注册: registry → dispatch → 回调执行（第四执行路）。
    #[tokio::test]
    async fn dynamic_executor_dispatches_via_callback() {
        let mut router = ToolRouter::new();
        assert!(
            router.register_dynamic(spec("a2a_remote_ping", "远程探活"), Arc::new(EchoExecutor),)
        );
        let route = router.route("a2a_remote_ping").unwrap();
        let ToolExecutor::Dynamic(handler) = &route.executor else {
            panic!("应为 Dynamic 执行器");
        };
        assert_eq!(
            handler.execute("a2a_remote_ping", "{}").await.unwrap(),
            "a2a_remote_ping:{}"
        );
    }

    // remove 让位（codex code-mode 移除 exec_command 的注册面等价物）。
    #[test]
    fn remove_returns_route() {
        let mut router = ToolRouter::new();
        router.register_builtin(spec("read", "r"));
        assert!(router.remove("read").is_some());
        assert!(router.route("read").is_none());
        assert!(router.is_empty());
    }

    // registry 生命周期: insert → get 命中；slot Drop → 自动摘除。
    #[test]
    fn registry_slot_cleans_up_on_drop() {
        let reg = Arc::new(ToolRouterRegistry::default());
        let mut router = ToolRouter::new();
        router.register_builtin(spec("read", "r"));
        {
            let _slot = reg.insert("req-1", router);
            assert!(reg.get("req-1").is_some());
        }
        assert!(reg.get("req-1").is_none(), "slot Drop 后应自动摘除");
    }
}
