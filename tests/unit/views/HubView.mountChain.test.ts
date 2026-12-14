// 批次 257：hub 挂载链上「一处订阅注册抛 ⇒ 后面十四路一起没命」。
//
// 现症（改前 `src/views/HubView.vue` 的 `onMounted`，`:245`/`:317`/`:331`/`:342`/`:349`/`:372`/`:410`/
// `:449`/`:452`/`:455`/`:458`/`:463`/`:468`/`:477`/`:524` 十五处）：每处写成 `listeners.track(await listen(…))`。
// 登记器 `createUnlistenRegistry().track()` 本来就收未 resolve 的注册（`Promise.resolve` 归一化、失败只
// warn 一句、dispose 后迟到即释放），而调用点的 `await` 把失败抢回挂载链的直线控制流 ⇒
// 窗口可见性 / DPI / 鼠标开关 / 动作列表 / 配置热更 / 委托状态 / shell 四路 stdout-stderr-error-close /
// IM 入站 / 模型加载上报串在同一条链上，任一路 ACL 被拒就全断，还把整扇窗标成「启动未完成」。
//
// ⚠️ 与批 256 的差别是**后果的宽度**：`useAgentSpace` 那条链尾是「回填 + 快照」，而 hub 这条链尾挂着
// `reportStartupStage('ready')` 之后的全部监听 —— 前半段抛 ⇒ 用户看到的是「hub 起来了但不再听任何事」，
// 后半段抛 ⇒ 连启动阶段都报不成。所以断言读的是**整条链的形状**：谁注册了、谁没注册、启动报了哪几档。
//
// 夹具纪律（承批 256 第二条坑）：`mockListen` 的失败实现**每条用例都要在 beforeEach 回到成功形状**，
// 否则 `vi.clearAllMocks()` 只清调用记录、reject 会渗进下一条。
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { ref, nextTick } from 'vue'
import { mount, flushPromises, type VueWrapper } from '@vue/test-utils'
import HubView from '@/views/HubView.vue'
import { EVENT } from '@/types/events'
import { mockListen } from '../../mocks/tauri-event'
import { mockGetCurrentWindow } from '../../mocks/tauri-window'

const ok = () => Promise.resolve(vi.fn())
const mocks = vi.hoisted(() => {
  const settle = () => Promise.resolve(vi.fn())
  return {
    reportStartupStage: vi.fn(() => Promise.resolve()),
    rcGet: vi.fn(() => Promise.resolve(undefined)),
    addLog: vi.fn(),
    subscribeStatus: vi.fn(() => settle()),
    subscribeSession: vi.fn(() => settle()),
    onDpiChanged: vi.fn(() => settle()),
    setupModelChangeListener: vi.fn(() => settle()),
    initEngine: vi.fn(() => Promise.resolve(true)),
    applyFraming: vi.fn(),
    startTicker: vi.fn(),
    getManager: vi.fn(() => ({
      startTicker: mocks.startTicker, stopTicker: vi.fn(), applyFraming: mocks.applyFraming,
      handleDpiChange: vi.fn(), getMotionList: vi.fn(() => ({})), getExpressionList: vi.fn(() => []),
    })),
    loadRegistry: vi.fn(() => Promise.resolve()),
    initialize: vi.fn(() => Promise.resolve()),
    loadTtsConfig: vi.fn(() => Promise.resolve()),
    emotionInit: vi.fn(() => Promise.resolve()),
    emotionDispose: vi.fn(),
    restoreDeskPet: vi.fn(() => Promise.resolve()),
    initSessionListener: vi.fn(() => Promise.resolve()),
    destroySessionListener: vi.fn(),
    agentStateInit: vi.fn(() => Promise.resolve()),
    agentStateDestroy: vi.fn(),
    handleDelegationEvent: vi.fn(() => Promise.resolve(null)),
    prewarmAuxWindows: vi.fn(),
    sendMessage: vi.fn(() => Promise.resolve()),
  }
})

const refObj = (v: unknown) => ref(v)

