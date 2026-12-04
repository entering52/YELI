// L3 Agent 核心 — 插件管理器（发现/安装/加载/卸载 + hook 总线 + 工具聚合提供者）
// 职责:
//   1. 插件生命周期: scan → install(审批) → load(spawn backend + 握手 + 注册工具/skill)
//      → unload(注销 + 关停进程) → uninstall(删目录 + 撤销授权)
//   2. hook 总线: tool.pre_execute（deny 拒绝）/ tool.post_execute（替换结果）
//      —— deepseek-harness pre/post waterfall 的进程化版本
//   3. PluginProvider: 聚合全部已加载插件工具为单一 ToolProvider（注册进 ToolRegistry）
// 设计参考: QwenPaw loader（发现/热装卸/延迟注册）+ deepseek-harness（disposer 注册）
// 规则: R3.3.1, R3.3.2, R2.7.1, R8.6.4

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use serde::Serialize;
use tauri::Manager;
use ts_rs::TS;

use super::host::PluginHost;
use super::manifest::PluginManifest;
use super::permission;
use super::types::{ToolExecCtx, ToolProvider};
use crate::ai_chat::types::ToolDefinition;

/// 已知 hook 事件（manifest.hooks 校验用）
/// v1 工具级: pre_execute（deny 拒绝）/ post_execute（替换结果）。
/// v2 回合级（2026-08-28，codex hooks crate 语义对齐）: turn.stop（模型停笔后
/// 阻断收束 + 续跑提示 / 强制停止）、turn.after_agent（回合最终收束前观察点，
/// abort 中止）——经 runtime/hooks.rs PluginTurnHookBridge 挂进 TurnHookRegistry。
pub const HOOK_TOOL_PRE_EXECUTE: &str = "tool.pre_execute";
pub const HOOK_TOOL_POST_EXECUTE: &str = "tool.post_execute";
pub const HOOK_TURN_STOP: &str = "turn.stop";
pub const HOOK_TURN_AFTER_AGENT: &str = "turn.after_agent";
pub const KNOWN_HOOKS: &[&str] = &[
    HOOK_TOOL_PRE_EXECUTE,
    HOOK_TOOL_POST_EXECUTE,
    HOOK_TURN_STOP,
    HOOK_TURN_AFTER_AGENT,
];

/// 校验 hook 声明（未知事件 fail-closed）
pub fn validate_hooks(hooks: &[String]) -> Result<(), String> {
    for h in hooks {
        if !KNOWN_HOOKS.contains(&h.as_str()) {
            return Err(format!(
                "未知 hook '{}'（可用: {}）",
                h,
                KNOWN_HOOKS.join(", ")
            ));
        }
    }
    Ok(())
}

/// 已加载插件条目
struct LoadedPlugin {
    manifest: PluginManifest,
    dir: PathBuf,
    /// 后端进程宿主（skills-only 插件为 None）
    host: Option<Arc<PluginHost>>,
    /// 注册的工具：full_name（含前缀）→ (本地名, 定义)
    tools: HashMap<String, (String, ToolDefinition)>,
    /// 实际生效的 hook 订阅（manifest ∩ initialize 响应；无 backend 则为空）
    active_hooks: Vec<String>,
}

/// 插件状态快照（前端管理 UI 数据源）
#[derive(Clone, Debug, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct PluginInfo {
    pub manifest: PluginManifest,
    /// 进程已加载（工具可被 agent 调用）
    pub loaded: bool,
    pub enabled: bool,
    pub granted_permissions: Vec<String>,
    /// 已声明但未授权（审批面板高亮）
    pub pending_permissions: Vec<String>,
    /// 注册的工具全名
    pub tool_names: Vec<String>,
    /// 最近一次加载失败原因
    pub error: Option<String>,
}

/// 插件管理器 —— Tauri state（Arc<PluginManager>）
pub struct PluginManager {
    plugins: RwLock<HashMap<String, LoadedPlugin>>,
    /// 串行化 load/unload（防同插件并发装卸竞态）
    lifecycle_lock: tokio::sync::Mutex<()>,
}

