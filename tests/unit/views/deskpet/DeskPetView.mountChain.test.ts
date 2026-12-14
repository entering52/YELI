// 批次 259：桌宠窗挂载链上「一处订阅注册抛 ⇒ 连模型引擎带其后全部一起没命」，而窗口是透明的。
//
// 现症（改前 `src/views/deskpet/DeskPetView.vue` 的 `onMounted`，`:248`/`:280`/`:281`/`:289`/`:334` 五处）：
// 每处写成 `listeners.track(await …)`。登记器 `createUnlistenRegistry().track()` 本来就收未 resolve 的注册
// （`Promise.resolve` 归一化、失败只 warn 一句、dispose 后迟到即释放，`useTauriEvents.ts:42-52`），而调用点的
// `await` 把失败抢回挂载链的直线控制流 ⇒ 模型加载复位 / 最小化两路 / 落位保存 / DPI 自适应
// 串在同一条链上，任一路 ACL 被拒就把它**之后的全部**带走。
//
// ⚠️ 半径比批 256/257/258 三窗都狠，因为 `:248` 那一处排在**模型引擎之前**：链一断，`:260 initEngine()`、
// `:270 startTicker()`、`:296 scheduleRandomAction()` 全部没跑，而 canvas 的 `.canvas-hidden` 绑的是
// `modelState !== 'ready'`（`:368`）⇒ **桌宠直接是一片透明**（`modelState` 停在 `idle`）。这个窗口没有标题栏、
// 没有边框、还是点击穿透的 ⇒ 用户看不见任何"出错了"的形状，只会觉得"桌宠自己消失了"，重开还是透明。
// 外层也没有 catch（`:235` 那条 `onMounted(async () => {` 一路直下），异常只是没人接的 rejection。
//
// 所以断言读的是「谁注册了 + 引擎起没起 + 穿透热区挂没挂」，而不是任何错误提示。
//
// 夹具纪律（承批 256 坑②、批 257/258）：会 reject 的替身必须在 `beforeEach` 显式回到成功形状；
// 本窗还额外要覆盖 `mockGetCurrentWindow` —— 根夹具那个默认窗口没有 `setAlwaysOnTop`，链首第二句就 TypeError。
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { ref, nextTick } from 'vue'
import { mount, flushPromises, type VueWrapper } from '@vue/test-utils'
import DeskPetView from '@/views/deskpet/DeskPetView.vue'
import { EVENT } from '@/types/events'
import { mockEmit, mockListen } from '../../../mocks/tauri-event'
import { mockGetCurrentWindow } from '../../../mocks/tauri-window'

const ok = () => Promise.resolve(vi.fn())
const mocks = vi.hoisted(() => ({
  configGet: vi.fn(() => Promise.resolve(null)),
  configSet: vi.fn(() => Promise.resolve()),
  loadTtsConfig: vi.fn(() => Promise.resolve()),
  loadRegistry: vi.fn(() => Promise.resolve()),
  initEngine: vi.fn(() => Promise.resolve(true)),
  setupModelChangeListener: vi.fn(() => Promise.resolve()),
  triggerSpeechBubble: vi.fn(),
  emotionInit: vi.fn(() => Promise.resolve()),
  emotionDispose: vi.fn(),
  startTicker: vi.fn(),
  stopTicker: vi.fn(),
  destroyApp: vi.fn(),
  handleDpiChange: vi.fn(),
  fitAndCenterModel: vi.fn(),
  playRandomAction: vi.fn(),
  getModel: vi.fn(() => ({ getBounds: () => ({ x: 0, y: 0, width: 10, height: 10 }) })),
  onDpiChanged: vi.fn(() => Promise.resolve(vi.fn())),
  onMoved: vi.fn(() => Promise.resolve(vi.fn())),
  setAlwaysOnTop: vi.fn(() => Promise.resolve()),
  setShadow: vi.fn(() => Promise.resolve()),
  outerPosition: vi.fn(async () => ({ x: 12, y: 34 })),
  setClickThrough: vi.fn(() => Promise.resolve()),
  testModelHitCss: vi.fn(() => ({ isHit: true, hitAreaName: 'Head' })),
  startDrag: vi.fn(),
}))

