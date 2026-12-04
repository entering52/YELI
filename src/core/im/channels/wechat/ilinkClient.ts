import { fetch } from '@/core/http'
import QRCode from 'qrcode'
import { sanitizeLog } from '../../sanitize'

export interface ILinkCredentials {
  token: string
  botId: string
  userId: string
  baseUrl: string
}

export interface ILinkMessage {
  seq: number
  messageId: string | number
  fromUserId: string
  toUserId: string
  createTimeMs: number
  messageType: number
  contextToken: string | undefined
  text?: string
}

/**
 * 扫码状态轮询结果 —— 对齐官方状态机（wechatbot.dev / @tencent-weixin/openclaw-weixin）：
 * wait → scaned → need_verifycode（配对验证码）→ confirmed；
 * 分支：expired（换码）、scaned_but_redirect（IDC 重定向）、binded_redirect（已绑定直连）、
 * verify_code_blocked（验证码错误次数超限 → 换码）。
 */
export type QRStatus =
  | { status: 'wait' }
  | { status: 'scaned' }
  | { status: 'confirmed'; credentials: ILinkCredentials }
  | { status: 'need_verifycode'; verifyTip?: string }
  | { status: 'verify_code_blocked' }
  | { status: 'expired' }
  | { status: 'scaned_but_redirect'; redirectHost: string }
  | { status: 'binded_redirect' }

const API_BASE_URL = 'https://ilinkai.weixin.qq.com'

/** 客户端版本：编码进 iLink-App-ClientVersion 头（uint32：major<<16 | minor<<8 | patch） */
const CLIENT_VERSION = '1.0.0'

function encodeClientVersion(v: string): number {
  const [major = 0, minor = 0, patch = 0] = v.split('.').map(n => parseInt(n, 10) || 0)
  return ((major & 0xFFFF) << 16) | ((minor & 0xFF) << 8) | (patch & 0xFF)
}

function randomUin(): string {
  const n = (Math.random() * 0xFFFFFFFF >>> 0).toString(10)
  return btoa(n)
}

function makeHeaders(token?: string): Record<string, string> {
  const headers: Record<string, string> = {
    'Content-Type': 'application/json',
    // 官方协议规范：App-Id 固定 'bot'；ClientVersion 为 uint32 编码版本号
    'iLink-App-Id': 'bot',
    'iLink-App-ClientVersion': String(encodeClientVersion(CLIENT_VERSION)),
    'AuthorizationType': 'ilink_bot_token',
    'X-WECHAT-UIN': randomUin(),
  }
  if (token) headers['Authorization'] = `Bearer ${token}`
  return headers
}

interface WeChatMessage {
  seq: number
  message_id: string
  from_user_id: string
  to_user_id: string
  create_time_ms: number
  message_type: number
  context_token?: string
  item_list?: WechatMessageItem[]
}

/** 官方 MessageItemType：TEXT=1 IMAGE=2 VOICE=3 FILE=4 VIDEO=5 */
interface WechatMessageItem {
  type?: number
  text_item?: { text?: string }
  voice_item?: { text?: string }
  ref_msg?: { title?: string; message_item?: WechatMessageItem }
}

/**
 * 入站文本提取（对齐官方 bodyFromItemList）：
 * 遍历 item_list 取首个 TEXT item；语音消息取转写文本；
 * 引用消息拼接 [引用: ...] 前缀。仅取 item_list[0] 会丢语音/引用/多 item 消息。
 */
function bodyFromItemList(itemList?: WechatMessageItem[]): string {
  if (!itemList?.length) return ''
  for (const item of itemList) {
    if (item.type === 1 && item.text_item?.text != null) {
      const text = String(item.text_item.text)
      const ref = item.ref_msg
      if (!ref) return text
      const parts: string[] = []
      if (ref.title) parts.push(ref.title)
      if (ref.message_item) {
        const refBody = bodyFromItemList([ref.message_item])
        if (refBody) parts.push(refBody)
      }
      if (!parts.length) return text
      return `[引用: ${parts.join(' | ')}]\n${text}`
    }
    // 语音转文字：voice_item.text 为服务端转写内容
    if (item.type === 3 && item.voice_item?.text) {
      return item.voice_item.text
    }
  }
  return ''
}

