// WS 传输封装 — QQ 网关专用受控 WebSocket（Rust 侧 URL 门禁）
// 替代 @tauri-apps/plugin-websocket：镜像其 API 形态（connect/addListener/send/disconnect），
// 使 gateway.ts 改动最小。消息经 Rust ws_connect 的 Channel 回传，形态与插件一致：
// { type: 'Text'|'Binary'|'Ping'|'Pong'|'Close', data?: unknown }
import { Channel, invoke } from '@tauri-apps/api/core'

export type WsMessage = {
  type: 'Text' | 'Binary' | 'Ping' | 'Pong' | 'Close'
  data?: unknown
}

export class WsConnection {
  id: number
  private listeners: Set<(message: WsMessage) => void>

  constructor(id: number, listeners: Set<(message: WsMessage) => void>) {
    this.id = id
    this.listeners = listeners
  }

  addListener(cb: (message: WsMessage) => void): () => void {
    this.listeners.add(cb)
    return () => {
      this.listeners.delete(cb)
    }
  }

  async send(message: string): Promise<void> {
    await invoke('ws_send', { id: this.id, payload: message })
  }

  async disconnect(): Promise<void> {
    try {
      await invoke('ws_close', { id: this.id })
    } catch {
      // best-effort：连接可能已被对端/reader 清理，静默忽略
    }
  }
}

export async function wsConnect(url: string): Promise<WsConnection> {
  const listeners = new Set<(message: WsMessage) => void>()
  const onMessage = new Channel<WsMessage>()
  onMessage.onmessage = (message) => {
    listeners.forEach((l) => l(message))
  }
  const id = await invoke<number>('ws_connect', { url, onMessage })
  return new WsConnection(id, listeners)
}
