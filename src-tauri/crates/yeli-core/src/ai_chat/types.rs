use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Instant;
use tokio::sync::{oneshot, Mutex};
use ts_rs::TS;

/// OpenCode 参考: packages/llm/src/schema/events.ts — LLMEvent
/// 保留了 start→delta→end 生命周期 + tool-input 累加器模式
#[derive(Serialize, Deserialize, Clone)]
#[serde(tag = "type")]
/// 完整参考 OpenCode packages/llm/src/schema/events.ts
/// 对照 LLMEvent 15 variants + ContentPart 中的 tool-call/tool-result 字段
pub enum YeliStreamEvent {
    // — 文本块生命周期 (参考 events.ts text-start/delta/end) —
    TextStart,
    TextDelta {
        content: String,
    },
    TextEnd,

    // — 推理内容生命周期 (参考 events.ts reasoning-start/delta/end) —
    ReasoningStart,
    ReasoningDelta {
        content: String,
    },
    ReasoningEnd,

    // — 情感标签 (夜璃 特有) —
    Emotion {
        emotion: String,
        /// R3.5.3: 情绪强度 0.0-1.0（[emotion:happy:0.9] 显式值，缺省 1.0），
        /// 前端据此做"随时间向 neutral 衰减"的持续情绪状态。
        intensity: f32,
    },

    // — 工具调用生命周期 (参考 events.ts + tool-stream.ts) —
    /// tool_input.id + name (来自 provider)
    ToolInputStart {
        tool_call_id: String,
        name: String,
    },
    /// 流式参数片段 (按 index 累加，参考 tool-stream.ts appendOrStart)
    ToolInputDelta {
        tool_call_id: String,
        delta: String,
    },
    /// 参数完整 (参考 tool-stream.ts finishWithInput — 解析累积 JSON)
    ToolCall {
        tool_call_id: String,
        name: String,
        args: String,
    },
    /// 工具执行结果 (参考 messages.ts ToolResultPart + ToolResultValue)
    /// result.type = "json"|"text"|"error"|"content" (OpenCode ToolResultValue)
    ToolResult {
        tool_call_id: String,
        name: String,
        result_type: String,
        result_value: String,
    },
    /// 工具执行错误 (参考 events.ts tool-error)
    ToolError {
        tool_call_id: String,
        name: String,
        error: String,
    },

    // — 委托请求 —
    DelegateRequest {
        task_id: String,
        name: String,
        args: String,
    },

    // — 元数据 (参考 events.ts Usage — 含 cache 分解) —
    Usage {
        input_tokens: u32,
        output_tokens: u32,
        reasoning_tokens: Option<u32>,
        cache_read_tokens: Option<u32>,
        cache_write_tokens: Option<u32>,
    },

    // — 终止 (参考 events.ts finish — 含 finishReason) —
    Error {
        code: YeliErrorCode,
        message: String,
        retryable: bool,
    },
    /// 重试进度 (429/5xx retryable 时发射，见 protocol.rs send_chat_request_with_retry)
    RetryStatus {
        seq: u32,
        turn_id: String,
        attempt: u32,
        max_retries: u32,
        message: String,
    },
    Finish {
        finish_reason: String,
    }, // "stop" | "tool_calls" | "length" | "error"
}

/// B1: 流事件全局广播无请求隔离——所有 EVENT_STREAM 事件通过该信封打包，
/// wire 输出保持扁平（serde flatten + internally-tagged 联合），每个事件携带
/// request_id 供前端多流监听者按请求归属过滤（R4.1.2 按 turn/请求丢弃过期回合）。
#[derive(Serialize, Deserialize, Clone)]
pub struct StreamEventEnvelope {
    pub request_id: String,
    #[serde(flatten)]
    pub event: YeliStreamEvent,
}

impl StreamEventEnvelope {
    /// 构造带请求归属的流事件（克隆内部事件，构造点零改动）。
    pub fn with_request_id(request_id: &str, event: &YeliStreamEvent) -> Self {
        Self {
            request_id: request_id.to_string(),
            event: event.clone(),
        }
    }
}

