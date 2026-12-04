// L3 Agent 核心 — 插件后端 wire 协议（NDJSON JSON-RPC 2.0 over stdio）
// 职责: 宿主 ↔ 插件子进程的消息编解码 + 方法常量 + 握手/工具/hook 结果类型。
// 设计参考: MCP 的 initialize/tools/list/tools/call 形状（降低插件作者迁移成本），
//           hook 语义参考 deepseek-harness pre/post-execute 的 allow/deny。
// 规则: R8.6.4
//
// 线格式：每行一个 JSON 对象（NDJSON）。宿主 → 插件为请求；插件 → 宿主仅回响应
// （v1 不支持插件反向调用宿主 API；日志经 stderr 透传）。

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const JSONRPC_VERSION: &str = "2.0";

/// 宿主 → 插件方法名
pub const METHOD_INITIALIZE: &str = "initialize";
pub const METHOD_TOOLS_CALL: &str = "tools/call";
pub const METHOD_HOOKS_CALL: &str = "hooks/call";
pub const METHOD_SHUTDOWN: &str = "shutdown";

// ── 宿主 → 插件 ──

#[derive(Debug, Serialize)]
pub struct RpcRequest {
    pub jsonrpc: &'static str,
    pub id: u64,
    pub method: String,
    pub params: Value,
}

/// 通知（无 id，不期待响应；shutdown 用）
#[derive(Debug, Serialize)]
pub struct RpcNotification {
    pub jsonrpc: &'static str,
    pub method: String,
    pub params: Value,
}

// ── 插件 → 宿主 ──

#[derive(Debug, Deserialize)]
pub struct RpcResponse {
    pub id: Option<u64>,
    #[serde(default)]
    pub result: Option<Value>,
    #[serde(default)]
    pub error: Option<RpcErrorObj>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct RpcErrorObj {
    pub code: i64,
    pub message: String,
}

// ── initialize 握手 ──

/// 握手请求（宿主 → 插件，camelCase wire：protocolVersion / pluginDir / grantedPermissions）
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeParams {
    /// 协议版本（PLUGIN_API_VERSION）
    pub protocol_version: String,
    /// 插件安装目录（绝对路径；后端据此定位自身资源）
    pub plugin_dir: String,
    /// 已授权权限列表
    #[serde(default)]
    pub granted_permissions: Vec<String>,
}

/// 握手响应（插件 → 宿主，camelCase：serverInfo 对齐 MCP）
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeResult {
    #[serde(default)]
    pub server_info: Option<ServerInfo>,
    /// 插件声明的工具（注册进 ToolRegistry，自动加前缀）
    #[serde(default)]
    pub tools: Vec<PluginToolDef>,
    /// 插件实际订阅的 hook 事件（与 manifest.hooks 合并取交集）
    #[serde(default)]
    pub hooks: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ServerInfo {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub version: String,
}

/// 插件工具定义（wire 形状，camelCase：inputSchema / dangerLevel）；
/// 注册时映射为宿主 ToolDefinition + 前缀
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginToolDef {
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// JSON Schema（缺省为空 object）
    #[serde(default)]
    pub input_schema: Value,
    /// "safe" | "confirm" | "forbidden"（缺省 confirm——fail-closed）
    #[serde(default = "default_danger")]
    pub danger_level: String,
}

fn default_danger() -> String {
    "confirm".to_string()
}

impl PluginToolDef {
    pub fn danger(&self) -> crate::ai_chat::types::DangerLevel {
        match self.danger_level.as_str() {
            "safe" => crate::ai_chat::types::DangerLevel::Safe,
            "forbidden" => crate::ai_chat::types::DangerLevel::Forbidden,
            _ => crate::ai_chat::types::DangerLevel::Confirm,
        }
    }
}

// ── tools/call ──

#[derive(Debug, Deserialize, Serialize)]
pub struct ToolCallParams {
    /// 插件本地工具名（宿主已剥前缀）
    pub name: String,
    /// 工具参数（对象）
    #[serde(default)]
    pub arguments: Value,
}

#[derive(Debug, Default, Deserialize)]
pub struct ToolCallResult {
    /// MCP 形状：[{type:"text", text:"..."}]；非文本块被忽略
    #[serde(default)]
    pub content: Vec<ContentBlock>,
    #[serde(default)]
    pub is_error: bool,
}

#[derive(Debug, Default, Deserialize)]
pub struct ContentBlock {
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(default)]
    pub text: String,
}

impl ToolCallResult {
    /// 拼接全部文本块为单一结果字符串
    pub fn text(&self) -> String {
        self.content
            .iter()
            .filter(|c| c.kind.is_empty() || c.kind == "text")
            .map(|c| c.text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

// ── hooks/call ──

#[derive(Debug, Deserialize, Serialize)]
pub struct HookCallParams {
    /// hook 事件名（"tool.pre_execute" / "tool.post_execute"）
    pub event: String,
    /// 事件负载（各事件 schema 见 manager.rs hook 常量注释）
    pub payload: Value,
}

/// hook 裁决：decision = "continue" | "deny"（pre）；post 可替换结果
#[derive(Debug, Default, Deserialize, Serialize)]
pub struct HookResult {
    #[serde(default)]
    pub decision: String,
    #[serde(default)]
    pub message: String,
    /// post_execute 场景：替换后的工具结果文本
    #[serde(default)]
    pub result: Option<String>,
}

impl HookResult {
    pub fn is_deny(&self) -> bool {
        self.decision == "deny"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_tool_call_result() {
        let raw = r#"{"content":[{"type":"text","text":"hello"},{"type":"image","data":"..."}],"isError":false}"#;
        let r: ToolCallResult = serde_json::from_str(raw).unwrap();
        assert_eq!(r.text(), "hello");
        assert!(!r.is_error);
    }

    #[test]
    fn parse_empty_result() {
        let r: ToolCallResult = serde_json::from_str("{}").unwrap();
        assert_eq!(r.text(), "");
    }

    #[test]
    fn danger_default_confirm() {
        let t: PluginToolDef = serde_json::from_str(r#"{"name":"x"}"#).unwrap();
        assert!(matches!(
            t.danger(),
            crate::ai_chat::types::DangerLevel::Confirm
        ));
        let t: PluginToolDef =
            serde_json::from_str(r#"{"name":"x","dangerLevel":"safe"}"#).unwrap();
        assert!(matches!(
            t.danger(),
            crate::ai_chat::types::DangerLevel::Safe
        ));
    }

    #[test]
    fn hook_result_deny() {
        let h: HookResult =
            serde_json::from_str(r#"{"decision":"deny","message":"blocked"}"#).unwrap();
        assert!(h.is_deny());
        assert_eq!(h.message, "blocked");
    }
}
