import type { AgentStatePayload } from '@bindings/AgentStatePayload'
import type { AgentProgressPayload } from '@bindings/AgentProgressPayload'
import type { ConfigChangedPayload } from '@bindings/ConfigChangedPayload'
import type { ToolConfirmRequiredPayload } from '@bindings/ToolConfirmRequiredPayload'
import type { TodoChangedPayload } from '@bindings/TodoChangedPayload'
import type { EmbeddingStatusResponse } from '@bindings/EmbeddingStatusResponse'
import type { ReembedProgressPayload } from '@bindings/ReembedProgressPayload'
import type { EmbedderStatusPayload } from '@bindings/EmbedderStatusPayload'
import type { GoalDecompositionPayload } from '@bindings/GoalDecompositionPayload'
import type { GoalStatePayload } from '@bindings/GoalStatePayload'
import type { ContextCompactedPayload } from '@bindings/ContextCompactedPayload'
import type { MediaAsset } from '@/core/chatFlow'

export type { AgentStatePayload, AgentProgressPayload, ConfigChangedPayload, ToolConfirmRequiredPayload, TodoChangedPayload, EmbeddingStatusResponse, ReembedProgressPayload, EmbedderStatusPayload, GoalDecompositionPayload, GoalStatePayload, ContextCompactedPayload }

/** tool://confirm-resolved payload（镜像 Rust ToolConfirmResolvedPayload，camelCase） */
export interface ToolConfirmResolvedPayload {
  toolCallId: string
  /** 最终裁决：true=允许 / false=拒绝或超时 */
  approved: boolean
  /** 解决路径：answered（用户应答）/ timeout（30s 超时按拒绝处理） */
  reason: 'answered' | 'timeout' | string
}

