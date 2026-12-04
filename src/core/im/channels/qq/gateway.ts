import { fetch } from '@/core/http'
import { wsConnect, type WsConnection, type WsMessage } from '@/api/ws'
import { sanitizeLog } from '../../sanitize'

export type QQGatewayStatus = 'disconnected' | 'connecting' | 'connected' | 'resuming' | 'reconnecting' | 'error'

export interface QQEvent {
  op: number
  d?: unknown
  s?: number
  t?: string
}

type MessageHandler = (event: QQEvent) => void
type StatusHandler = (status: QQGatewayStatus) => void

export class QQGateway {
  private ws: WsConnection | null = null
  private token: string = ''
  private accessToken: string = ''
  private intents: number = 0
  private baseUrl: string = ''
  private sessionId: string | null = null
  private seq: number = 0
  private heartbeatTimer: ReturnType<typeof setInterval> | null = null
  private heartbeatInterval: number = 0
  private _status: QQGatewayStatus = 'disconnected'
  private messageHandler: MessageHandler | null = null
  private statusHandler: StatusHandler | null = null

  private reconnectTimer: ReturnType<typeof setTimeout> | null = null
  private reconnectAttempt: number = 0
  private maxReconnectDelay: number = 30000
  private stopped: boolean = false
  private reconnectFailures: number = 0
  private lastDisconnectReason: 'invalid_session' | 'network_error' | 'other' = 'other'

  private static readonly RECONNECT_CAPS: Record<string, number> = {
    invalid_session: 3,
    network_error: 10,
    other: 5,
  }

  private tokenRefresher: (() => Promise<string>) | null = null

  get status(): QQGatewayStatus { return this._status }

  onMessage(handler: MessageHandler): void { this.messageHandler = handler }
  onStatus(handler: StatusHandler): void { this.statusHandler = handler }

  private setStatus(s: QQGatewayStatus) {
    this._status = s
    this.statusHandler?.(s)
  }

  updateAccessToken(token: string): void {
    this.accessToken = token
  }

  updateToken(wsToken: string): void {
    this.token = wsToken
  }

  async connect(
    wsToken: string,
    intents: number,
    baseUrl?: string,
    accessToken?: string,
    tokenRefresher?: () => Promise<string>
  ): Promise<void> {
    this.stopped = false
    this.reconnectAttempt = 0
    this.reconnectFailures = 0
    this.lastDisconnectReason = 'other'
    this.token = wsToken
    this.accessToken = accessToken || ''
    this.intents = intents
    this.baseUrl = baseUrl || 'https://api.sgroup.qq.com'
    this.tokenRefresher = tokenRefresher || null
    this.cleanupWs()
    await this.connectWs()
  }

  disconnect(): void {
    this.stopped = true
    this.clearReconnectTimer()
    this.clearHeartbeat()
    this.cleanupWs()
    this.sessionId = null
    this.seq = 0
    this.reconnectAttempt = 0
    this.reconnectFailures = 0
    this.lastDisconnectReason = 'other'
    this.setStatus('disconnected')
  }

  // ponytail: _status tracks connection state since Tauri plugin has no readyState
  isConnected(): boolean {
    return this._status === 'connected'
  }

  sendOp(op: number, data: unknown): void {
    try {
      this.ws?.send(JSON.stringify({ op, d: data }))
    } catch (e) {
      console.warn('[im-qq] sendOp failed:', sanitizeLog(e))
    }
  }

  private async connectWs(): Promise<void> {
    this.setStatus('connecting')
    try {
      const url = await this.fetchGatewayUrl()
      await this.createWs(url)
    } catch (e) {
      console.error('[im-qq] WebSocket connection failed:', sanitizeLog(e))
      this.lastDisconnectReason = 'network_error'
      if (!this.stopped) this.scheduleReconnect()
    }
  }

  private async fetchGatewayUrl(): Promise<string> {
    console.log(`[im-qq] Fetching gateway URL from ${this.baseUrl}`)
    const res = await fetch(`${this.baseUrl}/gateway/bot`, {
      headers: { Authorization: `QQBot ${this.accessToken}` }
    })
    if (!res.ok) {
      const body = await res.text().catch(() => '')
      throw new Error(`Gateway URL fetch ${res.status}: ${sanitizeLog(body)}`)
    }
    const data = await res.json()
    if (!data.url) throw new Error('Gateway URL empty in response')
    return data.url
  }

  private async createWs(url: string): Promise<void> {
    this.cleanupWs()

    try {
      this.ws = await wsConnect(url)
      console.log(`[im-qq] WebSocket opened, url=${url.substring(0, 40)}...`)

      this.ws.addListener((message: WsMessage) => {
        if (message.type === 'Text') {
          try {
            JSON.parse(message.data as string)
            this.handleMessage({ data: message.data as string } as MessageEvent)
          } catch {
            // ignore JSON parse failures
          }
        } else if (message.type === 'Close') {
          this.handleClose()
        }
      })
    } catch (e) {
      throw new Error(`WebSocket connection failed: ${e}`)
    }
  }