/// 直接复制自 OpenCode packages/llm/src/schema/errors.ts
/// 修改: NoRoute→NoProvider, UnknownProvider→Unknown, 移除 Unused
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub enum YeliErrorCode {
    InvalidRequest,        // 请求格式错误
    NoProvider,            // 找不到提供商路由 (原 NoRoute)
    Authentication,        // API Key 无效 (401)
    RateLimit,             // 频率限制 (429, 可重试)
    QuotaExceeded,         // 配额超限
    ContentPolicy,         // 内容策略拦截
    ProviderInternal,      // 服务端错误 (500+, 可重试)
    Transport,             // 网络传输错误 (原 Transport)
    InvalidProviderOutput, // 无法解析响应
    Unknown,               // 未知错误 (原 UnknownProvider)
    Cancelled,             // 用户取消 (Yuki 新增)
    Timeout, // L1-1b: 隐藏回合 max_duration 超时（区别于用户取消，TurnExecutor 据此标「部分完成」）
}

#[derive(Clone, Serialize, Deserialize, Debug, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct ProviderConfig {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub provider: String,
    pub base_url: String,
    pub model_name: String,
    pub api_key: String,
    /// Provider 级温度——非空时覆盖请求级（人格）温度
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    /// 思考强度："low" | "medium" | "high"（None = 不发送，模型默认行为）。
    /// openai/custom → OpenAI reasoning_effort；anthropic → thinking.budget_tokens。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_level: Option<String>,
    /// 最大输出 tokens（None = 端点默认；anthropic 默认 4096）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
}

/// 直接复制 OpenCode packages/llm/src/schema/errors.ts LLMError 模式
/// retryable 映射完全复制 errors.ts (仅 RateLimit + ProviderInternal 可重试)
#[derive(Serialize, Deserialize, Debug)]
pub struct YeliError {
    pub code: YeliErrorCode,
    pub message: String,
    pub retryable: bool,
    /// 部分回复内容（timeout 等场景下保留已产出文本）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub partial_reply: Option<String>,
}

impl YeliError {
    pub fn new(code: YeliErrorCode, msg: impl Into<String>) -> Self {
        let msg = msg.into();
        let retryable = matches!(
            code,
            YeliErrorCode::RateLimit | YeliErrorCode::ProviderInternal
        );
        Self {
            code,
            message: msg,
            retryable,
            partial_reply: None,
        }
    }

    /// 创建带部分回复的错误（max_duration timeout 等场景）。
    pub fn with_partial_reply(
        code: YeliErrorCode,
        msg: impl Into<String>,
        partial: String,
    ) -> Self {
        let msg = msg.into();
        let retryable = matches!(
            code,
            YeliErrorCode::RateLimit | YeliErrorCode::ProviderInternal
        );
        Self {
            code,
            message: msg,
            retryable,
            partial_reply: Some(partial),
        }
    }
}

/// 直接复制 OpenCode packages/llm/src/schema/messages.ts ToolDefinition
/// 差异: 去掉 Effect Schema 的 cache/metadata/native 字段
#[derive(Clone, Serialize, Deserialize, Debug, TS)]
#[ts(export)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    #[ts(type = "Record<string, unknown>")]
    pub input_schema: serde_json::Value, // JSON Schema (OpenCode: JsonSchema)
    #[serde(default)]
    #[ts(type = "Record<string, unknown> | undefined")]
    pub output_schema: Option<serde_json::Value>,
    /// R3.2.3 #34/#35: 工具危险等级 — 控制是否需用户确认才能执行
    #[serde(default = "default_danger_level")]
    pub danger_level: DangerLevel,
}

/// R3.2.3 #34/#35: 工具危险等级
/// Safe → 直接执行; Confirm → 弹出确认框, 等待用户响应; Forbidden → 拒绝执行
/// Default 实现 = Safe（derive 取首个变体）——不设 Default 的 serde 字段（如
/// ToolDefinition.danger_level）仍走各自显式 `default = "default_danger_level"`（Confirm）。
#[derive(Clone, Serialize, Deserialize, Debug, PartialEq, Default, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub enum DangerLevel {
    #[default]
    Safe,
    Confirm,
    Forbidden,
}

fn default_danger_level() -> DangerLevel {
    DangerLevel::Confirm
}

/// Agent 模式（2026-08-19，参照 QwenPaw modes 的模式即插件设计）：
/// - `Build` — 干活模式（wire 默认）：全量内置工具 + 插件工具，现状行为不变
/// - `Chat` — 闲聊模式：陪伴对话专用安全子集（recall/websearch/todo 等），
///   由 turn_executor 统一收窄并置 tools_curated——解决「陪聊却背着 36 个工具」
///   的注意力稀释问题；IM 回合同样使用该子集。
/// - `Pure` — 纯粹模式：一问一答零工具（tools 清空 + curated），干净纯粹——
///   用户明确不想要任何工具行为时的选择（2026-08-26，聊天室三态第三档）。
#[derive(Clone, Serialize, Deserialize, Debug, PartialEq, Default, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub enum AgentMode {
    #[default]
    Build,
    Chat,
    Pure,
}