impl PluginManager {
    pub fn new() -> Self {
        Self {
            plugins: RwLock::new(HashMap::new()),
            lifecycle_lock: tokio::sync::Mutex::new(()),
        }
    }

    /// 插件安装根目录 {appData}/plugins
    pub fn plugins_root(app_data: &Path) -> PathBuf {
        app_data.join("plugins")
    }

    /// 扫描已安装插件（磁盘 manifest），解析失败跳过并记日志
    pub fn scan_installed(app_data: &Path) -> Vec<(PluginManifest, PathBuf)> {
        let root = Self::plugins_root(app_data);
        let mut out = Vec::new();
        let rd = match std::fs::read_dir(&root) {
            Ok(rd) => rd,
            Err(_) => return out, // 目录不存在 = 无插件
        };
        for entry in rd.flatten() {
            let dir = entry.path();
            if !dir.is_dir() {
                continue;
            }
            match PluginManifest::read_from_dir(&dir) {
                Ok(m) => out.push((m, dir)),
                Err(e) => tracing::warn!("[plugin] 跳过无效插件目录 {}: {}", dir.display(), e),
            }
        }
        out.sort_by(|a, b| a.0.id.cmp(&b.0.id));
        out
    }

    /// 从本地目录安装：校验 manifest → 复制到 plugins/<id>。
    /// 已存在同 id → Err（需先卸载）。
    pub fn install_from_dir(app_data: &Path, source: &Path) -> Result<PluginManifest, String> {
        let manifest = PluginManifest::read_from_dir(source)?;
        let root = Self::plugins_root(app_data);
        std::fs::create_dir_all(&root).map_err(|e| format!("创建插件目录失败: {}", e))?;
        let target = root.join(&manifest.id);
        if target.exists() {
            return Err(format!("插件 '{}' 已安装（如需更新请先卸载）", manifest.id));
        }
        copy_dir_recursive(source, &target)?;
        Ok(manifest)
    }

    /// 启动时批量加载（enabled + 全部权限已授予的插件）；单个失败不阻断。
    pub async fn load_all<R: tauri::Runtime>(&self, app: &tauri::AppHandle<R>, app_data: &Path) {
        let enabled_map = permission::read_enabled(app);
        let grants = permission::read_grants(app);
        for (manifest, dir) in Self::scan_installed(app_data) {
            match permission::load_allowed(
                &manifest.permissions,
                &enabled_map,
                &grants,
                &manifest.id,
            ) {
                Ok(true) => {
                    if let Err(e) = self
                        .load_plugin(app, app_data, manifest.clone(), &dir)
                        .await
                    {
                        tracing::warn!("[plugin] '{}' 加载失败: {}", manifest.id, e);
                    }
                }
                Ok(false) => {}
                Err(missing) => {
                    tracing::info!(
                        "[plugin] '{}' 已启用但权限未批准（缺 {}），跳过加载",
                        manifest.id,
                        missing.join(",")
                    );
                }
            }
        }
    }

