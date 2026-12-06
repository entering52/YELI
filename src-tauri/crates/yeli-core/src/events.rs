//! L2 基础服务层 — 全局事件名称常量
//! 职责: 定义 Tauri 事件名常量 + 事件 Payload 结构体
//! 规则: R2.6, R8.6.4

use ts_rs::TS;

pub const EVENT_AGENT_STATE: &str = "agent://state";
/// Agent 任务进度（步骤/工具级，agent-space 面板展示）
pub const EVENT_AGENT_PROGRESS: &str = "agent://progress";
pub const EVENT_CONFIG_CHANGED: &str = "config://changed";
pub const EVENT_STREAM: &str = "agent://stream";
pub const EVENT_BROADCAST_LOG: &str = "system://log";
pub const EVENT_HISTORY_UPDATED: &str = "memory://history-updated";
pub const EVENT_GLOBAL_MOUSE_MOVE: &str = "input://mouse-move";
pub const EVENT_MOUSE_MOVE_TOGGLE: &str = "input://mouse-move-toggle";
pub const EVENT_EMOTION_TRIGGER: &str = "agent://emotion-motion";
/// LLM 身体表达工具（live2d_act / speak）→ 前端；payload 见 `ai_chat/tools/live2d_act.rs::BodyActPayload`
pub const EVENT_BODY_ACT: &str = "agent://body-act";
pub const EVENT_MODEL_CHANGED: &str = "live2d://model-changed";
pub const EVENT_MODEL_LOAD_ERROR: &str = "live2d://model-load-error";
pub const EVENT_SESSION_CHANGED: &str = "session://changed";
pub const EVENT_STATS_UPDATE: &str = "stats://update";
pub const EVENT_CLEAR_LOGS: &str = "console://clear-logs";
pub const EVENT_REQUEST_CURRENT_MOTIONS: &str = "motion://request-current";
pub const EVENT_REPLY_CURRENT_MOTIONS: &str = "motion://reply-current";
pub const EVENT_DESKPET_CHAT_MESSAGE: &str = "deskpet://chat-message";
pub const EVENT_IM_MESSAGE: &str = "im://message";
pub const EVENT_IM_STATUS_CHANGED: &str = "im://status-changed";
/// im_send 工具主动发送请求（Rust → hub 前端 IMLifecycle）：
/// 前端调 adapter.send() 后经 im_send_result 命令回执（request_id 配对）
pub const EVENT_IM_SEND_REQUEST: &str = "im://send-request";
pub const EVENT_IM_START: &str = "im://start";
pub const EVENT_IM_STOP: &str = "im://stop";
pub const EVENT_IM_RESTART: &str = "im://restart";
pub const EVENT_IM_REQUEST_STATUS: &str = "im://request-status";

// ── 交互式登录总线（前端内部：IMLifecycle ↔ 设置页）──
//
// ⚠️ **Rust 侧一条都不发出这九个名字，这不是死代码，别顺手删。**
// 它们登记在这里只有一个理由：这张表是全应用事件名的唯一清单，前端 `EVENT` 表按它镜像。
// 留在 `GAPS` 里当"前端自用"豁免也自洽，但豁免名单是会烂掉的——`event-contract.test.mjs`
// 只有在名字**进了注册表**之后才会比对两侧拼写；没进来的名字，前端把 `'im://login-ppol'`
// 写错也没人管（今天这九条的镜像一致性靠人眼）。同类先例：`session://changed` 与
// `console://clear-logs` 同样是"Rust 声明、前端发出"（实测 Rust 侧无 emit 点）。
// 想删它们的冲动，正该由那条锚回答：删一行 ⇒ 「前端 EVENT 表有而 Rust 没注册」立刻红。
//
// 链路现状（本轮逐条数过）：九条**都有 emit 也都有 listen**，缺的只是注册表里的家。

