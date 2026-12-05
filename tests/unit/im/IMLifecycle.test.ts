import { describe, it, expect, vi, beforeEach } from 'vitest'
import { IMLifecycle } from '@/core/im/IMLifecycle'
import { clearAdapters, getAdapter, registerAdapter, registerChannelFactory, clearChannelFactories } from '@/core/im/channelRegistry'
import { mockEmit, mockListen } from '../../mocks/tauri-event'
import { mockInvoke } from '../../mocks/tauri-core'
import { EVENT } from '@/types/events'
import type { IMChannelAdapter, IMChannelId, IMChannelStatus, InboundIMMessage, OutboundIMMessage, IMBootContext, LoginPrompt, LoginPollOutcome } from '@/core/im/types'

const { mockGetImConfig, mockGetImChannelSecrets, mockSet, mockGet } = vi.hoisted(() => ({
  mockGetImConfig: vi.fn(),
  mockGetImChannelSecrets: vi.fn(),
  mockSet: vi.fn(),
  mockGet: vi.fn(),
}))

vi.mock('@/composables/useRustConfig', () => ({
  useRustConfig: () => ({
    getImConfig: mockGetImConfig,
    getImChannelSecrets: mockGetImChannelSecrets,
    set: mockSet,
    get: mockGet,
  }),
}))

// 阻断真实渠道工厂注册（QQ/微信 adapter 的 boot 会发起真实网络请求），测试自行注册 mock 工厂
vi.mock('@/core/im/channels', () => ({}))
vi.mock('@/core/im/router', () => ({ IMRouter: vi.fn() }))

function defaultConfig() {
  return {
    qq: { enabled: false, appId: '', appSecretExists: false, botTokenExists: false, sandbox: false, ownerOpenId: null },
    wechat: { enabled: false, botTokenExists: false, botId: '', userId: '', loginTime: 0, ownerIlinkUserId: null },
  }
}

class MockAdapter implements IMChannelAdapter {
  readonly channelId: IMChannelId
  readonly label: string
  boot = vi.fn(async (_ctx: IMBootContext): Promise<boolean> => true)
  stop = vi.fn(async (): Promise<void> => {})
  getStatus = vi.fn((): IMChannelStatus => 'connected')
  onMessage = vi.fn((_h: (msg: InboundIMMessage) => void) => {})
  send = vi.fn(async (_msg: OutboundIMMessage) => ({ ok: true }))
  statusHandler: ((status: IMChannelStatus) => void) | null = null
  onStatusChange = vi.fn((h: (status: IMChannelStatus) => void) => { this.statusHandler = h })
  constructor(id: IMChannelId, label?: string) { this.channelId = id; this.label = label ?? id }
}

class MockLoginAdapter extends MockAdapter {
  login = vi.fn(async (): Promise<LoginPrompt> => ({ promptUrl: 'data:image/png;base64,qr', payload: 'qr-token' }))
  pollLogin = vi.fn(async (_prompt: LoginPrompt): Promise<LoginPollOutcome> => ({ confirmed: true }))
}

/** mockListen 底层签名收窄为 [事件名, 处理器][]，取指定事件的最新监听器 */
type ListenCall = [string, (e: { payload: unknown }) => void | Promise<void>]
function listenerFor(name: string): ((e: { payload: unknown }) => void | Promise<void>) | undefined {
  const calls = mockListen.mock.calls as unknown as ListenCall[]
  return calls.filter(([n]) => n === name).at(-1)?.[1]
}

function freshLifecycle(): IMLifecycle {
  const inst = (IMLifecycle as unknown as { instance?: IMLifecycle }).instance
  if (inst) inst.stop()
  ;(IMLifecycle as unknown as { instance: IMLifecycle | null }).instance = null
  return IMLifecycle.getInstance()
}