    /// 加载单个插件（manifest 已知）。步骤：spawn backend（如有）→ initialize 握手 →
    /// 工具前缀注册 + hook 订阅 + skill 目录登记。
    async fn load_plugin<R: tauri::Runtime>(
        &self,
        app: &tauri::AppHandle<R>,
        app_data: &Path,
        manifest: PluginManifest,
        dir: &Path,
    ) -> Result<(), String> {
        let _guard = self.lifecycle_lock.lock().await;
        // 已加载 → 先卸载（幂等热重载）。shutdown(&self) 经 Arc 解引用调用，
        // 执行中的工具调用仍持引用时也安全（宽限期后强杀由 host 内部处理）。
        if let Some(old) = self
            .plugins
            .write()
            .ok()
            .and_then(|mut g| g.remove(&manifest.id))
        {
            if let Some(host) = old.host {
                host.shutdown().await;
            }
        }

        // 权限检查（tool:register 未授权 → 不注册工具；skill:install 未授权 → 不挂 skill）
        let grants = permission::read_grants(app);
        let granted = grants.get(&manifest.id).cloned().unwrap_or_default();
        let can_register_tools = granted.contains(&"tool:register".to_string());
        let can_install_skills = granted.contains(&"skill:install".to_string());
        let can_listen = granted.contains(&"event:listen".to_string());

        let prefix = manifest.effective_tool_prefix();
        let mut host_opt: Option<Arc<PluginHost>> = None;
        let mut tools: HashMap<String, (String, ToolDefinition)> = HashMap::new();
        let mut active_hooks: Vec<String> = Vec::new();

        if let Some(ref backend) = manifest.entry.backend {
            let log_app = app.clone();
            let log_plugin_id = manifest.id.clone();
            let sink: super::host::LogSink = Arc::new(move |pid: &str, line: &str| {
                use tauri::Emitter;
                let _ = log_app.emit(
                    crate::events::EVENT_PLUGIN_LOG,
                    serde_json::json!({ "pluginId": pid, "line": line }),
                );
                let _ = log_plugin_id;
            });
            let host = PluginHost::spawn(&manifest.id, backend, dir, Some(sink)).await?;
            let init = host.initialize(dir).await?;
            let host = Arc::new(host);
            if can_register_tools {
                for t in init.tools {
                    let full = format!("{}{}", prefix, t.name);
                    if tools.contains_key(&full) {
                        return Err(format!(
                            "插件 '{}' 内部工具名重复（{}）",
                            manifest.id, t.name
                        ));
                    }
                    tools.insert(
                        full.clone(),
                        (
                            t.name.clone(),
                            ToolDefinition {
                                name: full,
                                description: t.description.clone(),
                                input_schema: if t.input_schema.is_object() {
                                    t.input_schema.clone()
                                } else {
                                    serde_json::json!({"type": "object"})
                                },
                                output_schema: None,
                                danger_level: t.danger(),
                            },
                        ),
                    );
                }
            }
            if can_listen {
                for h in init.hooks {
                    if manifest.hooks.contains(&h) && KNOWN_HOOKS.contains(&h.as_str()) {
                        active_hooks.push(h);
                    }
                }
            }
            host_opt = Some(host);
        }

        // skill 目录登记（can_install_skills 时）
        let mut extra_dirs: Vec<PathBuf> = Vec::new();
        if can_install_skills {
            for s in &manifest.skills {
                let d = dir.join(s);
                if d.is_dir() {
                    extra_dirs.push(d);
                }
            }
        }

        self.plugins
            .write()
            .map_err(|e| format!("插件表锁中毒: {}", e))?
            .insert(
                manifest.id.clone(),
                LoadedPlugin {
                    manifest: manifest.clone(),
                    dir: dir.to_path_buf(),
                    host: host_opt,
                    tools,
                    active_hooks,
                },
            );

        let _ = app_data; // 预留（未来持久化插件级会话状态）
        let _ = extra_dirs; // skill 目录经 skill_dirs() 实时读取（加载态即挂载）
        use tauri::Emitter;
        let _ = app.emit(
            crate::events::EVENT_PLUGIN_CHANGED,
            serde_json::json!({"id": manifest.id}),
        );
        Ok(())
    }

    /// 卸载（内存态：关进程 + 注销工具；磁盘保留）。
    pub async fn unload<R: tauri::Runtime>(&self, app: &tauri::AppHandle<R>, plugin_id: &str) {
        let _guard = self.lifecycle_lock.lock().await;
        let old = match self
            .plugins
            .write()
            .ok()
            .and_then(|mut g| g.remove(plugin_id))
        {
            Some(p) => p,
            None => return,
        };
        if let Some(host) = old.host {
            // 仍有引用（执行中的工具调用）→ shutdown 经 &self 调用依然安全；
            // 活动请求会在宽限/超时内自然失败
            host.shutdown().await;
        }
        use tauri::Emitter;
        let _ = app.emit(
            crate::events::EVENT_PLUGIN_CHANGED,
            serde_json::json!({"id": plugin_id}),
        );
    }

