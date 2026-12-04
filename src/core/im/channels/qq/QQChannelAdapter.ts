import { fetch } from '@/core/http'
import type { IMBootContext, IMChannelAdapter, InboundIMMessage, OutboundIMMessage, IMChannelStatus } from '../../types'
import { QQGateway, type QQGatewayStatus } from './gateway'
import { MessageDeduplicator } from '../../messageDeduplicator'
import { sanitizeLog } from '../../sanitize'

const QQ_INTENTS = {
  GUILDS: 1 << 0,
  C2C_GROUP_AT_MESSAGES: 1 << 25,
}

const INTENTS_C2C = QQ_INTENTS.GUILDS | QQ_INTENTS.C2C_GROUP_AT_MESSAGES

/** 每 N 条消息做一次去重表清理（防无限增长，1h 滚动窗口） */
const DEDUP_CLEANUP_EVERY = 100

/**
 * QQGatewayStatus → IMChannelStatus：'resuming'（恢复既有会话）归入 reconnecting。
 * 原实现用 `as IMChannelStatus` 强转把联合类型外的值放行给 UI，而 STATUS_LABELS
 * 与 .im-status.* 样式只覆盖五态 —— 归一化后类型与展示口径一致。
 */
function toChannelStatus(s: QQGatewayStatus): IMChannelStatus {
  return s === 'resuming' ? 'reconnecting' : s
}

export class QQChannelAdapter implements IMChannelAdapter {
  readonly channelId = 'qq' as const
  readonly label = 'QQ'
  private gateway = new QQGateway()
  private handler: ((msg: InboundIMMessage) => void) | null = null
  private accessToken: string = ''
  private baseUrl: string = 'https://api.sgroup.qq.com'
  private tokenRefreshTimer: ReturnType<typeof setInterval> | null = null
  // Cache credentials for refreshToken — boot 时装配一次，避免重复读配置
  private cachedAppId: string = ''
  private cachedAppSecret: string = ''
  private deduplicator = new MessageDeduplicator()
  private msgCounter = 0

  private buildSendBody(content: string, msgKey?: string): object {
    return {
      content,
      msg_type: 0,
      msg_id: msgKey || undefined
    }
  }

  private buildHeaders(): Record<string, string> {
    return {
      'Content-Type': 'application/json',
      'Authorization': `QQBot ${this.accessToken}`
    }
  }

  async boot(ctx: IMBootContext): Promise<boolean> {
    const [cfg, sec] = await Promise.all([ctx.getConfig(), ctx.getSecrets()])
    const appId = cfg.qq.appId
    const appSecret = sec.qqAppSecret
    const sandbox = cfg.qq.sandbox
    if (!appId || !appSecret) return false // 凭证不全：跳过启动（不算错误）

    this.deduplicator.reset()
    this.cachedAppId = appId
    this.cachedAppSecret = appSecret
    this.baseUrl = sandbox ? 'https://sandbox.api.sgroup.qq.com' : 'https://api.sgroup.qq.com'
    console.log(`[im-qq] Starting, sandbox=${!!sandbox}, baseUrl=${this.baseUrl}`)

    const tokenRes = await fetch('https://bots.qq.com/app/getAppAccessToken', {
      method: 'POST',
      body: JSON.stringify({ appId, clientSecret: appSecret }),
      headers: { 'Content-Type': 'application/json' },
      signal: AbortSignal.timeout(15000)
    })
    if (!tokenRes.ok) {
      const errBody = await tokenRes.text().catch(() => '(无响应体)')
      throw new Error(`获取 QQ AccessToken 失败 HTTP ${tokenRes.status}: ${sanitizeLog(errBody)}`)
    }
    const data = await tokenRes.json().catch(e => {
      throw new Error(`解析 QQ AccessToken 响应失败: ${sanitizeLog(e)}`)
    })
    this.accessToken = data.access_token
    if (!this.accessToken) {
      const errDetail = JSON.stringify(data)
      console.error(`[im-qq] Failed to get access token: ${sanitizeLog(errDetail)}`)
      throw new Error(`Failed to get QQ access token: ${errDetail}`)
    }
    console.log(`[im-qq] Access token obtained, expires_in=${data.expires_in}`)

    this.gateway.onMessage((event) => {
      if (event.op !== 0 || event.t !== 'C2C_MESSAGE_CREATE') return
      const d = event.d as { author: { user_openid: string }; content: string; msg_id?: string }
      // 网关重连/resume 会重投同一条消息：按 msg_id 去重（QQ 必带 msg_id）
      if (this.deduplicator.isDuplicate({ msg_id: String(d.msg_id ?? ''), item_list: [] })) return
      if (++this.msgCounter >= DEDUP_CLEANUP_EVERY) {
        this.msgCounter = 0
        this.deduplicator.cleanup()
      }
      this.handler?.({
        channel: 'qq',
        externalUserId: d.author.user_openid,
        externalConversationId: d.author.user_openid,
        contentType: 'text',
        text: d.content,
        raw: d,
        receivedAt: Date.now()
      })
    })

    const wsToken = `QQBot ${this.accessToken}`

    const tokenRefresher = async (): Promise<string> => {
      await this.refreshToken()
      this.gateway.updateAccessToken(this.accessToken)
      const newWsToken = `QQBot ${this.accessToken}`
      this.gateway.updateToken(newWsToken)
      return newWsToken
    }

    this.startTokenRefresh()

    console.log(`[im-qq] Connecting WebSocket with intents=${INTENTS_C2C}`)
    await this.gateway.connect(wsToken, INTENTS_C2C, this.baseUrl, this.accessToken, tokenRefresher)
    return true
  }

