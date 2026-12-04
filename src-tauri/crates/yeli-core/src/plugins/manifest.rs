// L3 Agent 核心 — 插件清单（manifest.json）模型与校验
// 职责: 定义插件声明格式（元数据/入口/权限/工具前缀/skill 目录/hook 订阅），
//       加载前 fail-closed 校验（id 格式 / 协议版本 / 权限集 / hook 集）。
// 设计参考: QwenPaw PluginManifest（Pydantic 校验）+ opencode config schema
// 规则: R2.2.3（错误消息不含内部路径细节之外的信息泄漏面）, R8.6.4

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use ts_rs::TS;

/// 插件协议主版本（宿主与后端进程握手校验）
pub const PLUGIN_API_VERSION: &str = "1";

/// 后端进程入口声明
#[derive(Clone, Debug, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct BackendEntry {
    /// 启动命令（如 "node" / "python" / "uvx"；同 MCP 服务器命令信任级：用户显式安装）
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// 插件私有环境变量（注入子进程；不落敏感值时应走 env_store）
    #[serde(default)]
    pub env: HashMap<String, String>,
    /// 工作目录（相对插件根目录的路径；缺省 = 插件根目录）
    #[serde(default)]
    pub cwd: Option<String>,
}

/// 插件入口（backend 必填其一才提供工具/hook；纯 skill 插件可两者皆空）
#[derive(Clone, Debug, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct PluginEntry {
    #[serde(default)]
    pub backend: Option<BackendEntry>,
    /// 预留：前端入口（本版不加载，仅校验存在性）
    #[serde(default)]
    pub frontend: Option<String>,
}

/// 插件清单 —— {appData}/plugins/<id>/manifest.json
#[derive(Clone, Debug, Default, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct PluginManifest {
    /// 全局唯一 id（建议反向域名：com.example.weather；同时是安装目录名）
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub author: String,
    /// 协议版本（必须为 "1"）
    pub api_version: String,
    #[serde(default)]
    pub entry: PluginEntry,
    /// 申请的权限（安装时逐项审批；见 permission.rs）
    #[serde(default)]
    pub permissions: Vec<String>,
    /// 工具名前缀（缺省从 id 末段派生：com.example.weather → weather__）
    #[serde(default)]
    pub tool_prefix: Option<String>,
    /// skill 目录（相对插件根；目录下 *.md 挂入 skill 工具加载路径）
    #[serde(default)]
    pub skills: Vec<String>,
    /// 订阅的 hook 事件（见 hooks 常量；无 backend 的插件声明 hook 无效）
    #[serde(default)]
    pub hooks: Vec<String>,
    #[serde(default)]
    pub homepage: Option<String>,
}

/// id 合法字符（防路径穿越：目录名即 id）
/// pub(crate)：manager::uninstall 等以 id 拼路径的入口必须复用同一校验
pub(crate) fn valid_plugin_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-')
        && !id.starts_with('.')
        && !id.contains("..")
}

/// 从 id 派生默认工具前缀（com.example.weather → weather__）
pub fn derive_tool_prefix(id: &str) -> String {
    let last = id.rsplit(['.', '-', '_']).next().unwrap_or("plugin");
    let last = if last.is_empty() { "plugin" } else { last };
    format!("{}__", last)
}

impl PluginManifest {
    /// 解析 + fail-closed 校验。任何不合法字段 → Err（带字段名）。
    pub fn parse_and_validate(json: &str) -> Result<Self, String> {
        let m: PluginManifest =
            serde_json::from_str(json).map_err(|e| format!("manifest.json 解析失败: {}", e))?;
        m.validate()?;
        Ok(m)
    }