    /// 设置启用状态；enabled 且权限齐全 → 尝试加载，disabled → 卸载。
    pub async fn set_enabled<R: tauri::Runtime>(
        &self,
        app: &tauri::AppHandle<R>,
        app_data: &Path,
        plugin_id: &str,
        enabled: bool,
    ) -> Result<(), String> {
        permission::write_enabled(app, plugin_id, enabled)?;
        if !enabled {
            self.unload(app, plugin_id).await;
            return Ok(());
        }
        let found = Self::scan_installed(app_data)
            .into_iter()
            .find(|(m, _)| m.id == plugin_id);
        match found {
            Some((m, dir)) => self.load_plugin(app, app_data, m, &dir).await,
            None => Err(format!("插件 '{}' 未安装", plugin_id)),
        }
    }

    /// 审批权限（全量替换该插件授权）；授权后如已启用则尝试加载。
    pub async fn approve<R: tauri::Runtime>(
        &self,
        app: &tauri::AppHandle<R>,
        app_data: &Path,
        plugin_id: &str,
        perms: &[String],
    ) -> Result<(), String> {
        permission::write_grant(app, plugin_id, perms)?;
        let enabled = permission::read_enabled(app)
            .get(plugin_id)
            .copied()
            .unwrap_or(false);
        if enabled {
            if let Some((m, dir)) = Self::scan_installed(app_data)
                .into_iter()
                .find(|(m, _)| m.id == plugin_id)
            {
                return self.load_plugin(app, app_data, m, &dir).await;
            }
        }
        use tauri::Emitter;
        let _ = app.emit(
            crate::events::EVENT_PLUGIN_CHANGED,
            serde_json::json!({"id": plugin_id}),
        );
        Ok(())
    }

    /// 卸载 + 删目录 + 撤销授权与启用状态。
    pub async fn uninstall<R: tauri::Runtime>(
        &self,
        app: &tauri::AppHandle<R>,
        app_data: &Path,
        plugin_id: &str,
    ) -> Result<(), String> {
        // 安全门禁（路径穿越防护）：plugin_id 同时是待删除目录名，必须通过 manifest
        // 同款 id 校验——否则 ".."、绝对路径等经 Path::join 语义可让 remove_dir_all
        // 删除任意目录（含 app_data 根、secrets、db）。安装路径已校验（read_from_dir），
        // 此处堵的是前端直接传入的 uninstall 入口。
        if !super::manifest::valid_plugin_id(plugin_id) {
            return Err(format!("插件 id 不合法: {}", plugin_id));
        }
        self.unload(app, plugin_id).await;
        permission::revoke_grant(app, plugin_id)?;
        // 清启用状态
        if let Some(cm) = app.try_state::<crate::config::ConfigManager<R>>() {
            cm.update(
                "plugins.enabled",
                |mut enabled_map: std::collections::HashMap<String, bool>| {
                    enabled_map.remove(plugin_id);
                    Ok(enabled_map)
                },
            )
            .map_err(|e| e.to_payload().message)?;
        }
        let root = Self::plugins_root(app_data);
        let dir = root.join(plugin_id);
        if dir.exists() {
            // 双保险：规范化后必须仍位于 plugins_root 内（纵深防御，理论上 id 校验已阻断）
            let canonical = dir
                .canonicalize()
                .map_err(|e| format!("解析插件目录失败: {}", e))?;
            let root_canonical = root
                .canonicalize()
                .map_err(|e| format!("解析插件根目录失败: {}", e))?;
            if !canonical.starts_with(&root_canonical) {
                return Err(format!("插件目录越界，拒绝删除: {}", plugin_id));
            }
            std::fs::remove_dir_all(&dir).map_err(|e| format!("删除插件目录失败: {}", e))?;
        }
        Ok(())
    }

