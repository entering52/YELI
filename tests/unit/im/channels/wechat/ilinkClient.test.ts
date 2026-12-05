import { describe, it, expect, vi, beforeEach } from 'vitest'
import { ILinkClient } from '@/core/im/channels/wechat/ilinkClient'
import { fetch as mockFetch } from '@tauri-apps/plugin-http'
import QRCode from 'qrcode'

vi.mock('@tauri-apps/plugin-http')
vi.mock('qrcode', () => ({ default: { toDataURL: vi.fn() } }))

const mockQRDataUrl = 'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg=='

describe('ILinkClient', () => {
  let client: ILinkClient

  beforeEach(() => {
    vi.clearAllMocks()
    client = new ILinkClient()
    vi.mocked(QRCode.toDataURL).mockResolvedValue(mockQRDataUrl)
  })

  it('login uses POST with local_token_list (官方协议) and calls QRCode.toDataURL', async () => {
    mockFetch.mockResolvedValue({
      ok: true,
      json: () => Promise.resolve({ qrcode_img_content: 'https://weixin.qq.com/l/test123', qrcode: 'token123' })
    })
    const result = await client.login()
    expect(result.qrcodeUrl).toBe(mockQRDataUrl)
    expect(result.qrcode).toBe('token123')
    expect(QRCode.toDataURL).toHaveBeenCalledWith('https://weixin.qq.com/l/test123', expect.objectContaining({ width: 300 }))
    const call = mockFetch.mock.calls[0]
    // 官方 fetchQRCode：POST + local_token_list（服务端据此识别已绑定账号）
    expect(call[1].method).toBe('POST')
    expect(JSON.parse(call[1].body)).toEqual({ local_token_list: [] })
  })

  it('login throws on non-ok response', async () => {
    mockFetch.mockResolvedValue({
      ok: false, status: 500,
      text: () => Promise.resolve('Internal Server Error'),
      json: () => Promise.resolve({})
    })
    await expect(client.login()).rejects.toThrow('HTTP 500: Internal Server Error')
  })

  it('login throws on API error field', async () => {
    mockFetch.mockResolvedValue({
      ok: true,
      json: () => Promise.resolve({ error: '二维码生成异常' })
    })
    await expect(client.login()).rejects.toThrow('二维码生成异常')
  })

  it('login throws on empty qrcode_img_content', async () => {
    mockFetch.mockResolvedValue({
      ok: true,
      json: () => Promise.resolve({})
    })
    await expect(client.login()).rejects.toThrow('二维码内容为空')
  })

  it('pollQrCode returns { status: wait } for unknown status', async () => {
    mockFetch.mockResolvedValue({
      ok: true,
      status: 200,
      text: vi.fn().mockResolvedValue(''),
      json: () => Promise.resolve({ status: 'waiting' })
    })
    const result = await client.pollQrCode('qrcode123')
    expect(result).toEqual({ status: 'wait' })
  })

  it('pollQrCode returns credentials when confirmed', async () => {
    mockFetch.mockResolvedValue({
      ok: true,
      status: 200,
      text: vi.fn().mockResolvedValue(''),
      json: () => Promise.resolve({
        status: 'confirmed',
        bot_token: 'bt_xxx',
        ilink_bot_id: 'bot123',
        ilink_user_id: 'user456',
        baseurl: 'https://custom.weixin.qq.com'
      })
    })
    const result = await client.pollQrCode('qrcode123')
    expect(result.status).toBe('confirmed')
    if (result.status !== 'confirmed') return
    expect(result.credentials.token).toBe('bt_xxx')
    expect(result.credentials.botId).toBe('bot123')
    expect(result.credentials.baseUrl).toBe('https://custom.weixin.qq.com')
  })

  it('getUpdates returns messages on success', async () => {
    mockFetch.mockResolvedValue({
      json: () => Promise.resolve({
        ret: 0,
        get_updates_buf: 'buf_abc',
        msgs: [{
          seq: 1, message_id: 'mid1', from_user_id: 'fu1',
          to_user_id: 'tu1', create_time_ms: 1000,
          message_type: 1, context_token: 'ct1',
          item_list: [{ type: 1, text_item: { text: 'hello' } }]
        }]
      })
    })
    ;(client as any).credentials = { token: 't', botId: 'b', userId: 'u', baseUrl: 'https://base' }

    const msgs = await client.getUpdates()
    expect(msgs).toHaveLength(1)
    expect(msgs[0].text).toBe('hello')
    expect(msgs[0].messageId).toBe('mid1')
  })

  it('getUpdates extracts voice-to-text and quoted message body (官方 bodyFromItemList)', async () => {
    mockFetch.mockResolvedValue({
      json: () => Promise.resolve({
        ret: 0,
        msgs: [
          {
            seq: 1, message_id: 'mid_v', from_user_id: 'fu1', to_user_id: 'tu1',
            create_time_ms: 1000, message_type: 1, context_token: 'ct1',
            // 语音消息：text 字段为服务端转写
            item_list: [{ type: 3, voice_item: { text: '语音转写内容' } }]
          },
          {
            seq: 2, message_id: 'mid_r', from_user_id: 'fu1', to_user_id: 'tu1',
            create_time_ms: 2000, message_type: 1, context_token: 'ct2',
            // 引用消息：引用另一条文本消息
            item_list: [{
              type: 1,
              text_item: { text: '回复内容' },
              ref_msg: { title: '原消息标题', message_item: { type: 1, text_item: { text: '被引用的文本' } } }
            }]
          },
          {
            seq: 3, message_id: 'mid_m', from_user_id: 'fu1', to_user_id: 'tu1',
            create_time_ms: 3000, message_type: 1, context_token: 'ct3',
            // 多 item：首个非文本 item（如图片）+ 后续文本 item
            item_list: [{ type: 2, image_item: {} }, { type: 1, text_item: { text: '图片后面的文字' } }]
          }
        ]
      })
    })
    ;(client as any).credentials = { token: 't', botId: 'b', userId: 'u', baseUrl: 'https://base' }

    const msgs = await client.getUpdates()
    expect(msgs[0].text).toBe('语音转写内容')
    expect(msgs[1].text).toBe('[引用: 原消息标题 | 被引用的文本]\n回复内容')
    expect(msgs[2].text).toBe('图片后面的文字')
  })

  it('getUpdates returns empty array when no messages', async () => {
    mockFetch.mockResolvedValue({
      json: () => Promise.resolve({ ret: 0, msgs: [] })
    })
    ;(client as any).credentials = { token: 't', botId: 'b', userId: 'u', baseUrl: 'https://base' }

    const msgs = await client.getUpdates()
    expect(msgs).toEqual([])
  })

  it('getUpdates throws on SESSION_EXPIRED', async () => {
    mockFetch.mockResolvedValue({
      json: () => Promise.resolve({ ret: -14 })
    })
    ;(client as any).credentials = { token: 't', botId: 'b', userId: 'u', baseUrl: 'https://base' }

    await expect(client.getUpdates()).rejects.toThrow('SESSION_EXPIRED')
  })

  it('getUpdates throws when not logged in', async () => {
    await expect(client.getUpdates()).rejects.toThrow('Not logged in')
  })

  it('sendMessage returns ok:true on success', async () => {
    mockFetch.mockResolvedValue({
      json: () => Promise.resolve({ ret: 0 })
    })
    ;(client as any).credentials = { token: 't', botId: 'b', userId: 'u', baseUrl: 'https://base' }

    const result = await client.sendMessage('to_user', 'hello', 'ct1')
    expect(result.ok).toBe(true)
  })

  it('sendMessage returns rate_limited on errcode -2', async () => {
    mockFetch.mockResolvedValue({
      json: () => Promise.resolve({ errcode: -2 })
    })
    ;(client as any).credentials = { token: 't', botId: 'b', userId: 'u', baseUrl: 'https://base' }

    const result = await client.sendMessage('to_user', 'hello', 'ct1')
    expect(result.ok).toBe(false)
    expect(result.error).toBe('rate_limited')
  })

  it('sendMessage returns error on SESSION_EXPIRED', async () => {
    mockFetch.mockResolvedValue({
      json: () => Promise.resolve({ errcode: -14 })
    })
    ;(client as any).credentials = { token: 't', botId: 'b', userId: 'u', baseUrl: 'https://base' }

    const result = await client.sendMessage('to_user', 'hello', 'ct1')
    expect(result.ok).toBe(false)
    expect(result.error).toContain('SESSION_EXPIRED')
  })

  it('sendMessage returns error when not logged in', async () => {
    const result = await client.sendMessage('to_user', 'hello', 'ct1')
    expect(result.ok).toBe(false)
    expect(result.error).toBe('Not logged in')
  })

  it('clearSession resets state', () => {
    ;(client as any).credentials = { token: 't' } as any
    ;(client as any).updatesBuf = 'buf_xyz'
    client.clearSession()
    expect(client.isLoggedIn()).toBe(false)
  })

  it('isLoggedIn returns false initially', () => {
    expect(client.isLoggedIn()).toBe(false)
  })

  it('isLoggedIn returns true after pollQrCode confirmed', async () => {
    mockFetch.mockResolvedValue({
      ok: true,
      status: 200,
      text: vi.fn().mockResolvedValue(''),
      json: () => Promise.resolve({
        status: 'confirmed',
        bot_token: 'bt_xxx',
        ilink_bot_id: 'bot123',
        ilink_user_id: 'user456'
      })
    })
    await client.pollQrCode('qrcode')
    expect(client.isLoggedIn()).toBe(true)
  })
})
