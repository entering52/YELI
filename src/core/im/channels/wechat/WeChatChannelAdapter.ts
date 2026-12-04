import type { IMBootContext, InboundIMMessage, OutboundIMMessage, IMChannelStatus, LoginCapableAdapter, LoginPollOutcome, LoginPrompt } from '../../types'
import { MessageDeduplicator } from '../../messageDeduplicator'
import { ILinkClient } from './ilinkClient'
import { emit } from '@tauri-apps/api/event'
import { EVENT } from '@/types/events'
import { sanitizeLog } from '../../sanitize'

/** 二维码自动换码预算（官方 MAX_QR_REFRESH_COUNT：expired / verify_code_blocked 共享计数） */
const QR_REFRESH_BUDGET = 3

export class WeChatChannelAdapter implements LoginCapableAdapter {
  readonly channelId = 'wechat' as const
  readonly label = '微信'
  readonly client: ILinkClient
  private handler: ((msg: InboundIMMessage) => void) | null = null
  private polling = false
  private _status: IMChannelStatus = 'disconnected'
  private generation = 0
  private deduplicator = new MessageDeduplicator()
  private retryCount = 0
  private readonly sessionMaxRetries = 3
  /** 本轮登录的换码次数（login() 发起新一轮时归零） */
  private qrRefreshCount = 0
  /** 已登录账号的外部用户 ID（扫码者本人）：boot 恢复 / confirmed 时更新，供 lifecycle 自动绑定 owner */
  private loginAccountId: string | undefined
  /** boot 注入的配置上下文：凭据/游标/context_tokens 的持久化经此完成（登录能力内化） */
  private ctx: IMBootContext | null = null
  /** 状态跃迁订阅者（lifecycle 注入）：统一转 IM_STATUS_CHANGED */
  private statusHandler: ((status: IMChannelStatus) => void) | null = null

  constructor(client?: ILinkClient) {
    this.client = client ?? new ILinkClient()
  }

  async boot(ctx: IMBootContext): Promise<boolean> {
    this.ctx = ctx
    const [cfg, sec] = await Promise.all([ctx.getConfig(), ctx.getSecrets()])
    // Restore persisted credentials
    const botToken = sec.wechatBotToken
    const botId = cfg.wechat.botId
    const userId = cfg.wechat.userId
    // B7 前端防御：旧会话/Rust 未回传时 sec.wechatSyncBuf 可能为 undefined，
    // 必须归为 ''（等价空游标），否则 setSyncBuf(undefined) 会把 client.updatesBuf
    // 覆盖成 undefined → 增量续拉时 get_updates_buf 被 JSON.stringify 丢弃，
    // 游标丢失/重复拉取。
    const syncBuf = sec.wechatSyncBuf ?? ''
    if (botToken && botId && userId) {
      // baseurl 持久化恢复（官方：confirmed 返回的 baseurl 可能为 IDC 域名，须沿用而非硬编码）
      const baseUrl = sec.wechatBaseUrl || 'https://ilinkai.weixin.qq.com'
      this.client.setCredentials({ token: botToken, botId, userId, baseUrl })
      this.client.setSyncBuf(syncBuf)
      // context_token 按用户缓存恢复（重启后未触发新入站消息前，出站兜底仍可路由）
      this.client.setContextTokens(sec.wechatContextTokens)
      this.loginAccountId = userId
    }
    // 持久化接线（persist 内部已吞配置降级错误）：游标 / context_tokens / 凭据
    this.client.setOnSyncBufUpdated((buf) => {
      void this.ctx?.persist('im.wechat.syncBuf', buf)
    })
    this.client.setOnContextTokensUpdated((tokens) => {
      void this.ctx?.persist('im.wechat.contextTokens', tokens)
    })
    this.client.setOnCredentialsUpdated((creds) => {
      void this.ctx?.persist('im.wechat.botToken', creds.token)
      void this.ctx?.persist('im.wechat.botId', creds.botId)
      void this.ctx?.persist('im.wechat.userId', creds.userId)
      void this.ctx?.persist('im.wechat.baseUrl', creds.baseUrl)
    })

    // 微信无预置凭证要求（扫码登录按需补齐）：恒启动轮询，未登录时自旋等待
    this.generation++
    this.retryCount = 0 // 新会话新额度：stop→boot 不累积上次的过期重试计数
    this.setStatus(this.client.isLoggedIn() ? 'connected' : 'connecting')
    this.polling = true
    this.pollLoop()
    return true
  }

