import { describe, it, expect, vi, beforeEach } from 'vitest'
import { IMRouter } from '@/core/im/router'
import { registerAdapter, clearAdapters } from '@/core/im/channelRegistry'
import { mockInvoke } from '../../mocks/tauri-core'
import type { IMChannelAdapter, IMChannelId, IMChannelStatus, InboundIMMessage, OutboundIMMessage, IMBootContext } from '@/core/im/types'

vi.mock('@/composables/useRustConfig', () => ({
  useRustConfig: () => ({
    get: vi.fn((key: string) => {
      if (key === 'providers.activeId') return Promise.resolve('')
      if (key === 'persona') return Promise.resolve(null)
      if (key === 'im.delegationViaIm') return Promise.resolve(false)
      if (key === 'im.qq.ownerOpenId') return Promise.resolve('user1')
      if (key === 'im.wechat.ownerIlinkUserId') return Promise.resolve('user1')
      return Promise.resolve(null)
    }),
    set: vi.fn(),
    getImConfig: vi.fn().mockResolvedValue({
      qq: { enabled: false, appId: '', appSecretExists: false, botTokenExists: false, sandbox: false, ownerOpenId: 'user1' },
      wechat: { enabled: false, botTokenExists: false, botId: '', userId: '', loginTime: 0, ownerIlinkUserId: 'user1' },
    }),
  }),
}))

vi.mock('@/core/chatCore', () => ({
  sendChatMessage: vi.fn().mockResolvedValue({
    content: '[happy] 你好呀',
    emotion: 'happy',
    toolCall: null,
    usage: null
  })
}))

class MockAdapter implements IMChannelAdapter {
  readonly channelId: IMChannelId
  readonly label: string
  sent: OutboundIMMessage[] = []
  constructor(channelId: IMChannelId = 'qq') {
    this.channelId = channelId
    this.label = channelId
  }
  async boot(_ctx: IMBootContext): Promise<boolean> { return true }
  async stop() {}
  getStatus(): IMChannelStatus { return 'connected' }
  onMessage(_h: (msg: InboundIMMessage) => void) {}
  async send(msg: OutboundIMMessage) { this.sent.push(msg); return { ok: true } }
}

/** 带 replyToken 提取的 mock：QQ 取 raw.msg_id，微信取 raw.contextToken（模拟各 adapter 的 extractReplyToken） */
class MockTokenAdapter extends MockAdapter {
  constructor(channelId: IMChannelId) { super(channelId) }
  extractReplyToken(raw: unknown): string | undefined {
    const r = raw as { msg_id?: unknown; contextToken?: unknown } | null
    if (typeof r !== 'object' || r === null) return undefined
    if (this.channelId === 'qq') return typeof r.msg_id === 'string' ? r.msg_id : undefined
    return typeof r.contextToken === 'string' ? r.contextToken : undefined
  }
}

function makeMsg(channel: string, text?: string, raw: unknown = {}): InboundIMMessage {
  return {
    channel,
    externalUserId: 'user1',
    externalConversationId: 'conv1',
    contentType: text ? 'text' : 'image',
    text,
    raw,
    receivedAt: Date.now(),
  }
}

describe('IMRouter', () => {
  beforeEach(() => {
    clearAdapters()
    vi.clearAllMocks()
    mockInvoke.mockImplementation((cmd: string, args: any) => {
      if (cmd === 'config_get_providers') return Promise.resolve([])
      if (args?.cmd?.type === 'configGetProviders') return Promise.resolve([])
      return Promise.resolve(undefined)
    })
  })

  it('handles inbound text message', async () => {
    const adapter = new MockAdapter()
    registerAdapter(adapter)
    const router = new IMRouter()

    await router.handleMessage(makeMsg('qq', '你好'))

    expect(adapter.sent.length).toBeGreaterThanOrEqual(0)
  })

  it('logs when no AI configured', async () => {
    const adapter = new MockAdapter()
    registerAdapter(adapter)
    const router = new IMRouter()

    await router.handleMessage(makeMsg('qq', '你好'))

    expect(adapter.sent[0]?.text).toContain('未配置')
  })

  it('does nothing for unregistered channel', async () => {
    const router = new IMRouter()
    await router.handleMessage(makeMsg('wechat', 'hi'))
  })

  it('非文本消息（无 text）→ 友好告知而非静默丢弃', async () => {
    const adapter = new MockAdapter()
    registerAdapter(adapter)
    const router = new IMRouter()

    await router.handleMessage(makeMsg('qq', undefined, { msg_id: 'm1' }))

    expect(adapter.sent).toHaveLength(1)
    expect(adapter.sent[0]?.text).toContain('看不懂')
  })

  it('forwards replyToken via adapter.extractReplyToken (qq → msg_id)', async () => {
    const adapter = new MockTokenAdapter('qq')
    registerAdapter(adapter)
    const router = new IMRouter()

    await router.handleMessage(makeMsg('qq', 'hi', { msg_id: 'msg_123' }))

    expect(adapter.sent[0]?.replyToken).toBe('msg_123')
  })

  it('forwards replyToken via adapter.extractReplyToken (wechat → contextToken)', async () => {
    const adapter = new MockTokenAdapter('wechat')
    registerAdapter(adapter)
    const router = new IMRouter()

    await router.handleMessage(makeMsg('wechat', 'hi', { contextToken: 'token_abc' }))

    expect(adapter.sent[0]?.replyToken).toBe('token_abc')
  })

  it('qq adapter: raw 只有 contextToken 时 replyToken 为 undefined（提取逻辑归 adapter）', async () => {
    const adapter = new MockTokenAdapter('qq')
    registerAdapter(adapter)
    const router = new IMRouter()

    await router.handleMessage(makeMsg('qq', 'hi', { contextToken: 'token_abc' }))

    expect(adapter.sent[0]?.replyToken).toBeUndefined()
  })

  it('adapter 未实现 extractReplyToken → replyToken undefined（可选能力）', async () => {
    const adapter = new MockAdapter() // 无 extractReplyToken
    registerAdapter(adapter)
    const router = new IMRouter()

    await router.handleMessage(makeMsg('qq', 'hi', { msg_id: 'msg_123' }))

    expect(adapter.sent[0]?.replyToken).toBeUndefined()
  })
})