/// 回合类型（SessionLoop TurnKind，L1-L2 五值）：
/// - `Normal` — 用户/IM 回合，现状权限（wire 默认）
/// - `HiddenReport` — 通知汇报：Safe 工具清单 + turn_limits（Phase 1）
/// - `GoalStep` — 目标步骤执行：普通权限 + turn_limits（L2）
/// - `GoalCompletionReport` — 目标完成/暂停汇报：Safe 清单（L2，语义独立不复用 HiddenReport）
/// - `Perception` — 环境感知观察回合（具身阶段 2 · PR2）：空工具集 + 60s/1 轮 +
///   静默（不广播 agent://state，不进 turn://available 渲染交接）；产出经
///   handle_turn_end 沉淀 anima 观察记忆（tags=observation），不直接面向用户
///
/// wire 兼容：缺失字段回退 Normal 由 ChatRequest 字段级 `#[serde(default)]` + `#[default] Normal`
/// 实现（容器级 `#[serde(default)]` 只对 struct 合法，enum 不可用，先例 DangerLevel 亦无）。
#[derive(Clone, Serialize, Deserialize, Debug, PartialEq, Default, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub enum TurnKind {
    #[default]
    Normal,
    HiddenReport,
    GoalStep,
    GoalCompletionReport,
    Perception,
}

impl TurnKind {
    /// 获取回合类型的默认超时时长（秒）。
    /// 分级超时避免长工具调用场景的无意义超时中断。
    /// - HiddenReport: 30s（快速汇报）
    /// - Normal: 120s（标准用户交互）
    /// - GoalStep: 300s（长任务执行，如编译、大文件处理）
    /// - GoalCompletionReport: 60s（目标完成汇报）
    /// - Perception: 60s（观察笔记生成，空工具单轮采样）
    pub fn default_timeout_secs(&self) -> u64 {
        match self {
            TurnKind::HiddenReport => 30,
            TurnKind::Normal => 120,
            TurnKind::GoalStep => 300,
            TurnKind::GoalCompletionReport => 60,
            TurnKind::Perception => 60,
        }
    }
}

#[derive(Clone, Serialize, Deserialize, Debug, TS)]
#[ts(export)]
pub struct ChatRequest {
    pub session_id: String,
    pub messages: Vec<ChatMessage>,
    pub system_prompt: String,
    pub provider: ProviderConfig,
    pub tools: Vec<ToolDefinition>,
    pub workspace_path: String,
    pub temperature: Option<f32>,
    pub round: u32, // 当前反馈轮次 (0 = 初始请求)
    #[serde(default)]
    pub request_id: String, // 全链路追踪 ID (Rust 侧生成)
    /// 回合类型（SessionLoop）：前端不显式发送时默认 Normal
    #[serde(default)]
    pub turn_kind: TurnKind,
    /// 工具集已由构造方收窄（IM 回合等）——stream.rs 据此跳过内置/MCP 全量注入，
    /// 防止「turn_executor 给了安全子集、stream.rs 又追加全量」的收窄失效。
    #[serde(default)]
    pub tools_curated: bool,
    /// v2.0 §17.1 记忆作用域主体：空串（缺省）按机主 "owner" 处理，recall 据此做主体分区，
    /// 防 A 主体私事被 B 会话召回（记忆系统.md §17.1）。2026-11-02 单用户口径收敛：
    /// IM 回合只可能是机主本人，恒传空串；开放多用户须改 "{channel}:{user_id}"，防跨主体召回。
    #[serde(default)]
    pub subject: String,
    /// Agent 模式：Chat = 闲聊安全子集（turn_executor 收窄）；Build = 全量（默认）
    #[serde(default)]
    pub agent_mode: AgentMode,
}

#[derive(Clone, Serialize, Deserialize, Debug, TS)]
#[ts(export)]
pub struct ChatMessage {
    pub role: String, // "system" | "user" | "assistant"
    pub content: String,
}

pub use super::tool_outcome::CancelToken;

