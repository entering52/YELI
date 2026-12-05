import { describe, it, expect, vi, beforeEach } from 'vitest'
import { QQChannelAdapter } from '@/core/im/channels/qq/QQChannelAdapter'
import type { IMBootContext, OutboundIMMessage } from '@/core/im/types'

const mockFetch = vi.hoisted(() => vi.fn())
vi.mock('@/core/http', () => ({ fetch: mockFetch }))

function makeCtx(qq?: Partial<{ appId: string; appSecret: string }>): IMBootContext {
  return {
    getConfig: async () => ({
      qq: {
        enabled: true,
        appId: qq?.appId ?? '',
        appSecretExists: !!qq?.appSecret,
        botTokenExists: false,
        sandbox: false,
        ownerOpenId: null,
      },
      wechat: { enabled: false, botTokenExists: false, botId: '', userId: '', loginTime: 0, ownerIlinkUserId: null },
    }),
    getSecrets: async () => ({ qqAppSecret: qq?.appSecret ?? '', qqBotToken: '', wechatBotToken: '', wechatSyncBuf: '', wechatBaseUrl: '', wechatContextTokens: {} }),
    get: async () => null,
    persist: async () => {},
  }
}

describe('QQChannelAdapter', () => {
  it('boot returns false without credentials (skip start, not error)', async () => {
    const adapter = new QQChannelAdapter()
    await expect(adapter.boot(makeCtx())).resolves.toBe(false)
  })

  it('boot returns false with empty appId', async () => {
    const adapter = new QQChannelAdapter()
    await expect(adapter.boot(makeCtx({ appId: '', appSecret: 'secret' }))).resolves.toBe(false)
  })

  it('reports disconnected initially', () => {
    const adapter = new QQChannelAdapter()
    expect(adapter.getStatus()).toBe('disconnected')
  })

  it('has correct channelId', () => {
    const adapter = new QQChannelAdapter()
    expect(adapter.channelId).toBe('qq')
  })

  it('extractReplyToken reads msg_id from raw dispatch payload', () => {
    const adapter = new QQChannelAdapter()
    expect(adapter.extractReplyToken?.({ msg_id: 'm1' })).toBe('m1')
    expect(adapter.extractReplyToken?.({})).toBeUndefined()
    expect(adapter.extractReplyToken?.(null)).toBeUndefined()
  })
})

describe('QQChannelAdapter.send 富媒体表情（send_sticker）', () => {
  beforeEach(() => mockFetch.mockReset())

  const mediaMsg: OutboundIMMessage = {
    channel: 'qq',
    externalUserId: 'owner_1',
    externalConversationId: 'owner_1',
    text: '',
    media: { fileName: 's17.png', dataBase64: 'aGVsbG8=' },
  }
  const okJson = (data: unknown) => ({ ok: true, status: 200, json: async () => data })

  it('files 上传（base64）→ file_info → msg_type=7 发送', async () => {
    mockFetch
      .mockResolvedValueOnce(okJson({ file_info: 'fi-123' }))
      .mockResolvedValueOnce(okJson({}))
    const adapter = new QQChannelAdapter()
    const res = await adapter.send(mediaMsg)

    expect(res.ok).toBe(true)
    expect(mockFetch).toHaveBeenCalledTimes(2)
    const [uploadUrl, uploadInit] = mockFetch.mock.calls[0]
    expect(uploadUrl).toBe('https://api.sgroup.qq.com/v2/users/owner_1/files')
    expect(JSON.parse(uploadInit.body)).toEqual({ file_type: 1, file_data: 'aGVsbG8=', srv_send_msg: false })
    const [msgUrl, msgInit] = mockFetch.mock.calls[1]
    expect(msgUrl).toBe('https://api.sgroup.qq.com/v2/users/owner_1/messages')
    const body = JSON.parse(msgInit.body)
    expect(body.msg_type).toBe(7)
    expect(body.media).toEqual({ file_info: 'fi-123' })
  })

  it('上传响应缺 file_info → 明确失败，不再发消息', async () => {
    mockFetch.mockResolvedValueOnce(okJson({}))
    const adapter = new QQChannelAdapter()
    const res = await adapter.send(mediaMsg)

    expect(res.ok).toBe(false)
    expect(res.error).toContain('file_info')
    expect(mockFetch).toHaveBeenCalledTimes(1)
  })

  it('上传 HTTP 错误 → 透出状态码', async () => {
    mockFetch.mockResolvedValueOnce({ ok: false, status: 403, json: async () => ({ code: 1 }) })
    const adapter = new QQChannelAdapter()
    const res = await adapter.send(mediaMsg)

    expect(res.ok).toBe(false)
    expect(res.error).toContain('403')
    expect(mockFetch).toHaveBeenCalledTimes(1)
  })

  it('纯文本消息仍走 msg_type=0，不碰 files 上传', async () => {
    mockFetch.mockResolvedValueOnce(okJson({}))
    const adapter = new QQChannelAdapter()
    const res = await adapter.send({ ...mediaMsg, text: '你好', media: undefined })

    expect(res.ok).toBe(true)
    expect(mockFetch).toHaveBeenCalledTimes(1)
    const [url, init] = mockFetch.mock.calls[0]
    expect(url).toContain('/messages')
    expect(JSON.parse(init.body).msg_type).toBe(0)
  })
})
