import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import type { Mock } from 'vitest'
import { WeChatChannelAdapter } from '../channels/wechat/WeChatChannelAdapter'
import { ILinkClient } from '../channels/wechat/ilinkClient'
import type { ILinkCredentials, QRStatus } from '../channels/wechat/ilinkClient'
import type { IMBootContext } from '../types'
import { mockEmit } from '../../../../tests/mocks/tauri-event'
import { EVENT } from '@/types/events'

function makeCtx(overrides?: {
  wechat?: Partial<{ botId: string; userId: string; loginTime: number }>
  secrets?: Partial<{ wechatBotToken: string; wechatSyncBuf: string; wechatBaseUrl: string; wechatContextTokens: Record<string, string> }>
  stored?: Record<string, unknown>
}): IMBootContext & { persist: Mock<(key: string, value: unknown) => Promise<void>> } {
  const stored = overrides?.stored ?? {}
  return {
    getConfig: async () => ({
      qq: { enabled: false, appId: '', appSecretExists: false, botTokenExists: false, sandbox: false, ownerOpenId: null },
      wechat: {
        enabled: true, botTokenExists: false,
        botId: overrides?.wechat?.botId ?? '',
        userId: overrides?.wechat?.userId ?? '',
        loginTime: overrides?.wechat?.loginTime ?? 0,
        ownerIlinkUserId: null,
      },
    }),
    getSecrets: async () => ({
      qqAppSecret: '',
      qqBotToken: '',
      wechatBotToken: overrides?.secrets?.wechatBotToken ?? '',
      wechatSyncBuf: overrides?.secrets?.wechatSyncBuf ?? '',
      wechatBaseUrl: overrides?.secrets?.wechatBaseUrl ?? '',
      wechatContextTokens: overrides?.secrets?.wechatContextTokens ?? {},
    }),
    get: async <T,>(key: string) => (key in stored ? stored[key] as T : null),
    persist: vi.fn<(key: string, value: unknown) => Promise<void>>(),
  }
}