    pub fn validate(&self) -> Result<(), String> {
        if !valid_plugin_id(&self.id) {
            return Err(format!(
                "插件 id 不合法（仅限字母/数字/./_/-，长度 1-64，不得以 . 开头或包含 ..）: {}",
                self.id
            ));
        }
        if self.name.trim().is_empty() {
            return Err("插件 name 不能为空".to_string());
        }
        if self.version.trim().is_empty() {
            return Err("插件 version 不能为空".to_string());
        }
        if self.api_version != PLUGIN_API_VERSION {
            return Err(format!(
                "插件协议版本不兼容（要求 {}，声明 {}）：请更新插件或宿主",
                PLUGIN_API_VERSION, self.api_version
            ));
        }
        super::permission::validate_permissions(&self.permissions)?;
        super::manager::validate_hooks(&self.hooks)?;
        if let Some(ref be) = self.entry.backend {
            if be.command.trim().is_empty() {
                return Err("entry.backend.command 不能为空".to_string());
            }
        }
        if let Some(ref prefix) = self.tool_prefix {
            if prefix.is_empty()
                || !prefix
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                return Err(format!("toolPrefix 不合法（仅限字母/数字/_）: {}", prefix));
            }
        }
        Ok(())
    }

    /// 有效工具前缀（显式声明优先，否则从 id 派生）
    pub fn effective_tool_prefix(&self) -> String {
        self.tool_prefix
            .clone()
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| derive_tool_prefix(&self.id))
    }

    /// 从磁盘读取 manifest（plugin_dir/manifest.json）
    pub fn read_from_dir(plugin_dir: &Path) -> Result<Self, String> {
        let path = plugin_dir.join("manifest.json");
        let content = std::fs::read_to_string(&path)
            .map_err(|e| format!("读取 manifest.json 失败: {}", e))?;
        Self::parse_and_validate(&content)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn minimal_json(id: &str) -> String {
        format!(
            r#"{{
                "id": "{}",
                "name": "测试插件",
                "version": "0.1.0",
                "apiVersion": "1",
                "entry": {{ "backend": {{ "command": "node", "args": ["main.js"] }} }}
            }}"#,
            id
        )
    }

    #[test]
    fn parse_minimal() {
        let m = PluginManifest::parse_and_validate(&minimal_json("com.example.demo")).unwrap();
        assert_eq!(m.effective_tool_prefix(), "demo__");
        assert_eq!(m.entry.backend.as_ref().unwrap().command, "node");
    }

    #[test]
    fn reject_path_traversal_id() {
        assert!(PluginManifest::parse_and_validate(&minimal_json("../evil")).is_err());
        assert!(PluginManifest::parse_and_validate(&minimal_json(".hidden")).is_err());
        assert!(PluginManifest::parse_and_validate(&minimal_json("a..b")).is_err());
    }

    #[test]
    fn reject_bad_api_version() {
        let json = minimal_json("com.example.demo").replace("\"1\"", "\"99\"");
        let err = PluginManifest::parse_and_validate(&json).unwrap_err();
        assert!(err.contains("协议版本"), "got: {err}");
    }

    #[test]
    fn reject_unknown_permission() {
        let json = minimal_json("com.example.demo").replace(
            "\"entry\"",
            "\"permissions\": [\"root:everything\"], \"entry\"",
        );
        let err = PluginManifest::parse_and_validate(&json).unwrap_err();
        assert!(err.contains("权限"), "got: {err}");
    }

    #[test]
    fn reject_unknown_hook() {
        let json = minimal_json("com.example.demo")
            .replace("\"entry\"", "\"hooks\": [\"kernel:hook\"], \"entry\"");
        let err = PluginManifest::parse_and_validate(&json).unwrap_err();
        assert!(err.contains("hook"), "got: {err}");
    }

    #[test]
    fn skills_only_plugin_ok() {
        let json = r#"{"id":"com.example.skillonly","name":"纯技能","version":"1.0.0","apiVersion":"1","skills":["skills"]}"#.to_string();
        let m = PluginManifest::parse_and_validate(&json).unwrap();
        assert!(m.entry.backend.is_none());
        assert_eq!(m.skills, vec!["skills".to_string()]);
    }

    #[test]
    fn explicit_tool_prefix_wins() {
        let json = minimal_json("com.example.demo")
            .replace("\"entry\"", "\"toolPrefix\":\"wx_\",\"entry\"");
        let m = PluginManifest::parse_and_validate(&json).unwrap();
        assert_eq!(m.effective_tool_prefix(), "wx_");
    }
}