/// 用户从设置页发起某渠道交互式登录（payload `{ channel }`）
pub const EVENT_IM_LOGIN: &str = "im://login";
/// 向适配器要一次登录状态/二维码刷新（`{ channel }`）
pub const EVENT_IM_LOGIN_POLL: &str = "im://login-poll";
/// 用户取消进行中的交互式登录（`{ channel }`）
pub const EVENT_IM_LOGIN_CANCEL: &str = "im://login-cancel";
/// 需要用户去扫码：广播二维码/提示页地址（`{ channel, promptUrl }`）
pub const EVENT_IM_LOGIN_PROMPT: &str = "im://login-prompt";
/// 登录流程出结果（成功或失败终态，前端据此收尾）
pub const EVENT_IM_LOGIN_RESULT: &str = "im://login-result";
/// 登录失败（`{ channel, error }`；与 result 配对，供设置页与聊天窗分别呈现）
pub const EVENT_IM_LOGIN_FAIL: &str = "im://login-fail";
/// 消息路由发现渠道未登录、需要先登录（`{ channel, reason }`）
pub const EVENT_IM_LOGIN_REQUIRED: &str = "im://login-required";
/// 适配器索要用户补充输入，如微信配对验证码（`{ channel, hint }`）
pub const EVENT_IM_LOGIN_INPUT_REQUIRED: &str = "im://login-input-required";
/// 用户把补充输入填回来（`{ channel, input }`）
pub const EVENT_IM_LOGIN_INPUT: &str = "im://login-input";

// ── 主人配对总线（2026-11-02 IM 接入安全加固；前端内部：router ↔ settings）──
//
// 单用户口径：本应用只有一位主人。owner 绑定之外的 IM 会话一律不进 agent；
// 配对码只用于把「正在发消息的这个 IM 身份」确认为主人本人（绑定 owner），
// 不产生任何新用户/新权限。Rust 侧不发出这三条名字，登记理由同 im://login* 九条。

/// router 对未绑定渠道的入站消息发出配对码挑战后广播（`{ channel, externalUserId, expiresAt }`），
/// 设置页「主人配对」卡片据此出现
pub const EVENT_IM_PAIRING_PENDING: &str = "im://pairing-pending";
/// 设置页提交配对码（`{ channel, code }`），lifecycle 校验并绑定 owner
pub const EVENT_IM_PAIRING_CONFIRM: &str = "im://pairing-confirm";
/// 配对结果（`{ channel, ok, externalUserId, error }`；ok 时 externalUserId 为新绑定的主人 ID）
pub const EVENT_IM_PAIRING_RESULT: &str = "im://pairing-result";

pub const EVENT_TASK_STATUS: &str = "orchestrator://task-status-changed";
/// 环境感知快照变化（env_perception 采样线程 diff 后广播；前端 StatusBar 消费）
pub const EVENT_ENV_CHANGED: &str = "env://changed";
pub const EVENT_TASK_PROGRESS: &str = "orchestrator://task-progress";
pub const EVENT_OPEN_SETTINGS: &str = "app://open-settings";
pub const EVENT_DPI_CHANGED: &str = "system://dpi-changed";
pub const EVENT_TOGGLE_MUTE: &str = "app://toggle-mute";
pub const EVENT_TOGGLE_ALWAYS_ON_TOP: &str = "app://toggle-always-on-top";
pub const EVENT_ANIMA_REEMBED_PROGRESS: &str = "anima://reembed-progress";
pub const EVENT_ANIMA_EMBEDDER_STATUS: &str = "anima://embedder-status";
pub const EVENT_ANIMA_GRAPH_ACTIVATION: &str = "anima://graph-activation";
pub const EVENT_ANIMA_GRAPH_CHANGED: &str = "anima://graph-changed";
pub const EVENT_ANIMA_MEMORY_REVOKED: &str = "anima://memory-revoked";
/// 记忆修订事件（v1.6 矛盾→修订链路 L2 落地后广播；前端据此重取记忆列表/版本链）
pub const EVENT_ANIMA_MEMORY_REVISED: &str = "anima://memory-revised";
pub const EVENT_ANIMA_RELATION_CHANGED: &str = "anima://relation-changed";
// ── 插件系统（plugins/manager.rs 加载/卸载/日志转发）──
pub const EVENT_PLUGIN_CHANGED: &str = "plugin://changed";
pub const EVENT_PLUGIN_LOG: &str = "plugin://log";
// ── PTY 终端（exec_runtime/pty.rs 输出流与退出通知）──
pub const EVENT_TERMINAL_OUTPUT: &str = "terminal://output";
pub const EVENT_TERMINAL_EXIT: &str = "terminal://exit";
// ── A2A 服务（a2a/mod.rs + server.rs 启停/异常退出广播；payload { running, port, error }）──
pub const EVENT_A2A_STATUS_CHANGED: &str = "a2a://status-changed";