export class ILinkClient {
  private credentials: ILinkCredentials | null = null
  private updatesBuf: string = ''
  /** 扫码轮询基地址：scaned_but_redirect 的 redirect_host 会切换 IDC，后续状态轮询沿用 */
  private qrApiBaseUrl = API_BASE_URL
  /** 用户提交的配对验证码：下一次 pollQrCode 携带；scaned/confirmed 表示已被接受（消费） */
  private pendingVerifyCode: string | null = null
  /** 服务端建议的 long-poll 超时（ms），随 getupdates 响应动态更新 */
  private longPollTimeoutMs = 35000
  // S1 P2-5 (2026-08-15): 原为 `static knownTokens: string[]`，token 防重集合随
  // 扫码历史静态驻留永不清理 → 改 Set 去重（本文内仅 includes/push 自用，无外部读）。
  private static knownTokens: Set<string> = new Set()
  /**
   * context_token 按用户缓存（官方 contextTokenStore 语义）：
   * 每条入站消息刷新该用户的最新 token；出站无显式 token 时回填，否则消息无法路由（静默丢失）。
   */
  private contextTokens = new Map<string, string>()
  private onCredentialsUpdated: ((creds: ILinkCredentials) => void) | null = null
  private onSyncBufUpdated: ((buf: string) => void) | null = null
  private onContextTokensUpdated: ((tokens: Record<string, string>) => void) | null = null

  setOnCredentialsUpdated(cb: (creds: ILinkCredentials) => void): void {
    this.onCredentialsUpdated = cb
  }

  setOnSyncBufUpdated(cb: (buf: string) => void): void {
    this.onSyncBufUpdated = cb
  }

  setOnContextTokensUpdated(cb: (tokens: Record<string, string>) => void): void {
    this.onContextTokensUpdated = cb
  }

  async login(): Promise<{ qrcodeUrl: string; qrcode: string }> {
    // 官方为 POST 且携带 local_token_list（当前 token + 历史扫码 token）：
    // 服务端据此识别「已绑定过」账号 → 直接返回 binded_redirect，避免重复绑定。
    const localTokens = [this.credentials?.token, ...ILinkClient.knownTokens]
      .filter((t): t is string => !!t)
      .slice(0, 10)
    const res = await fetch(`${API_BASE_URL}/ilink/bot/get_bot_qrcode?bot_type=3`, {
      method: 'POST',
      headers: makeHeaders(),
      body: JSON.stringify({ local_token_list: localTokens }),
      signal: AbortSignal.timeout(20000)
    }).catch(e => {
      console.error('[ilink] QR code fetch failed:', sanitizeLog(e))
      throw new Error(`网络请求失败: ${sanitizeLog(e)}`)
    })
    if (!res.ok) {
      const body = await res.text().catch(() => '(无法读取响应体)')
      console.error(`[ilink] QR code API returned ${res.status}:`, sanitizeLog(body))
      throw new Error(`HTTP ${res.status}: ${sanitizeLog(body)}`)
    }
    const data = await res.json().catch(e => {
      console.error('[ilink] QR code response parse failed:', sanitizeLog(e))
      throw new Error(`响应解析失败: ${sanitizeLog(e)}`)
    })
    if (data.error || data.errmsg) {
      console.error('[ilink] QR code API error:', sanitizeLog(data.error || data.errmsg))
      throw new Error(data.error || data.errmsg)
    }
    if (!data.qrcode_img_content) {
      console.error('[ilink] QR code API returned empty qrcode_img_content. Full response keys:', Object.keys(data))
      throw new Error('API 返回的二维码内容为空')
    }
    const qrcodeUrl = await QRCode.toDataURL(data.qrcode_img_content, {
      width: 300,
      margin: 2,
      color: { dark: '#000000', light: '#ffffff' }
    }).catch(e => {
      console.error('[ilink] QRCode.toDataURL failed:', sanitizeLog(e))
      throw new Error(`二维码图片生成失败: ${sanitizeLog(e)}`)
    })
    return { qrcodeUrl, qrcode: data.qrcode }
  }

