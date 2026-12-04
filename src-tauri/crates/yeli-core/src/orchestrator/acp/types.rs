// src-tauri/src/orchestrator/acp/types.rs
// 所属层级：L3 Agent 核心层
// 职责：ACP v1 协议全部数据类型 + JSON-RPC 2.0 信封 + 读写构造 helpers
// 对应规则：规则.md R3.1.1 / R8.6.4；限制.md #73（文件头注释）、#12（禁 unwrap/expect/panic）
//
// 协议权威依据：D:\Cache\agent-client-protocol-main\schema\v1\schema.json（字段形状一律以此为准）
// 与设计文档的差异（以 schema 为准）：
//   1. SessionUpdate 变体共 11 个（非 9 个），tag 名为 `sessionUpdate`：
//      user_message_chunk / agent_message_chunk / agent_thought_chunk / tool_call /
//      tool_call_update / plan / available_commands_update / current_mode_update /
//      config_option_update / session_info_update / usage_update，外加 Unknown 兜底变体。
//   2. `current_mode_update` 的 tag 是 current_mode_update（设计文档写 session_mode_update，错误）。
//   3. ToolCallContent 的 "content" 变体是 { "type":"content", "content": <ContentBlock> }
//      （嵌套 content 字段），不是设计文档里的裸 newtype。
//
// 说明：本文件字段名一律使用 ACP 协议 wire 格式（camelCase），如 sessionId / toolCallId /
// protocolVersion 等，这是 JSON 键名，不能改成 snake_case（否则与 schema.json 字段形状不符）。
// 故模块级关闭 non_snake_case 警告。

#![allow(non_snake_case)]

use serde::de::Error as DeError;
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

// ─── 错误码（JSON-RPC + ACP 保留区）──────────────────────────────
pub const ERR_CANCELLED: i32 = -32800;
pub const ERR_METHOD_NOT_FOUND: i32 = -32601;
pub const ERR_INVALID_PARAMS: i32 = -32602;
pub const ERR_INTERNAL: i32 = -32603;

// ─── JSON-RPC 2.0 信封 ───────────────────────────────────────────

/// JSON-RPC RequestId：Number / String / Null（协议允许，惯例用 Number）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RequestId {
    Number(i64),
    String(String),
    Null,
}

/// 读侧信封：先解析为 RawMessage，再按「id + method / method / id + result|error」路由。
#[derive(Debug, Clone, Deserialize)]
pub struct RawMessage {
    pub jsonrpc: String,
    pub id: Option<RequestId>,
    pub method: Option<String>,
    pub params: Option<Value>,
    pub result: Option<Value>,
    pub error: Option<JsonRpcError>,
}

/// JSON-RPC 错误对象。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonRpcError {
    pub code: i32,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

// ─── 写侧构造 helpers ────────────────────────────────────────────

/// 构造一条 Client→Agent 请求。
pub fn build_request(id: i64, method: &str, params: Value) -> Value {
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    })
}

/// 构造一条 Client→Agent 通知（无 id）。
pub fn build_notification(method: &str, params: Value) -> Value {
    serde_json::json!({
        "jsonrpc": "2.0",
        "method": method,
        "params": params,
    })
}

/// 构造一条成功响应。
pub fn build_response(id: &RequestId, result: Value) -> Value {
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

/// 构造一条错误响应。
pub fn build_error_response(id: &RequestId, code: i32, message: &str) -> Value {
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message },
    })
}

// ─── Client→Agent 请求参数 ───────────────────────────────────────

/// initialize 请求参数。
#[derive(Debug, Clone, Serialize)]
pub struct InitializeParams {
    pub protocolVersion: i32,
    pub clientCapabilities: ClientCapabilities,
    pub clientInfo: Implementation,
}

/// Client capabilities（声明 fs 能力，terminal 不声明）。
#[derive(Debug, Clone, Serialize)]
pub struct ClientCapabilities {
    pub fs: FileSystemCapabilities,
    #[serde(skip_serializing_if = "is_false")]
    pub terminal: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Debug, Clone, Serialize)]
pub struct FileSystemCapabilities {
    pub readTextFile: bool,
    pub writeTextFile: bool,
}