/// 姿态事件（心境 → Live2D 姿态层；`session_loop::posture` 低频广播：变化或 15s 心跳，非逐帧）
pub const EVENT_ANIMA_POSTURE: &str = "anima://posture";

/// 姿态事件 payload：`<world>` 块已有的心境 / 亲密度 / 精力，量化到 0.01（前端映射见
/// `src/live2d/posture-map.ts`）。valence ∈ [-1,1]，其余 ∈ [0,1]；energy = 1 − 疲劳。
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct PosturePayload {
    pub valence: f32,
    pub arousal: f32,
    pub intimacy: f32,
    pub energy: f32,
}

/// 记忆撤销事件 payload（v1.6 被遗忘权 — 擦除后逐条推送）
#[derive(Clone, serde::Serialize, serde::Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct MemoryRevokedPayload {
    pub id: String,
    pub content: String,
    #[ts(type = "number")]
    pub revoked_at: i64,
}

/// 记忆修订事件 payload（v1.6 矛盾→修订链路）。
///
/// ⚠️ 字段名**严格照文档** `扩展规格` 的 v1.6/v2.0「events_ipc」节 / `记忆系统.md` §16.7 事件段的
/// `MemoryRevisedPayload{memoryId, supersededId, revision, confidence}`，**一个都不许改**。
/// 隔壁 `MemoryRevokedPayload` 就是前车之鉴：文档写 `{memoryId, reason, erasedBy}`、
/// 代码却是 `{id, content, revokedAt}`，两套名字并存至今（只改文档不改代码，因为
/// `MemoryEraseCard.vue:98` 已按代码那套消费）。新 payload 不再重蹈。
#[derive(Clone, serde::Serialize, serde::Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct MemoryRevisedPayload {
    /// 修订后的新记忆 id（`supersedes_id` 指向 `superseded_id` 的那一行）
    pub memory_id: String,
    /// 被取代的旧记忆 id（旧行不删不 revoke，仅召回降权 ×0.3）
    pub superseded_id: String,
    /// 新记忆的版本号（= 旧 revision + 1）
    #[ts(type = "number")]
    pub revision: i64,
    /// L2 判定的置信度（前端可据此决定是否展示"已修订"提示）
    pub confidence: f32,
}
/// 关系变更事件 payload（v2.0 — 交互演化/字段更新后广播，前端据此刷新卡片）
#[derive(Clone, serde::Serialize, serde::Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct RelationChangedPayload {
    pub relation_id: String,
    pub intimacy: f32,
    pub trust: f32,
}
pub const EVENT_SHELL_STDOUT: &str = "shell://stdout";
pub const EVENT_SHELL_STDERR: &str = "shell://stderr";
pub const EVENT_SHELL_ERROR: &str = "shell://error";
pub const EVENT_SHELL_CLOSE: &str = "shell://close";
pub const EVENT_APP_SHUTDOWN: &str = "app://shutdown";
pub const EVENT_AUDIO_STOP: &str = "audio://stop";

// 已有的 StreamEvent payload (从 types.rs 引用, 不需重定义)
// Agent state payload
#[derive(Clone, serde::Serialize, serde::Deserialize, TS)]
#[ts(export)]
pub struct AgentStatePayload {
    pub state: String, // idle, thinking, tool_calling, speaking
    pub tool_name: Option<String>,
}