vi.mock('@/composables/useRustConfig', () => ({
  useRustConfig: vi.fn(() => ({ get: mocks.configGet, set: mocks.configSet })),
  clearConfigCache: vi.fn(),
}))
vi.mock('@/composables/useLive2D', () => ({
  useLive2D: vi.fn(() => ({
    live2dCanvas: ref<HTMLCanvasElement | null>(null),
    getManager: () => ({
      startTicker: mocks.startTicker, stopTicker: mocks.stopTicker, destroyApp: mocks.destroyApp,
      handleDpiChange: mocks.handleDpiChange, fitAndCenterModel: mocks.fitAndCenterModel,
      playRandomAction: mocks.playRandomAction, getModel: mocks.getModel,
    }),
    loadRegistry: mocks.loadRegistry,
    initEngine: mocks.initEngine,
    setupModelChangeListener: mocks.setupModelChangeListener,
  })),
}))
vi.mock('@/composables/useChat', () => ({
  useChat: vi.fn(() => ({
    chatInputText: ref(''), sendMessage: vi.fn(), triggerSpeechBubble: mocks.triggerSpeechBubble,
    liveText: ref(''), liveEntryId: ref(null), bubbleMessage: ref(''), clearBubbleMessage: vi.fn(),
  })),
}))
vi.mock('@/composables/useTTS', () => ({
  useTTS: vi.fn(() => ({ loadTtsConfig: mocks.loadTtsConfig, stopTTS: vi.fn(), isPlayingTTS: ref(false) })),
}))
vi.mock('@/composables/useRecorder', () => ({
  useRecorder: vi.fn(() => ({ isAutoVoiceMode: ref(false), startAutoVoice: vi.fn(), stopAutoVoice: vi.fn() })),
}))
vi.mock('@/composables/useDrag', () => ({ useDrag: vi.fn(() => ({ startDrag: mocks.startDrag })) }))
vi.mock('@/composables/useVisibilityTicker', () => ({ useVisibilityTicker: vi.fn(() => vi.fn()) }))
vi.mock('@/composables/useEmotionExpression', () => ({
  useEmotionExpression: vi.fn(() => ({ init: mocks.emotionInit, dispose: mocks.emotionDispose, handle: vi.fn() })),
}))
vi.mock('@/api/events', () => ({ onDpiChanged: mocks.onDpiChanged }))
vi.mock('@/api/window', () => ({ setClickThrough: mocks.setClickThrough }))
vi.mock('@/api/emotion', () => ({ broadcastEmotion: vi.fn(() => Promise.resolve()) }))
vi.mock('@/api/rpc', () => ({ isConfigDegradedError: vi.fn(() => false) }))
vi.mock('@/core/ipc', () => ({ getIpcBridge: vi.fn(() => ({ transcribeAudio: vi.fn(() => Promise.resolve({ text: '', emotion: '' })) })) }))
vi.mock('@/live2d/hit-test', () => ({ testModelHitCss: mocks.testModelHitCss }))

/** 链上五路 `listen()` 的**发起顺序**（另两路是 `appWindow.onMoved` 与 `onDpiChanged`）；
 *  2026-12-10 P1：hub 转发回合的回流 `deskpet://chat-reply` 在 initEngine 之前发起（不 await）；
 *  2026-12-10 P2：点击穿透后端同步 `deskpet://click-through` 与穿透热区一起挂（onMoved 之后、DPI 之前） */
const LISTEN_CHAIN: string[] = [
  EVENT.MODEL_LOADED,
  EVENT.DESKPET_CHAT_REPLY,
  'tauri://minimized',
  'tauri://unminimized',
  EVENT.DESKPET_CLICK_THROUGH,
]

interface Gate { promise: Promise<() => void>; resolve: (v: () => void) => void }
function deferred(): Gate {
  let res!: (v: () => void) => void
  const promise = new Promise<() => void>((r) => { res = r })
  return { promise, resolve: res }
}

let view: VueWrapper | null = null
function spyWarn() { return vi.spyOn(console, 'warn').mockImplementation(() => {}) }
let warn: ReturnType<typeof spyWarn> | null = null