    /// 状态快照列表（管理 UI）。未加载的已安装插件也列出（loaded=false）。
    pub fn list<R: tauri::Runtime>(
        &self,
        app: &tauri::AppHandle<R>,
        app_data: &Path,
    ) -> Vec<PluginInfo> {
        let grants = permission::read_grants(app);
        let enabled_map = permission::read_enabled(app);
        let loaded = self.plugins.read().ok();
        let mut out: Vec<PluginInfo> = Vec::new();
        for (manifest, _dir) in Self::scan_installed(app_data) {
            let entry = loaded.as_ref().and_then(|g| g.get(&manifest.id));
            let granted = grants.get(&manifest.id).cloned().unwrap_or_default();
            let pending: Vec<String> = manifest
                .permissions
                .iter()
                .filter(|p| !granted.contains(p))
                .cloned()
                .collect();
            out.push(PluginInfo {
                tool_names: entry
                    .map(|e| {
                        let mut names: Vec<String> = e.tools.keys().cloned().collect();
                        names.sort();
                        names
                    })
                    .unwrap_or_default(),
                loaded: entry.is_some(),
                enabled: enabled_map.get(&manifest.id).copied().unwrap_or(false),
                granted_permissions: granted,
                pending_permissions: pending,
                manifest,
                error: None,
            });
        }
        out
    }

    /// pre-tool hook 总线：任一订阅插件 deny → Err（拒绝消息）。
    /// 无订阅插件 → 立即 Ok（零开销快路径）。
    pub async fn pre_tool_execute(&self, tool_name: &str, args: &str) -> Result<(), String> {
        let subscribers: Vec<Arc<PluginHost>> = self.hook_subscribers(HOOK_TOOL_PRE_EXECUTE);
        if subscribers.is_empty() {
            return Ok(());
        }
        let payload = serde_json::json!({ "tool": tool_name, "args": args });
        for host in subscribers {
            match host.call_hook(HOOK_TOOL_PRE_EXECUTE, payload.clone()).await {
                Ok(h) if h.is_deny() => {
                    return Err(format!(
                        "插件 '{}' 拦截了工具 '{}'：{}",
                        host.plugin_id(),
                        tool_name,
                        if h.message.is_empty() {
                            "未提供原因".to_string()
                        } else {
                            h.message
                        }
                    ));
                }
                Ok(_) => {}
                Err(e) => {
                    // hook 通道故障不阻断工具（fail-open on transport, fail-closed on deny）
                    tracing::warn!("[plugin] pre_execute hook 调用失败: {}", e);
                }
            }
        }
        Ok(())
    }

    /// post-tool hook 总线：订阅插件可按序替换结果文本（waterfall——后一个拿到前一个的输出）。
    pub async fn post_tool_execute(&self, tool_name: &str, result: &str) -> String {
        let subscribers: Vec<Arc<PluginHost>> = self.hook_subscribers(HOOK_TOOL_POST_EXECUTE);
        let mut current = result.to_string();
        if subscribers.is_empty() {
            return current;
        }
        for host in subscribers {
            let payload = serde_json::json!({ "tool": tool_name, "result": current });
            match host.call_hook(HOOK_TOOL_POST_EXECUTE, payload).await {
                Ok(h) => {
                    if let Some(r) = h.result {
                        current = r;
                    }
                }
                Err(e) => tracing::warn!("[plugin] post_execute hook 调用失败: {}", e),
            }
        }
        current
    }

    /// turn.stop hook 总线（codex Stop 命令钩子语义）: 订阅插件在模型停笔后、
    /// 回合收束前裁决。返回 (should_stop, block 时续跑提示)。
    /// decision = "stop" → 强制收束；decision = "block" + 非空 message → 阻断
    /// 收束并注入 message 为续跑提示（codex block 须配 reason，空 reason = 无效
    /// block 忽略）；其余直通。传输故障 fail-open（warn 直通，同 pre_execute）。
    pub async fn turn_stop(
        &self,
        payload: &crate::runtime::hooks::TurnStopHookPayload<'_>,
    ) -> (bool, Option<String>) {
        let subscribers: Vec<Arc<PluginHost>> = self.hook_subscribers(HOOK_TURN_STOP);
        let mut should_stop = false;
        let mut continuation: Option<String> = None;
        if subscribers.is_empty() {
            return (should_stop, continuation);
        }
        let params = serde_json::json!({
            "thread_id": payload.thread_id,
            "turn_id": payload.turn_id,
            "session_id": payload.session_id,
            "turn_kind": payload.turn_kind,
            "stop_hook_active": payload.stop_hook_active,
            "last_reply": payload.last_reply,
        });
        for host in subscribers {
            match host.call_hook(HOOK_TURN_STOP, params.clone()).await {
                Ok(h) => {
                    if h.decision == "stop" {
                        should_stop = true;
                    } else if h.decision == "block" {
                        // codex stop.rs: block 无 reason → invalid_block_reason，忽略阻断。
                        let prompt = h.message.trim();
                        if !prompt.is_empty() && continuation.is_none() {
                            continuation = Some(prompt.to_string());
                        } else if prompt.is_empty() {
                            tracing::warn!(
                                "[plugin] '{}' turn.stop block 未给续跑提示，忽略阻断",
                                host.plugin_id()
                            );
                        }
                    }
                }
                Err(e) => tracing::warn!("[plugin] turn.stop hook 调用失败: {}", e),
            }
            // 任一 stop 即收束（聚合层 stop 优先，后续插件裁决不再需要）。
            if should_stop {
                break;
            }
        }
        (should_stop, continuation)
    }