describe('IMLifecycle（渠道开放化：工厂驱动 + 通用登录）', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    mockGetImConfig.mockResolvedValue(defaultConfig())
    mockGetImChannelSecrets.mockResolvedValue({ qqAppSecret: '', qqBotToken: '', wechatBotToken: '', wechatSyncBuf: '' })
    mockGet.mockResolvedValue(null)
    clearAdapters()
    clearChannelFactories()
  })

  it('is a singleton', () => {
    const a = IMLifecycle.getInstance()
    const b = IMLifecycle.getInstance()
    expect(a).toBe(b)
  })

  it('isRunning returns false before init', () => {
    expect(freshLifecycle().isRunning()).toBe(false)
  })

  it('init does not crash when all channels disabled / no factories', async () => {
    const lifecycle = freshLifecycle()
    await lifecycle.init()
    expect(lifecycle.isRunning()).toBe(true)
  })

  it('init twice does not re-initialize', async () => {
    const lifecycle = freshLifecycle()
    await lifecycle.init()
    const spy = vi.spyOn(lifecycle as unknown as { startChannel: unknown }, 'startChannel')
    await lifecycle.init()
    expect(spy).not.toHaveBeenCalled()
  })

  it('init boots enabled channels via factories（boot 注入配置上下文）', async () => {
    const adapter = new MockAdapter('qq', 'QQ')
    registerChannelFactory({ channelId: 'qq', label: 'QQ', create: () => adapter })
    mockGetImConfig.mockResolvedValue({ ...defaultConfig(), qq: { ...defaultConfig().qq, enabled: true } })

    const lifecycle = freshLifecycle()
    await lifecycle.init()

    expect(adapter.boot).toHaveBeenCalledTimes(1)
    const ctx = adapter.boot.mock.calls[0][0]
    expect(ctx.getConfig).toBeTypeOf('function')
    expect(ctx.getSecrets).toBeTypeOf('function')
    expect(getAdapter('qq')).toBe(adapter)
    // 消息处理器接线：adapter 收到消息 → router（此处 mock）处理
    expect(adapter.onMessage).toHaveBeenCalled()
  })

  it('init skips disabled channels', async () => {
    const adapter = new MockAdapter('qq')
    registerChannelFactory({ channelId: 'qq', label: 'QQ', create: () => adapter })
    const lifecycle = freshLifecycle()
    await lifecycle.init()
    expect(adapter.boot).not.toHaveBeenCalled()
  })

  it('startChannel with unregistered channel is a no-op', async () => {
    const lifecycle = freshLifecycle()
    await expect(lifecycle.restart('telegram')).resolves.toBeUndefined()
    expect(getAdapter('telegram')).toBeUndefined()
  })

  it('boot returning false (credentials missing) does not throw and adapter stays registered', async () => {
    const adapter = new MockAdapter('qq')
    adapter.boot.mockResolvedValue(false)
    registerChannelFactory({ channelId: 'qq', label: 'QQ', create: () => adapter })

    const lifecycle = freshLifecycle()
    await expect(lifecycle.restart('qq')).resolves.toBeUndefined()
    expect(adapter.boot).toHaveBeenCalled()
    expect(getAdapter('qq')).toBe(adapter)
  })

  it('restart stops then re-boots the registered adapter', async () => {
    const adapter = new MockAdapter('qq')
    registerChannelFactory({ channelId: 'qq', label: 'QQ', create: () => adapter })
    mockGetImConfig.mockResolvedValue({ ...defaultConfig(), qq: { ...defaultConfig().qq, enabled: true } })
    const lifecycle = freshLifecycle()
    await lifecycle.init()
    expect(adapter.boot).toHaveBeenCalledTimes(1)
    await lifecycle.restart('qq')
    expect(adapter.stop).toHaveBeenCalledTimes(1)
    expect(adapter.boot).toHaveBeenCalledTimes(2)
  })

  it('stop stops all adapters and resets running state', async () => {
    const adapter = new MockAdapter('qq')
    registerChannelFactory({ channelId: 'qq', label: 'QQ', create: () => adapter })
    // 渠道需启用：init 才会经工厂创建并注册 adapter（stop 遍历的是运行实例注册表）
    mockGetImConfig.mockResolvedValue({ ...defaultConfig(), qq: { ...defaultConfig().qq, enabled: true } })
    const lifecycle = freshLifecycle()
    await lifecycle.init()
    await lifecycle.stop()
    expect(adapter.stop).toHaveBeenCalledTimes(1)
    expect(lifecycle.isRunning()).toBe(false)
  })

  describe('状态跃迁转发（onStatusChange → IM_STATUS_CHANGED）', () => {
    // 回归：渠道内部跃迁（长轮询 connecting→connected 恢复、断线重连成功）原先
    // 只有命令处理器事后 emit 兜底，内部跃迁无人上报 → 设置页徽标停在旧值。
    it('渠道内部跃迁经 lifecycle 统一广播', async () => {
      const adapter = new MockAdapter('wechat')
      registerChannelFactory({ channelId: 'wechat', label: '微信', create: () => adapter })
      mockGetImConfig.mockResolvedValue({ ...defaultConfig(), wechat: { ...defaultConfig().wechat, enabled: true } })

      const lifecycle = freshLifecycle()
      await lifecycle.init()

      // boot 前已装配转发通道
      expect(adapter.onStatusChange).toHaveBeenCalled()
      mockEmit.mockClear()

      adapter.statusHandler?.('connected')
      // relayStatus 内含动态 import，需推进事件循环
      await vi.waitFor(() =>
        expect(mockEmit).toHaveBeenCalledWith(EVENT.IM_STATUS_CHANGED, { channel: 'wechat', status: 'connected' })
      )
    })
  })

  describe('登录即绑定 owner（autoBindOwner）', () => {
    class MockAccountAdapter extends MockAdapter {
      accountId: string | undefined
      constructor(id: IMChannelId, accountId?: string) { super(id); this.accountId = accountId }
      getLoginAccountId = vi.fn((): string | undefined => this.accountId)
    }

    it('boot 后未绑定 owner → 自动绑定登录账号', async () => {
      const adapter = new MockAccountAdapter('wechat', 'scanner@im.wechat')
      registerChannelFactory({ channelId: 'wechat', label: '微信', create: () => adapter })
      mockGetImConfig.mockResolvedValue({ ...defaultConfig(), wechat: { ...defaultConfig().wechat, enabled: true } })
      mockGet.mockResolvedValue(null) // owner 未绑定

      const lifecycle = freshLifecycle()
      await lifecycle.init()

      expect(mockSet).toHaveBeenCalledWith('im.wechat.ownerIlinkUserId', 'scanner@im.wechat')
    })

    it('已绑定 owner（含其他账号）→ 不覆盖', async () => {
      const adapter = new MockAccountAdapter('wechat', 'scanner@im.wechat')
      registerChannelFactory({ channelId: 'wechat', label: '微信', create: () => adapter })
      // 已手动绑定：owner 经 imGetConfig 结构体读取（im.wechat.* 属敏感前缀，
      // configGet 读侧恒返回 null，故此处不能用 mockGet 模拟既有绑定）
      mockGetImConfig.mockResolvedValue({
        ...defaultConfig(),
        wechat: { ...defaultConfig().wechat, enabled: true, ownerIlinkUserId: 'someone_else@im.wechat' },
      })

      const lifecycle = freshLifecycle()
      await lifecycle.init()

      expect(mockSet).not.toHaveBeenCalledWith('im.wechat.ownerIlinkUserId', expect.anything())
    })

    it('adapter 未实现 getLoginAccountId → 不触发绑定（可选能力，向后兼容）', async () => {
      const adapter = new MockAdapter('qq')
      registerChannelFactory({ channelId: 'qq', label: 'QQ', create: () => adapter })
      mockGetImConfig.mockResolvedValue({ ...defaultConfig(), qq: { ...defaultConfig().qq, enabled: true } })
      mockGet.mockResolvedValue(null)

      const lifecycle = freshLifecycle()
      await lifecycle.init()

      expect(mockSet).not.toHaveBeenCalledWith('im.qq.ownerOpenId', expect.anything())
    })

    it('绑定失败（配置降级）不阻塞渠道启动', async () => {
      const adapter = new MockAccountAdapter('wechat', 'scanner@im.wechat')
      registerChannelFactory({ channelId: 'wechat', label: '微信', create: () => adapter })
      mockGetImConfig.mockResolvedValue({ ...defaultConfig(), wechat: { ...defaultConfig().wechat, enabled: true } })
      mockGet.mockResolvedValue(null)
      // 降级专用码（通用 CONFIG_ERROR 是普通失败，不再被当作降级吞掉）
      mockSet.mockRejectedValue({
        code: 'CONFIG_UNAVAILABLE',
        message: '配置存储不可用（ConfigManager 初始化失败），请检查 yeli_rust.json 或重启应用',
      })

      const lifecycle = freshLifecycle()
      await lifecycle.init()

      expect(adapter.boot).toHaveBeenCalledTimes(1) // 渠道照常启动
      expect(getAdapter('wechat')).toBe(adapter)
    })
  })

  it('boot ctx persist 转发到 rc.set（配置写入单一出口）', async () => {
    const adapter = new MockAdapter('qq')
    registerChannelFactory({ channelId: 'qq', label: 'QQ', create: () => adapter })
    const lifecycle = freshLifecycle()
    await lifecycle.init()
    await lifecycle.restart('qq')

    const ctx = adapter.boot.mock.calls.at(-1)![0] as IMBootContext
    await ctx.persist('im.qq.someKey', 'value')
    expect(mockSet).toHaveBeenCalledWith('im.qq.someKey', 'value')
    const cfg = await ctx.getConfig()
    expect(cfg).toEqual(defaultConfig())
  })
})