  async pollQrCode(qrcode: string): Promise<QRStatus> {
    // 提交了验证码 → 附到查询参数；服务端校验后状态推进（scaned/confirmed）或打回（need_verifycode 带 verify_tip）
    let url = `${this.qrApiBaseUrl}/ilink/bot/get_qrcode_status?qrcode=${encodeURIComponent(qrcode)}`
    if (this.pendingVerifyCode) {
      url += `&verify_code=${encodeURIComponent(this.pendingVerifyCode)}`
    }
    const res = await fetch(url, {
      headers: makeHeaders(),
      // 官方 QR_LONG_POLL_TIMEOUT_MS = 35s：get_qrcode_status 为长轮询，
      // 客户端超时对齐官方，超时按 wait 处理继续轮询
      signal: AbortSignal.timeout(35000)
    })
    if (!res.ok) {
      console.error(`[ilink] QR poll returned ${res.status}:`, sanitizeLog(await res.text().catch(() => '')))
      return { status: 'wait' }
    }
    const data = await res.json().catch(() => null)
    if (!data) return { status: 'wait' }
    switch (data.status) {
      case 'confirmed': {
        this.pendingVerifyCode = null
        this.credentials = {
          token: data.bot_token,
          botId: data.ilink_bot_id,
          userId: data.ilink_user_id,
          baseUrl: data.baseurl || API_BASE_URL,
        }
        if (data.bot_token) {
          ILinkClient.knownTokens.add(data.bot_token)
        }
        this.onCredentialsUpdated?.(this.credentials)
        return { status: 'confirmed', credentials: this.credentials }
      }
      case 'scaned':
        // 验证码被接受：清空待提交验证码，等待用户在手机上确认
        this.pendingVerifyCode = null
        return { status: 'scaned' }
      case 'need_verifycode':
        return { status: 'need_verifycode', verifyTip: data.verify_tip }
      case 'verify_code_blocked':
        this.pendingVerifyCode = null
        return { status: 'verify_code_blocked' }
      case 'expired':
        return { status: 'expired' }
      case 'scaned_but_redirect':
        // IDC 重定向：后续状态轮询切换到 redirect_host
        if (data.redirect_host) this.qrApiBaseUrl = `https://${data.redirect_host}`
        return { status: 'scaned_but_redirect', redirectHost: data.redirect_host || '' }
      case 'binded_redirect':
        return { status: 'binded_redirect' }
      default:
        return { status: 'wait' }
    }
  }

  /** 提交配对验证码（手机微信上显示的数字）：下一次 pollQrCode 携带 */
  submitVerifyCode(code: string): void {
    this.pendingVerifyCode = code.trim() || null
  }