  /** LoginCapableAdapter：发起扫码登录，返回二维码提示（promptUrl）+ 轮询载荷（qrcode token） */
  async login(): Promise<LoginPrompt> {
    this.qrRefreshCount = 0
    const { qrcodeUrl, qrcode } = await this.client.login()
    return { promptUrl: qrcodeUrl, payload: qrcode }
  }

  /** LoginCapableAdapter：轮询扫码状态（官方状态机）；确认后凭据/登录时间经 boot ctx 持久化（内化，lifecycle 无感知） */
  async pollLogin(prompt: LoginPrompt): Promise<LoginPollOutcome> {
    const qrcode = typeof prompt.payload === 'string' ? prompt.payload : ''
    const result = await this.client.pollQrCode(qrcode)
    switch (result.status) {
      case 'confirmed':
        await this.ctx?.persist('im.wechat.loginTime', Date.now())
        this.loginAccountId = result.credentials.userId
        return { confirmed: true }
      case 'binded_redirect':
        // 该微信号已绑定本应用：本地凭证仍有效则直接视为登录成功（无需重新扫码）
        if (this.client.isLoggedIn()) return { confirmed: true }
        throw new Error('微信账号已绑定过，但本地凭证缺失：请重新扫码')
      case 'expired':
      case 'verify_code_blocked': {
        // 换码：二维码过期 / 验证码错误次数超限（共享预算，与官方一致）
        if (this.qrRefreshCount >= QR_REFRESH_BUDGET) {
          throw new Error('二维码多次失效，请重新发起登录')
        }
        this.qrRefreshCount++
        const { qrcodeUrl, qrcode: newQr } = await this.client.login()
        return { confirmed: false, refreshedPrompt: { promptUrl: qrcodeUrl, payload: newQr } }
      }
      case 'need_verifycode':
        return { confirmed: false, needInput: { hint: result.verifyTip || '请输入手机微信上显示的配对验证码' } }
      case 'scaned':
      case 'scaned_but_redirect':
      case 'wait':
      default:
        return { confirmed: false }
    }
  }

  /** LoginCapableAdapter：提交配对验证码（手机微信上显示的数字），由下一次 pollLogin 轮询携带 */
  submitLoginInput(input: string): void {
    this.client.submitVerifyCode(input)
  }

  /** 已登录账号的外部用户 ID（扫码者本人）：lifecycle 据此自动绑定 owner */
  getLoginAccountId(): string | undefined {
    return this.loginAccountId
  }

  /** 微信被动回复令牌：入站消息 raw（ILinkMessage）携带 contextToken */
  extractReplyToken(raw: unknown): string | undefined {
    const m = raw as { contextToken?: unknown } | null
    return typeof m === 'object' && m !== null && typeof m.contextToken === 'string' ? m.contextToken : undefined
  }