/// 聊天状态管理 — 注册/注销流任务
/// 委托结果等待器 — 前端通过 submit_delegation_result 通知结果
pub struct DelegationWaiters {
    waiters: Arc<Mutex<HashMap<String, oneshot::Sender<String>>>>,
}

impl Default for DelegationWaiters {
    fn default() -> Self {
        Self::new()
    }
}

impl DelegationWaiters {
    pub fn new() -> Self {
        Self {
            waiters: Arc::new(Mutex::new(HashMap::new())),
        }
    }
    pub async fn register(&self, task_id: String) -> oneshot::Receiver<String> {
        let (tx, rx) = oneshot::channel();
        self.waiters.lock().await.insert(task_id, tx);
        rx
    }
    pub async fn notify(&self, task_id: &str, result: String) {
        if let Some(tx) = self.waiters.lock().await.remove(task_id) {
            let _ = tx.send(result);
        }
    }
    /// B4: 移除超时/通道关闭后残留的 sender，防止 HashMap 无限增长（内存泄漏）
    pub async fn cleanup(&self, id: &str) {
        self.waiters.lock().await.remove(id);
    }
}

/// 工具确认回复（内部类型，不上 wire）。
/// `remember`：用户点了「始终允许此命令」（2026-09-12 命令白名单）——目前仅 `bash` 消费，
/// 由 `tool_loop` 批准分支据此把规范命令行写入 `command_allowlist.txt`。
/// `answers`：ask 结构化提问的答案 JSON（2026-09-13，AskAnswers 序列化串）——仅 ask
/// 表单态消费，由 `tool_loop` 格式化为「用户回答」文本回传 LLM；其余工具恒 None。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfirmReply {
    pub approved: bool,
    pub remember: bool,
    pub answers: Option<String>,
}

/// 工具确认等待器 — 前端通过 SubmitToolConfirmation 通知是否批准工具执行
/// R3.2.3 #34/#35: Confirm 级工具需用户确认, 30s 超时自动拒绝
pub struct ToolConfirmationWaiters {
    waiters: Arc<Mutex<HashMap<String, oneshot::Sender<ConfirmReply>>>>,
}

impl Default for ToolConfirmationWaiters {
    fn default() -> Self {
        Self::new()
    }
}

impl ToolConfirmationWaiters {
    pub fn new() -> Self {
        Self {
            waiters: Arc::new(Mutex::new(HashMap::new())),
        }
    }
    pub async fn register(&self, tool_call_id: String) -> oneshot::Receiver<ConfirmReply> {
        let (tx, rx) = oneshot::channel();
        self.waiters.lock().await.insert(tool_call_id, tx);
        rx
    }
    /// 仅批准/拒绝（既有调用点与测试用）——「不记住命令」是这里的默认语义。
    pub async fn notify(&self, tool_call_id: &str, approved: bool) {
        self.notify_full(tool_call_id, approved, false, None).await
    }
    /// 带「始终允许此命令」语义的批准（rpc.rs 的 SubmitToolConfirmation 用）。
    pub async fn notify_with_remember(&self, tool_call_id: &str, approved: bool, remember: bool) {
        self.notify_full(tool_call_id, approved, remember, None)
            .await
    }
    /// 全量语义（2026-09-13）：remember（bash 白名单）+ answers（ask 结构化提问答案 JSON）。
    pub async fn notify_full(
        &self,
        tool_call_id: &str,
        approved: bool,
        remember: bool,
        answers: Option<String>,
    ) {
        if let Some(tx) = self.waiters.lock().await.remove(tool_call_id) {
            let _ = tx.send(ConfirmReply {
                approved,
                remember,
                answers,
            });
        }
    }
    /// B4: 移除超时/通道关闭后残留的 sender，防止 HashMap 无限增长（内存泄漏）
    pub async fn cleanup(&self, id: &str) {
        self.waiters.lock().await.remove(id);
    }
}

/// 会话级工具批准（R3.2.3）：前端确认弹窗「会话始终允许」后写入，
/// 同一会话后续同工具调用跳过确认门
pub struct SessionGrants {
    map: tokio::sync::Mutex<HashMap<String, HashSet<String>>>,
}

/// im_send 工具回执等待器 — 前端 IMLifecycle 调 adapter.send() 后经
/// im_send_result 命令回执（request_id 配对）。形状同 ToolConfirmationWaiters，
/// 载荷为发送结果 JSON（{ok, error?}）。
pub struct ImSendWaiters {
    waiters: Arc<Mutex<HashMap<String, oneshot::Sender<String>>>>,
}