/// Client / Agent 实现元信息。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Implementation {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub version: String,
}

/// session/new 请求参数。
#[derive(Debug, Clone, Serialize)]
pub struct NewSessionParams {
    pub cwd: String,
    /// **刻意空集，不下降到子 agent**（零下放裁定，账本 §7.292）；恒为 `[]`，
    /// 协议必填不能省略/null（opencode -32602）；元素类型仅为协议形状保留。
    #[serde(default)]
    pub mcpServers: Vec<McpServerConfig>,
}

/// MCP stdio server 配置（对应 schema 的 McpServerStdio）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub name: String,
    pub command: String,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub args: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub env: Vec<EnvVariable>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnvVariable {
    pub name: String,
    pub value: String,
}

/// session/prompt 请求参数。
#[derive(Debug, Clone, Serialize)]
pub struct PromptParams {
    pub sessionId: String,
    pub prompt: Vec<ContentBlock>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub systemPrompt: Option<String>,
    // tools — v1 不传（agent 自带完整工具集）
}

/// session/cancel 通知参数。
#[derive(Debug, Clone, Serialize)]
pub struct CancelParams {
    pub sessionId: String,
}

// ─── Agent 响应类型 ──────────────────────────────────────────────

/// initialize 响应（仅取 protocolVersion 做版本校验）。
#[derive(Debug, Clone, Deserialize)]
pub struct InitializeResponse {
    pub protocolVersion: i32,
    #[serde(default)]
    pub agentCapabilities: Option<AgentCapabilities>,
    #[serde(default)]
    pub authMethods: Vec<Value>,
    pub agentInfo: Option<Implementation>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AgentCapabilities {
    #[serde(default)]
    pub loadSession: bool,
    #[serde(default)]
    pub promptCapabilities: Option<PromptCapabilities>,
    #[serde(default)]
    pub mcpCapabilities: Option<McpCapabilities>,
    #[serde(default)]
    pub sessionCapabilities: Option<Value>,
    #[serde(default)]
    pub auth: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PromptCapabilities {
    #[serde(default)]
    pub image: bool,
    #[serde(default)]
    pub audio: bool,
    #[serde(default)]
    pub embeddedContext: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct McpCapabilities {
    #[serde(default)]
    pub http: bool,
    #[serde(default)]
    pub sse: bool,
}

/// session/new 响应。
#[derive(Debug, Clone, Deserialize)]
pub struct NewSessionResponse {
    pub sessionId: String,
}

/// session/prompt 响应。
#[derive(Debug, Clone, Deserialize)]
pub struct PromptResponse {
    pub stopReason: StopReason,
}

/// Stop reason（未知 reason 兜底为 Unknown，协议演进不崩溃）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    EndTurn,
    MaxTokens,
    MaxTurnRequests,
    Refusal,
    Cancelled,
    #[serde(other)]
    Unknown,
}

// ─── Agent→Client 请求（agent 问我们的）──────────────────────────

/// session/request_permission 请求。
#[derive(Debug, Clone, Deserialize)]
pub struct RequestPermissionRequest {
    pub sessionId: String,
    pub toolCall: ToolCallUpdate,
    #[serde(default)]
    pub options: Vec<PermissionOption>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PermissionOption {
    pub optionId: String,
    pub name: String,
    pub kind: PermissionOptionKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionOptionKind {
    AllowOnce,
    AllowAlways,
    RejectOnce,
    RejectAlways,
    #[serde(other)]
    Unknown,
}

/// 我们的应答（协议要求嵌套 outcome）。
#[derive(Debug, Clone, Serialize)]
pub struct RequestPermissionResponse {
    pub outcome: RequestPermissionOutcome,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "outcome")]
pub enum RequestPermissionOutcome {
    #[serde(rename = "selected")]
    Selected { optionId: String },
    #[serde(rename = "cancelled")]
    Cancelled,
}

/// fs/read_text_file 请求。
#[derive(Debug, Clone, Deserialize)]
pub struct ReadTextFileRequest {
    pub sessionId: String,
    pub path: String,
    pub line: Option<u32>,
    pub limit: Option<u32>,
}

/// fs/read_text_file 响应（不是裸字符串）。
#[derive(Debug, Clone, Serialize)]
pub struct ReadTextFileResponse {
    pub content: String,
}

/// fs/write_text_file 请求。
#[derive(Debug, Clone, Deserialize)]
pub struct WriteTextFileRequest {
    pub sessionId: String,
    pub path: String,
    pub content: String,
}
// fs/write_text_file 成功响应：null（见 client.rs 的 build_response(id, Value::Null)）

// ─── Agent→Client 通知 ───────────────────────────────────────────

/// session/update 通知参数（字段名是 `update`）。
#[derive(Debug, Clone, Deserialize)]
pub struct SessionNotification {
    pub sessionId: String,
    pub update: SessionUpdate,
}

/// SessionUpdate 枚举：11 个协议变体 + Unknown 兜底。
#[derive(Debug, Clone)]
pub enum SessionUpdate {
    UserMessageChunk(ContentChunk),
    AgentMessageChunk(ContentChunk),
    AgentThoughtChunk(ContentChunk),
    ToolCall(ToolCall),
    ToolCallUpdate(ToolCallUpdate),
    Plan(Plan),
    AvailableCommandsUpdate(AvailableCommandsUpdate),
    CurrentModeUpdate(CurrentModeUpdate),
    ConfigOptionUpdate(ConfigOptionUpdate),
    SessionInfoUpdate(SessionInfoUpdate),
    UsageUpdate(UsageUpdate),
    /// 未识别 tag：保留原始 JSON，协议演进不崩溃。
    Unknown(String, Value),
}

impl SessionUpdate {
    /// 变体名（供前端 EVENT_TASK_PROGRESS 的 update_kind 使用）。
    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::UserMessageChunk(_) => "user_message_chunk",
            Self::AgentMessageChunk(_) => "agent_message_chunk",
            Self::AgentThoughtChunk(_) => "agent_thought_chunk",
            Self::ToolCall(_) => "tool_call",
            Self::ToolCallUpdate(_) => "tool_call_update",
            Self::Plan(_) => "plan",
            Self::AvailableCommandsUpdate(_) => "available_commands_update",
            Self::CurrentModeUpdate(_) => "current_mode_update",
            Self::ConfigOptionUpdate(_) => "config_option_update",
            Self::SessionInfoUpdate(_) => "session_info_update",
            Self::UsageUpdate(_) => "usage_update",
            Self::Unknown(_, _) => "unknown",
        }
    }
}

impl<'de> Deserialize<'de> for SessionUpdate {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = Value::deserialize(deserializer)?;
        let tag = value
            .get("sessionUpdate")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();

