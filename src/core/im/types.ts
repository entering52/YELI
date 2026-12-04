/**
 * IM 渠道类型层（2026-08-21 渠道开放化重构）：
 * - IMChannelId 为开放字符串：新平台无需改此类型，在 channels/index.ts 注册工厂即可
 * - 配置装配（凭证读取/恢复）下沉到 adapter.boot(ctx)，lifecycle 不再有平台分支
 * - 交互式登录（扫码等）抽象为 LoginCapableAdapter，lifecycle 经通用事件驱动
 */

/** 渠道标识：开放字符串（注册工厂时约定，如 'qq' / 'wechat' / 未来的 'telegram'） */
export type IMChannelId = string
export type IMChannelStatus = 'disconnected' | 'connecting' | 'connected' | 'reconnecting' | 'error'

export interface InboundIMMessage {
  channel: IMChannelId
  externalUserId: string
  externalConversationId: string
  contentType: 'text' | 'image' | 'voice' | 'file' | 'video'
  text?: string
  mediaUrl?: string
  raw: unknown
  receivedAt: number
}

/** 出站富媒体（send_sticker 的 QQ 表情）：字节 base64 直传，
 *  由适配器走平台上传链路（QQ：files → file_info → msg_type=7） */
export interface OutboundIMMedia {
  fileName: string
  dataBase64: string
}

export interface OutboundIMMessage {
  channel: IMChannelId
  externalUserId: string
  externalConversationId: string
  text?: string
  media?: OutboundIMMedia
  replyToken?: string
}

/**
 * 渠道启动上下文（lifecycle 注入到 adapter.boot）：
 * - getConfig/getSecrets：Rust 镜像的 IM 配置/凭证（既有平台）
 * - get/persist：通用配置读写（新平台按 im.<channel>.* 键约定直读直写，无需 Rust 改动）；
 *   persist 统一吞掉配置降级错误（CONFIG_UNAVAILABLE 由全局 ConfigDegradedBanner 呈现）
 */
export interface IMBootContext {
  getConfig(): Promise<ImConfig>
  getSecrets(): Promise<ImChannelSecrets>
  get<T>(key: string): Promise<T | null>
  persist(key: string, value: unknown): Promise<void>
}

/** 交互式登录（扫码等）发起后返回的登录凭据展示信息 */
export interface LoginPrompt {
  /** 展示给用户的登录提示（如二维码图片 URL） */
  promptUrl: string
  /** 轮询登录状态所需的平台载荷（如微信 qrcode token），pollLogin 时回传 */
  payload: unknown
}

/** 交互式登录单次轮询结果（渠道无关）：确认 / 需用户补充输入 / 提示已自动刷新 */
export interface LoginPollOutcome {
  confirmed: boolean
  /** 需要用户补充输入（如微信配对验证码）：lifecycle 广播 IM_LOGIN_INPUT_REQUIRED，前端经 IM_LOGIN_INPUT 提交 */
  needInput?: { hint?: string }
  /** 原提示已失效并自动刷新（如二维码过期换码）：前端需用新 promptUrl 替换展示并继续轮询 */
  refreshedPrompt?: LoginPrompt
}

export interface IMChannelAdapter {
  readonly channelId: IMChannelId
  /** 展示名（会话标题/日志用），如 'QQ' / '微信' */
  readonly label: string
  /**
   * 装配配置并启动：从 ctx 读取自身配置与凭证、恢复会话状态、拉起连接。
   * 凭证不全时返回 false（跳过启动，不算错误）；启动失败向上抛（由调用方反馈）。
   */
  boot(ctx: IMBootContext): Promise<boolean>
  stop(): Promise<void>
  getStatus(): IMChannelStatus
  onMessage(handler: (msg: InboundIMMessage) => void): void
  send(msg: OutboundIMMessage): Promise<{ ok: boolean; error?: string }>
  /** 可选：从入站消息 raw 中提取被动回复令牌（QQ 的 msg_id / 微信的 contextToken） */
  extractReplyToken?(raw: unknown): string | undefined
  /**
   * 可选：渠道已登录账号的外部用户 ID（扫码/授权登录者本人）。
   * lifecycle 在 boot 后据此自动绑定 owner（仅未绑定时，不覆盖手动配置）。
   * 新渠道实现此方法即可享受「登录即绑定 owner」，无需改 lifecycle。
   */
  getLoginAccountId?(): string | undefined
  /**
   * 可选：订阅渠道状态跃迁。渠道内部的状态变化（connecting→connected 恢复、
   * 断线→reconnecting→connected 等）经此回调上报，由 lifecycle 统一转
   * `IM_STATUS_CHANGED`——渠道不自行 emit，事件总线单一归属 lifecycle。
   * 不实现则仅命令处理器（IM_START/STOP/RESTART）事后兜底 emit，
   * 长轮询/心跳期间的内部跃迁无人知晓，设置页徽标会停在旧值。
   */
  onStatusChange?(handler: (status: IMChannelStatus) => void): void
}

/** 支持交互式登录（扫码/授权链接等）的渠道 */
export interface LoginCapableAdapter extends IMChannelAdapter {
  login(): Promise<LoginPrompt>
  pollLogin(prompt: LoginPrompt): Promise<LoginPollOutcome>
  /** 可选：提交交互式登录的补充输入（如微信配对验证码），由后续 pollLogin 轮询携带消费 */
  submitLoginInput?(input: string): void
}

export function isLoginCapable(a: IMChannelAdapter): a is LoginCapableAdapter {
  return typeof (a as LoginCapableAdapter).login === 'function'
    && typeof (a as LoginCapableAdapter).pollLogin === 'function'
}

/**
 * 按渠道字段读取 enabled（ImConfig 是 Rust 镜像的结构化类型；
 * 新平台在 Rust 侧同构追加 `<channel>: { enabled }` 字段即可被自动发现）。
 */
export function isChannelEnabled(cfg: ImConfig, channelId: IMChannelId): boolean {
  const c = (cfg as unknown as Record<string, { enabled?: boolean } | undefined>)[channelId]
  return !!c?.enabled
}

// ── Rust 类型（src-tauri/crates/yeli-core/src/im/mod.rs）：2026-11-26 起直接用 ts-rs 生成物 ──
// 此前是手工镜像，原因是 loginTime（u64）被生成成 bigint、contextTokens 被生成成可选值的索引类型；
// Rust 侧已用 `#[ts(type = ...)]` 按线格式标注，生成物与原镜像逐字段一致。
import type { QqChannelConfig } from '@bindings/QqChannelConfig'
import type { WeChatChannelConfig } from '@bindings/WeChatChannelConfig'
import type { ImConfig } from '@bindings/ImConfig'
import type { ImChannelSecrets } from '@bindings/ImChannelSecrets'
export type { QqChannelConfig, WeChatChannelConfig, ImConfig, ImChannelSecrets }
