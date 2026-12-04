// L3 Agent 核心 — 插件权限模型（安装时审批 + 运行时 DangerLevel 双层）
// 职责: 已知权限清单与说明（审批 UI 数据源）+ manifest 权限校验 +
//       授权持久化（ConfigManager key: plugins.grants / plugins.enabled）。
// 设计参考: deepseek-harness pre-execute waterfall 的 allow/deny 语义（本版简化为
//           安装时一次性授权，运行时沿用工具级 DangerLevel 门）
// 规则: R3.3.2, R8.6.4

use std::collections::HashMap;

use tauri::Manager;

/// 已知权限（id, 中文说明）——审批面板按此渲染（PluginList RPC 原样下发前端，单一真相源）
pub const KNOWN_PERMISSIONS: &[(&str, &str)] = &[
    ("tool:register", "注册 LLM 工具（agent 可调用）"),
    ("skill:install", "安装技能文件（进入 skill 加载路径）"),
    ("event:listen", "订阅运行时 hook 事件"),
    ("fs:read", "读取工作区与应用数据目录文件"),
    ("fs:write", "写入工作区文件"),
    ("net:fetch", "发起网络请求"),
    ("shell:exec", "执行 shell 命令"),
    // A2A 预留（2026-08-18）：远程 Agent 端点注册与调用。
    // v1 宿主不消费该权限位——插件声明它须用户显式授权，未来 A2A 通道
    // （registry PRIORITY_REMOTE 提供者）上线时直接按此授权位放行，无需迁移。
    ("a2a:connect", "连接远程 Agent（A2A 协议端点注册与调用）"),
];

pub fn permission_label(id: &str) -> &'static str {
    KNOWN_PERMISSIONS
        .iter()
        .find(|(k, _)| *k == id)
        .map(|(_, v)| *v)
        .unwrap_or("未知权限")
}

/// 校验权限列表：未知权限 → Err（fail-closed，防 manifest 塞私货）
pub fn validate_permissions(perms: &[String]) -> Result<(), String> {
    for p in perms {
        if !KNOWN_PERMISSIONS.iter().any(|(k, _)| k == p) {
            return Err(format!(
                "未知权限 '{}'（可用权限：{}）",
                p,
                KNOWN_PERMISSIONS
                    .iter()
                    .map(|(k, _)| *k)
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }
    Ok(())
}

/// 从 ConfigManager 读取全部授权（id → 已批准权限列表）
pub fn read_grants<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> HashMap<String, Vec<String>> {
    app.try_state::<crate::config::ConfigManager<R>>()
        .and_then(|cm| cm.get::<HashMap<String, Vec<String>>>("plugins.grants"))
        .unwrap_or_default()
}

/// 写入单个插件的授权（全量替换该 id 的权限集）
pub fn write_grant<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    plugin_id: &str,
    perms: &[String],
) -> Result<(), String> {
    let cm = app
        .try_state::<crate::config::ConfigManager<R>>()
        .ok_or_else(|| "配置存储不可用".to_string())?;
    cm.update(
        "plugins.grants",
        |mut grants: HashMap<String, Vec<String>>| {
            if perms.is_empty() {
                grants.remove(plugin_id);
            } else {
                grants.insert(plugin_id.to_string(), perms.to_vec());
            }
            Ok(grants)
        },
    )
    .map_err(|e| e.to_payload().message)
}

/// 撤销单个插件的全部授权（卸载时调用）
pub fn revoke_grant<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    plugin_id: &str,
) -> Result<(), String> {
    write_grant(app, plugin_id, &[])
}

/// 读取全部启用状态（id → enabled）
pub fn read_enabled<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> HashMap<String, bool> {
    app.try_state::<crate::config::ConfigManager<R>>()
        .and_then(|cm| cm.get::<HashMap<String, bool>>("plugins.enabled"))
        .unwrap_or_default()
}

/// 写入单个插件的启用状态
pub fn write_enabled<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    plugin_id: &str,
    enabled: bool,
) -> Result<(), String> {
    let cm = app
        .try_state::<crate::config::ConfigManager<R>>()
        .ok_or_else(|| "配置存储不可用".to_string())?;
    cm.update("plugins.enabled", |mut map: HashMap<String, bool>| {
        map.insert(plugin_id.to_string(), enabled);
        Ok(map)
    })
    .map_err(|e| e.to_payload().message)
}

/// 插件是否满足加载条件：已启用 且 manifest 声明的权限全部已授权
pub fn load_allowed(
    manifest_perms: &[String],
    enabled_map: &HashMap<String, bool>,
    grants: &HashMap<String, Vec<String>>,
    plugin_id: &str,
) -> Result<bool, Vec<String>> {
    let enabled = enabled_map.get(plugin_id).copied().unwrap_or(false);
    if !enabled {
        return Ok(false);
    }
    let granted = grants.get(plugin_id).cloned().unwrap_or_default();
    let missing: Vec<String> = manifest_perms
        .iter()
        .filter(|p| !granted.contains(p))
        .cloned()
        .collect();
    if missing.is_empty() {
        Ok(true)
    } else {
        Err(missing)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_known_and_unknown() {
        assert!(validate_permissions(&["tool:register".into()]).is_ok());
        let err = validate_permissions(&["tool:register".into(), "nope".into()]).unwrap_err();
        assert!(err.contains("nope"));
    }

    #[test]
    fn label_lookup() {
        assert_eq!(
            permission_label("tool:register"),
            "注册 LLM 工具（agent 可调用）"
        );
        assert_eq!(permission_label("nope"), "未知权限");
    }

    #[test]
    fn load_allowed_gating() {
        let enabled = HashMap::from([("p1".to_string(), true)]);
        let grants = HashMap::from([("p1".to_string(), vec!["tool:register".to_string()])]);
        // 全部授权 → 允许
        assert!(load_allowed(&["tool:register".into()], &enabled, &grants, "p1") == Ok(true));
        // 缺权限 → Err 列出缺失项
        let r = load_allowed(
            &["tool:register".into(), "net:fetch".into()],
            &enabled,
            &grants,
            "p1",
        );
        assert_eq!(r.unwrap_err(), vec!["net:fetch".to_string()]);
        // 未启用 → false
        assert!(load_allowed(&[], &enabled, &grants, "p2") == Ok(false));
    }
}