        // 移除 tag 字段后，剩余字段即为变体 payload
        let mut payload = value.clone();
        if let Some(obj) = payload.as_object_mut() {
            obj.remove("sessionUpdate");
        }

        match tag.as_str() {
            "user_message_chunk" => serde_json::from_value(payload)
                .map(SessionUpdate::UserMessageChunk)
                .map_err(D::Error::custom),
            "agent_message_chunk" => serde_json::from_value(payload)
                .map(SessionUpdate::AgentMessageChunk)
                .map_err(D::Error::custom),
            "agent_thought_chunk" => serde_json::from_value(payload)
                .map(SessionUpdate::AgentThoughtChunk)
                .map_err(D::Error::custom),
            "tool_call" => serde_json::from_value(payload)
                .map(SessionUpdate::ToolCall)
                .map_err(D::Error::custom),
            "tool_call_update" => serde_json::from_value(payload)
                .map(SessionUpdate::ToolCallUpdate)
                .map_err(D::Error::custom),
            "plan" => serde_json::from_value(payload)
                .map(SessionUpdate::Plan)
                .map_err(D::Error::custom),
            "available_commands_update" => serde_json::from_value(payload)
                .map(SessionUpdate::AvailableCommandsUpdate)
                .map_err(D::Error::custom),
            "current_mode_update" => serde_json::from_value(payload)
                .map(SessionUpdate::CurrentModeUpdate)
                .map_err(D::Error::custom),
            "config_option_update" => serde_json::from_value(payload)
                .map(SessionUpdate::ConfigOptionUpdate)
                .map_err(D::Error::custom),
            "session_info_update" => serde_json::from_value(payload)
                .map(SessionUpdate::SessionInfoUpdate)
                .map_err(D::Error::custom),
            "usage_update" => serde_json::from_value(payload)
                .map(SessionUpdate::UsageUpdate)
                .map_err(D::Error::custom),
            other => Ok(SessionUpdate::Unknown(other.to_string(), value)),
        }
    }
}