describe('WeChatChannelAdapter（boot 自装配 + 登录能力内化）', () => {
  let adapter: WeChatChannelAdapter
  let mockClient: ILinkClient

  beforeEach(() => {
    mockClient = new ILinkClient()
    // 阻断 pollLoop 触发真实网络请求
    vi.spyOn(mockClient, 'getUpdates').mockResolvedValue([])
    adapter = new WeChatChannelAdapter(mockClient)
  })

  afterEach(async () => {
    // 统一停掉 pollLoop，避免测试间残留轮询定时器
    await adapter.stop()
  })

  describe('login / pollLogin（LoginCapableAdapter 官方状态机）', () => {
    it('login returns LoginPrompt (promptUrl + payload)', async () => {
      vi.spyOn(mockClient, 'login').mockResolvedValue({ qrcodeUrl: 'data:image/png;base64,abc', qrcode: 'token123' })
      const result = await adapter.login()
      expect(result).toEqual({ promptUrl: 'data:image/png;base64,abc', payload: 'token123' })
      expect(mockClient.login).toHaveBeenCalledTimes(1)
    })

    it('login propagates network error', async () => {
      vi.spyOn(mockClient, 'login').mockRejectedValue(new Error('Network error'))
      await expect(adapter.login()).rejects.toThrow('Network error')
    })

    it('pollLogin returns { confirmed: false } when waiting（未确认不写 loginTime）', async () => {
      const ctx = makeCtx()
      await adapter.boot(ctx)
      vi.spyOn(mockClient, 'pollQrCode').mockResolvedValue({ status: 'wait' } as QRStatus)

      const outcome = await adapter.pollLogin({ promptUrl: 'url', payload: 'qrcode_xxx' })
      expect(outcome.confirmed).toBe(false)
      expect(mockClient.pollQrCode).toHaveBeenCalledWith('qrcode_xxx')
      expect(ctx.persist).not.toHaveBeenCalledWith('im.wechat.loginTime', expect.anything())
      await adapter.stop()
    })

    it('pollLogin returns confirmed when 扫码确认 + 凭据/baseurl/登录时间经 ctx 持久化（内化）', async () => {
      const ctx = makeCtx()
      // 捕获 adapter 注册的凭据回调：注册发生在 boot 内，spy 须在 boot 之前挂上
      let credsCb: ((creds: ILinkCredentials) => void) | undefined
      vi.spyOn(mockClient, 'setOnCredentialsUpdated').mockImplementation((cb) => { credsCb = cb })
      await adapter.boot(ctx)
      const creds = { token: 'bot_token_xxx', botId: 'bot_123', userId: 'user_456', baseUrl: 'https://ilinkai.weixin.qq.com' }
      vi.spyOn(mockClient, 'pollQrCode').mockImplementation(async () => {
        credsCb?.(creds)
        return { status: 'confirmed', credentials: creds }
      })

      const outcome = await adapter.pollLogin({ promptUrl: 'url', payload: 'qrcode_xxx' })
      expect(outcome.confirmed).toBe(true)
      expect(ctx.persist).toHaveBeenCalledWith('im.wechat.botToken', 'bot_token_xxx')
      expect(ctx.persist).toHaveBeenCalledWith('im.wechat.botId', 'bot_123')
      expect(ctx.persist).toHaveBeenCalledWith('im.wechat.userId', 'user_456')
      expect(ctx.persist).toHaveBeenCalledWith('im.wechat.baseUrl', 'https://ilinkai.weixin.qq.com')
      expect(ctx.persist).toHaveBeenCalledWith('im.wechat.loginTime', expect.any(Number))
    })

    it('pollLogin propagates error', async () => {
      await adapter.boot(makeCtx())
      vi.spyOn(mockClient, 'pollQrCode').mockRejectedValue(new Error('Network error'))
      await expect(adapter.pollLogin({ promptUrl: 'url', payload: 'qrcode_xxx' })).rejects.toThrow('Network error')
      await adapter.stop()
    })

    it('pollLogin: expired → 预算内自动换码并返回 refreshedPrompt', async () => {
      await adapter.boot(makeCtx())
      vi.spyOn(mockClient, 'login').mockResolvedValue({ qrcodeUrl: 'data:image/png;base64,new', qrcode: 'qrcode_new' })
      vi.spyOn(mockClient, 'pollQrCode').mockResolvedValue({ status: 'expired' })

      const outcome = await adapter.pollLogin({ promptUrl: 'url', payload: 'qrcode_xxx' })
      expect(outcome.confirmed).toBe(false)
      expect(outcome.refreshedPrompt).toEqual({ promptUrl: 'data:image/png;base64,new', payload: 'qrcode_new' })
    })

    it('pollLogin: 换码预算耗尽（3 次）→ 抛错终止登录', async () => {
      await adapter.boot(makeCtx())
      vi.spyOn(mockClient, 'login').mockResolvedValue({ qrcodeUrl: 'data:image/png;base64,x', qrcode: 'q1' })
      vi.spyOn(mockClient, 'pollQrCode').mockResolvedValue({ status: 'expired' })

      const prompt = { promptUrl: 'url', payload: 'qrcode_xxx' }
      for (let i = 0; i < 3; i++) {
        const outcome = await adapter.pollLogin(prompt)
        expect(outcome.refreshedPrompt).toBeDefined()
      }
      await expect(adapter.pollLogin(prompt)).rejects.toThrow('二维码多次失效')
    })

    it('pollLogin: need_verifycode → needInput（透传服务端 verify_tip）', async () => {
      await adapter.boot(makeCtx())
      vi.spyOn(mockClient, 'pollQrCode').mockResolvedValue({ status: 'need_verifycode', verifyTip: '验证码输入错误' })

      const outcome = await adapter.pollLogin({ promptUrl: 'url', payload: 'qrcode_xxx' })
      expect(outcome.confirmed).toBe(false)
      expect(outcome.needInput?.hint).toBe('验证码输入错误')
    })

    it('pollLogin: binded_redirect 且本地凭证有效 → 直接 confirmed（无需重扫）', async () => {
      await adapter.boot(makeCtx({ wechat: { botId: 'b1', userId: 'u1' }, secrets: { wechatBotToken: 'wx_t' } }))
      vi.spyOn(mockClient, 'pollQrCode').mockResolvedValue({ status: 'binded_redirect' })

      const outcome = await adapter.pollLogin({ promptUrl: 'url', payload: 'qrcode_xxx' })
      expect(outcome.confirmed).toBe(true)
    })

    it('submitLoginInput 透传 client.submitVerifyCode（配对验证码）', () => {
      const spy = vi.spyOn(mockClient, 'submitVerifyCode')
      adapter.submitLoginInput('1234')
      expect(spy).toHaveBeenCalledWith('1234')
    })
  })

  describe('boot（配置自装配）', () => {
    it('恢复持久化凭据：setCredentials（含持久化 baseUrl）+ setSyncBuf + contextTokens', async () => {
      const setCredentials = vi.spyOn(mockClient, 'setCredentials')
      const setSyncBuf = vi.spyOn(mockClient, 'setSyncBuf')
      const setContextTokens = vi.spyOn(mockClient, 'setContextTokens')

      // baseUrl / contextTokens 经 getSecrets 回读（**不**放 stored）：stored 只喂
      // ctx.get = configGet，而读侧对 im.wechat.* 敏感前缀恒返回 null —— 与真实门禁
      // 同形，故本用例同时是回归测试：若实现退回 ctx.get，恢复会静默退化。
      const ctx = makeCtx({
        wechat: { botId: 'b1', userId: 'u1', loginTime: 1780000000000 },
        secrets: {
          wechatBotToken: 'wx_t',
          wechatSyncBuf: 'sb1',
          wechatBaseUrl: 'https://ilinkai-idc.weixin.qq.com',
          wechatContextTokens: { 'user@im.wechat': 'ctx_tok_1' },
        },
      })
      const ok = await adapter.boot(ctx)

      expect(ok).toBe(true)
      expect(setCredentials).toHaveBeenCalledWith(expect.objectContaining({
        token: 'wx_t', botId: 'b1', userId: 'u1', baseUrl: 'https://ilinkai-idc.weixin.qq.com',
      }))
      expect(setSyncBuf).toHaveBeenCalledWith('sb1')
      expect(setContextTokens).toHaveBeenCalledWith({ 'user@im.wechat': 'ctx_tok_1' })
      await adapter.stop()
    })

    it('无持久化 baseUrl 时回退默认域名', async () => {
      const setCredentials = vi.spyOn(mockClient, 'setCredentials')
      await adapter.boot(makeCtx({ wechat: { botId: 'b1', userId: 'u1' }, secrets: { wechatBotToken: 'wx_t' } }))
      expect(setCredentials).toHaveBeenCalledWith(expect.objectContaining({ baseUrl: 'https://ilinkai.weixin.qq.com' }))
      await adapter.stop()
    })

    it('无凭据时不恢复但照常启动（等待扫码登录）', async () => {
      const setCredentials = vi.spyOn(mockClient, 'setCredentials')

      const ok = await adapter.boot(makeCtx())

      expect(ok).toBe(true)
      expect(setCredentials).not.toHaveBeenCalled()
      await adapter.stop()
    })

    it('syncBuf 更新经 ctx.persist 持久化', async () => {
      const ctx = makeCtx({ secrets: { wechatBotToken: 'wx_t', wechatSyncBuf: 'sb0' } })
      await adapter.boot(ctx)

      // 模拟 client 收到新游标回调（boot 已接线 setOnSyncBufUpdated → ctx.persist）
      mockClient.setSyncBuf('sb2')
      ;(mockClient as unknown as { onSyncBufUpdated?: (buf: string) => void }).onSyncBufUpdated?.('sb2')
      await new Promise(r => setTimeout(r, 0))
      expect(ctx.persist).toHaveBeenCalledWith('im.wechat.syncBuf', 'sb2')
      await adapter.stop()
    })

    it('contextTokens 更新经 ctx.persist 持久化（contextTokenStore 语义）', async () => {
      const ctx = makeCtx({ secrets: { wechatBotToken: 'wx_t' } })
      await adapter.boot(ctx)

      ;(mockClient as unknown as { onContextTokensUpdated?: (tokens: Record<string, string>) => void }).onContextTokensUpdated?.({ 'u@im.wechat': 't1' })
      await new Promise(r => setTimeout(r, 0))
      expect(ctx.persist).toHaveBeenCalledWith('im.wechat.contextTokens', { 'u@im.wechat': 't1' })
      await adapter.stop()
    })

    it('空 syncBuf 归一为空字符串（B7：undefined 会丢游标）', async () => {
      const setSyncBuf = vi.spyOn(mockClient, 'setSyncBuf')
      await adapter.boot(makeCtx({ wechat: { botId: 'b1', userId: 'u1' }, secrets: { wechatBotToken: 'wx_t' } }))
      expect(setSyncBuf).toHaveBeenCalledWith('')
      await adapter.stop()
    })
  })

  describe('会话过期（响应式：服务器 -14 为唯一真相源）', () => {
    it('SESSION_EXPIRED → 清理持久化会话（凭证/游标/context_tokens）+ 拉起重登', async () => {
      const ctx = makeCtx({
        wechat: { botId: 'b1', userId: 'u1', loginTime: 1780000000000 },
        secrets: { wechatBotToken: 'wx_t', wechatSyncBuf: 'sb1' },
      })
      vi.spyOn(mockClient, 'getUpdates').mockRejectedValue(new Error('SESSION_EXPIRED'))
      // 状态经 onStatusChange 上报（渠道不自行 emit，由 lifecycle 统一转事件）
      const statuses: string[] = []
      adapter.onStatusChange?.((s) => statuses.push(s))

      await adapter.boot(ctx)
      // pollLoop 异步处理：等待 catch 分支（清理 + 状态上报）完成
      await new Promise(r => setTimeout(r, 50))

      expect(ctx.persist).toHaveBeenCalledWith('im.wechat.botToken', '')
      expect(ctx.persist).toHaveBeenCalledWith('im.wechat.botId', '')
      expect(ctx.persist).toHaveBeenCalledWith('im.wechat.userId', '')
      expect(ctx.persist).toHaveBeenCalledWith('im.wechat.loginTime', 0)
      expect(ctx.persist).toHaveBeenCalledWith('im.wechat.syncBuf', '')
      expect(ctx.persist).toHaveBeenCalledWith('im.wechat.contextTokens', {})
      expect(ctx.persist).toHaveBeenCalledWith('im.wechat.baseUrl', null)
      expect(mockClient.isLoggedIn()).toBe(false)
      expect(statuses).toContain('reconnecting')
      expect(mockEmit).toHaveBeenCalledWith(EVENT.IM_LOGIN_REQUIRED, { channel: 'wechat', reason: 'session-expired' })
      await adapter.stop()
    })
  })

  // ── 徽标恢复回归：connecting → connected 必须上报 ──
  // 原实现只在错误/重连分支自行 emit，成功恢复的 connecting→connected 翻转
  // （pollLoop 内）无人上报，设置页徽标会永远停在「连接中」。
  describe('状态跃迁上报（onStatusChange）', () => {
    it('登录凭证就绪后 connecting → connected 经 onStatusChange 上报', async () => {
      const statuses: string[] = []
      adapter.onStatusChange?.((s) => statuses.push(s))

      await adapter.boot(makeCtx()) // 无凭证 → connecting
      expect(statuses[0]).toBe('connecting')

      // 等价扫码确认时 client 内部注入凭证（mock pollQrCode 会绕过真实实现的
      // setCredentials，故此处直接调用，模拟确认后的登录态）
      mockClient.setCredentials({
        token: 't', botId: 'b', userId: 'scanner@im.wechat',
        baseUrl: 'https://ilinkai.weixin.qq.com',
      })

      // pollLoop 下一轮 getUpdates 成功（beforeEach 已 mockResolvedValue([])）→ connected
      await vi.waitFor(() => expect(statuses).toContain('connected'), { timeout: 5000 })
      await adapter.stop()
    })
  })

  describe('send（context_token 回填）', () => {
    it('replyToken 缺省时由 client 回填该用户最近入站 context_token', async () => {
      await adapter.boot(makeCtx({ wechat: { botId: 'b1', userId: 'u1' }, secrets: { wechatBotToken: 'wx_t' } }))
      const spy = vi.spyOn(mockClient, 'sendMessage').mockResolvedValue({ ok: true })

      await adapter.send({ channel: 'wechat', externalUserId: 'u@im.wechat', externalConversationId: 'u@im.wechat', text: 'hi' })
      expect(spy).toHaveBeenCalledWith('u@im.wechat', 'hi', '')
      await adapter.stop()
    })

    it('replyToken 优先透传，不依赖缓存', async () => {
      await adapter.boot(makeCtx({ wechat: { botId: 'b1', userId: 'u1' }, secrets: { wechatBotToken: 'wx_t' } }))
      const spy = vi.spyOn(mockClient, 'sendMessage').mockResolvedValue({ ok: true })

      await adapter.send({ channel: 'wechat', externalUserId: 'u@im.wechat', externalConversationId: 'u@im.wechat', text: 'hi', replyToken: 'tok_direct' })
      expect(spy).toHaveBeenCalledWith('u@im.wechat', 'hi', 'tok_direct')
      await adapter.stop()
    })
  })

  describe('extractReplyToken', () => {
    it('提取 raw.contextToken', () => {
      expect(adapter.extractReplyToken({ contextToken: 'tok' })).toBe('tok')
      expect(adapter.extractReplyToken({})).toBeUndefined()
      expect(adapter.extractReplyToken(null)).toBeUndefined()
      expect(adapter.extractReplyToken({ contextToken: 123 })).toBeUndefined()
    })
  })

  describe('getLoginAccountId（登录即绑定 owner 的账号来源）', () => {
    it('boot 恢复持久化凭据后返回登录者 userId', async () => {
      await adapter.boot(makeCtx({ wechat: { botId: 'b1', userId: 'u_owner@im.wechat' }, secrets: { wechatBotToken: 'wx_t' } }))
      expect(adapter.getLoginAccountId()).toBe('u_owner@im.wechat')
      await adapter.stop()
    })

    it('无凭据时返回 undefined（未登录，不触发 owner 绑定）', async () => {
      await adapter.boot(makeCtx())
      expect(adapter.getLoginAccountId()).toBeUndefined()
      await adapter.stop()
    })

    it('pollLogin confirmed 后返回登录者 userId', async () => {
      await adapter.boot(makeCtx())
      const creds = { token: 't', botId: 'b', userId: 'scanner@im.wechat', baseUrl: 'https://ilinkai.weixin.qq.com' }
      vi.spyOn(mockClient, 'pollQrCode').mockResolvedValue({ status: 'confirmed', credentials: creds })
      await adapter.pollLogin({ promptUrl: 'url', payload: 'qr' })
      expect(adapter.getLoginAccountId()).toBe('scanner@im.wechat')
      await adapter.stop()
    })

    it('SESSION_EXPIRED 清理后清空 loginAccountId', async () => {
      const ctx = makeCtx({ wechat: { botId: 'b1', userId: 'u1' }, secrets: { wechatBotToken: 'wx_t' } })
      vi.spyOn(mockClient, 'getUpdates').mockRejectedValue(new Error('SESSION_EXPIRED'))
      await adapter.boot(ctx)
      await new Promise(r => setTimeout(r, 50))
      expect(adapter.getLoginAccountId()).toBeUndefined()
      await adapter.stop()
    })
  })
})