/// Agent 任务进度事件（agent://progress）——让用户在 agent-space 面板感知任务进行：
/// 当前执行到第几步/共几步、正在调用什么工具、步骤完成/目标完成。
/// kind 取值：goal_step_start / step_done / tool_call / goal_done / goal_paused / goal_cancelled
#[derive(Clone, serde::Serialize, serde::Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct AgentProgressPayload {
    pub kind: String,
    /// 当前步骤序号（0-based；goal 步骤场景）
    pub step_index: Option<u32>,
    /// 步骤总数（goal 步骤场景）
    pub step_total: Option<u32>,
    /// 步骤标题（goal 步骤场景）
    pub step_title: Option<String>,
    /// 工具名（tool_call 场景）
    pub tool_name: Option<String>,
    /// 工具参数摘要（截断，tool_call 场景）
    pub tool_args: Option<String>,
    /// 目标描述 / 附加信息
    pub goal_title: Option<String>,
    pub session_id: String,
}

// Config changed payload (R2.3.4 / 限制#29)
#[derive(Clone, serde::Serialize, serde::Deserialize, TS)]
#[ts(export)]
pub struct ConfigChangedPayload {
    pub key: String,
}

pub const EVENT_TOOL_CONFIRM_REQUIRED: &str = "tool://confirm-required";

/// ask 结构化提问的一个选项（2026-09-13，Claude Code AskUserQuestion 风格）。
/// `preview`：选项预览文本（说明长文 / ASCII mockup），弹窗右侧面板等宽字体展示。
#[derive(Clone, serde::Serialize, serde::Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct AskOption {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub preview: Option<String>,
}

/// ask 结构化提问的一道题（单选/多选由 multiSelect 决定）。
#[derive(Clone, serde::Serialize, serde::Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct AskQuestion {
    pub question: String,
    /// 顶部 tab 短标签（缺省由 Rust 归一化时截取问题首段）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub header: Option<String>,
    #[serde(default)]
    pub multi_select: bool,
    pub options: Vec<AskOption>,
}

/// ask 结构化提问表单（2026-09-13）。题面由 Rust `ask_tools::parse_form`
/// 校验归一化后才下发——前端只渲染已验证结构、**不解析 LLM 原始 args**
/// （策略唯一真相源在 Rust，前端不复刻）。
#[derive(Clone, serde::Serialize, serde::Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct AskForm {
    pub questions: Vec<AskQuestion>,
}

#[derive(Clone, serde::Serialize, serde::Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ToolConfirmRequiredPayload {
    pub tool_call_id: String,
    pub name: String,
    pub args: String,
    pub risk_tier: String,
    /// 「会话始终允许」对本工具是否有意义（策略来自 Rust `tools::confirm_gate_policy`，
    /// 前端只按此布尔量渲染按钮，**不得按工具名硬编码**——2026-09-12）。
    /// false：`ask`/`im_send`（无条件确认门）/ `bash`（会话级 grant 语义过宽，改用
    /// 逐条命令白名单「始终允许此命令」）。
    pub session_grantable: bool,
    /// bash 专用（2026-09-12 命令白名单）：本弹窗点「始终允许此命令」时**将写入**
    /// `command_allowlist.txt` 的规范命令行。**只读展示，前端绝不回传**——规范形的
    /// 定义在 Rust 一侧（避免前端复刻第二真相源而漂移），落盘文本由 Rust 从待确认
    /// 任务状态取，前端结构上无法指名任意命令。非 bash / 无 command 参数时为 None。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub canonical_command: Option<String>,
    /// ask 结构化提问（2026-09-13）：Some = 弹窗渲染**表单态**（逐题作答后经
    /// `SubmitToolConfirmation.answers` 回传）；None = 弹窗渲染既有**确认态**
    /// （拒绝 / 允许一次 / 会话始终允许 / 始终允许此命令）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub ask_form: Option<AskForm>,
}