impl Default for ImSendWaiters {
    fn default() -> Self {
        Self::new()
    }
}

impl ImSendWaiters {
    pub fn new() -> Self {
        Self {
            waiters: Arc::new(Mutex::new(HashMap::new())),
        }
    }
    pub async fn register(&self, request_id: String) -> oneshot::Receiver<String> {
        let (tx, rx) = oneshot::channel();
        self.waiters.lock().await.insert(request_id, tx);
        rx
    }
    pub async fn notify(&self, request_id: &str, result: String) {
        if let Some(tx) = self.waiters.lock().await.remove(request_id) {
            let _ = tx.send(result);
        }
    }
    /// 超时/通道关闭后清理残留 sender，防 HashMap 无限增长（对齐 ToolConfirmationWaiters）
    pub async fn cleanup(&self, id: &str) {
        self.waiters.lock().await.remove(id);
    }
}

impl Default for SessionGrants {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionGrants {
    pub fn new() -> Self {
        Self {
            map: tokio::sync::Mutex::new(HashMap::new()),
        }
    }
    pub async fn has_grant(&self, session_id: &str, tool: &str) -> bool {
        self.map
            .lock()
            .await
            .get(session_id)
            .map(|s| s.contains(tool))
            .unwrap_or(false)
    }
    pub async fn add_grant(&self, session_id: &str, tool: &str) {
        self.map
            .lock()
            .await
            .entry(session_id.to_string())
            .or_default()
            .insert(tool.to_string());
    }
}

// L3 Agent 核心 — 工具结果缓存（中间件缓存：幂等外部调用结果 TTL 复用）
// 规则: R3.2.3 限制#34
// 只缓存 websearch/webfetch（幂等外部数据调用）；read/grep/glob 与写/执行/任务/
// 记忆（write/edit/bash/apply_patch/task_*/memory_write/ask）等副作用工具禁止入缓存。
// 内存态，重启丢失（对齐 McpToolCache）。
pub struct ToolResultCache {
    cache: StdMutex<HashMap<String, (Instant, String)>>,
    /// 缓存命中计数器（测试/可观测性用）：get 命中 TTL 内条目时 +1。
    hits: std::sync::atomic::AtomicU64,
}

/// websearch/webfetch 缓存 TTL：300s（5 分钟）
pub const WEB_TTL_SECS: u64 = 300;

/// 容量上限：超过整体清空（对齐 RECALL_BILL 模式，防内存膨胀）
const MAX_ENTRIES: usize = 200;

impl Default for ToolResultCache {
    fn default() -> Self {
        Self::new()
    }
}

impl ToolResultCache {
    pub fn new() -> Self {
        Self {
            cache: StdMutex::new(HashMap::new()),
            hits: std::sync::atomic::AtomicU64::new(0),
        }
    }
    /// TTL 内返回缓存值（克隆）并累计命中计数；TTL 外不返回并顺手清理该条目。
    /// ttl_secs 由调用方传入（web 工具统一 WEB_TTL_SECS），条目本身存写入时刻。
    pub fn get(&self, key: &str, ttl_secs: u64) -> Option<String> {
        let mut map = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((t, v)) = map.get(key) {
            if t.elapsed().as_secs() < ttl_secs {
                self.hits.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                return Some(v.clone());
            }
            map.remove(key);
        }
        None
    }
    /// 累计缓存命中次数（测试断言缓存路径生效用）。
    pub fn hits(&self) -> u64 {
        self.hits.load(std::sync::atomic::Ordering::Relaxed)
    }
    /// 写缓存；容量超 MAX_ENTRIES 时整体清空后写入当前项（对齐 RECALL_BILL 防膨胀）。
    pub fn set(&self, key: String, value: String) {
        let mut map = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() >= MAX_ENTRIES && !map.contains_key(&key) {
            map.clear();
        }
        map.insert(key, (Instant::now(), value));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_yuki_stream_event_serialization_has_type_field() {
        let event = YeliStreamEvent::TextDelta {
            content: "hello".into(),
        };
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["type"], "TextDelta");
        assert_eq!(json["content"], "hello");
    }