    /// turn.after_agent hook 总线（codex HookEvent::AfterAgent 语义）: 回合最终
    /// 收束前观察点。返回 Some(插件 id) = 请求中止回合（codex FailedAbort →
    /// run_turn return Ok(None)）；传输故障 fail-open。
    pub async fn turn_after_agent(
        &self,
        payload: &crate::runtime::hooks::AfterAgentHookPayload<'_>,
    ) -> Option<String> {
        let subscribers: Vec<Arc<PluginHost>> = self.hook_subscribers(HOOK_TURN_AFTER_AGENT);
        if subscribers.is_empty() {
            return None;
        }
        let params = serde_json::json!({
            "thread_id": payload.thread_id,
            "turn_id": payload.turn_id,
            "session_id": payload.session_id,
            "last_reply": payload.last_reply,
        });
        for host in subscribers {
            match host.call_hook(HOOK_TURN_AFTER_AGENT, params.clone()).await {
                Ok(h) if h.decision == "abort" => return Some(host.plugin_id().to_string()),
                Ok(_) => {}
                Err(e) => tracing::warn!("[plugin] turn.after_agent hook 调用失败: {}", e),
            }
        }
        None
    }

    /// 是否存在订阅指定 hook 的插件（2026-08-24）：dispatch 热路径预检——
    /// post_tool_execute 返回 String 必然分配（bash 输出可达 32KB），无订阅时
    /// 调用方据此完全跳过 hook 调用，零分配直通。
    pub fn has_hook_subscribers(&self, hook: &str) -> bool {
        match self.plugins.read() {
            Ok(guard) => guard
                .values()
                .any(|p| p.active_hooks.iter().any(|h| h == hook) && p.host.is_some()),
            Err(_) => false,
        }
    }