/// 确认已解决回播（2026-08-15）：confirm-required 广播到所有窗口（hub/chat-room 弹窗
/// 同时出现），但应答只 notify oneshot、不回播 → 其它窗口弹窗永不消失。
/// resolved 在「任一窗口应答」与「30s 超时 fail-closed」两条路径都广播，
/// 各窗口 ToolConfirmPopup 按 toolCallId 匹配后清空本地 pending。
pub const EVENT_TOOL_CONFIRM_RESOLVED: &str = "tool://confirm-resolved";

/// CUA 急停热键触发广播（缺陷 I/K，realtest3/4）：Ctrl+Alt+F12 按下即广播
/// "hotkey"——前端/日志可感知急停已生效（旧版只置标志，用户按下后系统毫无感知）。
pub const EVENT_CUA_EMERGENCY: &str = "cua://emergency";

/// send_sticker 的 chat 通道：表情消息已落库，前端据此向对应会话追加气泡
/// （payload 见 sticker.rs 执行臂，camelCase：sessionId/entryId/label/url/userAdded）。
pub const EVENT_STICKER_CHAT: &str = "sticker://chat";

/// IM 富媒体载荷（send_sticker im 通道）：图片字节 base64 直传前端，
/// QQ 适配器走 files 上传（file_type=1, file_data）→ file_info → msg_type=7。
#[derive(Clone, serde::Serialize, serde::Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct ImMediaPayload {
    /// 原始文件名（仅作展示/日志，上传内容以 data_base64 为准）
    pub file_name: String,
    pub data_base64: String,
}

/// im_send 工具发送请求 payload（EVENT_IM_SEND_REQUEST）：
/// hub 前端 IMLifecycle 据此调 adapter.send()，完成后经 im_send_result 命令回执
#[derive(Clone, serde::Serialize, serde::Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct ImSendRequestPayload {
    /// 回执配对 ID（uuid）：前端回执时原样带回，Rust 侧 oneshot 按此唤醒
    pub request_id: String,
    /// 渠道标识（'qq' / 'wechat' / 开放字符串）
    pub channel: String,
    /// 收件人平台用户 ID
    pub to_user: String,
    /// 消息文本（router 侧不剥离 Markdown——主动发送不经 router，adapter 自行处理）
    pub text: String,
    /// send_sticker 的 IM 表情（仅 QQ）；im_send 纯文本时 None
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub media: Option<ImMediaPayload>,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolConfirmResolvedPayload {
    pub tool_call_id: String,
    /// 最终裁决：true=允许 / false=拒绝或超时
    pub approved: bool,
    /// 解决路径：answered（用户应答）/ timeout（30s 超时按拒绝处理）
    pub reason: String,
}

// 编排/代理线 — 委托任务实时进度摘要（阶段 C：ACP 事件 → 前端进度展示）
#[derive(Clone, serde::Serialize, serde::Deserialize, TS)]
#[ts(export)]
pub struct TaskProgressEvent {
    pub task_id: String,
    pub session_id: String,
    pub update_kind: String, // "tool_call" | "tool_call_update" | "agent_message_chunk" | ...
    pub payload: Option<String>, // 序列化的进度摘要 JSON（仅 tool 相关变体提取字段）
}

pub const EVENT_TODO_CHANGED: &str = "todo://changed";

// ─── 委托实时观察（2026-11-14 多 Agent 委托升级）───────────────────
/// 结构化实时记录流：文本增量 / 工具调用 / 工具更新 / 原生会话绑定 / 系统提示。
/// 与 TASK_PROGRESS（摘要）不同，本事件承载完整可回放 transcript，供 Agent 空间实时界面渲染。
pub const EVENT_TASK_TRANSCRIPT: &str = "orchestrator://task-transcript";
/// 委托会话档案变化（启动 / 原生会话绑定 / 终态），payload = DelegationSessionRecord。
pub const EVENT_TASK_SESSION: &str = "orchestrator://task-session";
pub const EVENT_TASK_VIEW: &str = "orchestrator://task-view";
pub const EVENT_TASK_VIEW_RESULT: &str = "orchestrator://task-view-result";