    #[test]
    fn test_yuki_error_code_roundtrip() {
        let cases = vec![
            (YeliErrorCode::InvalidRequest, "InvalidRequest"),
            (YeliErrorCode::Authentication, "Authentication"),
            (YeliErrorCode::RateLimit, "RateLimit"),
            (YeliErrorCode::ProviderInternal, "ProviderInternal"),
            (YeliErrorCode::Unknown, "Unknown"),
        ];
        for (code, expected) in cases {
            let json = serde_json::to_value(&code).unwrap();
            assert_eq!(json, expected);
            let deserialized: YeliErrorCode = serde_json::from_value(json).unwrap();
            let json2 = serde_json::to_value(&deserialized).unwrap();
            assert_eq!(json2, expected);
        }
    }

    #[test]
    fn test_yuki_error_new_retryable_mapping() {
        let rate = YeliError::new(YeliErrorCode::RateLimit, "rate limit");
        assert!(rate.retryable);
        let internal = YeliError::new(YeliErrorCode::ProviderInternal, "err");
        assert!(internal.retryable);
        let auth = YeliError::new(YeliErrorCode::Authentication, "bad key");
        assert!(!auth.retryable);
        let invalid = YeliError::new(YeliErrorCode::InvalidRequest, "bad req");
        assert!(!invalid.retryable);
    }

    #[test]
    fn test_chat_request_roundtrip() {
        let msg = ChatMessage {
            role: "user".into(),
            content: "hi".into(),
        };
        let req = ChatRequest {
            session_id: "s-1".into(),
            messages: vec![msg],
            system_prompt: "be nice".into(),
            provider: ProviderConfig {
                id: "p1".into(),
                name: "t".into(),
                provider: String::new(),
                base_url: "http://localhost".into(),
                model_name: "gpt-4".into(),
                api_key: "sk-x".into(),
                temperature: None,
                thinking_level: None,
                max_tokens: None,
            },
            tools: vec![],
            workspace_path: "/tmp".into(),
            temperature: Some(0.7),
            round: 0,
            request_id: String::new(),
            turn_kind: TurnKind::Normal,
            tools_curated: false,
            agent_mode: Default::default(),
            subject: String::new(),
        };
        let json = serde_json::to_value(&req).unwrap();
        let de: ChatRequest = serde_json::from_value(json).unwrap();
        assert_eq!(de.session_id, "s-1");
        assert_eq!(de.messages[0].content, "hi");
        assert_eq!(de.provider.model_name, "gpt-4");
        assert_eq!(de.temperature, Some(0.7));
    }

    #[test]
    fn test_turn_kind_serde_camel_case_roundtrip() {
        // 全部 5 值：序列化与反序列化均走 camelCase（与 TS 镜像 `'normal'|'hiddenReport'|...` 一致）
        let cases = [
            (TurnKind::Normal, "normal"),
            (TurnKind::HiddenReport, "hiddenReport"),
            (TurnKind::GoalStep, "goalStep"),
            (TurnKind::GoalCompletionReport, "goalCompletionReport"),
            (TurnKind::Perception, "perception"),
        ];
        for (kind, expected) in cases {
            let json = serde_json::to_value(&kind).unwrap();
            assert_eq!(json, expected, "serialize {kind:?}");
            let de: TurnKind = serde_json::from_value(json).unwrap();
            assert_eq!(de, kind);
        }
        // 未知变体 → 拒绝（fail-closed，不会静默映射成 Normal）
        let de: Result<TurnKind, _> =
            serde_json::from_value(serde_json::json!("selfInitiatedReport"));
        assert!(de.is_err());
    }

    #[test]
    fn test_chat_request_turn_kind_wire_compat() {
        // 前端显式发送 hiddenReport（wire camelCase，provider 字段同 camelCase）→ 正确反序列化
        let req: ChatRequest = serde_json::from_value(serde_json::json!({
            "session_id": "s-1",
            "messages": [],
            "system_prompt": "be nice",
            "provider": {"id": "p1", "name": "t", "provider": "", "baseUrl": "http://localhost", "modelName": "gpt-4", "apiKey": "sk-x"},
            "tools": [],
            "workspace_path": "/tmp",
            "temperature": 0.7,
            "round": 0,
            "request_id": "r",
            "turn_kind": "hiddenReport"
        }))
        .unwrap();
        assert_eq!(req.turn_kind, TurnKind::HiddenReport);
        // 序列化方向也走 camelCase，与 TS 镜像一致
        let value = serde_json::to_value(&req).unwrap();
        assert_eq!(value["turn_kind"], "hiddenReport");

        // 省略字段 → 默认 Normal（前端零改动，旧 JSON 兼容）
        let req_default: ChatRequest = serde_json::from_value(serde_json::json!({
            "session_id": "s-1",
            "messages": [],
            "system_prompt": "be nice",
            "provider": {"id": "p1", "name": "t", "provider": "", "baseUrl": "http://localhost", "modelName": "gpt-4", "apiKey": "sk-x"},
            "tools": [],
            "workspace_path": "/tmp",
            "temperature": 0.7,
            "round": 0,
            "request_id": "r"
        }))
        .unwrap();
        assert_eq!(req_default.turn_kind, TurnKind::Normal);
    }