const listenNames = () => mockListen.mock.calls.map(c => String(c[0]))
/** 链首之后的一整段：引擎、ticker、兜底阴影、穿透热区、DPI —— 链一断全没命 */
function chainFacts() {
  return {
    engine: mocks.initEngine.mock.calls.length,
    modelChange: mocks.setupModelChangeListener.mock.calls.length,
    ticker: mocks.startTicker.mock.calls.length,
    shadow: mocks.setShadow.mock.calls.length,
    moved: mocks.onMoved.mock.calls.length,
    dpi: mocks.onDpiChanged.mock.calls.length,
  }
}
/** 点击穿透热区：挂在 `.model-area` 上的 mousemove（`:305-330`），链断了它就没了 ⇒ 穿透卡在上一状态 */
async function hitTestFires(host: VueWrapper) {
  const el = host.find('.model-area').element as HTMLElement | null
  if (!el) return false
  vi.spyOn(performance, 'now').mockReturnValue(1_000_000)
  const before = mocks.setClickThrough.mock.calls.length
  el.dispatchEvent(new MouseEvent('mousemove', { clientX: 5, clientY: 5 }))
  await flushPromises()
  return mocks.setClickThrough.mock.calls.length > before
}
/** 登记器那句 warn 是注册失败的唯一留痕口径 */
function registerFailures(): string[] {
  return (warn!.mock.calls as unknown as unknown[][]).map(c => String(c[0])).filter(m => m.includes('事件监听注册失败'))
}

async function mountPet() {
  view = mount(DeskPetView, { shallow: true, attachTo: document.body })
  await flushPromises()
  await nextTick()
  await flushPromises()
  return view
}