#[derive(Clone, serde::Serialize, serde::Deserialize, TS)]
#[ts(export)]
pub struct TaskViewRequest {
    pub request_id: String,
    pub task_id: String,
    /// task action=view 发出前已校验只有这两个值（ai_chat/tools/task action=view.rs）⇒ TS 侧收窄成字面量联合
    #[ts(type = "\"live\" | \"native\"")]
    pub view: String,
}

#[derive(Clone, serde::Serialize, serde::Deserialize, TS)]
#[ts(export)]
pub struct TaskViewResult {
    pub request_id: String,
    pub opened: bool,
    pub note: String,
}

#[derive(Clone, serde::Serialize, serde::Deserialize, TS)]
#[ts(export)]
pub struct TaskTranscriptEvent {
    pub task_id: String,
    pub session_id: String,
    #[ts(type = "number")]
    pub seq: u64,
    /// text | tool_call | tool_update | session | system
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// 工具入参/出参（JSON 字符串，已截断）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
}

/// todo/plan 状态变更事件 payload（agent-space 据此刷新计划区）
#[derive(Clone, serde::Serialize, serde::Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct TodoChangedPayload {
    pub state: crate::ai_chat::tools::todo::TodoState,
}

// ─── SessionLoop 渲染交接（1c）+ IM 回传（1d）───

/// 新回合可用事件（emit_all，前端按 session_id 过滤；1c 渲染交接协议）
pub const EVENT_TURN_AVAILABLE: &str = "turn://available";

/// 回合完成事件（IM 适配器监听发回原渠道 + 前端窗口监听显示；agent C 依赖）
pub const EVENT_TURN_COMPLETED: &str = "turn://completed";

/// `turn://available` payload（D10：`context` 为给模型的 prompt 摘要**非回复**；
/// 回复文本由 claim 结果或 turn_poll 返回）
#[derive(Clone, serde::Serialize, serde::Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct TurnAvailablePayload {
    /// 复用 request_id（与 `agent://stream` 事件契约对齐）
    pub turn_id: String,
    pub session_id: String,
    /// 回合来源字符串（`TurnSource::as_wire_str()`，如 "notification:<task_id>"）
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "string | null")]
    pub context: Option<String>,
    #[ts(type = "number")]
    pub created_at: i64,
}

/// `turn://completed` payload（1d IM 回传：reply_text 经 IM 适配器发回原渠道）
#[derive(Clone, serde::Serialize, serde::Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct TurnCompletedPayload {
    pub turn_id: String,
    pub session_id: String,
    pub reply_text: String,
    pub source: String,
}

// ─── runtime 上下文压缩事件（ThreadEvent::ContextCompacted 的前端出口）───

/// 上下文压缩完成事件（runtime/compact.rs emit_all；前端按 session_id 过滤后显示压缩提示）
pub const EVENT_CONTEXT_COMPACTED: &str = "agent://context-compacted";

/// `agent://context-compacted` payload（auto/manual/pre-sampling 压缩共用）
#[derive(Clone, serde::Serialize, serde::Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct ContextCompactedPayload {
    pub session_id: String,
    pub thread_id: String,
    /// 压缩摘要字符数
    pub summary_chars: u32,
    /// 被替换归档的历史条目数
    pub replaced_items: u32,
    /// 压缩窗口序号（第几次压缩，1 起）
    pub window_number: u32,
    /// 触发原因（manual / pre_sampling / auto_context_limit）
    pub reason: String,
}

// ─── L2 GoalEngine 事件（emit_all，前端按需过滤）───

/// 拆解结果广播事件（goal_confirm 后非流式 LLM 拆解成功 → agent-space 待确认清单）
pub const EVENT_GOAL_DECOMPOSITION: &str = "goal://decomposition";