  /** QQ 被动回复令牌：C2C_MESSAGE_CREATE 的 dispatch payload `d` 携带 msg_id */
  extractReplyToken(raw: unknown): string | undefined {
    const d = raw as { msg_id?: unknown } | null
    return typeof d === 'object' && d !== null && typeof d.msg_id === 'string' ? d.msg_id : undefined
  }

  private async refreshToken(): Promise<void> {
    const appId = this.cachedAppId
    const appSecret = this.cachedAppSecret
    if (!appId || !appSecret) throw new Error('QQ AppID or AppSecret not configured')

    const res = await fetch('https://bots.qq.com/app/getAppAccessToken', {
      method: 'POST',
      body: JSON.stringify({ appId, clientSecret: appSecret }),
      headers: { 'Content-Type': 'application/json' },
      signal: AbortSignal.timeout(15000)
    })
    if (!res.ok) {
      const errBody = await res.text().catch(() => '(无响应体)')
      throw new Error(`刷新 QQ AccessToken 失败 HTTP ${res.status}: ${sanitizeLog(errBody)}`)
    }
    const data = await res.json()
    this.accessToken = data.access_token
    if (!this.accessToken) throw new Error(`刷新 QQ AccessToken 失败: ${JSON.stringify(data)}`)
  }

  private startTokenRefresh(): void {
    this.stopTokenRefresh()
    this.tokenRefreshTimer = setInterval(async () => {
      try {
        await this.refreshToken()
        if (this.accessToken) {
          this.gateway.updateAccessToken(this.accessToken)
          this.gateway.updateToken(`QQBot ${this.accessToken}`)
        }
      } catch (e) {
        console.error('[im-qq] Proactive token refresh failed:', sanitizeLog(e))
      }
    }, 7100 * 1000)
  }

  private stopTokenRefresh(): void {
    if (this.tokenRefreshTimer) {
      clearInterval(this.tokenRefreshTimer)
      this.tokenRefreshTimer = null
    }
  }

  async stop(): Promise<void> {
    this.stopTokenRefresh()
    this.gateway.disconnect()
  }

  getStatus(): IMChannelStatus {
    return toChannelStatus(this.gateway.status)
  }

  /** 状态跃迁订阅（lifecycle 注入）：gateway 内所有跃迁已集中走 setStatus，直接转发 */
  onStatusChange(handler: (status: IMChannelStatus) => void): void {
    this.gateway.onStatus((s) => handler(toChannelStatus(s)))
  }

  onMessage(handler: (msg: InboundIMMessage) => void): void {
    this.handler = handler
  }

  /** 富媒体表情（send_sticker）：files 上传拿 file_info → msg_type=7 发送。
   *  QQ 内嵌格式只支持平台系统 emoji，自定义图片必须走这条上传链路。 */
  private async sendMedia(msg: OutboundIMMessage): Promise<{ ok: boolean; error?: string }> {
    const media = msg.media!
    const doUpload = () => fetch(`${this.baseUrl}/v2/users/${msg.externalUserId}/files`, {
      method: 'POST',
      headers: this.buildHeaders(),
      body: JSON.stringify({ file_type: 1, file_data: media.dataBase64, srv_send_msg: false }),
      signal: AbortSignal.timeout(15000)
    })
    let uploadRes = await doUpload()
    if (uploadRes.status === 401) {
      await this.refreshToken()
      uploadRes = await doUpload()
    }
    if (!uploadRes.ok) {
      const err = await uploadRes.json().catch(() => ({}))
      return { ok: false, error: `QQ 富媒体上传 ${uploadRes.status}: ${JSON.stringify(err)}` }
    }
    const data = await uploadRes.json().catch(() => ({}))
    const fileInfo = data?.file_info
    if (!fileInfo) {
      return { ok: false, error: `QQ 富媒体上传响应缺少 file_info: ${JSON.stringify(data)}` }
    }

    const body = {
      msg_type: 7,
      media: { file_info: fileInfo },
      msg_id: msg.replyToken || undefined
    }
    const doSend = () => fetch(`${this.baseUrl}/v2/users/${msg.externalUserId}/messages`, {
      method: 'POST',
      headers: this.buildHeaders(),
      body: JSON.stringify(body),
      signal: AbortSignal.timeout(15000)
    })
    let sendRes = await doSend()
    if (sendRes.status === 401) {
      await this.refreshToken()
      sendRes = await doSend()
    }
    if (!sendRes.ok) {
      const err = await sendRes.json().catch(() => ({}))
      return { ok: false, error: `QQ API ${sendRes.status}: ${JSON.stringify(err)}` }
    }
    return { ok: true }
  }

  async send(msg: OutboundIMMessage): Promise<{ ok: boolean; error?: string }> {
    try {
      if (msg.media) return await this.sendMedia(msg)
      const url = `${this.baseUrl}/v2/users/${msg.externalUserId}/messages`
      const res = await fetch(url, {
        method: 'POST',
        headers: this.buildHeaders(),
        body: JSON.stringify(this.buildSendBody(msg.text || '', msg.replyToken || undefined))
      })

      if (res.status === 401) {
        console.warn('[im-qq] 401 on send, refreshing token')
        await this.refreshToken()
        const retryRes = await fetch(url, {
          method: 'POST',
          headers: this.buildHeaders(),
          body: JSON.stringify(this.buildSendBody(msg.text || '', msg.replyToken || undefined))
        })
        if (!retryRes.ok) {
          const err = await retryRes.json().catch(() => ({}))
          return { ok: false, error: `QQ API ${retryRes.status}: ${JSON.stringify(err)}` }
        }
        return { ok: true }
      }

      if (!res.ok) {
        const err = await res.json().catch(() => ({}))
        return { ok: false, error: `QQ API ${res.status}: ${JSON.stringify(err)}` }
      }
      return { ok: true }
    } catch (e) {
      return { ok: false, error: String(e) }
    }
  }
}