vi.mock('@/api/startup', () => ({ reportStartupStage: mocks.reportStartupStage }))
vi.mock('@/composables/useRustConfig', () => ({
  useRustConfig: vi.fn(() => ({ get: mocks.rcGet, set: vi.fn(() => Promise.resolve()) })),
  clearConfigCache: vi.fn(),
}))
vi.mock('@/composables/useConsole', () => ({ useConsole: vi.fn(() => ({ addLog: mocks.addLog })) }))
vi.mock('@/composables/useLive2D', () => ({
  useLive2D: vi.fn(() => ({
    live2dCanvas: refObj(null), activeModel: refObj(null), getManager: mocks.getManager,
    loadRegistry: mocks.loadRegistry, initEngine: mocks.initEngine,
    setupModelChangeListener: mocks.setupModelChangeListener,
    onScaleChange: vi.fn(), onPosChange: vi.fn(),
  })),
}))
vi.mock('@/composables/useChat', () => ({
  useChat: vi.fn(() => ({
    isSpeaking: refObj(false), chatInputText: refObj(''), bubbleMessage: refObj(''), liveText: refObj(''),
    liveEntryId: refObj(null), clearBubbleMessage: vi.fn(), isSending: refObj(false), turnEnd: refObj(null),
    isThinking: refObj(false), triggerSpeechBubble: vi.fn(), sendMessage: mocks.sendMessage,
    cancelChat: vi.fn(), stopTTS: vi.fn(),
    character: {
      affectionScore: refObj(0), affectionTier: refObj('初识'),
      refresh: vi.fn(() => Promise.resolve()),
    },
    chatHistory: refObj([]), isChatHistoryOpen: refObj(false), clearChatHistory: vi.fn(),
    initSessionListener: mocks.initSessionListener, destroySessionListener: mocks.destroySessionListener,
  })),
}))
vi.mock('@/composables/useMotion', () => ({
  useMotion: vi.fn(() => ({ currentMotions: refObj({}), savedAliases: refObj({}) })),
}))
vi.mock('@/composables/useEmotionExpression', () => ({
  useEmotionExpression: vi.fn(() => ({ init: mocks.emotionInit, dispose: mocks.emotionDispose })),
}))
vi.mock('@/composables/useTTS', () => ({
  useTTS: vi.fn(() => ({ loadTtsConfig: mocks.loadTtsConfig, stopTTS: vi.fn(), isPlayingTTS: refObj(false) })),
}))
vi.mock('@/composables/useVoiceInput', () => ({
  useVoiceInput: vi.fn(() => ({
    isAutoVoiceMode: refObj(false), isRecording: refObj(false),
    toggleVoice: vi.fn(), stopAutoVoice: vi.fn(),
  })),
}))
vi.mock('@/composables/useDeskPet', () => ({
  useDeskPet: vi.fn(() => ({ isDeskPetActive: refObj(false), toggleDeskPet: vi.fn(), restoreDeskPetOnStartup: mocks.restoreDeskPet })),
}))
vi.mock('@/composables/useAgentState', () => ({
  useAgentState: vi.fn(() => ({
    agentState: refObj('idle'), agentToolName: refObj(''), init: mocks.agentStateInit, destroy: mocks.agentStateDestroy,
  })),
}))
vi.mock('@/composables/useAppInit', () => ({
  useAppInit: vi.fn(() => ({
    companionDays: refObj(1), memoryCount: refObj(0), currentMood: refObj('开心'), initialize: mocks.initialize,
  })),
}))
vi.mock('@/composables/useDrag', () => ({ useDrag: vi.fn(() => ({ startDrag: vi.fn() })) }))
vi.mock('@/composables/useVisibilityTicker', () => ({ useVisibilityTicker: vi.fn(() => vi.fn()) }))
vi.mock('@/composables/useAuxWindows', () => ({
  useAuxWindows: vi.fn(() => ({
    settings: { open: vi.fn(() => Promise.resolve()), visible: refObj(false) },
    chatRoom: { open: vi.fn(() => Promise.resolve()), visible: refObj(false) },
    agent: { open: vi.fn(() => Promise.resolve()), visible: refObj(false) },
  })),
  prewarmAuxWindows: mocks.prewarmAuxWindows,
}))
vi.mock('@/api/events', () => ({ onDpiChanged: mocks.onDpiChanged }))
vi.mock('@/api/mouse', () => ({ toggleMouseTracking: vi.fn(() => Promise.resolve()) }))
vi.mock('@/api/rpc', () => ({ isConfigDegradedError: vi.fn(() => false) }))
vi.mock('@/core/persona/delegationBridge', () => ({
  handleDelegationEvent: mocks.handleDelegationEvent,
  cancelActiveDelegation: vi.fn(() => Promise.resolve()),
  inspectDelegation: vi.fn(() => Promise.resolve()),
}))
vi.mock('@/core/orchestrator/delegation', () => ({
  subscribeToTaskStatus: mocks.subscribeStatus,
  subscribeToTaskSession: mocks.subscribeSession,
}))
vi.mock('@/stores', () => ({
  useDelegationStore: vi.fn(() => ({ activeDelegations: [], updateStatus: vi.fn(), ingestDispatchFailure: vi.fn(), clearFinished: vi.fn() })),
}))