  private handleClose(): void {
    this.clearHeartbeat()
    if (this.stopped) {
      this.setStatus('disconnected')
      return
    }
    if (this._status === 'reconnecting' || this._status === 'connecting') return
    this.setStatus('reconnecting')
    this.scheduleReconnect()
  }

  private handleMessage(event: MessageEvent): void {
    let msg: QQEvent
    try {
      msg = JSON.parse(event.data as string)
    } catch {
      console.warn('[im-qq] Failed to parse WS message:', sanitizeLog(event.data))
      return
    }

    switch (msg.op) {
      case 10:
        this.onHello(msg)
        break
      case 0:
        this.onDispatch(msg)
        break
      case 7:
        this.onReconnect()
        break
      case 9:
        this.onInvalidSession(msg)
        break
    }

    this.messageHandler?.(msg)
  }

  private onHello(msg: QQEvent): void {
    this.heartbeatInterval = (msg.d as { heartbeat_interval: number }).heartbeat_interval
    console.log(`[im-qq] Hello received, heartbeat_interval=${this.heartbeatInterval}`)
    if (this.sessionId) {
      this.resume()
    } else {
      this.identify()
    }
    this.startHeartbeat()
  }

  private onDispatch(msg: QQEvent): void {
    const d = msg.d as { session_id: string; user?: { id: string } }
    this.seq = msg.s || this.seq
    if (msg.t === 'READY') {
      this.sessionId = d.session_id
      this.reconnectAttempt = 0
      this.reconnectFailures = 0
      this.lastDisconnectReason = 'other'
      console.log(`[im-qq] Ready: session_id=${this.sessionId}, user=${d.user?.id}`)
      this.setStatus('connected')
    } else if (msg.t === 'RESUMED') {
      this.reconnectAttempt = 0
      this.reconnectFailures = 0
      this.lastDisconnectReason = 'other'
      console.log('[im-qq] Resumed')
      this.setStatus('connected')
    }
  }

  private onReconnect(): void {
    console.log('[im-qq] Op 7 reconnect requested, server will close connection')
  }

  private onInvalidSession(msg: QQEvent): void {
    const canResume = msg.d === true
    console.warn(`[im-qq] Invalid session (op 9), canResume=${canResume}, seq=${this.seq}`)
    if (!canResume) {
      this.sessionId = null
      this.lastDisconnectReason = 'invalid_session'
    }
    this.ws?.disconnect()
  }

  private scheduleReconnect(): void {
    if (this.stopped) return
    this.clearReconnectTimer()

    const cap = QQGateway.RECONNECT_CAPS[this.lastDisconnectReason] ?? 5
    this.reconnectFailures++
    if (this.reconnectFailures > cap) {
      console.error(`[im-qq] Max reconnect attempts (${cap}) for ${this.lastDisconnectReason} reached, giving up`)
      this.setStatus('error')
      this.stopped = true
      return
    }

    const delay = Math.min(1000 * Math.pow(2, this.reconnectAttempt), this.maxReconnectDelay)
    this.reconnectAttempt++
    console.log(`[im-qq] Reconnecting in ${delay}ms (attempt ${this.reconnectAttempt}, failure ${this.reconnectFailures}/${cap})`)

    this.setStatus('reconnecting')
    this.reconnectTimer = setTimeout(async () => {
      this.reconnectTimer = null
      if (this.stopped) return

      if (this.tokenRefresher) {
        try {
          const refreshedToken = await this.tokenRefresher()
          if (refreshedToken) this.token = refreshedToken
        } catch (e) {
          console.error('[im-qq] Token refresh before reconnect failed:', sanitizeLog(e))
        }
      }

      await this.connectWs()
    }, delay)
  }

  private clearReconnectTimer(): void {
    if (this.reconnectTimer) {
      clearTimeout(this.reconnectTimer)
      this.reconnectTimer = null
    }
  }

  private startHeartbeat(): void {
    this.clearHeartbeat()
    this.heartbeatTimer = setInterval(() => {
      this.sendOp(1, this.seq || null)
    }, this.heartbeatInterval)
  }

  private clearHeartbeat(): void {
    if (this.heartbeatTimer) {
      clearInterval(this.heartbeatTimer)
      this.heartbeatTimer = null
    }
  }

  private cleanupWs(): void {
    if (this.ws) {
      this.ws.disconnect()
      this.ws = null
    }
  }

  private identify(): void {
    const tokenPrefix = this.token.split(' ')[0]
    console.log(`[im-qq] Identify: intents=${this.intents}, tokenPrefix=${tokenPrefix}`)
    this.setStatus('connecting')
    this.sendOp(2, {
      token: this.token,
      intents: this.intents,
      shard: [0, 1]
    })
  }

  private resume(): void {
    if (!this.sessionId) return
    this.setStatus('resuming')
    this.sendOp(6, {
      token: this.token,
      session_id: this.sessionId,
      seq: this.seq
    })
  }
}