  async getUpdates(): Promise<ILinkMessage[]> {
    if (!this.credentials) throw new Error('Not logged in')

    let res
    try {
      res = await fetch(`${this.credentials.baseUrl}/ilink/bot/getupdates`, {
        method: 'POST',
        headers: makeHeaders(this.credentials.token),
        body: JSON.stringify({
          // B7 前端防御：updatesBuf 在任何路径下都不得为 undefined（setSyncBuf 已归
          // 一为 ''），此处兜底保证游标字段恒被序列化，绝不因 undefined 被丢弃。
          get_updates_buf: this.updatesBuf ?? '',
          base_info: { channel_version: 'yeli/1.0' }
        }),
        signal: AbortSignal.timeout(this.longPollTimeoutMs)
      })
    } catch (e) {
      // AbortError = long-poll timeout (expected); other errors are unexpected.
      // 注意：Tauri http 插件在 abort 时抛普通 Error('Request canceled')（非 DOMException），
      // 两种形态都须识别，否则每个 35s 长轮询周期都会打一条误导性 warn（日志噪音）。
      const expectedAbort = (e instanceof DOMException && e.name === 'AbortError')
        || (e instanceof Error && e.message === 'Request canceled')
      if (!expectedAbort) {
        console.warn('[ilink] poll fetch failed:', sanitizeLog(e))
      }
      return []
    }
    const data = await res.json()

    if (data.ret === -14) throw new Error('SESSION_EXPIRED')
    if (data.ret !== 0 && data.ret !== undefined) throw new Error(`API_ERROR: ${JSON.stringify(data)}`)

    // 服务端建议的 long-poll 超时：动态采纳（官方实现行为）
    if (typeof data.longpolling_timeout_ms === 'number' && data.longpolling_timeout_ms > 0) {
      this.longPollTimeoutMs = data.longpolling_timeout_ms
    }

    if (data.get_updates_buf) {
      this.updatesBuf = data.get_updates_buf
      this.onSyncBufUpdated?.(this.updatesBuf)
    }

    // context_token 按用户刷新：任何出站消息（含非直接回复）都取该用户最新 token 路由
    let tokensDirty = false
    for (const m of (data.msgs || []) as WeChatMessage[]) {
      if (m.context_token && m.from_user_id && this.contextTokens.get(m.from_user_id) !== m.context_token) {
        this.contextTokens.set(m.from_user_id, m.context_token)
        tokensDirty = true
      }
    }
    if (tokensDirty) {
      this.onContextTokensUpdated?.(this.getContextTokens())
    }

    return ((data.msgs || []) as WeChatMessage[]).map(m => ({
      seq: m.seq,
      messageId: m.message_id,
      fromUserId: m.from_user_id,
      toUserId: m.to_user_id,
      createTimeMs: m.create_time_ms,
      messageType: m.message_type,
      contextToken: m.context_token,
      text: bodyFromItemList(m.item_list),
    }))
  }

  async sendMessage(to: string, text: string, contextToken: string): Promise<{ ok: boolean; error?: string }> {
    if (!this.credentials) return { ok: false, error: 'Not logged in' }

    // 无显式 token 时回填该用户最近入站消息的 context_token（官方 contextTokenStore 语义）
    const token = contextToken || this.contextTokens.get(to) || ''
    if (!token) {
      console.warn(`[ilink] sendMessage to ${sanitizeLog(to)} without context_token: 消息可能无法路由`)
    }

    try {
      const res = await fetch(`${this.credentials.baseUrl}/ilink/bot/sendmessage`, {
        method: 'POST',
        headers: makeHeaders(this.credentials.token),
        body: JSON.stringify({
          msg: {
            // 官方语义：from_user_id 传空串（发送者身份由 Bearer token 推导）
            from_user_id: '',
            to_user_id: to,
            client_id: `yeli-${Date.now()}`,
            message_type: 2,
            message_state: 2,
            context_token: token,
            item_list: [{ type: 1, text_item: { text } }]
          },
          base_info: { channel_version: 'yeli/1.0' }
        })
      })
      const data = await res.json()
      if (data.errcode === -14) throw new Error('SESSION_EXPIRED')
      if (data.errcode === -2) return { ok: false, error: 'rate_limited' }
      if (data.ret !== 0 && data.ret !== undefined) return { ok: false, error: JSON.stringify(data) }
      return { ok: true }
    } catch (e) {
      return { ok: false, error: String(e) }
    }
  }

  setSyncBuf(buf: string): void {
    // B7 前端防御：调用方（IMLifecycle 恢复路径）可能传入 undefined（旧会话/Rust
    // 未回传 wechatSyncBuf），归一为 '' 保证 updatesBuf 恒为 string，
    // get_updates_buf 永不被 JSON.stringify 丢弃。
    this.updatesBuf = buf ?? ''
  }

  setCredentials(creds: ILinkCredentials): void {
    this.credentials = creds
  }

  /** 恢复按用户缓存的 context_token（boot 时从持久化配置回读） */
  setContextTokens(tokens: Record<string, string> | null | undefined): void {
    this.contextTokens = new Map(Object.entries(tokens ?? {}))
  }

  getContextTokens(): Record<string, string> {
    return Object.fromEntries(this.contextTokens)
  }

  clearSession(): void {
    this.credentials = null
    this.updatesBuf = ''
    this.contextTokens.clear()
    this.onContextTokensUpdated?.({})
  }

  isLoggedIn(): boolean {
    return this.credentials !== null
  }
}
