import { describe, it, expect, vi, beforeEach } from 'vitest'
import { QQGateway } from '@/core/im/channels/qq/gateway'

const { MockWS, resetMockWS } = vi.hoisted(() => {
  class MockWS {
    static OPEN = 1
    sent: string[] = []
    url: string
    _listeners: Array<(msg: any) => void> = []
    closed = false

    static _instanceQueue: MockWS[] = []
    static _instances: MockWS[] = []

    constructor(url: string) {
      this.url = url
    }

    static connect(url: string): Promise<MockWS> {
      let ws: MockWS
      if (MockWS._instanceQueue.length > 0) {
        ws = MockWS._instanceQueue.shift()!
      } else {
        ws = new MockWS(url)
      }
      MockWS._instances.push(ws)
      return Promise.resolve(ws)
    }

    addListener(cb: (msg: any) => void) {
      this._listeners.push(cb)
    }

    send(data: string) {
      this.sent.push(JSON.parse(data))
    }

    disconnect() {
      this.closed = true
      for (const cb of this._listeners) {
        cb({ type: 'Close' })
      }
    }

    _fireMessage(data: string) {
      for (const cb of this._listeners) {
        cb({ type: 'Text', data })
      }
    }

    _fireClose() {
      for (const cb of this._listeners) {
        cb({ type: 'Close' })
      }
    }
  }

  function resetMockWS() {
    MockWS._instanceQueue = []
    MockWS._instances = []
  }

  return { MockWS, resetMockWS }
})

// gateway.ts 的 WS 传输已从 @tauri-apps/plugin-websocket 迁到受控的 @/api/ws（Rust 侧 URL 门禁）。
// mock 目标随之切换；MockWS 形态（connect/addListener/send/disconnect）与 WsConnection 一致。
vi.mock('@/api/ws', () => ({
  wsConnect: (url: string) => MockWS.connect(url),
}))

vi.mock('@/core/http', () => ({
  fetch: vi.fn().mockResolvedValue({
    ok: true,
    status: 200,
    text: vi.fn().mockResolvedValue(''),
    json: () => Promise.resolve({ url: 'wss://api.sgroup.qq.com/websocket/' }),
  }),
}))

describe('QQGateway', () => {
  let gateway: QQGateway

  beforeEach(() => {
    resetMockWS()
    gateway = new QQGateway()
  })

  it('starts disconnected', () => {
    expect(gateway.status).toBe('disconnected')
  })

  it('connects and updates status', async () => {
    const statuses: string[] = []
    gateway.onStatus((s) => statuses.push(s))
    gateway.onMessage(() => {})

    await gateway.connect('test_token', 513)
    expect(statuses).toContain('connecting')
  })

  it('disconnect cleans up', async () => {
    await gateway.connect('test_token', 513)
    gateway.disconnect()
    expect(gateway.status).toBe('disconnected')
  })

  it('sendOp sends valid JSON', async () => {
    await gateway.connect('test_token', 513)
    const ws = (gateway as any).ws
    ws.sent = []
    gateway.sendOp(1, null)
    expect(ws.sent[0]).toEqual({ op: 1, d: null })
  })

  it('processes Hello event and sends Identify', async () => {
    const ws = new MockWS('wss://test')
    MockWS._instanceQueue = [ws]

    await gateway.connect('test_token', 513)

    ws._fireMessage(JSON.stringify({ op: 10, d: { heartbeat_interval: 30000 } }))

    const sentIdentify = ws.sent.find((s: any) => s.op === 2)
    expect(sentIdentify).toBeDefined()
    expect(sentIdentify.d.token).toBe('test_token')
  })

  it('processes Ready event', async () => {
    const ws = new MockWS('wss://test')
    MockWS._instanceQueue = [ws]

    await gateway.connect('test_token', 513)

    ws._fireMessage(JSON.stringify({ op: 10, d: { heartbeat_interval: 30000 } }))
    ws._fireMessage(JSON.stringify({ op: 0, s: 1, t: 'READY', d: { session_id: 'sess_123', user: { id: 'bot1' } } }))

    expect((gateway as any).sessionId).toBe('sess_123')
  })

  it('handles Invalid Session op 9 by clearing sessionId', async () => {
    const ws = new MockWS('wss://test')
    MockWS._instanceQueue = [ws]

    await gateway.connect('test_token', 513)

    ws._fireMessage(JSON.stringify({ op: 10, d: { heartbeat_interval: 30000 } }))
    ws._fireMessage(JSON.stringify({ op: 0, s: 1, t: 'READY', d: { session_id: 'sess_123', user: { id: 'bot1' } } }))
    ;(gateway as any).sessionId = 'sess_123'
    ws._fireMessage(JSON.stringify({ op: 9, d: false }))

    expect((gateway as any).sessionId).toBeNull()
    expect(ws.closed).toBe(true)
  })

  it('resume sends op 6 with session data', () => {
    (gateway as any).sessionId = 'sess_456'
    ;(gateway as any).seq = 42
    const ws = new MockWS('wss://test')
    ;(gateway as any).ws = ws
    gateway.resume('resume_token')

    const resumeOp = ws.sent.find((s: any) => s.op === 6)
    expect(resumeOp).toBeDefined()
    expect(resumeOp.d.session_id).toBe('sess_456')
    expect(resumeOp.d.seq).toBe(42)
  })

  it('does not resume without sessionId', () => {
    const ws = new MockWS('wss://test')
    ;(gateway as any).ws = ws
    gateway.resume('token')
    expect(ws.sent.length).toBe(0)
  })

  it('connect twice closes first connection', async () => {
    const ws1 = new MockWS('wss://test')
    const ws2 = new MockWS('wss://test')
    MockWS._instanceQueue = [ws1, ws2]

    await gateway.connect('t1', 513)
    await gateway.connect('t2', 513)
    expect(ws1.closed).toBe(true)
  })

  it('isConnected returns true after connect', async () => {
    const ws = new MockWS('wss://test')
    MockWS._instanceQueue = [ws]

    await gateway.connect('test', 513)

    ws._fireMessage(JSON.stringify({ op: 10, d: { heartbeat_interval: 30000 } }))
    ws._fireMessage(JSON.stringify({ op: 0, s: 1, t: 'READY', d: { session_id: 'sess_123', user: { id: 'bot1' } } }))

    expect(gateway.isConnected()).toBe(true)
  })
})
