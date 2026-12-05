import { describe, it, expect, beforeEach } from 'vitest'
import { registerAdapter, getAdapter, getAllAdapters, clearAdapters, registerChannelFactory, getChannelFactory, listChannelFactories, clearChannelFactories } from '@/core/im/channelRegistry'
import type { IMChannelAdapter, IMChannelId, IMChannelStatus, InboundIMMessage, OutboundIMMessage, IMBootContext } from '@/core/im/types'

class MockAdapter implements IMChannelAdapter {
  readonly channelId: IMChannelId
  readonly label: string
  private handler: ((msg: InboundIMMessage) => void) | null = null
  private _status: IMChannelStatus = 'disconnected'
  booted = false

  constructor(id: IMChannelId) { this.channelId = id; this.label = id }

  async boot(_ctx: IMBootContext): Promise<boolean> { this.booted = true; this._status = 'connected'; return true }
  async stop(): Promise<void> { this._status = 'disconnected'; this.handler = null }
  getStatus(): IMChannelStatus { return this._status }
  onMessage(handler: (msg: InboundIMMessage) => void): void { this.handler = handler }
  async send(msg: OutboundIMMessage): Promise<{ ok: boolean; error?: string }> { return { ok: true } }
}

describe('channelRegistry', () => {
  beforeEach(() => {
    clearAdapters()
    clearChannelFactories()
  })

  it('starts empty', () => {
    expect(getAllAdapters()).toHaveLength(0)
    expect(listChannelFactories()).toHaveLength(0)
  })

  it('registers and retrieves an adapter', () => {
    const qq = new MockAdapter('qq')
    registerAdapter(qq)
    expect(getAdapter('qq')).toBe(qq)
  })

  it('returns undefined for unregistered channel', () => {
    expect(getAdapter('wechat' as IMChannelId)).toBeUndefined()
  })

  it('lists all registered adapters', () => {
    registerAdapter(new MockAdapter('qq'))
    registerAdapter(new MockAdapter('wechat'))
    expect(getAllAdapters()).toHaveLength(2)
  })

  it('boot updates status to connected', async () => {
    const qq = new MockAdapter('qq')
    registerAdapter(qq)
    const ctx = {
      getConfig: async () => ({}),
      getSecrets: async () => ({}),
      get: async () => null,
      persist: async () => {},
    }
    await qq.boot(ctx)
    expect(qq.getStatus()).toBe('connected')
  })
})

describe('channelRegistry factories（渠道开放化）', () => {
  beforeEach(() => {
    clearAdapters()
    clearChannelFactories()
  })

  it('registers and creates adapters via factory', () => {
    registerChannelFactory({ channelId: 'telegram', label: 'Telegram', create: () => new MockAdapter('telegram') })
    const factory = getChannelFactory('telegram')
    expect(factory).toBeDefined()
    expect(factory!.label).toBe('Telegram')

    const adapter = factory!.create()
    expect(adapter.channelId).toBe('telegram')
  })

  it('lists registered factories', () => {
    registerChannelFactory({ channelId: 'qq', label: 'QQ', create: () => new MockAdapter('qq') })
    registerChannelFactory({ channelId: 'wechat', label: '微信', create: () => new MockAdapter('wechat') })
    const ids = listChannelFactories().map((f) => f.channelId)
    expect(ids).toContain('qq')
    expect(ids).toContain('wechat')
  })

  it('first registration wins (idempotent, HMR-safe)', () => {
    registerChannelFactory({ channelId: 'qq', label: 'QQ', create: () => new MockAdapter('qq') })
    registerChannelFactory({ channelId: 'qq', label: '另一个 QQ', create: () => new MockAdapter('qq') })
    expect(listChannelFactories()).toHaveLength(1)
    expect(getChannelFactory('qq')!.label).toBe('QQ')
  })

  it('returns undefined for unregistered factory', () => {
    expect(getChannelFactory('nonexistent')).toBeUndefined()
  })
})