/** 链上 11 路 `listen()` 的**发起顺序**（`config://changed` 在链首与链中各订一次，故出现两回）
 *  批 262 刀三：由 15 路减为 12 路 —— 移除了「零生产者」的 `tauri://minimized` /
 *  `tauri://unminimized`（连 `tauri::WindowEvent` 枚举都没有 Minimized 变体）与
 *  `WINDOW_VISIBILITY_CHANGED`（唯一动作是写 `isWindowHidden`，而它已无读者）。
 *  批 264 减法：再减为 11 路 —— `im://chat-incoming` 两侧零生产者（Rust 无 emit、前端无 use），
 *  监听块连同 EVENT 常量、events.rs 常量一并删除。 */
const CHAIN: string[] = [
  EVENT.CONFIG_CHANGED,
  EVENT.MOUSE_MOVE_TOGGLE,
  EVENT.REQUEST_CURRENT_MOTIONS,
  EVENT.CONFIG_CHANGED,
  EVENT.SHELL_STDOUT,
  EVENT.SHELL_STDERR,
  EVENT.SHELL_ERROR,
  EVENT.SHELL_CLOSE,
  EVENT.MODEL_LOAD_ERROR,
  EVENT.MODEL_LOADED,
  EVENT.DESKPET_CHAT_MESSAGE,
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
const startupStages = () => mocks.reportStartupStage.mock.calls.map(c => String(c[0]))
/** 链尾三件事实：它们排在全部订阅之后，链一断就一个都收不到 */
function tailFacts() {
  return {
    dpi: mocks.onDpiChanged.mock.calls.length,
    delegation: mocks.subscribeStatus.mock.calls.length,
    session: mocks.initSessionListener.mock.calls.length,
    deskPet: mocks.restoreDeskPet.mock.calls.length,
    emotion: mocks.emotionInit.mock.calls.length,
  }
}
/** 登记器那句 warn 是注册失败的唯一留痕口径 */
function registerFailures(): string[] {
  return (warn!.mock.calls as unknown as unknown[][]).map(c => String(c[0])).filter(m => m.includes('事件监听注册失败'))
}
/** 挂载链跑到底的标志：既报过 view 也报过 ready，且没被 'failed' 盖掉 */
function reachedReady(): boolean { return startupStages().includes('ready') }

async function mountHub() {
  view = mount(HubView, { shallow: true })
  await flushPromises()
  await nextTick()
  await flushPromises()
  return view
}

describe('hub 挂载链：一处订阅注册失败只作废那一订阅', () => {
  beforeEach(() => {
    warn = spyWarn()
    vi.spyOn(console, 'table').mockImplementation(() => {})
    vi.spyOn(console, 'error').mockImplementation(() => {})
    // ⚠️ 会 reject 的替身必须每条回到成功形状（clearAllMocks 只清调用记录、不清实现）
    mockListen.mockReset()
    mockListen.mockImplementation(ok)
    mockGetCurrentWindow.mockImplementation(() => ({ label: 'hub' }))
    mocks.applyFraming.mockReset()
    mocks.startTicker.mockReset()
    for (const fn of [mocks.reportStartupStage, mocks.subscribeStatus, mocks.onDpiChanged,
      mocks.setupModelChangeListener, mocks.initEngine, mocks.loadRegistry, mocks.initialize,
      mocks.loadTtsConfig, mocks.emotionInit, mocks.restoreDeskPet, mocks.initSessionListener,
      mocks.agentStateInit, mocks.rcGet, mocks.prewarmAuxWindows]) {
      fn.mockReset()
    }
    mocks.reportStartupStage.mockImplementation(ok)
    mocks.subscribeStatus.mockImplementation(ok)
    mocks.onDpiChanged.mockImplementation(ok)
    mocks.setupModelChangeListener.mockImplementation(ok)
    mocks.initEngine.mockImplementation(() => Promise.resolve(true))
    for (const fn of [mocks.loadRegistry, mocks.initialize, mocks.loadTtsConfig, mocks.emotionInit,
      mocks.restoreDeskPet, mocks.initSessionListener, mocks.agentStateInit]) {
      fn.mockImplementation(() => Promise.resolve())
    }
    mocks.rcGet.mockImplementation(() => Promise.resolve(undefined))
  })

  afterEach(() => {
    view?.unmount()
    view = null
    vi.useRealTimers()
    vi.unstubAllGlobals()
    vi.restoreAllMocks()
  })

  it('⓪ 全部注册成功 ⇒ 链上 11 路监听 + DPI + 委托订阅 + 链尾四件全到位（分母）', async () => {
    await mountHub()
    expect(listenNames()).toEqual(CHAIN)
    expect(tailFacts()).toEqual({ dpi: 1, delegation: 1, session: 1, deskPet: 1, emotion: 1 })
    expect(startupStages()).toEqual(['view', 'ready'])
    expect(registerFailures()).toEqual([])
  })

  it('MODEL_LOADED 只响应本窗口事件，桌宠加载不得触发主窗口重新取景', async () => {
    let modelLoaded: ((event: { payload: { source: string } }) => void) | null = null
    mockListen.mockImplementation((name: string, cb: (event: { payload: { source: string } }) => void) => {
      if (name === EVENT.MODEL_LOADED) modelLoaded = cb
      return ok()
    })
    await mountHub()
    mocks.applyFraming.mockClear()

    modelLoaded!({ payload: { source: 'deskpet' } })
    expect(mocks.applyFraming).not.toHaveBeenCalled()
    modelLoaded!({ payload: { source: 'hub' } })
    expect(mocks.applyFraming).toHaveBeenCalledWith('half')
  })

  it('① 链首 `config://changed` 注册失败 ⇒ 其后 10 路照订、链尾四件照做、启动不许报 failed', async () => {
    mockListen.mockImplementation((name: string) =>
      name === EVENT.CONFIG_CHANGED ? Promise.reject(new Error('ACL 拒绝')) : ok())

    await mountHub()

    expect(mocks.onDpiChanged, '一处注册失败把 DPI 监听也带走了').toHaveBeenCalledTimes(1)
    expect(mocks.subscribeStatus, '一处注册失败把委托状态订阅带走了').toHaveBeenCalledTimes(1)
    expect(listenNames().filter(n => n === EVENT.SHELL_STDOUT)).toHaveLength(1)
    expect(listenNames().filter(n => n === EVENT.MODEL_LOADED)).toHaveLength(1)
    expect(listenNames().filter(n => n === EVENT.DESKPET_CHAT_MESSAGE)).toHaveLength(1)
    expect(mocks.initSessionListener, '链尾读取被中途的 rejection 掐死').toHaveBeenCalledTimes(1)
    expect(reachedReady(), `启动阶段被一次注册失败改写成 ${JSON.stringify(startupStages())}`).toBe(true)
    expect(registerFailures(), '注册失败的留痕只能由登记器发一条').toHaveLength(2) // 同一个事件名订了两路
  })

  it('② 链中段 `shell://stdout` 注册失败 ⇒ shell 另三路 + 模型两路 + 桌宠一路全照订', async () => {
    mockListen.mockImplementation((name: string) =>
      name === EVENT.SHELL_STDOUT ? Promise.reject(new Error('event 插件未就绪')) : ok())

    await mountHub()

    expect(listenNames().filter(n => n.startsWith('shell://'))).toEqual([
      EVENT.SHELL_STDOUT, EVENT.SHELL_STDERR, EVENT.SHELL_ERROR, EVENT.SHELL_CLOSE,
    ], 'shell 四路断在第一条 ⇒ 后三路没人收，终端面板从此静默')
    expect(listenNames()).toContain(EVENT.MODEL_LOAD_ERROR)
    expect(mocks.initSessionListener).toHaveBeenCalledTimes(1)
    expect(reachedReady()).toBe(true)
  })

  it('③ 链尾 `deskpet://chat-message` 注册失败 ⇒ 它之后的 `initSessionListener()` 仍执行', async () => {
    mockListen.mockImplementation((name: string) =>
      name === EVENT.DESKPET_CHAT_MESSAGE ? Promise.reject(new Error('窗口正在销毁')) : ok())

    await mountHub()

    expect(mocks.initSessionListener, '订阅注册失败不该顺带掐掉链尾的会话监听').toHaveBeenCalledTimes(1)
    expect(registerFailures()).toHaveLength(1)
  })

  it('④ 两路各挂 ⇒ 两条留痕、互不掩盖（失败半径 = 那一订阅，不是那一次挂载）', async () => {
    const failing = new Set([EVENT.MOUSE_MOVE_TOGGLE, EVENT.MODEL_LOADED])
    mockListen.mockImplementation((name: string) => (failing.has(String(name)) ? Promise.reject(new Error('ACL 被拒')) : ok()))

    await mountHub()

    // ⚠️ 这里读的是**有没有发起注册**（`listen()` 被调用过），成败由登记器那句留痕单独判 ——
    // 断言「链没断」只能看发起，看不出某一路的注册结果，两件事别混在一条断言里。
    expect(listenNames()).toEqual(CHAIN)
    expect(registerFailures()).toHaveLength(2)
    expect(mocks.subscribeStatus).toHaveBeenCalledTimes(1)
    expect(reachedReady()).toBe(true)
  })

  it('⑤ DPI 注册失败 ⇒ 其后 11 路监听全照订（链上 `listen()` 只有 11 处，DPI 不是其中之一，故单独验）', async () => {
    mocks.onDpiChanged.mockImplementation(() => Promise.reject(new Error('monitor 句柄拿不到')))

    await mountHub()

    expect(listenNames()).toEqual(CHAIN, 'DPI 一路注册失败带走了其后全部监听')
    expect(mocks.subscribeStatus, 'DPI 失败顺带掐掉了委托订阅').toHaveBeenCalledTimes(1)
    expect(mocks.initSessionListener).toHaveBeenCalledTimes(1)
    expect(reachedReady(), `启动阶段被 DPI 的 rejection 改写成 ${JSON.stringify(startupStages())}`).toBe(true)
    expect(registerFailures()).toHaveLength(1)
  })

  it('⑥ 委托状态订阅失败 ⇒ shell/模型/桌宠五路与链尾照做', async () => {
    mocks.subscribeStatus.mockImplementation(() => Promise.reject(new Error('orchestrator 未就绪')))

    await mountHub()

    expect(listenNames().filter(n => n.startsWith('shell://'))).toHaveLength(4, '委托订阅失败带走了 shell 四路')
    expect(listenNames()).toContain(EVENT.DESKPET_CHAT_MESSAGE)
    expect(mocks.initSessionListener, '链尾读取被中途的 rejection 掐死').toHaveBeenCalledTimes(1)
    expect(reachedReady(), `启动阶段被委托订阅的 rejection 改写成 ${JSON.stringify(startupStages())}`).toBe(true)
    expect(registerFailures()).toHaveLength(1)
  })

  it('⑦ 注册比卸载慢 ⇒ 迟到的监听立即释放（X-1 竞态）', async () => {
    const gates = Array.from({ length: 11 }, () => deferred())
    let i = 0
    mockListen.mockImplementation(() => gates[i++].promise)

    const host = await mountHub()
    host.unmount()
    view = null

    const unlisteners = gates.map(() => vi.fn())
    gates.forEach((g, n) => { g.resolve(unlisteners[n]) })
    await flushPromises()

    expect(mockListen).toHaveBeenCalledTimes(11)
    unlisteners.forEach((unlisten, n) => {
      expect(unlisten, `第 ${n} 路迟到的监听没有立即释放 ⇒ 每次重挂载叠一份泄漏`).toHaveBeenCalledTimes(1)
    })
  })

  describe('Live2D 渲染循环（ticker）只在有模型时起', () => {
    it('⬚ 模型加载成功（ready） ⇒ 启动 ticker，并按半身取景', async () => {
      mocks.initEngine.mockImplementation(() => Promise.resolve(true))
      await mountHub()
      expect(mocks.startTicker).toHaveBeenCalledTimes(1)
      expect(mocks.applyFraming).toHaveBeenCalledWith('half')
    })

    it('⬛ 无模型（initEngine 返回 false → empty） ⇒ 不空转 ticker，启动照常到 ready', async () => {
      mocks.initEngine.mockImplementation(() => Promise.resolve(false))
      await mountHub()
      expect(mocks.startTicker).not.toHaveBeenCalled()
      expect(mocks.applyFraming).not.toHaveBeenCalled()
      expect(reachedReady()).toBe(true)
      // 空态不影响后续链路：监听与桌宠恢复照做
      expect(tailFacts()).toEqual({ dpi: 1, delegation: 1, session: 1, deskPet: 1, emotion: 1 })
    })

    it('⬜ 模型初始化抛错（SDK/动态 import 失败 → error） ⇒ 不起 ticker，也不把整扇窗报成启动失败', async () => {
      mocks.initEngine.mockImplementation(() => Promise.reject(new Error('Live2D Core SDK 未能加载')))
      await mountHub()
      expect(mocks.startTicker).not.toHaveBeenCalled()
      expect(startupStages()).toEqual(['view', 'ready'])
      expect(tailFacts().session).toBe(1)
    })
  })

  describe('空闲预热辅助窗口（prewarmAuxWindows）', () => {
    /** 把 requestIdleCallback 换成可手动触发的队列（jsdom 没有它） */
    function stubIdle() {
      const queue: Array<() => void> = []
      const ric = vi.fn((cb: () => void) => queue.push(cb))
      const cancel = vi.fn()
      vi.stubGlobal('requestIdleCallback', ric)
      vi.stubGlobal('cancelIdleCallback', cancel)
      return { queue, ric, cancel }
    }

    it('⑧ ready 与引擎/ticker 之后才调度预热：挂载链不等它，空闲回调触发后恰好预热一次', async () => {
      const idle = stubIdle()
      await mountHub()

      // 链尾的桌宠恢复 / 会话监听都跑完了，而预热还没触发 ⇒ 没有把预热 await 在挂载链上
      expect(tailFacts()).toEqual({ dpi: 1, delegation: 1, session: 1, deskPet: 1, emotion: 1 })
      expect(reachedReady()).toBe(true)
      expect(idle.ric).toHaveBeenCalledTimes(1)
      expect(mocks.prewarmAuxWindows).not.toHaveBeenCalled()

      // 顺序：调度发生在 ready 上报与 Live2D initEngine 之后
      const scheduledAt = idle.ric.mock.invocationCallOrder[0]
      const readyAt = mocks.reportStartupStage.mock.invocationCallOrder[startupStages().indexOf('ready')]
      expect(scheduledAt).toBeGreaterThan(readyAt)
      expect(scheduledAt).toBeGreaterThan(mocks.initEngine.mock.invocationCallOrder[0])

      idle.queue[0]()
      expect(mocks.prewarmAuxWindows).toHaveBeenCalledTimes(1)
    })

    it('⑨ 卸载先于空闲回调 ⇒ 取消调度，迟到的回调也不再预热', async () => {
      const idle = stubIdle()
      const host = await mountHub()
      host.unmount()
      view = null

      expect(idle.cancel).toHaveBeenCalledWith(1) // stub 的 id = 队列长度
      idle.queue[0]() // 即使取消没拦住，回调里还有 disposed 守卫
      expect(mocks.prewarmAuxWindows).not.toHaveBeenCalled()
    })

    it('⑩ 挂载链还在跑时就被卸载（如启动失败销毁 hub） ⇒ 根本不会调度预热', async () => {
      const idle = stubIdle()
      const gate = deferred()
      mocks.initEngine.mockImplementation(() => gate.promise.then(() => true))
      const host = mount(HubView, { shallow: true })
      await flushPromises()
      host.unmount()
      gate.resolve(() => {})
      await flushPromises()

      expect(idle.ric).not.toHaveBeenCalled()
      expect(mocks.prewarmAuxWindows).not.toHaveBeenCalled()
    })

    it('⑪ 没有 requestIdleCallback 时退化为 800ms 定时器，到点才预热，卸载后不再触发', async () => {
      vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
      vi.stubGlobal('requestIdleCallback', undefined)
      const host = await mountHub()
      vi.advanceTimersByTime(799)
      expect(mocks.prewarmAuxWindows).not.toHaveBeenCalled()
      vi.advanceTimersByTime(1)
      expect(mocks.prewarmAuxWindows).toHaveBeenCalledTimes(1)

      // 另一份挂载：定时器还没到就卸载 ⇒ 不再触发
      host.unmount()
      view = null
      mocks.prewarmAuxWindows.mockClear()
      const again = await mountHub()
      again.unmount()
      view = null
      vi.advanceTimersByTime(5000)
      expect(mocks.prewarmAuxWindows).not.toHaveBeenCalled()
    })
  })
})

// 源码锚自批 258 起合并成全仓一份：判据在 `tests/unit/subscriptionAwaitAnchor.test.ts`
// （`HubView.vue` 已登记进它那张 MIGRATED 表），尺子在 `tests/helpers/subscriptionAnchor.ts`。
// 本文件的 ⑤⑥ 两条仍然要留着 —— 行为用例注入的是 `mocks.onDpiChanged` / `subscribeStatus`，
// 只盯 `mockListen` 的话这两路退回 `await` 只有锚抓得到，半径后果没人量。
