import { describe, it, expect, vi } from 'vitest'
import { WeChatChannelAdapter } from '@/core/im/channels/wechat/WeChatChannelAdapter'
import type { IMBootContext, OutboundIMMessage } from '@/core/im/types'
import { EVENT } from '@/types/events'

vi.mock('@tauri-apps/api/event', () => ({
  emit: vi.fn(),
  listen: vi.fn(),
}))

function makeCtx(): IMBootContext {
  return {
    getConfig: async () => ({
      qq: { enabled: false, appId: '', appSecretExists: false, botTokenExists: false, sandbox: false, ownerOpenId: null },
      wechat: { enabled: true, botTokenExists: false, botId: '', userId: '', loginTime: 0, ownerIlinkUserId: null },
    }),
    getSecrets: async () => ({ qqAppSecret: '', qqBotToken: '', wechatBotToken: '', wechatSyncBuf: '', wechatBaseUrl: '', wechatContextTokens: {} }),
    get: async () => null,
    persist: async () => {},
  }
}

function createMockClient() {
  return {
    login: vi.fn(),
    pollQrCode: vi.fn(),
    getUpdates: vi.fn().mockRejectedValue(new Error('Not logged in')),
    sendMessage: vi.fn().mockResolvedValue({ ok: true }),
    clearSession: vi.fn(),
    isLoggedIn: vi.fn().mockReturnValue(false),
    setCredentials: vi.fn(),
    setSyncBuf: vi.fn(),
    setContextTokens: vi.fn(),
    setOnSyncBufUpdated: vi.fn(),
    setOnCredentialsUpdated: vi.fn(),
    setOnContextTokensUpdated: vi.fn(),
    submitVerifyCode: vi.fn(),
  }
}

describe('WeChatChannelAdapter', () => {
  it('reports disconnected initially', () => {
    const adapter = new WeChatChannelAdapter(createMockClient())
    expect(adapter.getStatus()).toBe('disconnected')
  })

  it('has correct channelId', () => {
    const adapter = new WeChatChannelAdapter(createMockClient())
    expect(adapter.channelId).toBe('wechat')
  })

  it('send requires replyToken', async () => {
    const client = createMockClient()
    client.sendMessage = vi.fn().mockImplementation((_to: string, _text: string, contextToken: string) => {
      if (!contextToken) return Promise.resolve({ ok: false, error: 'context_token is required' })
      return Promise.resolve({ ok: true })
    })
    const adapter = new WeChatChannelAdapter(client)
    const msg: OutboundIMMessage = {
      channel: 'wechat',
      externalUserId: 'user1',
      externalConversationId: 'conv1',
      text: 'hello'
    }
    const result = await adapter.send(msg)
    expect(result.ok).toBe(false)
    expect(result.error).toContain('context_token')
  })

  it('boot without credentials sets status to connecting, not connected', async () => {
    const adapter = new WeChatChannelAdapter(createMockClient())
    const ok = await adapter.boot(makeCtx())
    expect(ok).toBe(true) // 微信无预置凭证要求：恒启动轮询，等待扫码登录
    expect(adapter.getStatus()).toBe('connecting')
    await adapter.stop()
  })

  it('getUpdates success transitions status to connected', async () => {
    const client = createMockClient()
    client.isLoggedIn.mockReturnValue(true)
    client.getUpdates.mockResolvedValue([])

    const adapter = new WeChatChannelAdapter(client)
    await adapter.boot(makeCtx())
    await new Promise(r => setTimeout(r, 50))
    expect(adapter.getStatus()).toBe('connected')
    await adapter.stop()
  })

  it('stop changes status to disconnected', async () => {
    const adapter = new WeChatChannelAdapter(createMockClient())
    await adapter.boot(makeCtx())
    await adapter.stop()
    expect(adapter.getStatus()).toBe('disconnected')
  })

  it('SESSION_EXPIRED (pollLoop reactive -14) clears session and emits IM_LOGIN_REQUIRED once', async () => {
    const client = createMockClient()
    client.isLoggedIn.mockReturnValue(true)
    // 第一次 getUpdates 抛 SESSION_EXPIRED；clearSession 后 isLoggedIn=false → 自旋等待
    client.getUpdates.mockRejectedValueOnce(new Error('SESSION_EXPIRED'))
    const { emit } = await import('@tauri-apps/api/event')

    const adapter = new WeChatChannelAdapter(client)
    await adapter.boot(makeCtx())
    await new Promise(r => setTimeout(r, 100))

    // 响应式过期：清理内存会话一次 + 发一次重登广播
    const loginRequiredCalls = (emit as ReturnType<typeof vi.fn>).mock.calls.filter(c => c[0] === EVENT.IM_LOGIN_REQUIRED)
    expect(loginRequiredCalls.length).toBe(1)
    expect(client.clearSession).toHaveBeenCalledTimes(1)

    // stop() 静默停止：不再触发重登广播
    await adapter.stop()
    const afterStop = (emit as ReturnType<typeof vi.fn>).mock.calls.filter(c => c[0] === EVENT.IM_LOGIN_REQUIRED)
    expect(afterStop.length).toBe(1)
  })

  it('stop is silent: no IM_LOGIN_REQUIRED emitted on user-initiated stop', async () => {
    const client = createMockClient()
    client.isLoggedIn.mockReturnValue(true)
    client.getUpdates.mockResolvedValue([])
    const { emit } = await import('@tauri-apps/api/event')
    ;(emit as ReturnType<typeof vi.fn>).mockClear()

    const adapter = new WeChatChannelAdapter(client)
    await adapter.boot(makeCtx())
    await new Promise(r => setTimeout(r, 50))
    await adapter.stop()

    const loginRequiredCalls = (emit as ReturnType<typeof vi.fn>).mock.calls.filter(c => c[0] === EVENT.IM_LOGIN_REQUIRED)
    expect(loginRequiredCalls.length).toBe(0)
  })
})
