// ProviderInfo：ts-rs 生成（2026-11-26 起）。Rust 侧三个 Option 字段加了 `#[ts(optional = nullable)]`，
// 生成为 `temperature?: number | null` 等，与原手工镜像一致。
import type { ProviderInfo } from '@bindings/ProviderInfo'
export type { ProviderInfo }

/** 设置页编辑态：ProviderInfo（含 apiKeyExists 回显）+ 明文 apiKey。
 *  不是 Rust ProviderConfig 的镜像（后者没有 apiKeyExists）；发给 Rust 时多出的字段被 serde 忽略 */
export interface ProviderConfig extends ProviderInfo {
  apiKey: string
}

export interface McpConfig {
  name: string
  command: string
  args: string[]
  env: Record<string, string> | null
  enabled: boolean
  // 镜像 Rust McpConfig.danger（DangerLevel 枚举，serde 缺省=Safe）。
  // 缺省/旧配置= safe（直执行）；仅显式 'confirm' 走 30s 前端确认门。
  danger?: 'safe' | 'confirm' | 'forbidden'
  // 工具白名单（镜像 Rust McpConfig.tools）：null/缺省 = 全量注入；
  // 数组 = 只注入名单内工具；空数组 = 显式清零。设置页编辑后写回。
  tools?: string[] | null
  isExpanded?: boolean  // UI 状态：卡片是否展开
}

export interface PersonaConfig {
  prompt: string
  /** 创造力温度——null/缺省 = 不下发该参数，由引擎默认值决定（与 ProviderInfo.temperature 同语义） */
  temperature?: number | null
}

// Live2D 模型注册项（持久化于 config 的 'yeli_models'）
export interface ModelEntry {
  id: string
  name: string
  path: string
  // 导入时的唯一目录名（app_data_dir()/models/<dir>，原名_时间戳，保证 asset URL 唯一）。
  // 删除模型时据此同步删除磁盘目录；旧版本条目可能无此字段（删除时跳过磁盘删除）。
  dir?: string
  // 来源：'builtin' = 随包内置默认模型（不可删、可恢复）；'user' 或省略 = 用户上传。
  // 为未来下载市场预留扩展位（可后续加 remoteId/version/author 等字段）。
  origin?: 'builtin' | 'user'
  defScale: number
  defX: number
  defY: number
  preview?: string
}

// 单个模型的个性化设置（持久化于 config 的 'yeli_model_setting_<id>'）
export interface ModelSetting {
  emotionMotions?: Record<string, string[]>
  /** 情绪 → 表情绑定（增强调度：表情独立通道，与动作并行） */
  emotionExpressions?: Record<string, string>
}

// TTS 语音配置项（不含 apiKey，用于前端展示，来自 Rust get_tts_info_list）
export interface TtsInfoEntry {
  id: string
  name: string
  engineType: string
  apiUrl: string
  speed: number
  voiceId?: string
  model?: string
  gptWeightPath?: string
  sovitsWeightPath?: string
  refAudioPath?: string
  promptText?: string
  promptLang?: string
  textLang?: string
  [key: string]: unknown
}

// TTS 语音配置项（持久化于 config 的 'tts.list' 含 apiKey，仅 Rust 侧完整访问）
// 索引签名用于 DynamicForm 的动态字段编辑（onUpdate/onRemove）
export interface TtsConfigEntry {
  id: string
  name: string
  engineType: string
  apiUrl: string
  speed: number
  apiKey?: string
  voiceId?: string
  gptWeightPath?: string
  sovitsWeightPath?: string
  refAudioPath?: string
  promptText?: string
  promptLang?: string
  textLang?: string
  [key: string]: unknown
}

export interface ChatRequest {
  session_id: string
  messages: ChatRequestMessage[]
  system_prompt: string
  provider: {
    id: string
    name: string
    provider: string
    baseUrl: string
    modelName: string
    apiKey: string
  }
  tools: ToolDefinition[]
  workspace_path: string
  temperature: number | null
  round: number
  /** 与 Rust ChatRequest 镜像（serde default，Rust 自动补）；前端发送可不填 */
  request_id?: string
  /** 工具集已收窄标记（Rust 侧 IM 回合设置；前端不填 = false 走全量注入） */
  tools_curated?: boolean
  /** Agent 模式：'chat' = 闲聊（Rust 侧收窄为安全工具集）；'build' = 干活全量（默认）；
   * 'pure' = 纯粹（一问一答零工具，Rust 侧清空全部工具） */
  agent_mode?: 'chat' | 'build' | 'pure'
}

export interface ChatRequestMessage {
  role: 'system' | 'user' | 'assistant'
  content: string
}

export interface ToolDefinition {
  name: string
  description: string
  input_schema: Record<string, unknown>
  output_schema?: Record<string, unknown>
  /** Rust 侧 serde default=Confirm；memory/history 必须显式传 'safe' 否则触发确认弹窗 */
  danger_level?: 'safe' | 'confirm' | 'forbidden'
}

// OpenAI 风格的函数工具声明（委托工具 / memory / history 均为此形状）
export interface FunctionToolDef {
  type: 'function'
  function: {
    name: string
    description: string
    parameters: Record<string, unknown>
  }
}

/** Rust YeliStreamEvent 镜像（wire 扁平，无 request_id——Rust 侧 StreamEventEnvelope flatten 补齐） */
export type StreamEventInner =
  | { type: 'TextStart' }
  | { type: 'TextDelta'; content: string }
  | { type: 'TextEnd' }
  | { type: 'ReasoningStart' }
  | { type: 'ReasoningDelta'; content: string }
  | { type: 'ReasoningEnd' }
  | { type: 'Emotion'; emotion: string; intensity: number }
  | { type: 'ToolInputStart'; tool_call_id: string; name: string }
  | { type: 'ToolInputDelta'; tool_call_id: string; delta: string }
  | { type: 'ToolCall'; tool_call_id: string; name: string; args: string }
  | { type: 'ToolResult'; tool_call_id: string; name: string; result_type: string; result_value: string }
  | { type: 'ToolError'; tool_call_id: string; name: string; error: string }
  | { type: 'DelegateRequest'; task_id: string; name: string; args: string }
  | { type: 'Usage'; input_tokens: number; output_tokens: number; reasoning_tokens?: number; cache_read_tokens?: number; cache_write_tokens?: number }
  | { type: 'Error'; code: string; message: string; retryable: boolean }
  | { type: 'RetryStatus'; seq: number; turn_id: string; attempt: number; max_retries: number; message: string }
  | { type: 'Finish'; finish_reason: string }

/** B1: EVENT.STREAM payload — 与 Rust StreamEventEnvelope（serde flatten）镜像：事件 + request_id 平铺 */
export type StreamEvent = StreamEventInner & { request_id?: string }

/** 思考过程显示方式（三态合一，2026-08-16 替代旧 chat.showThinking + chat.autoExpandThinking
 *  两开关的语义重叠）：hidden=不渲染思考块；collapsed=渲染但默认收起；expanded=渲染且默认展开 */
export type ThinkingDisplay = 'hidden' | 'collapsed' | 'expanded'