// 事件名称常量 (镜像 Rust events.rs) — 全部使用 域://动作 格式
export const EVENT = {
  AGENT_STATE: 'agent://state',
  /** Agent 任务进度（步骤/工具级，payload AgentProgressPayload）——聊天室进度条/agent-space 面板 */
  AGENT_PROGRESS: 'agent://progress',
  /** 上下文压缩完成（payload ContextCompactedPayload）——聊天室状态卡压缩提示（按 session_id 过滤，6s 自动消隐） */
  CONTEXT_COMPACTED: 'agent://context-compacted',
  CONFIG_CHANGED: 'config://changed',
  STREAM: 'agent://stream',
  /** 1c：新回合可用广播（payload TurnAvailablePayload，camelCase）——前端按 session_id 过滤后 claim_turn 认领渲染 */
  TURN_AVAILABLE: 'turn://available',
  /** 1d：SessionLoop 单回合完成广播（payload TurnCompletedPayload，camelCase）——IM 适配器据此把回复发回原渠道 */
  TURN_COMPLETED: 'turn://completed',
  /** 媒体生成/编辑落盘完成（payload MediaGeneratedPayload，camelCase）——聊天室把当批资产
   *  作为一个 media part 追加到当前 assistant 回合（Rust 侧文本信封是兜底，事件才是渲染源） */
  MEDIA_GENERATED: 'media://generated',
  /** send_sticker 的 chat 通道（payload StickerChatPayload，camelCase）——表情消息已由 Rust 落库，
   *  聊天室按 sessionId 匹配后追加独立表情气泡（不依赖 LLM 把 markdown 照抄进正文） */
  STICKER_CHAT: 'sticker://chat',
  /** 媒体任务状态推进（payload MediaTaskProgressPayload，camelCase）——长任务
   *  （视频）转后台后的进度/终态广播。Rust 侧 emit 点在 media/video.rs::emit_progress，
   *  刻意不是 ts-rs 生成的类型：载荷是手拼 JSON，字段与 MediaTask 的 camelCase 形态对齐 */
  MEDIA_TASK_PROGRESS: 'media://task-progress',
  BROADCAST_LOG: 'system://log',
  HISTORY_UPDATED: 'memory://history-updated',
  GLOBAL_MOUSE_MOVE: 'input://mouse-move',
  MOUSE_MOVE_TOGGLE: 'input://mouse-move-toggle',
  EMOTION_TRIGGER: 'agent://emotion-motion',
  /** LLM 身体表达工具（live2d_act / speak）→ 前端落地（payload BodyActPayload，见 composables/useBodyAct.ts） */
  BODY_ACT: 'agent://body-act',
  MODEL_CHANGED: 'live2d://model-changed',
  MODEL_LOADED: 'live2d://model-loaded',
  MODEL_LOAD_ERROR: 'live2d://model-load-error',
  /** 双通道表情预设切换（payload ExpressionEventPayload）——face/gesture 独立通道 */
  LIVE2D_EXPRESSION: 'live2d://expression',
  SESSION_CHANGED: 'session://changed',
  STATS_UPDATE: 'stats://update',
  CLEAR_LOGS: 'console://clear-logs',
  REQUEST_CURRENT_MOTIONS: 'motion://request-current',
  REPLY_CURRENT_MOTIONS: 'motion://reply-current',
  DESKPET_CHAT_MESSAGE: 'deskpet://chat-message',
  IM_MESSAGE: 'im://message',
  IM_STATUS_CHANGED: 'im://status-changed',
  /** im_send 工具主动发送请求（Rust → hub IMLifecycle）：payload ImSendRequestPayload，
   *  前端调 adapter.send() 后经 im_send_result 命令回执（requestId 配对） */
  IM_SEND_REQUEST: 'im://send-request',
  IM_START: 'im://start',
  IM_STOP: 'im://stop',
  IM_RESTART: 'im://restart',
  IM_REQUEST_STATUS: 'im://request-status',
  /** 通用交互式登录（2026-08-21 渠道开放化）：settings ↔ lifecycle ↔ adapter，渠道无关。
   *  payload 均携带 { channel }；支持扫码/授权链接的 adapter 实现 LoginCapableAdapter 即可接入 */
  IM_LOGIN: 'im://login',
  IM_LOGIN_POLL: 'im://login-poll',
  IM_LOGIN_CANCEL: 'im://login-cancel',
  IM_LOGIN_PROMPT: 'im://login-prompt',
  IM_LOGIN_RESULT: 'im://login-result',
  IM_LOGIN_FAIL: 'im://login-fail',
  /** adapter 主动请求重新登录（如微信会话过期）：lifecycle 收到后自动拉起登录流程 */
  IM_LOGIN_REQUIRED: 'im://login-required',
  /** 登录流程需要用户补充输入（如微信配对验证码）：payload { channel, hint } */
  IM_LOGIN_INPUT_REQUIRED: 'im://login-input-required',
  /** settings 提交登录补充输入（验证码等）：payload { channel, input }，adapter 经 submitLoginInput 消费 */
  IM_LOGIN_INPUT: 'im://login-input',
  /** 主人配对（2026-11-02 IM 接入安全加固）：router 对未绑定渠道的入站消息发出配对码挑战后广播
   *  payload { channel, externalUserId, expiresAt }，设置页「主人配对」卡片据此出现。
   *  单用户口径：配对码只用于确认"这就是主人本人"，不产生新用户 */
  IM_PAIRING_PENDING: 'im://pairing-pending',
  /** settings 提交配对码：payload { channel, code }，lifecycle 校验并绑定 owner */
  IM_PAIRING_CONFIRM: 'im://pairing-confirm',
  /** 配对结果：payload { channel, ok, externalUserId, error }（ok 时 externalUserId 为新绑定的主人 ID） */
  IM_PAIRING_RESULT: 'im://pairing-result',
  TASK_STATUS: 'orchestrator://task-status-changed',
  TASK_PROGRESS: 'orchestrator://task-progress',
  /** 委托实时记录流（payload TaskTranscriptEvent）：文本增量/工具调用/原生会话绑定 */
  TASK_TRANSCRIPT: 'orchestrator://task-transcript',
  /** 委托会话档案变化（payload DelegationSessionRecord）：受理/原生绑定/终态 */
  TASK_SESSION: 'orchestrator://task-session',
  TASK_VIEW: 'orchestrator://task-view',
  TASK_VIEW_RESULT: 'orchestrator://task-view-result',
  /** 环境感知快照变化（payload EnvSnapshotPayload，camelCase）——具身智能阶段 2；
   *  Rust env-sampler 30s tick diff 后广播，前端 StatusBar 等消费 */
  ENV_CHANGED: 'env://changed',
  TODO_CHANGED: 'todo://changed',
  /** L2：目标拆解结果（payload GoalDecompositionPayload）——agent-space 待确认清单 */
  GOAL_DECOMPOSITION: 'goal://decomposition',
  /** L2：目标状态变化（payload GoalStatePayload）——暂停/恢复/取消按钮驱动 */
  GOAL_STATE: 'goal://state',
  /** 电脑操作急停请求已收到，不代表执行器已停止；消费者重新查询只读状态。 */
  CUA_EMERGENCY: 'cua://emergency',
  /** 急停热键注册状态变化；实际可用性以 cua_emergency_status 查询为准。 */
  CUA_HOTKEY_STATUS: 'cua://hotkey-status',
  APP_SHUTDOWN: 'app://shutdown',
  OPEN_SETTINGS: 'app://open-settings',
  TOGGLE_MUTE: 'app://toggle-mute',
  TOGGLE_ALWAYS_ON_TOP: 'app://toggle-always-on-top',
  TOOL_CONFIRM_REQUIRED: 'tool://confirm-required',
  /** 确认已解决回播（应答/超时）——各窗口 ToolConfirmPopup 按 toolCallId 匹配后清空本地 pending */
  TOOL_CONFIRM_RESOLVED: 'tool://confirm-resolved',
  DPI_CHANGED: 'system://dpi-changed',
  ANIMA_REEMBED_PROGRESS: 'anima://reembed-progress',
  ANIMA_EMBEDDER_STATUS: 'anima://embedder-status',
  ANIMA_GRAPH_ACTIVATION: 'anima://graph-activation',
  ANIMA_GRAPH_CHANGED: 'anima://graph-changed',
  /** 姿态事件（心境/亲密度/精力 → Live2D 姿态层；payload PosturePayload，5s 采样、变化或 15s 心跳） */
  ANIMA_POSTURE: 'anima://posture',
  ANIMA_MEMORY_REVOKED: 'anima://memory-revoked',
  /** 记忆修订（v1.6 矛盾→修订链路 L2 落地后广播，payload MemoryRevisedPayload，camelCase）
   *  —— 与 ANIMA_MEMORY_REVOKED 同属「记忆免疫」事件；被遗忘权面板据此失效重取列表 */
  ANIMA_MEMORY_REVISED: 'anima://memory-revised',
  ANIMA_RELATION_CHANGED: 'anima://relation-changed',
  SHELL_STDOUT: 'shell://stdout',
  SHELL_STDERR: 'shell://stderr',
  SHELL_ERROR: 'shell://error',
  SHELL_CLOSE: 'shell://close',
  /** show_float 工具浮窗显示（payload FloatShowPayload）——float-overlay 窗口渲染 */
  FLOAT_SHOW: 'float://show',
  /** Git 委托历史变更（Rust git_history.rs 落盘后广播）——agent-space 历史树刷新 */
  GIT_HISTORY_CHANGED: 'git-history://changed',
  /** 技能进化暂存区变化（harvest/adopt/discard 后广播）——进化面板重取 staging */
  EVOLUTION_CHANGED: 'evolution://changed',
  /** 插件状态变化（安装/启停/装卸，payload { id }）——PluginManagerView 刷新 */
  PLUGIN_CHANGED: 'plugin://changed',
  /** 插件后端进程日志行（payload { pluginId, line }）——插件日志面板 */
  PLUGIN_LOG: 'plugin://log',
  /** PTY 终端输出流（payload { id, data }）——TerminalPanel 按会话 id 过滤写入 */
  TERMINAL_OUTPUT: 'terminal://output',
  /** PTY 终端进程退出（payload { id, exitCode }）——TerminalPanel 标记会话结束
   *  ⚠️ 线格式是 camel：Rust 侧 `pty.rs` 用 `json!({ "id":…, "exitCode":… })` 手写 key */
  TERMINAL_EXIT: 'terminal://exit',
  /** A2A 服务状态变化（payload { running, port, error, bind, listensOn, tokenSet }）
   *  ——A2aSettings 刷新运行状态与可达性文案 */
  A2A_STATUS_CHANGED: 'a2a://status-changed',
} as const