/// 目标状态变化广播事件（Active/Running/Paused/Completed/Cancelled；Paused 携带 reason）
pub const EVENT_GOAL_STATE: &str = "goal://state";
pub const EVENT_CUA_HOTKEY_STATUS: &str = "cua://hotkey-status";

// ── 媒体生成（2026-09-24 图像 / 2026-09-25 视频）──
//
// 这两个名字此前只在 Rust 侧写裸字面量、前端手抄一份，**没进这张表**。
// `scripts/event-contract.test.mjs` 的第一轮产出就把它们判红了：注册的意义正是
// 让第二侧能镜像到，绕开它等于把"事件名漂移无人可发现"这个病再养一遍（评审 R3）。

/// 一批生成物已落盘（payload 见 `media::broadcast_generated`）。
/// 前台与后台两条完成路径共用，前端据此在会话里插入 media part。
pub const EVENT_MEDIA_GENERATED: &str = "media://generated";

/// 媒体任务状态推进（视频等长任务转后台后）。载荷是 `json!` 手拼体而非导出类型，
/// 所以 `src/types/events.ts::MediaTaskProgressPayload` 仍是手写镜像——但名字出自这里。
pub const EVENT_MEDIA_TASK_PROGRESS: &str = "media://task-progress";

// ── 从各模块搬回来的三个名字（2026-09-25）──
//
// 它们此前住在 `git_history.rs` / `skill_evolution.rs` / `ai_chat/tools/float_window.rs`
// 各自的 `pub const`，功能上没坏（两侧确实对得上），但**这张表就不是唯一来源了**：
// 前端要镜像一个名字，得先全仓搜才知道它存不存在。`event-contract.test.mjs` 把这三个
// 登记成了 `rustOnly`/`feOnly` 偏差，而那条锚有一条"登记的必须仍然成立"的自检——
// 搬回来就是把这三行债销掉的唯一方式（搬完不删登记，锚会自己判红）。

/// Git 委托历史变更（前端 agent-space 历史树据此刷新）
pub const EVENT_GIT_HISTORY_CHANGED: &str = "git-history://changed";

/// 技能进化暂存区变化（审核/晋升/丢弃后广播，前端进化面板重取 staging）
pub const EVENT_EVOLUTION_CHANGED: &str = "evolution://changed";

/// 浮窗展示一条内容（`float_window` 工具下发；payload 见该模块 `FloatShowPayload`）
pub const EVENT_FLOAT_SHOW: &str = "float://show";

/// `goal://decomposition` 的单个步骤（wire：id + title）
#[derive(Clone, serde::Serialize, serde::Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct GoalDecompStepWire {
    pub id: String,
    pub title: String,
}

/// `goal://decomposition` payload
#[derive(Clone, serde::Serialize, serde::Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct GoalDecompositionPayload {
    pub goal_id: String,
    /// 用户原目标文本
    pub goal: String,
    pub steps: Vec<GoalDecompStepWire>,
}

/// `goal://state` 的 reason 结构化对象（仅 Paused 携带；pause_reason 三值类别 + message 具体原因）
#[derive(Clone, serde::Serialize, serde::Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct GoalPauseReasonPayload {
    /// "Preempted" | "UserPaused" | "FailureBlocked"
    pub pause_reason: String,
    pub message: String,
}

/// `goal://state` payload（status 为 camelCase 枚举字符串；step_id 可选，Paused/进行中携带）
/// 注意：reason 字段**不要**用 `#[ts(type = "...")]` 覆盖——ts-rs 不会为覆盖字符串里的
/// 类型名生成 import（Go 面板踩过：GoalPauseReasonPayload 未导入）。让 ts-rs 从
/// `Option<GoalPauseReasonPayload>` 推导并自动 import。
#[derive(Clone, serde::Serialize, serde::Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct GoalStatePayload {
    pub goal_id: String,
    /// GoalStatus::as_str()：Active/Running/Paused/Completed/Cancelled
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<GoalPauseReasonPayload>,
}
