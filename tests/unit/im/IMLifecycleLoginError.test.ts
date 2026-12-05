// IM 渠道登录失败的那句话，最终是设置窗里扫码框下面的错误文本
// （`ImSettings.vue:143` 监听 `im://login-fail` 并把 `e.payload.error` 写进 `qrError.value`）。
// 而 `IMLifecycle.startLogin` 的 catch 里写的是 `String(e)` —— 后端 `ErrorPayload` 是普通对象
// （`Result<_, ErrorPayload>` ⇒ invoke reject 出对象，不是 Error）⇒ 屏幕上就是 `[object Object]`。
// 这是第一百一十八批量出的 77 处里的一族（IM 侧），第一百二十四批。断言取"该事件的全部 emit 载荷"
// 整体相等：没广播就是 `[]`，不会因为"根本没采到"而假绿。
import { describe, it, expect, vi, beforeEach } from 'vitest'
import { mockListen, mockEmit } from '../../mocks/tauri-event'
import { EVENT } from '@/types/events'

const login = vi.fn()
const pollLogin = vi.fn()

// 渠道注册表换成一棵只有假适配器的桩：startLogin 只问 getAdapter + isLoginCapable(login/pollLogin)。
// `./channels` 是"副作用注册内置渠道工厂"的模块，本用例不测它 ⇒ 直接换成空模块，
// 免得把 QQ/微信适配器本体的依赖（HTTP/加密/bindings）拖进来当噪声。
vi.mock('@/core/im/channels', () => ({}))
vi.mock('@/core/im/router', () => ({ IMRouter: class { async start() { return undefined } } }))

vi.mock('@/core/im/channelRegistry', () => ({
  registerAdapter: vi.fn(),
  registerChannelFactory: vi.fn(),
  getAdapter: vi.fn(() => ({ id: 'wechat', status: 'connected', login, pollLogin })),
  getAllAdapters: vi.fn(() => []),
  getChannelFactory: vi.fn(() => undefined),
  listChannelFactories: vi.fn(() => []),
}))

const captured = new Map<string, (e: { payload: unknown }) => unknown>()

/** 每个用例都要一个**新实例**：`getInstance()` 的单例带着 `initialized` 标记，
 *  第二个用例的 init() 会早退 ⇒ 监听器根本不会再注册（我第一版就撞在这）。 */
async function boot() {
  const { IMLifecycle } = await import('@/core/im/IMLifecycle')
  const lifecycle = new IMLifecycle()
  await lifecycle.init()
  return lifecycle
}

describe('IM 登录失败广播的是后端那句中文', () => {
  beforeEach(() => {
    captured.clear()
    mockEmit.mockReset()
    mockListen.mockImplementation((ev: string, h: (e: { payload: unknown }) => unknown) => {
      captured.set(ev, h)
      return vi.fn()
    })
    login.mockReset()
    pollLogin.mockReset()
  })

  it('adapter.login 以 ErrorPayload 失败 ⇒ error 是那句中文（带"可重试"），不是 [object Object]', async () => {
    await boot()
    const handler = captured.get(EVENT.IM_LOGIN)
    expect(typeof handler).toBe('function')

    login.mockRejectedValue({ code: 'IM_ERROR', message: '微信扫码组件未就绪', retryable: true })
    await handler!({ payload: { channel: 'wechat' } })

    const fails = mockEmit.mock.calls.filter(c => c[0] === EVENT.IM_LOGIN_FAIL).map(c => c[1])
    expect(fails).toEqual([{ channel: 'wechat', error: '微信扫码组件未就绪（可重试）' }])
  })

  it('真 Error 仍然只用 message（别把 helper 过拟合到 payload 一种形状）', async () => {
    await boot()
    const handler = captured.get(EVENT.IM_LOGIN)
    expect(typeof handler).toBe('function')

    login.mockRejectedValue(new Error('网络被中断'))
    await handler!({ payload: { channel: 'wechat' } })

    const fails = mockEmit.mock.calls.filter(c => c[0] === EVENT.IM_LOGIN_FAIL).map(c => c[1])
    expect(fails).toEqual([{ channel: 'wechat', error: '网络被中断' }])
  })
})