describe('桌宠窗挂载链：一处订阅注册失败只作废那一订阅', () => {
  beforeEach(() => {
    warn = spyWarn()
    vi.spyOn(console, 'error').mockImplementation(() => {})
    mockListen.mockReset()
    mockListen.mockImplementation(ok)
    for (const fn of [mocks.configGet, mocks.configSet, mocks.loadTtsConfig, mocks.loadRegistry,
      mocks.initEngine, mocks.setupModelChangeListener, mocks.triggerSpeechBubble, mocks.emotionInit,
      mocks.emotionDispose, mocks.startTicker, mocks.stopTicker, mocks.destroyApp, mocks.handleDpiChange,
      mocks.fitAndCenterModel, mocks.playRandomAction, mocks.getModel, mocks.onDpiChanged, mocks.onMoved,
      mocks.setAlwaysOnTop, mocks.setShadow, mocks.outerPosition, mocks.setClickThrough, mocks.testModelHitCss, mocks.startDrag]) {
      fn.mockReset()
    }
    mocks.configGet.mockImplementation(() => Promise.resolve(null))
    mocks.configSet.mockImplementation(() => Promise.resolve())
    mocks.loadTtsConfig.mockImplementation(() => Promise.resolve())
    mocks.loadRegistry.mockImplementation(() => Promise.resolve())
    mocks.initEngine.mockImplementation(() => Promise.resolve(true))
    mocks.setupModelChangeListener.mockImplementation(() => Promise.resolve())
    mocks.emotionInit.mockImplementation(() => Promise.resolve())
    mocks.onDpiChanged.mockImplementation(() => Promise.resolve(vi.fn()))
    mocks.setClickThrough.mockImplementation(() => Promise.resolve())
    mocks.testModelHitCss.mockReturnValue({ isHit: true, hitAreaName: 'Head' })
    mocks.getModel.mockReturnValue({ getBounds: () => ({ x: 0, y: 0, width: 10, height: 10 }) })
    // 根夹具那个默认窗口没有 setAlwaysOnTop / setShadow ⇒ 链首第二句就 TypeError，读不到本批的缺陷
    mockGetCurrentWindow.mockImplementation(() => ({
      label: 'deskpet',
      setAlwaysOnTop: mocks.setAlwaysOnTop,
      setShadow: mocks.setShadow,
      outerPosition: mocks.outerPosition,
      onMoved: mocks.onMoved,
      startDragging: vi.fn(),
    }))
  })

  afterEach(() => {
    view?.unmount()
    view = null
    vi.restoreAllMocks()
  })

  it('⓪ 全部注册成功 ⇒ 3 路 listen + onMoved + DPI 按序发起，引擎与穿透热区到位（分母）', async () => {
    const host = await mountPet()
    expect(listenNames()).toEqual(LISTEN_CHAIN)
    expect(chainFacts()).toEqual({ engine: 1, modelChange: 1, ticker: 1, shadow: 1, moved: 1, dpi: 1 })
    expect(registerFailures()).toEqual([])
    expect(await hitTestFires(host), '穿透热区没挂上 ⇒ 本批的用具接不住"点不动或挡住桌面"这一路').toBe(true)
  })

  it('MODEL_LOADED 只响应桌宠本窗口事件，主窗口加载不得触发桌宠重新居中', async () => {
    let modelLoaded: ((event: { payload: { source: string } }) => void) | null = null
    mockListen.mockImplementation((name: string, cb: (event: { payload: { source: string } }) => void) => {
      if (name === EVENT.MODEL_LOADED) modelLoaded = cb
      return ok()
    })
    await mountPet()
    mocks.fitAndCenterModel.mockClear()

    modelLoaded!({ payload: { source: 'hub' } })
    expect(mocks.fitAndCenterModel).not.toHaveBeenCalled()
    modelLoaded!({ payload: { source: 'deskpet' } })
    expect(mocks.fitAndCenterModel).toHaveBeenCalledTimes(1)
  })

  it('① 链首 `live2d://model-loaded` 注册失败 ⇒ 模型引擎照起、其后全部监听照订', async () => {
    mockListen.mockImplementation((name: string) =>
      name === EVENT.MODEL_LOADED ? Promise.reject(new Error('ACL 拒绝')) : ok())

    const host = await mountPet()

    expect(mocks.initEngine, '一路订阅注册失败把模型引擎初始化带走了 ⇒ 桌宠窗从此是一片透明（canvas 绑 modelState !== ready）')
      .toHaveBeenCalledTimes(1)
    for (const name of LISTEN_CHAIN.slice(1)) {
      expect(listenNames(), `链首注册失败带走了 ${name}`).toContain(name)
    }
    expect(chainFacts().moved, '落位订阅没命 ⇒ 桌宠位置从此不再保存').toBe(1)
    expect(chainFacts().dpi, 'DPI 订阅没命 ⇒ 缩放变更后模型错位').toBe(1)
    expect(await hitTestFires(host), '穿透热区被链首的失败带走 ⇒ 鼠标穿透卡在上一状态（点不动或挡住桌面）').toBe(true)
    expect(registerFailures(), '注册失败的留痕只能由登记器发一条').toHaveLength(1)
  })

  it('② 链中段 `tauri://minimized` 注册失败 ⇒ 其后 unminimized / 落位 / DPI 照订', async () => {
    mockListen.mockImplementation((name: string) =>
      name === 'tauri://minimized' ? Promise.reject(new Error('event 插件未就绪')) : ok())

    await mountPet()

    expect(listenNames(), '最小化一路抛 ⇒ 后面的恢复、落位、DPI 全没命').toEqual(LISTEN_CHAIN)
    expect(chainFacts().moved).toBe(1)
    expect(chainFacts().dpi).toBe(1)
    expect(registerFailures()).toHaveLength(1)
  })

  it('③ 链中 `appWindow.onMoved` 注册失败 ⇒ 它之后的 DPI 仍订上', async () => {
    mocks.onMoved.mockImplementation(() => Promise.reject(new Error('窗口正在销毁')))

    await mountPet()

    expect(listenNames(), '落位一路抛 ⇒ DPI 没人收（缩放变更后模型错位）').toEqual(LISTEN_CHAIN)
    expect(chainFacts().dpi).toBe(1)
    expect(registerFailures()).toHaveLength(1)
  })

  it('④ 链尾 `onDpiChanged` 注册失败 ⇒ 只作废它自己，前面全部到位', async () => {
    mocks.onDpiChanged.mockImplementation(() => Promise.reject(new Error('DPI 事件 ACL 被该窗拒')))

    await mountPet()

    expect(listenNames()).toEqual(LISTEN_CHAIN)
    expect(chainFacts()).toEqual({ engine: 1, modelChange: 1, ticker: 1, shadow: 1, moved: 1, dpi: 1 })
    expect(registerFailures()).toHaveLength(1)
  })

  it('⑤ 两路各挂 ⇒ 两条留痕、互不掩盖（失败半径 = 那一订阅，不是那一次挂载）', async () => {
    const failing = new Set([EVENT.MODEL_LOADED, 'tauri://minimized'])
    mockListen.mockImplementation((name: string) => (failing.has(String(name)) ? Promise.reject(new Error('ACL 被拒')) : ok()))

    await mountPet()

    // ⚠️ 这里读的是**有没有发起注册**（`listen()` 被调用过），成败由登记器那句留痕单独判 —— 两件事别混在一条断言里。
    expect(listenNames()).toEqual(LISTEN_CHAIN)
    expect(registerFailures()).toHaveLength(2)
    expect(chainFacts()).toEqual({ engine: 1, modelChange: 1, ticker: 1, shadow: 1, moved: 1, dpi: 1 })
  })

  it('⑥ 注册比卸载慢 ⇒ 七路迟到的监听立即释放（X-1 竞态）', async () => {
    const gates = Array.from({ length: 7 }, () => deferred())
    // 前五路是 `listen()`（MODEL_LOADED / chat-reply / minimized / unminimized / click-through），
    // 后两路各是 `appWindow.onMoved`、`onDpiChanged` —— 三样入口一视同仁，都要走登记器
    let i = 0
    mockListen.mockImplementation(() => gates[i++].promise)
    mocks.onMoved.mockImplementation(() => gates[5].promise)
    mocks.onDpiChanged.mockImplementation(() => gates[6].promise)

    const host = await mountPet()
    host.unmount()
    view = null

    const unlisteners = gates.map(() => vi.fn())
    gates.forEach((g, n) => { g.resolve(unlisteners[n]) })
    await flushPromises()

    unlisteners.forEach((unlisten, n) => {
      expect(unlisten, `第 ${n} 路迟到的监听没有立即释放 ⇒ 每次重挂载叠一份泄漏`).toHaveBeenCalledTimes(1)
    })
  })

  // ── 2026-12-10 P1：共用气泡 + 转发回流 + 悬停接管鼠标 ──

  it('⑦ 挂载共用 SpeechBubble；指针停在气泡上临时关闭穿透，离开后按模型未命中恢复穿透', async () => {
    mocks.testModelHitCss.mockReturnValue({ isHit: false, hitAreaName: '' })
    const host = await mountPet()
    const bubble = host.findComponent({ name: 'SpeechBubble' })
    expect(bubble.exists(), '桌宠模板里没挂气泡 ⇒ triggerSpeechBubble 永远没人看见').toBe(true)

    expect(await hitTestFires(host), '未命中且本就在穿透 ⇒ 不应重复打 IPC').toBe(false)
    bubble.vm.$emit('hover', true)
    await flushPromises()
    expect(mocks.setClickThrough).toHaveBeenLastCalledWith(false)
    bubble.vm.$emit('hover', false)
    await new Promise(r => setTimeout(r, 260)) // 重开穿透带 200ms 滞回
    expect(mocks.setClickThrough).toHaveBeenLastCalledWith(true)
  })

  it('⑧ 发送 → 立即「正在思考...」→ hub 流式回传 → 完成；别的 relayId 的迟到回调不覆盖本轮', async () => {
    let replyHandler: ((e: { payload: unknown }) => void) | null = null
    mockEmit.mockClear()
    mockListen.mockImplementation((name: string, cb: (e: { payload: unknown }) => void) => {
      if (name === EVENT.DESKPET_CHAT_REPLY) replyHandler = cb
      return ok()
    })
    const host = await mountPet()
    await host.find('button[title="对话"]').trigger('click')
    const input = host.find('input.chat-input')
    await input.setValue('今天天气怎么样')
    await input.trigger('keydown', { key: 'Enter' })
    await flushPromises()

    const sent = mockEmit.mock.calls.find(c => c[0] === EVENT.DESKPET_CHAT_MESSAGE)
    expect(sent, '没有把消息转发给 hub').toBeTruthy()
    const { relayId, text } = sent![1] as { relayId: string; text: string }
    expect(text).toBe('今天天气怎么样')
    const bubble = () => host.findComponent({ name: 'SpeechBubble' })
    expect(bubble().props()).toMatchObject({ visible: true, message: '正在思考...' })

    replyHandler!({ payload: { relayId, phase: 'streaming', text: '晴' } })
    await flushPromises()
    expect(bubble().props('message')).toBe('晴')
    replyHandler!({ payload: { relayId: 'old-round', phase: 'done', text: '上一轮的旧回复' } })
    await flushPromises()
    expect(bubble().props('message'), '跨轮次迟到回调覆盖了新一轮').toBe('晴')
    replyHandler!({ payload: { relayId, phase: 'done', text: '晴，最高 18 度' } })
    await flushPromises()
    expect(bubble().props()).toMatchObject({ visible: true, message: '晴，最高 18 度' })
  })

  // ── 2026-12-10 P2：气泡不再挡拖拽 + 失焦清理 + Rust 穿透同步 ──

  const press = (x = 10, y = 10) => new MouseEvent('mousedown', { button: 0, clientX: x, clientY: y })
  const moveTo = (x: number, y: number) => window.dispatchEvent(new MouseEvent('mousemove', { clientX: x, clientY: y }))
  const release = (x: number, y: number) => window.dispatchEvent(new MouseEvent('mouseup', { clientX: x, clientY: y }))

  it('⑨ 气泡文字区按住移动 ≥5px ⇒ 拖动窗口；<5px 抬起既不拖也不触发摸头互动', async () => {
    const host = await mountPet()
    const bubble = host.findComponent({ name: 'SpeechBubble' })
    expect(bubble.props('draggable'), '桌宠里的气泡必须可拖').toBe(true)

    bubble.vm.$emit('press', press())
    moveTo(12, 12)
    release(12, 12)
    expect(mocks.startDrag).not.toHaveBeenCalled()
    expect(mocks.playRandomAction, '气泡上的轻点不是摸头').not.toHaveBeenCalled()

    bubble.vm.$emit('press', press())
    moveTo(16, 10)
    expect(mocks.startDrag).toHaveBeenCalledTimes(1)
  })

  it('⑩ 按下后窗口失焦 ⇒ 丢弃这次按下：回来后的移动不再莫名拖窗，抬起也不算摸头', async () => {
    const host = await mountPet()
    await host.find('.model-area').trigger('mousedown', { button: 0, clientX: 10, clientY: 10 })
    window.dispatchEvent(new Event('blur'))
    moveTo(40, 40)
    release(40, 40)
    expect(mocks.startDrag).not.toHaveBeenCalled()
    expect(mocks.playRandomAction).not.toHaveBeenCalled()
  })

  it('⑪ Rust 穿透同步：窗内坐标命中模型 ⇒ 关穿透；Rust 已自行恢复 ⇒ 只对齐、不重复发 IPC', async () => {
    let syncHandler: ((e: { payload: unknown }) => void) | null = null
    mockListen.mockImplementation((name: string, cb: (e: { payload: unknown }) => void) => {
      if (name === EVENT.DESKPET_CLICK_THROUGH) syncHandler = cb
      return ok()
    })
    await mountPet()
    expect(syncHandler, '没有订阅 deskpet://click-through ⇒ 穿透后指针移回模型没人知道').not.toBeNull()

    mocks.testModelHitCss.mockReturnValue({ isHit: true, hitAreaName: 'Body' })
    syncHandler!({ payload: { clickThrough: true, x: 20, y: 30 } })
    expect(mocks.setClickThrough.mock.calls).toEqual([[false]])

    syncHandler!({ payload: { clickThrough: false, x: 20, y: 30 } })
    expect(mocks.setClickThrough.mock.calls, 'Rust 已经恢复接收鼠标，前端不该再发一次').toEqual([[false]])
  })
})