    #[test]
    fn test_danger_level_serde_camel_case_roundtrip() {
        // 前端 buildChatRequest 发送的小写 JSON（wire 格式 cameraCase）；
        // 无 #[serde(rename_all = "camelCase")] 时 serde 期望 "Confirmed"→ 反序列化失败，
        // 导致整个 ChatRequest 在 Tauri IPC 层拒绝 → useChat.ts 弹出"启动对话失败"（T5 回归防护）
        let tool: ToolDefinition = serde_json::from_value(serde_json::json!({
            "name": "delegate_to_opencode",
            "description": "delegate task",
            "input_schema": {"type": "object", "properties": {}, "required": []},
            "danger_level": "confirm"
        }))
        .unwrap();
        assert_eq!(tool.danger_level, DangerLevel::Confirm);

        let tool_safe: ToolDefinition = serde_json::from_value(serde_json::json!({
            "name": "memory",
            "description": "memory search",
            "input_schema": {"type": "object", "properties": {}, "required": []},
            "danger_level": "safe"
        }))
        .unwrap();
        assert_eq!(tool_safe.danger_level, DangerLevel::Safe);

        // 序列化方向也走 camelCase，与 TS 镜像声明 'safe'|'confirm'|'forbidden' 保持一致
        let value = serde_json::to_value(tool).unwrap();
        assert_eq!(value["danger_level"], "confirm");
    }

    #[test]
    fn test_cancel_token() {
        let t = CancelToken::new();
        assert!(!t.is_cancelled());
        t.cancel();
        assert!(t.is_cancelled());
    }

    #[tokio::test(start_paused = true)]
    async fn test_cancel_token_wakes_waiter_and_remembers_cancellation() {
        let token = CancelToken::new();
        let waiting = token.clone();
        let waiter = tokio::spawn(async move { waiting.cancelled().await });
        tokio::task::yield_now().await;
        token.cancel();
        tokio::time::timeout(std::time::Duration::from_secs(1), waiter)
            .await
            .expect("取消应唤醒等待者")
            .expect("等待任务不应 panic");
        token.cancelled().await;
    }

    #[test]
    fn test_stream_event_envelope_flat_wire_format() {
        // B1 核心防线：StreamEventEnvelope（serde flatten + internally-tagged）
        // 序列化必须产出扁平 JSON { type, ..., request_id } —— 前端 StreamEvent
        // 交叉类型（StreamEventInner & { request_id? }）直接解构 p.request_id；
        // 若 flatten 失效退化为嵌套 { request_id, event: { type } }，
        // 前端所有按 request_id 的过滤将静默失效（多流交叉污染回归）。
        let ev = YeliStreamEvent::TextDelta {
            content: "你好".into(),
        };
        let env = StreamEventEnvelope::with_request_id("rid-001", &ev);
        let value = serde_json::to_value(&env).unwrap();
        let obj = value.as_object().unwrap();
        assert_eq!(
            obj.len(),
            3,
            "扁平结构：type + content + request_id，was: {value}"
        );
        assert_eq!(obj["type"], "TextDelta");
        assert_eq!(obj["content"], "你好");
        assert_eq!(obj["request_id"], "rid-001");

        // 反序列化方向（Tauri payload String → serde_json）也扁平还原
        let back: StreamEventEnvelope = serde_json::from_value(value).unwrap();
        assert!(matches!(back.event, YeliStreamEvent::TextDelta { .. }));
        assert_eq!(back.request_id, "rid-001");
    }