// ─── ContentBlock / ContentChunk ─────────────────────────────────

/// 内容块（写侧只发 Text；读侧对未知 type 兜底为 Unknown）。
#[derive(Debug, Clone)]
pub enum ContentBlock {
    Text(TextContent),
    Image {
        data: String,
        mimeType: String,
    },
    ResourceLink {
        uri: String,
        name: String,
    },
    Resource {
        resource: Value,
    },
    Audio {
        data: String,
        mimeType: String,
    },
    /// 未识别 type：保留原始对象。
    Unknown(Value),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextContent {
    pub text: String,
}

impl Serialize for ContentBlock {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self {
            ContentBlock::Text(t) => {
                let mut map = serializer.serialize_map(Some(2))?;
                map.serialize_entry("type", "text")?;
                map.serialize_entry("text", &t.text)?;
                map.end()
            }
            ContentBlock::Image { data, mimeType } => {
                let mut map = serializer.serialize_map(Some(3))?;
                map.serialize_entry("type", "image")?;
                map.serialize_entry("data", data)?;
                map.serialize_entry("mimeType", mimeType)?;
                map.end()
            }
            ContentBlock::ResourceLink { uri, name } => {
                let mut map = serializer.serialize_map(Some(3))?;
                map.serialize_entry("type", "resource_link")?;
                map.serialize_entry("uri", uri)?;
                map.serialize_entry("name", name)?;
                map.end()
            }
            ContentBlock::Resource { resource } => {
                let mut map = serializer.serialize_map(Some(2))?;
                map.serialize_entry("type", "resource")?;
                map.serialize_entry("resource", resource)?;
                map.end()
            }
            ContentBlock::Audio { data, mimeType } => {
                let mut map = serializer.serialize_map(Some(3))?;
                map.serialize_entry("type", "audio")?;
                map.serialize_entry("data", data)?;
                map.serialize_entry("mimeType", mimeType)?;
                map.end()
            }
            ContentBlock::Unknown(v) => v.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for ContentBlock {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = Value::deserialize(deserializer)?;
        let type_name = value.get("type").and_then(Value::as_str).unwrap_or("");
        match type_name {
            "text" => {
                let text = value
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                Ok(ContentBlock::Text(TextContent { text }))
            }
            "image" => {
                let data = value
                    .get("data")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let mime_type = value
                    .get("mimeType")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                Ok(ContentBlock::Image {
                    data,
                    mimeType: mime_type,
                })
            }
            "resource_link" => {
                let uri = value
                    .get("uri")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let name = value
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                Ok(ContentBlock::ResourceLink { uri, name })
            }
            "resource" => {
                let resource = value.get("resource").cloned().unwrap_or(Value::Null);
                Ok(ContentBlock::Resource { resource })
            }
            "audio" => {
                let data = value
                    .get("data")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let mime_type = value
                    .get("mimeType")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                Ok(ContentBlock::Audio {
                    data,
                    mimeType: mime_type,
                })
            }
            _ => Ok(ContentBlock::Unknown(value)),
        }
    }
}

/// 流式 chunk。
#[derive(Debug, Clone, Deserialize)]
pub struct ContentChunk {
    pub content: ContentBlock,
    pub messageId: Option<String>,
}

// ─── ToolCall / ToolCallUpdate ───────────────────────────────────

/// 工具调用首次通知（title 必填）。
#[derive(Debug, Clone, Deserialize)]
pub struct ToolCall {
    pub toolCallId: String,
    pub title: String,
    pub kind: Option<ToolKind>,
    pub status: Option<ToolCallStatus>,
    #[serde(default)]
    pub content: Vec<ToolCallContent>,
    #[serde(default)]
    pub locations: Vec<ToolCallLocation>,
    pub rawInput: Option<Value>,
    pub rawOutput: Option<Value>,
}

/// 工具调用更新通知（仅 toolCallId 必填）。
#[derive(Debug, Clone, Deserialize)]
pub struct ToolCallUpdate {
    pub toolCallId: String,
    pub kind: Option<ToolKind>,
    pub status: Option<ToolCallStatus>,
    pub title: Option<String>,
    pub content: Option<Vec<ToolCallContent>>,
    pub locations: Option<Vec<ToolCallLocation>>,
    pub rawInput: Option<Value>,
    pub rawOutput: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolKind {
    Read,
    Edit,
    Delete,
    Move,
    Search,
    Execute,
    Think,
    Fetch,
    SwitchMode,
    Other,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolCallStatus {
    Pending,
    InProgress,
    Completed,
    Failed,
    #[serde(other)]
    Unknown,
}

/// 工具调用产生的内容（type 判别：content / diff / terminal）。
#[derive(Debug, Clone)]
pub enum ToolCallContent {
    Content {
        content: ContentBlock,
    },
    Diff(DiffContent),
    Terminal {
        terminalId: String,
    },
    /// 未识别 type：保留原始对象。
    Unknown(Value),
}

impl<'de> Deserialize<'de> for ToolCallContent {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = Value::deserialize(deserializer)?;
        let type_name = value.get("type").and_then(Value::as_str).unwrap_or("");
        match type_name {
            "content" => {
                let content = value
                    .get("content")
                    .cloned()
                    .ok_or_else(|| D::Error::custom("content 变体缺少 content 字段"))?;
                let block = ContentBlock::deserialize(content).map_err(D::Error::custom)?;
                Ok(ToolCallContent::Content { content: block })
            }
            "diff" => {
                let path = value
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let new_text = value
                    .get("newText")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let old_text = value
                    .get("oldText")
                    .and_then(Value::as_str)
                    .map(|s| s.to_string());
                Ok(ToolCallContent::Diff(DiffContent {
                    path,
                    oldText: old_text,
                    newText: new_text,
                }))
            }
            "terminal" => {
                let terminal_id = value
                    .get("terminalId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                Ok(ToolCallContent::Terminal {
                    terminalId: terminal_id,
                })
            }
            _ => Ok(ToolCallContent::Unknown(value)),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct DiffContent {
    pub path: String,
    pub oldText: Option<String>,
    pub newText: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ToolCallLocation {
    pub path: String,
    pub line: Option<u32>,
}

// ─── Plan ────────────────────────────────────────────────────────

/// Agent 计划（全量替换）。
#[derive(Debug, Clone, Deserialize)]
pub struct Plan {
    #[serde(default)]
    pub entries: Vec<PlanEntry>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PlanEntry {
    pub content: String,
    pub priority: PlanPriority,
    pub status: PlanStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanPriority {
    High,
    Medium,
    Low,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanStatus {
    Pending,
    InProgress,
    Completed,
}

// ─── AvailableCommands / Mode / Config / SessionInfo / Usage ─────

#[derive(Debug, Clone, Deserialize)]
pub struct AvailableCommand {
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AvailableCommandsUpdate {
    #[serde(default)]
    pub availableCommands: Vec<AvailableCommand>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CurrentModeUpdate {
    pub currentModeId: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ConfigOptionUpdate {
    #[serde(default)]
    pub configOptions: Vec<SessionConfigOption>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SessionConfigOption {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub category: Option<String>,
    // type / currentValue / options 等字段由 serde 忽略（未知字段宽容）
}

#[derive(Debug, Clone, Deserialize)]
pub struct SessionInfoUpdate {
    pub title: Option<String>,
    pub updatedAt: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UsageUpdate {
    pub used: u64,
    pub size: u64,
    pub cost: Option<UsageCost>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UsageCost {
    pub amount: f64,
    pub currency: String,
}

// ─── 单元测试（SessionUpdate 全部 11 变体 + 兜底 + 默认值）────────

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(json: &str) -> SessionUpdate {
        serde_json::from_str(json).expect("SessionUpdate 反序列化失败")
    }

    #[test]
    fn test_user_message_chunk() {
        let su = parse(
            r#"{"sessionUpdate":"user_message_chunk","content":{"type":"text","text":"你好"}}"#,
        );
        match su {
            SessionUpdate::UserMessageChunk(c) => match c.content {
                ContentBlock::Text(t) => assert_eq!(t.text, "你好"),
                other => panic!("期望 Text 内容块，得到 {other:?}"),
            },
            other => panic!("期望 UserMessageChunk，得到 {other:?}"),
        }
    }

    #[test]
    fn test_agent_message_chunk() {
        let su = parse(
            r#"{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"我来分析"}}"#,
        );
        match su {
            SessionUpdate::AgentMessageChunk(c) => match c.content {
                ContentBlock::Text(t) => assert_eq!(t.text, "我来分析"),
                _ => panic!("期望 Text"),
            },
            _ => panic!("期望 AgentMessageChunk"),
        }
    }

    #[test]
    fn test_agent_thought_chunk() {
        let su = parse(
            r#"{"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":"思考中"}}"#,
        );
        match su {
            SessionUpdate::AgentThoughtChunk(c) => match c.content {
                ContentBlock::Text(t) => assert_eq!(t.text, "思考中"),
                _ => panic!("期望 Text"),
            },
            _ => panic!("期望 AgentThoughtChunk"),
        }
    }

    #[test]
    fn test_tool_call() {
        let json = r#"{
            "sessionUpdate":"tool_call",
            "toolCallId":"tc1",
            "title":"读文件",
            "kind":"read",
            "status":"pending",
            "content":[],
            "locations":[]
        }"#;
        let su = parse(json);
        match su {
            SessionUpdate::ToolCall(tc) => {
                assert_eq!(tc.toolCallId, "tc1");
                assert_eq!(tc.title, "读文件");
                assert_eq!(tc.kind, Some(ToolKind::Read));
                assert_eq!(tc.status, Some(ToolCallStatus::Pending));
                assert!(tc.content.is_empty());
                assert!(tc.locations.is_empty());
            }
            _ => panic!("期望 ToolCall"),
        }
    }

    #[test]
    fn test_tool_call_update_minimal() {
        // 只填必填字段也应成功
        let su = parse(r#"{"sessionUpdate":"tool_call_update","toolCallId":"tc1"}"#);
        match su {
            SessionUpdate::ToolCallUpdate(u) => {
                assert_eq!(u.toolCallId, "tc1");
                assert!(u.title.is_none());
                assert!(u.status.is_none());
                assert!(u.content.is_none());
            }
            _ => panic!("期望 ToolCallUpdate"),
        }
    }

    #[test]
    fn test_tool_call_update_with_content_diff() {
        let json = r#"{
            "sessionUpdate":"tool_call_update",
            "toolCallId":"tc1",
            "status":"completed",
            "content":[
                {"type":"diff","path":"src/Login.vue","newText":"fix","oldText":"bug"}
            ],
            "locations":[{"path":"src/Login.vue","line":3}]
        }"#;
        let su = parse(json);
        match su {
            SessionUpdate::ToolCallUpdate(u) => {
                let items = u.content.expect("content 应有值");
                assert_eq!(items.len(), 1);
                match &items[0] {
                    ToolCallContent::Diff(d) => {
                        assert_eq!(d.path, "src/Login.vue");
                        assert_eq!(d.oldText.as_deref(), Some("bug"));
                        assert_eq!(d.newText, "fix");
                    }
                    other => panic!("期望 Diff，得到 {other:?}"),
                }
                assert_eq!(
                    u.locations.as_ref().expect("locations 应有值")[0].line,
                    Some(3)
                );
            }
            _ => panic!("期望 ToolCallUpdate"),
        }
    }

    #[test]
    fn test_plan() {
        let json = r#"{"sessionUpdate":"plan","entries":[
            {"content":"任务一","priority":"high","status":"pending"},
            {"content":"任务二","priority":"low","status":"completed"}
        ]}"#;
        let su = parse(json);
        match su {
            SessionUpdate::Plan(p) => {
                assert_eq!(p.entries.len(), 2);
                assert_eq!(p.entries[0].priority, PlanPriority::High);
                assert_eq!(p.entries[1].status, PlanStatus::Completed);
            }
            _ => panic!("期望 Plan"),
        }
    }

    #[test]
    fn test_available_commands_update() {
        let json = r#"{"sessionUpdate":"available_commands_update","availableCommands":[
            {"name":"create_plan","description":"创建计划"},
            {"name":"research_codebase","description":"研究代码库"}
        ]}"#;
        let su = parse(json);
        match su {
            SessionUpdate::AvailableCommandsUpdate(c) => {
                assert_eq!(c.availableCommands.len(), 2);
                assert_eq!(c.availableCommands[0].name, "create_plan");
            }
            _ => panic!("期望 AvailableCommandsUpdate"),
        }
    }

    #[test]
    fn test_current_mode_update() {
        // 注意 tag 是 current_mode_update（不是 session_mode_update）
        let su = parse(r#"{"sessionUpdate":"current_mode_update","currentModeId":"code"}"#);
        match su {
            SessionUpdate::CurrentModeUpdate(m) => assert_eq!(m.currentModeId, "code"),
            _ => panic!("期望 CurrentModeUpdate"),
        }
    }

    #[test]
    fn test_config_option_update() {
        let json = r#"{"sessionUpdate":"config_option_update","configOptions":[
            {"id":"model","name":"模型","type":"select","currentValue":"deepseek",
             "options":[{"value":"deepseek","name":"DeepSeek"}]}
        ]}"#;
        let su = parse(json);
        match su {
            SessionUpdate::ConfigOptionUpdate(o) => {
                assert_eq!(o.configOptions.len(), 1);
                assert_eq!(o.configOptions[0].id, "model");
                assert_eq!(o.configOptions[0].name, "模型");
            }
            _ => panic!("期望 ConfigOptionUpdate"),
        }
    }

    #[test]
    fn test_session_info_update() {
        let su = parse(
            r#"{"sessionUpdate":"session_info_update","title":"修复登录页","updatedAt":"2026-07-31T10:00:00Z"}"#,
        );
        match su {
            SessionUpdate::SessionInfoUpdate(i) => {
                assert_eq!(i.title.as_deref(), Some("修复登录页"));
                assert_eq!(i.updatedAt.as_deref(), Some("2026-07-31T10:00:00Z"));
            }
            _ => panic!("期望 SessionInfoUpdate"),
        }
    }

    #[test]
    fn test_usage_update() {
        let json = r#"{"sessionUpdate":"usage_update","used":1234,"size":8192,"cost":{"amount":0.05,"currency":"USD"}}"#;
        let su = parse(json);
        match su {
            SessionUpdate::UsageUpdate(u) => {
                assert_eq!(u.used, 1234);
                assert_eq!(u.size, 8192);
                let cost = u.cost.expect("cost 应有值");
                assert_eq!(cost.currency, "USD");
                assert!((cost.amount - 0.05).abs() < 1e-9);
            }
            _ => panic!("期望 UsageUpdate"),
        }
    }

    #[test]
    fn test_unknown_fallback_keeps_raw() {
        let su = parse(r#"{"sessionUpdate":"future_thing","foo":123,"bar":{"baz":true}}"#);
        match su {
            SessionUpdate::Unknown(tag, value) => {
                assert_eq!(tag, "future_thing");
                assert_eq!(value["foo"], 123);
                assert_eq!(value["bar"]["baz"], true);
                assert_eq!(value["sessionUpdate"], "future_thing");
            }
            _ => panic!("期望 Unknown"),
        }
    }

    #[test]
    fn test_missing_optional_fields_defaults() {
        // tool_call 只给必填字段：kind/status → None，content/locations → 空
        let su = parse(r#"{"sessionUpdate":"tool_call","toolCallId":"tc2","title":"执行"}"#);
        match su {
            SessionUpdate::ToolCall(tc) => {
                assert_eq!(tc.kind, None);
                assert_eq!(tc.status, None);
                assert!(tc.content.is_empty());
                assert!(tc.locations.is_empty());
            }
            _ => panic!("期望 ToolCall"),
        }

        // plan 缺 entries → 空
        let su2 = parse(r#"{"sessionUpdate":"plan"}"#);
        match su2 {
            SessionUpdate::Plan(p) => assert!(p.entries.is_empty()),
            _ => panic!("期望 Plan"),
        }

        // session_info_update 缺所有字段 → None
        let su3 = parse(r#"{"sessionUpdate":"session_info_update"}"#);
        match su3 {
            SessionUpdate::SessionInfoUpdate(i) => {
                assert!(i.title.is_none());
                assert!(i.updatedAt.is_none());
            }
            _ => panic!("期望 SessionInfoUpdate"),
        }
    }

    #[test]
    fn test_kind_name() {
        let su = parse(r#"{"sessionUpdate":"tool_call","toolCallId":"x","title":"t"}"#);
        assert_eq!(su.kind_name(), "tool_call");
        let u = parse(r#"{"sessionUpdate":"usage_update","used":1,"size":2}"#);
        assert_eq!(u.kind_name(), "usage_update");
        let unk = parse(r#"{"sessionUpdate":"zzz"}"#);
        assert_eq!(unk.kind_name(), "unknown");
    }

    #[test]
    fn test_request_permission_response_nested_outcome() {
        let selected = RequestPermissionResponse {
            outcome: RequestPermissionOutcome::Selected {
                optionId: "once".to_string(),
            },
        };
        let val = serde_json::to_value(selected).unwrap();
        assert_eq!(
            val,
            json!({"outcome":{"outcome":"selected","optionId":"once"}})
        );

        let cancelled = RequestPermissionResponse {
            outcome: RequestPermissionOutcome::Cancelled,
        };
        let val2 = serde_json::to_value(cancelled).unwrap();
        assert_eq!(val2, json!({"outcome":{"outcome":"cancelled"}}));
    }

    #[test]
    fn test_stop_reason_deserialize() {
        let s: StopReason = serde_json::from_str(r#""end_turn""#).unwrap();
        assert_eq!(s, StopReason::EndTurn);
        let s: StopReason = serde_json::from_str(r#""max_turn_requests""#).unwrap();
        assert_eq!(s, StopReason::MaxTurnRequests);
        let s: StopReason = serde_json::from_str(r#""cancelled""#).unwrap();
        assert_eq!(s, StopReason::Cancelled);
        let s: StopReason = serde_json::from_str(r#""future_reason""#).unwrap();
        assert_eq!(s, StopReason::Unknown);
    }

    #[test]
    fn test_build_helpers() {
        let req = build_request(7, "initialize", json!({"protocolVersion": 1}));
        assert_eq!(req["jsonrpc"], "2.0");
        assert_eq!(req["id"], 7);
        assert_eq!(req["method"], "initialize");
        assert_eq!(req["params"]["protocolVersion"], 1);

        let notif = build_notification("session/cancel", json!({"sessionId": "s1"}));
        assert!(notif.get("id").is_none());
        assert_eq!(notif["method"], "session/cancel");
        assert_eq!(notif["params"]["sessionId"], "s1");

        let resp = build_response(&RequestId::Number(7), json!({"ok": true}));
        assert_eq!(resp["id"], 7);
        assert_eq!(resp["result"]["ok"], true);

        let err = build_error_response(
            &RequestId::String("abc".to_string()),
            -32601,
            "method not found",
        );
        assert_eq!(err["id"], "abc");
        assert_eq!(err["error"]["code"], -32601);
        assert_eq!(err["error"]["message"], "method not found");
    }

    #[test]
    fn test_content_block_unknown_fallback() {
        let cb: ContentBlock = serde_json::from_str(r#"{"type":"future_type","x":1}"#).unwrap();
        match cb {
            ContentBlock::Unknown(v) => assert_eq!(v["x"], 1),
            other => panic!("期望 Unknown，得到 {other:?}"),
        }
    }
}