describe('IMLifecycle 通用登录事件（LoginCapableAdapter）', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    mockGetImConfig.mockResolvedValue(defaultConfig())
    mockGetImChannelSecrets.mockResolvedValue({ qqAppSecret: '', qqBotToken: '', wechatBotToken: '', wechatSyncBuf: '' })
    clearAdapters()
    clearChannelFactories()
  })

  it('IM_LOGIN → adapter.login() → 广播 IM_LOGIN_PROMPT（含二维码）', async () => {
    const adapter = new MockLoginAdapter('wechat', '微信')
    registerChannelFactory({ channelId: 'wechat', label: '微信', create: () => adapter })

    const lifecycle = freshLifecycle()
    await lifecycle.init()

    const handler = listenerFor(EVENT.IM_LOGIN)
    expect(handler).toBeDefined()
    await handler!({ payload: { channel: 'wechat' } })

    expect(adapter.login).toHaveBeenCalledTimes(1)
    expect(mockEmit).toHaveBeenCalledWith(EVENT.IM_LOGIN_PROMPT, { channel: 'wechat', promptUrl: 'data:image/png;base64,qr' })
  })

  it('IM_LOGIN 按需启动：未注册 adapter 时先经工厂创建并 boot', async () => {
    const adapter = new MockLoginAdapter('wechat', '微信')
    registerChannelFactory({ channelId: 'wechat', label: '微信', create: () => adapter })

    const lifecycle = freshLifecycle()
    await lifecycle.init()
    expect(adapter.boot).not.toHaveBeenCalled() // init 时未启用

    await listenerFor(EVENT.IM_LOGIN)!({ payload: { channel: 'wechat' } })
    expect(adapter.boot).toHaveBeenCalledTimes(1)
    expect(adapter.login).toHaveBeenCalledTimes(1)
  })

  it('IM_LOGIN_POLL → pollLogin 确认 → 重启渠道 + 广播 confirmed', async () => {
    const adapter = new MockLoginAdapter('wechat', '微信')
    registerChannelFactory({ channelId: 'wechat', label: '微信', create: () => adapter })

    const lifecycle = freshLifecycle()
    await lifecycle.init()
    // 手动注册放在 freshLifecycle 之后：freshLifecycle 会 stop 上一实例并
    // 遍历全局 adapters 注册表，先注册会额外消耗一次 adapter.stop 计数
    registerAdapter(adapter)

    await listenerFor(EVENT.IM_LOGIN)!({ payload: { channel: 'wechat' } })
    await listenerFor(EVENT.IM_LOGIN_POLL)!({ payload: { channel: 'wechat' } })

    expect(adapter.pollLogin).toHaveBeenCalledWith(expect.objectContaining({ payload: 'qr-token' }))
    // 确认后重启（stop + boot）
    expect(adapter.stop).toHaveBeenCalledTimes(1)
    expect(adapter.boot).toHaveBeenCalledTimes(1)
    expect(mockEmit).toHaveBeenCalledWith(EVENT.IM_LOGIN_RESULT, { channel: 'wechat', confirmed: true })
  })

  it('IM_LOGIN_POLL 无 pending prompt 时静默忽略（不广播）', async () => {
    const adapter = new MockLoginAdapter('wechat', '微信')
    registerAdapter(adapter)

    const lifecycle = freshLifecycle()
    await lifecycle.init()

    await listenerFor(EVENT.IM_LOGIN_POLL)!({ payload: { channel: 'wechat' } })
    expect(adapter.pollLogin).not.toHaveBeenCalled()
    expect(mockEmit).not.toHaveBeenCalledWith(EVENT.IM_LOGIN_RESULT, expect.anything())
  })

  it('IM_LOGIN → 不支持交互式登录的渠道 → IM_LOGIN_FAIL', async () => {
    const adapter = new MockAdapter('qq', 'QQ') // 无 login/pollLogin
    registerAdapter(adapter)

    const lifecycle = freshLifecycle()
    await lifecycle.init()

    await listenerFor(EVENT.IM_LOGIN)!({ payload: { channel: 'qq' } })
    expect(mockEmit).toHaveBeenCalledWith(EVENT.IM_LOGIN_FAIL, { channel: 'qq', error: '该渠道不支持交互式登录' })
  })

  it('IM_LOGIN → 未注册渠道 → IM_LOGIN_FAIL', async () => {
    const lifecycle = freshLifecycle()
    await lifecycle.init()

    await listenerFor(EVENT.IM_LOGIN)!({ payload: { channel: 'telegram' } })
    expect(mockEmit).toHaveBeenCalledWith(EVENT.IM_LOGIN_FAIL, { channel: 'telegram', error: '渠道未注册' })
  })

  it('IM_LOGIN_REQUIRED（会话过期）走同一登录流程', async () => {
    const adapter = new MockLoginAdapter('wechat', '微信')
    registerAdapter(adapter)

    const lifecycle = freshLifecycle()
    await lifecycle.init()

    await listenerFor(EVENT.IM_LOGIN_REQUIRED)!({ payload: { channel: 'wechat', reason: 'session-expired' } })
    expect(adapter.login).toHaveBeenCalledTimes(1)
    expect(mockEmit).toHaveBeenCalledWith(EVENT.IM_LOGIN_PROMPT, { channel: 'wechat', promptUrl: 'data:image/png;base64,qr' })
  })

  it('IM_LOGIN_CANCEL 清除 pending prompt（后续 poll 静默）', async () => {
    const adapter = new MockLoginAdapter('wechat', '微信')
    registerAdapter(adapter)

    const lifecycle = freshLifecycle()
    await lifecycle.init()

    await listenerFor(EVENT.IM_LOGIN)!({ payload: { channel: 'wechat' } })
    await listenerFor(EVENT.IM_LOGIN_CANCEL)!({ payload: { channel: 'wechat' } })
    await listenerFor(EVENT.IM_LOGIN_POLL)!({ payload: { channel: 'wechat' } })

    expect(adapter.pollLogin).not.toHaveBeenCalled()
  })
})