    /// 收集订阅指定 hook 的插件宿主
    fn hook_subscribers(&self, hook: &str) -> Vec<Arc<PluginHost>> {
        match self.plugins.read() {
            Ok(guard) => guard
                .values()
                .filter(|p| p.active_hooks.iter().any(|h| h == hook))
                .filter_map(|p| p.host.clone())
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    /// 已加载插件的 skill 目录（skill_tool 额外挂载点）
    pub fn skill_dirs(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        if let Ok(guard) = self.plugins.read() {
            for p in guard.values() {
                for s in &p.manifest.skills {
                    let d = p.dir.join(s);
                    if d.is_dir() {
                        out.push(d);
                    }
                }
            }
        }
        out
    }

    /// 查找工具归属（full_name → (plugin_id, local_name, host)）
    fn find_tool(&self, tool_name: &str) -> Option<(String, String, Arc<PluginHost>)> {
        let guard = self.plugins.read().ok()?;
        for (id, p) in guard.iter() {
            if let Some((local, _def)) = p.tools.get(tool_name) {
                let host = p.host.clone()?;
                return Some((id.clone(), local.clone(), host));
            }
        }
        None
    }

    /// 关停全部插件（应用有序退出用）
    pub async fn shutdown_all(&self) {
        let drained: Vec<Option<Arc<PluginHost>>> = match self.plugins.write() {
            Ok(mut guard) => guard.drain().map(|(_, p)| p.host).collect(),
            Err(_) => return,
        };
        for host in drained.into_iter().flatten() {
            host.shutdown().await;
        }
    }
}

impl Default for PluginManager {
    fn default() -> Self {
        Self::new()
    }
}

/// 插件工具聚合提供者（注册进 ToolRegistry 的单一 "plugin" 提供者；
/// list/resolve 实时读取 PluginManager 加载态 → 卸载即自动消失）
pub struct PluginProvider<R> {
    pub manager: Arc<PluginManager>,
    _marker: std::marker::PhantomData<fn() -> R>,
}

impl<R> PluginProvider<R> {
    pub fn new(manager: Arc<PluginManager>) -> Self {
        Self {
            manager,
            _marker: std::marker::PhantomData,
        }
    }
}

#[async_trait::async_trait]
impl<R: tauri::Runtime> ToolProvider<R> for PluginProvider<R> {
    fn provider_id(&self) -> &str {
        "plugin"
    }

    fn list_tools(&self) -> Vec<ToolDefinition> {
        match self.manager.plugins.read() {
            Ok(guard) => {
                let mut defs: Vec<ToolDefinition> = guard
                    .values()
                    .flat_map(|p| p.tools.values().map(|(_, def)| def.clone()))
                    .collect();
                defs.sort_by(|a, b| a.name.cmp(&b.name));
                defs
            }
            Err(_) => Vec::new(),
        }
    }

    async fn execute_tool(
        &self,
        name: &str,
        args: &str,
        _ctx: &ToolExecCtx<'_, R>,
    ) -> Result<String, String> {
        let (_plugin_id, local, host) = self
            .manager
            .find_tool(name)
            .ok_or_else(|| format!("未知插件工具: {}", name))?;
        // 坏 JSON 显式报错（此前静默替换为 {} 继续调用，错误被掩盖、排查困难）；
        // 空串/纯空白视为无参调用（部分模型对无参工具传空串）
        let arguments: serde_json::Value = if args.trim().is_empty() {
            serde_json::json!({})
        } else {
            serde_json::from_str(args)
                .map_err(|e| format!("插件工具 '{}' 参数 JSON 无效: {}", name, e))?
        };
        host.call_tool(&local, arguments).await
    }
}

/// 递归复制目录
fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dst).map_err(|e| format!("创建目录失败 {}: {}", dst.display(), e))?;
    for entry in std::fs::read_dir(src).map_err(|e| format!("读取目录失败: {}", e))? {
        let entry = entry.map_err(|e| format!("读取目录项失败: {}", e))?;
        let ty = entry
            .file_type()
            .map_err(|e| format!("读取类型失败: {}", e))?;
        let to = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_recursive(&entry.path(), &to)?;
        } else if ty.is_file() {
            std::fs::copy(entry.path(), &to)
                .map_err(|e| format!("复制文件失败 {}: {}", entry.path().display(), e))?;
        }
        // 符号链接等跳过（防逃逸）
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hook_validation() {
        assert!(validate_hooks(&["tool.pre_execute".into()]).is_ok());
        assert!(validate_hooks(&["turn.stop".into(), "turn.after_agent".into()]).is_ok());
        assert!(validate_hooks(&["everything".into()]).is_err());
    }

    /// turn 级总线无订阅插件 → 直通（零开销快路径；裁决映射逻辑见
    /// host 集成测试与 manager.turn_stop 的 codex 语义注释）。
    #[tokio::test]
    async fn turn_hooks_no_subscribers_pass_through() {
        let mgr = PluginManager::new();
        let stop_payload = crate::runtime::hooks::TurnStopHookPayload {
            thread_id: "th-1",
            turn_id: "t-1",
            session_id: "s1",
            turn_kind: serde_json::json!("normal"),
            stop_hook_active: false,
            last_reply: "回复",
        };
        let (should_stop, continuation) = mgr.turn_stop(&stop_payload).await;
        assert!(!should_stop && continuation.is_none());

        let after_payload = crate::runtime::hooks::AfterAgentHookPayload {
            thread_id: "th-1",
            turn_id: "t-1",
            session_id: "s1",
            last_reply: "回复",
        };
        assert!(mgr.turn_after_agent(&after_payload).await.is_none());
    }