export type { TaskViewRequest } from '@bindings/TaskViewRequest'
export type { TaskViewResult } from '@bindings/TaskViewResult'

/** a2a://status-changed payload（镜像 Rust a2a/mod.rs emit_status，camelCase） */
export interface A2aStatusPayload {
  running: boolean
  port: number
  error: string
  /** 'lan' | 'loopback'；accept loop 意外退出时的广播可能缺省 */
  bind?: string
  /** 实际绑定地址（'0.0.0.0' | '127.0.0.1'）——UI 不得再自己猜 localhost */
  listensOn?: string
  /** 令牌是否已设置（**不含令牌值**） */
  tokenSet?: boolean
}

/** env://changed payload（镜像 Rust EnvSnapshot，camelCase）
 *  感知源独立降级——各字段 null = 未启用/采样失败；
 *  contextKind / category / sessionDurationSecs / fullscreenRatio / blocked 为 PR-6 新增
 *  （活动层产出；后端 ts-rs 绑定里时间类字段是 bigint，这里按实际 JSON 用 number） */
export interface EnvSnapshotPayload {
  /** 距上次键鼠输入秒数（L0） */
  idleSecs: number | null
  /** 前台应用进程名（L1） */
  fgApp: string | null
  /** 前台窗口标题（title_mode=app_and_title 且未命中隐私名单时） */
  fgTitle: string | null
  /** 隐私名单命中（标题被遮蔽） */
  fgSensitive: boolean
  /** 前台应用持续秒数（专注时长） */
  fgSecs: number | null
  /** true = 使用电池 */
  onBattery: boolean | null
  /** 锁屏态（L0，PR4）：true = 已锁屏；null = 查询失败/无权限 */
  locked: boolean | null
  /** 屏幕视觉摘要（L2，PR3）：定时截屏 → VLM 一句话概括；仅保留最近 1 条 */
  screenSummary: string | null
  /** 采样时刻（epoch 秒） */
  sampledAt: number
  /** 当前上下文态（PR-6）：idle/away/locked/working/programming/gaming/browsing/
   *  creating/communicating/media/unknown；null = 活动层尚未产出首轮 */
  contextKind: string | null
  /** 前台应用类别（PR-6）：working/programming/creating/communicating/browsing/
   *  media/gaming/other；null = L1 未启用或表外。仅供归因，不参与任何访问控制 */
  category: string | null
  /** 当前活动会话已持续秒数（PR-6）；null = 无进行中会话 */
  sessionDurationSecs: number | null
  /** 前台窗口几何全屏占比 [0,1]（PR-6） */
  fullscreenRatio: number
  /** 此刻是否命中硬否决（PR-6）：true = 不该打扰（游戏/全屏/演示/会议/影音），
   *  前端据此显示「忙碌中」——**不是**访问控制，真门禁在 Rust 侧 */
  blocked: boolean
}