describe('IMLifecycle im_send 主动发送回执（2026-08-22）', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    mockGetImConfig.mockResolvedValue(defaultConfig())
    mockGetImChannelSecrets.mockResolvedValue({ qqAppSecret: '', qqBotToken: '', wechatBotToken: '', wechatSyncBuf: '' })
    // im_send 回执路径对 invoke 结果做 .catch 链接——真实 invoke 恒返回 Promise，
    // mock 也必须返回 Promise（否则 "reading 'catch'" 假失败）
    mockInvoke.mockResolvedValue(undefined)
    clearAdapters()
    clearChannelFactories()
  })

  function sendPayload(overrides: Record<string, unknown> = {}) {
    return {
      payload: { requestId: 'req-1', channel: 'qq', toUser: 'owner_1', text: '你好', ...overrides },
    }
  }

  it('IM_SEND_REQUEST → adapter.send() → im_send_result 回执 ok', async () => {
    const adapter = new MockAdapter('qq', 'QQ')
    registerAdapter(adapter)
    const lifecycle = freshLifecycle()
    await lifecycle.init()

    await listenerFor(EVENT.IM_SEND_REQUEST)!(sendPayload())

    expect(adapter.send).toHaveBeenCalledWith({
      channel: 'qq',
      externalUserId: 'owner_1',
      externalConversationId: 'owner_1',
      text: '你好',
    })
    expect(mockInvoke).toHaveBeenCalledWith('im_send_result', { requestId: 'req-1', ok: true, error: null })
  })

  it('渠道未注册 → 回执失败（不调 send）', async () => {
    const lifecycle = freshLifecycle()
    await lifecycle.init()

    await listenerFor(EVENT.IM_SEND_REQUEST)!(sendPayload({ channel: 'telegram' }))

    expect(mockInvoke).toHaveBeenCalledWith('im_send_result', {
      requestId: 'req-1',
      ok: false,
      error: expect.stringContaining('未启动'),
    })
  })

  it('渠道未连接（status !== connected）→ 回执失败', async () => {
    const adapter = new MockAdapter('qq', 'QQ')
    adapter.getStatus.mockReturnValue('disconnected')
    registerAdapter(adapter)
    const lifecycle = freshLifecycle()
    await lifecycle.init()

    await listenerFor(EVENT.IM_SEND_REQUEST)!(sendPayload())

    expect(adapter.send).not.toHaveBeenCalled()
    expect(mockInvoke).toHaveBeenCalledWith('im_send_result', {
      requestId: 'req-1',
      ok: false,
      error: expect.stringContaining('未就绪'),
    })
  })

  it('adapter.send 返回 ok=false → 透传错误回执', async () => {
    const adapter = new MockAdapter('qq', 'QQ')
    adapter.send.mockResolvedValue({ ok: false, error: 'QQ API 403: 主动消息额度不足' })
    registerAdapter(adapter)
    const lifecycle = freshLifecycle()
    await lifecycle.init()

    await listenerFor(EVENT.IM_SEND_REQUEST)!(sendPayload())

    expect(mockInvoke).toHaveBeenCalledWith('im_send_result', {
      requestId: 'req-1',
      ok: false,
      error: 'QQ API 403: 主动消息额度不足',
    })
  })

  it('adapter.send 抛异常 → 回执失败且不冒泡', async () => {
    const adapter = new MockAdapter('qq', 'QQ')
    adapter.send.mockRejectedValue(new Error('network down'))
    registerAdapter(adapter)
    const lifecycle = freshLifecycle()
    await lifecycle.init()

    await expect(listenerFor(EVENT.IM_SEND_REQUEST)!(sendPayload())).resolves.toBeUndefined()

    expect(mockInvoke).toHaveBeenCalledWith('im_send_result', {
      requestId: 'req-1',
      ok: false,
      error: expect.stringContaining('network down'),
    })
  })

  it('send_sticker 表情（media）→ 透传 adapter.send（仅 QQ）', async () => {
    const adapter = new MockAdapter('qq', 'QQ')
    registerAdapter(adapter)
    const lifecycle = freshLifecycle()
    await lifecycle.init()

    const media = { fileName: 's17.png', dataBase64: 'aGVsbG8=' }
    await listenerFor(EVENT.IM_SEND_REQUEST)!(sendPayload({ text: '', media }))

    expect(adapter.send).toHaveBeenCalledWith({
      channel: 'qq',
      externalUserId: 'owner_1',
      externalConversationId: 'owner_1',
      text: '',
      media,
    })
    expect(mockInvoke).toHaveBeenCalledWith('im_send_result', { requestId: 'req-1', ok: true, error: null })
  })

  it('media 经非 QQ 渠道 → 明确回执失败（不做跨平台通用），不调 send', async () => {
    const adapter = new MockAdapter('wechat', '微信')
    registerAdapter(adapter)
    const lifecycle = freshLifecycle()
    await lifecycle.init()

    await listenerFor(EVENT.IM_SEND_REQUEST)!(sendPayload({
      channel: 'wechat',
      text: '',
      media: { fileName: 's17.png', dataBase64: 'aGVsbG8=' },
    }))

    expect(adapter.send).not.toHaveBeenCalled()
    expect(mockInvoke).toHaveBeenCalledWith('im_send_result', {
      requestId: 'req-1',
      ok: false,
      error: expect.stringContaining('仅 QQ'),
    })
  })
})