    #[test]
    fn test_stream_event_envelope_all_variants_carry_request_id() {
        // 每个变体经信封后都带 request_id —— 前端三监听者按此 fail-closed
        let samples = vec![
            YeliStreamEvent::TextStart,
            YeliStreamEvent::TextDelta {
                content: "x".into(),
            },
            YeliStreamEvent::TextEnd,
            YeliStreamEvent::ReasoningStart,
            YeliStreamEvent::ReasoningDelta {
                content: "x".into(),
            },
            YeliStreamEvent::ReasoningEnd,
            YeliStreamEvent::Emotion {
                emotion: "happy".into(),
                intensity: 0.9,
            },
            YeliStreamEvent::ToolInputStart {
                tool_call_id: "t1".into(),
                name: "m".into(),
            },
            YeliStreamEvent::ToolInputDelta {
                tool_call_id: "t1".into(),
                delta: "{}".into(),
            },
            YeliStreamEvent::ToolCall {
                tool_call_id: "t1".into(),
                name: "m".into(),
                args: "{}".into(),
            },
            YeliStreamEvent::ToolResult {
                tool_call_id: "t1".into(),
                name: "m".into(),
                result_type: "text".into(),
                result_value: "r".into(),
            },
            YeliStreamEvent::ToolError {
                tool_call_id: "t1".into(),
                name: "m".into(),
                error: "e".into(),
            },
            YeliStreamEvent::DelegateRequest {
                task_id: "d1".into(),
                name: "delegate_to_opencode".into(),
                args: "{}".into(),
            },
            YeliStreamEvent::Usage {
                input_tokens: 1,
                output_tokens: 2,
                reasoning_tokens: None,
                cache_read_tokens: None,
                cache_write_tokens: None,
            },
            YeliStreamEvent::Error {
                code: YeliErrorCode::Unknown,
                message: "e".into(),
                retryable: false,
            },
            YeliStreamEvent::RetryStatus {
                seq: 1,
                turn_id: "x".into(),
                attempt: 1,
                max_retries: 3,
                message: "m".into(),
            },
            YeliStreamEvent::Finish {
                finish_reason: "stop".into(),
            },
        ];
        for ev in samples {
            let value =
                serde_json::to_value(StreamEventEnvelope::with_request_id("rid-001", &ev)).unwrap();
            assert_eq!(
                value["request_id"], "rid-001",
                "variant must carry request_id: {value}"
            );
            assert!(
                value.get("type").is_some(),
                "variant must keep type tag: {value}"
            );
        }
    }

    #[test]
    fn test_tool_result_cache_hit_and_miss() {
        let cache = ToolResultCache::new();
        assert_eq!(
            cache.get("websearch|abc", WEB_TTL_SECS),
            None,
            "未写缓存 → miss"
        );
        cache.set("websearch|abc".into(), "result-1".into());
        assert_eq!(
            cache.get("websearch|abc", WEB_TTL_SECS),
            Some("result-1".into()),
            "同 key 命中"
        );
    }

    #[test]
    fn test_tool_result_cache_ttl_expiry() {
        let cache = ToolResultCache::new();
        cache.set("k".into(), "v".into());
        // ttl=0：任意 elapsed >= 0 都视为过期 → 不返回且顺手清理
        assert_eq!(cache.get("k", 0), None);
        assert_eq!(
            cache.get("k", WEB_TTL_SECS),
            None,
            "过期条目已清理，二次查仍 miss"
        );
        // 重新写入后在 TTL 内可命中
        cache.set("k".into(), "v2".into());
        assert_eq!(cache.get("k", WEB_TTL_SECS), Some("v2".into()));
    }

    #[test]
    fn test_tool_result_cache_capacity_bounded() {
        let cache = ToolResultCache::new();
        for i in 0..(MAX_ENTRIES + 5) as u32 {
            cache.set(format!("k{i}"), format!("v{i}"));
        }
        let len = cache.cache.lock().unwrap().len();
        assert!(len <= MAX_ENTRIES, "容量保护后应 ≤ MAX_ENTRIES，was {len}");
        assert_eq!(
            cache.get("k0", WEB_TTL_SECS),
            None,
            "超限整体清空 → 最早条目丢失"
        );
        let last = (MAX_ENTRIES + 5 - 1) as u32;
        assert_eq!(
            cache.get(&format!("k{last}"), WEB_TTL_SECS),
            Some(format!("v{last}")),
            "清空后写入的最新条目保留"
        );
    }

    #[test]
    fn test_tool_result_cache_key_isolation() {
        let cache = ToolResultCache::new();
        cache.set("websearch|a".into(), "r1".into());
        cache.set("webfetch|a".into(), "r2".into());
        assert_eq!(cache.get("websearch|a", WEB_TTL_SECS), Some("r1".into()));
        assert_eq!(cache.get("webfetch|a", WEB_TTL_SECS), Some("r2".into()));
    }
}