  private async pollLoop(): Promise<void> {
    const gen = this.generation
    let failCount = 0
    let cleanupCounter = 0

    while (this.polling && this.generation === gen) {
      if (!this.client.isLoggedIn()) {
        failCount++
        const delay = Math.min(1000 * Math.pow(2, Math.min(failCount - 1, 5)), 30000)
        await new Promise(r => setTimeout(r, delay))
        continue
      }

      failCount = 0

      try {
        const messages = await this.client.getUpdates()
        if (this._status === 'connecting' || this._status === 'reconnecting') {
          this.setStatus('connected')
        }
        this.retryCount = 0
        for (const msg of messages) {
          if (msg.messageType !== 1) continue
          if (this.deduplicator.isDuplicate({ msg_id: String(msg.messageId), item_list: [] })) continue
          // 官方 bodyFromItemList 语义：语音转文字/引用消息也能取到文本；
          // 提取后仍为空（纯图片/文件等无转写媒体）的消息跳过，不投递空文本
          if (!msg.text) continue
          this.handler?.({
            channel: 'wechat',
            externalUserId: msg.fromUserId,
            externalConversationId: msg.fromUserId,
            contentType: 'text',
            text: msg.text,
            raw: msg,
            receivedAt: msg.createTimeMs || Date.now()
          })
        }
        // Periodic deduplicator cleanup (every ~60 poll cycles ≈ 60 minutes long-poll)
        cleanupCounter++
        if (cleanupCounter >= 60) {
          cleanupCounter = 0
          this.deduplicator.cleanup()
        }
        // 官方 monitor 行为：响应后立即续拉（真实服务端 hold ~35s 控制节奏）。
        // 仅对「瞬时返回且无消息」的空响应加 1s 停顿：真实长轮询不会瞬时空返，
        // 该场景意味着服务端未 hold（异常/降级），立即重发会忙自旋；有消息时不
        // 停顿，保证连续消息的低延迟排空。
        if (messages.length === 0) {
          await new Promise(r => setTimeout(r, 1000))
        }
      } catch (e) {
        const err = String(e)
        if (err.includes('SESSION_EXPIRED')) {
          // 响应式过期（服务器 ret/errcode -14 为唯一真相源，无 24h 定时假设）：
          // 先清理内存会话 + 持久化凭证/游标/context_tokens（防止重启复活已死 token
          // 再白烧一次重试额度），再按额度拉起重新扫码。
          await this.clearPersistedSession()
          this.client.clearSession()
          this.retryCount++
          if (this.retryCount > this.sessionMaxRetries) {
            this.setStatus('error')
            this.polling = false
            break
          }
          this.setStatus('reconnecting')
          emit(EVENT.IM_LOGIN_REQUIRED, { channel: 'wechat', reason: 'session-expired' })
          const backoff = Math.min(5000 * Math.pow(2, this.retryCount - 1), 60000)
          await new Promise(r => setTimeout(r, backoff))
          continue
        } else if (err.includes('rate_limited') || err.includes('API_ERROR')) {
          const delay = Math.min(1000 * Math.pow(2, Math.min(failCount, 5)), 30000)
          await new Promise(r => setTimeout(r, delay))
          failCount++
        } else {
          console.error('[wechat-adapter] Unexpected poll error:', sanitizeLog(err))
          const delay = Math.min(1000 * Math.pow(2, Math.min(failCount, 5)), 30000)
          await new Promise(r => setTimeout(r, delay))
          failCount++
        }
      }
    }
  }

  /** 会话过期后的持久化清理：服务器已判死的 token/游标/context_tokens 不得在重启后复活 */
  private async clearPersistedSession(): Promise<void> {
    this.loginAccountId = undefined
    await this.ctx?.persist('im.wechat.botToken', '')
    await this.ctx?.persist('im.wechat.botId', '')
    await this.ctx?.persist('im.wechat.userId', '')
    await this.ctx?.persist('im.wechat.loginTime', 0)
    await this.ctx?.persist('im.wechat.syncBuf', '')
    await this.ctx?.persist('im.wechat.contextTokens', {})
    await this.ctx?.persist('im.wechat.baseUrl', null)
  }

  async stop(): Promise<void> {
    // 静默停止（不清理凭证/不触发重登）：stop 是用户主动关闭渠道，
    // 会话状态交由下次 boot 恢复或服务器 -14 判定
    this.polling = false
    this.setStatus('disconnected')
  }

  getStatus(): IMChannelStatus {
    if (this._status === 'connecting' || this._status === 'reconnecting') return this._status
    if (!this.client.isLoggedIn()) return 'disconnected'
    return this._status
  }

  /**
   * 状态跃迁唯一出口：赋值 + 通知订阅者（仅在实际变化时，避免长轮询每轮重复广播）。
   * 通知的是跃迁目标值而非 getStatus() 派生值——错误/重连分支已 clearSession，
   * 派生值会退化成 'disconnected'，丢掉「异常/重连中」语义。
   */
  private setStatus(next: IMChannelStatus): void {
    if (this._status === next) return
    this._status = next
    this.statusHandler?.(next)
  }

  /** 状态跃迁订阅（lifecycle 注入）：connecting→connected 恢复、断线重连等内部跃迁由此上报 */
  onStatusChange(handler: (status: IMChannelStatus) => void): void {
    this.statusHandler = handler
  }

  onMessage(handler: (msg: InboundIMMessage) => void): void {
    this.handler = handler
  }

  async send(msg: OutboundIMMessage): Promise<{ ok: boolean; error?: string }> {
    // externalUserId already includes @im.wechat suffix from iLink API
    // replyToken 缺省时 client 内部回填该用户最近入站 context_token（contextTokenStore）
    // SESSION_EXPIRED 不在此重试：会话已死，重试必然失败；
    // pollLoop 检测 -14 后统一清理会话并拉起重新扫码
    return await this.client.sendMessage(msg.externalUserId, msg.text || '', msg.replyToken || '')
  }
}