/** plugin://changed payload（镜像 Rust manager.rs emit，camelCase） */
export interface PluginChangedPayload {
  id: string
}

/** plugin://log payload（镜像 Rust manager.rs emit，camelCase） */
export interface PluginLogPayload {
  pluginId: string
  line: string
}

/** terminal://output payload（镜像 Rust pty.rs emit，camelCase） */
export interface TerminalOutputPayload {
  id: string
  data: string
}

/** terminal://exit payload（exitCode null = 非正常退出/无法获取） */
export interface TerminalExitPayload {
  id: string
  exitCode: number | null
}

/** float://show payload（镜像 Rust FloatShowPayload，camelCase） */
export interface FloatShowPayload {
  content: string
  /** notice | conversation | workspace | presence | sticker */
  style: string
  /** 显示秒数（到点前端 hide 窗口；Rust 侧兜底同样隐藏） */
  durationSecs: number
  /** 当前全局主题（仅 dark/light；旧值由主题归一化为 dark）：浮窗窗口未走 initTheme，
   *  前端据此把主题类补挂到 documentElement，颜色跟随全局 token 联动 */
  theme: string
  /** 表情包静态路径（仅 send_sticker，如 /stickers/s17.png；其余样式缺省） */
  image?: string
}

/** turn://completed payload（1d IM 迁移）——ts-rs 生成，`source` 恒在（Rust 侧是 String，不是 Option） */
export type { TurnCompletedPayload } from '@bindings/TurnCompletedPayload'

/** media://generated payload（镜像 Rust media::broadcast_generated，camelCase）。
 *  资产形状与 media part 的模型同源（MediaAsset）——事件即数据，前端不再回查尺寸/类型 */
export interface MediaGeneratedPayload {
  capability: string
  assets: MediaAsset[]
}

/** sticker://chat payload（镜像 Rust sticker.rs chat 执行臂的手拼 JSON，camelCase）。
 *  entryId = chat_history 行 rowid（落库失败为 null，前端仍追加内存条目） */
export interface StickerChatPayload {
  sessionId: string
  entryId: number | null
  placement?: { turnId: string; afterToolId: string }
  label: string
  /** 内置 = `/stickers/<file>` 同源静态；用户表情 = 绝对路径（渲染时 convertFileSrc） */
  url: string
  userAdded: boolean
}

/** 媒体任务状态：**由 codegen 提供**（源 `media/task.rs`，`@bindings/TaskStatus`），
 *  不再手抄——本仓库已经因为"前端对着过期副本做类型检查"漂移过一轮 */
import type { TaskStatus as MediaTaskStatus } from '@bindings/TaskStatus'
export type { MediaTaskStatus }

/** media://task-progress payload（镜像 Rust media/video.rs::emit_progress 的
 *  `json!` 手拼体——该载荷不是导出的 Rust 类型，所以这里必须是手写镜像；
 *  但 `status` 的取值域用的是生成类型，两侧不会各自漂移） */
export interface MediaTaskProgressPayload {
  taskId: string
  status: MediaTaskStatus
  /** 0-100；供应商不给进度时是 null —— UI 必须显示不确定态，不得当 0% 画 */
  progress: number | null
  sessionId: string
  /** 卡片标题要用：事件先于任何一次 RPC 拉取到达，只给 taskId 就只能现编一个标题 */
  capability: string
  model: string
}