    #[test]
    fn copy_dir_recursive_copies_tree() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        std::fs::write(src.path().join("manifest.json"), "{}").unwrap();
        std::fs::create_dir(src.path().join("skills")).unwrap();
        std::fs::write(src.path().join("skills/a.md"), "# A").unwrap();
        copy_dir_recursive(src.path(), &dst.path().join("plugin-x")).unwrap();
        assert!(dst.path().join("plugin-x/manifest.json").is_file());
        assert!(dst.path().join("plugin-x/skills/a.md").is_file());
    }

    #[test]
    fn plugin_provider_lists_nothing_when_empty() {
        let mgr = Arc::new(PluginManager::new());
        let provider = PluginProvider::<tauri::test::MockRuntime>::new(mgr.clone());
        assert!(provider.list_tools().is_empty());
        assert!(mgr.skill_dirs().is_empty());
    }

    /// 安全回归（路径穿越防护）：uninstall 对 ".."、绝对路径等恶意 id 必须
    /// 在删除任何东西之前拒绝，且不得波及 plugins_root 之外的目录。
    #[tokio::test]
    async fn uninstall_rejects_path_traversal_and_absolute_ids() {
        let app = tauri::test::mock_builder()
            .build(crate::test_support::isolated_mock_context())
            .expect("mock app build failed");
        let handle = app.handle().clone();
        let mgr = PluginManager::new();
        let app_data = tempfile::tempdir().unwrap();

        // 诱饵目录：plugins_root 之外，任何越界删除都会波及它
        let bait = app_data.path().join("bait_outside_plugins");
        std::fs::create_dir_all(&bait).unwrap();
        // app_data 内的敏感目录（plugins_root 之外）
        let secrets = app_data.path().join("secrets");
        std::fs::create_dir_all(&secrets).unwrap();

        for evil in [
            "..",
            "../evil",
            "a..b",
            ".hidden",
            "C:/Windows/System32",
            "/etc",
            "com.evil/x",
        ] {
            let err = mgr
                .uninstall(&handle, app_data.path(), evil)
                .await
                .unwrap_err();
            assert!(
                err.contains("不合法"),
                "id '{evil}' 必须被拒绝（got: {err}）"
            );
        }

        // 未发生任何删除：诱饵与 secrets 均健在
        assert!(bait.exists(), "越界删除不得发生（bait 被删）");
        assert!(secrets.exists(), "secrets 目录不得被删除");
    }

    #[tokio::test]
    async fn uninstall_without_config_returns_error_before_deleting_files() {
        let app = tauri::test::mock_builder()
            .build(crate::test_support::isolated_mock_context())
            .unwrap();
        let app_data = tempfile::tempdir().unwrap();
        let plugin = app_data.path().join("plugins/com.example.retained");
        std::fs::create_dir_all(&plugin).unwrap();
        let result = PluginManager::new()
            .uninstall(app.handle(), app_data.path(), "com.example.retained")
            .await;
        assert!(result.is_err());
        assert!(plugin.is_dir());
    }

    /// 正常 id 的 uninstall 不受门禁影响（配置可用且目录不存在 → 幂等 Ok）。
    #[tokio::test]
    async fn uninstall_valid_id_nonexistent_is_noop() {
        let _store_lock = crate::config::test_store_lock();
        let app = tauri::test::mock_builder()
            .plugin(tauri_plugin_store::Builder::new().build())
            .build(crate::test_support::isolated_mock_context())
            .expect("mock app build failed");
        let handle = app.handle().clone();
        handle.manage(crate::config::ConfigManager::from_app(&handle).unwrap());
        let mgr = PluginManager::new();
        let app_data = tempfile::tempdir().unwrap();
        // 合法 id + 未安装 → Ok（幂等），不因门禁误伤
        mgr.uninstall(&handle, app_data.path(), "com.example.never-installed")
            .await
            .expect("合法 id 的 uninstall 应幂等成功");
    }
}
