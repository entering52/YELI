// 批次 258：聊天主窗挂载链上「一处订阅注册抛 ⇒ 后面五路 + 链尾两件事一起没命」。
//
// 现症（改前 `src/views/ChatView.vue` 的 `onMounted`，`:339`/`:354`/`:376`/`:381`/`:390`/`:395` 六处）：
// 每处写成 `listeners.track(await listen(…))`。登记器 `createUnlistenRegistry().track()` 本来就收未 resolve
// 的注册（`Promise.resolve` 归一化、失败只 warn 一句、dispose 后迟到即释放，`useTauriEvents.ts:42-52`），
// 而调用点的 `await` 把失败抢回挂载链的直线控制流 ⇒ 配置热同步 / IM 入站 / IM 通道状态 / 上下文压缩提示 /
// 媒体生成落卡 / 媒体任务进度串在同一条链上，任一路 ACL 被拒就带走其后全部订阅 **和链尾两件事**
// （`void seedMediaTasks()` `:399` 补台账、`chat.searchJump` `:401-414` 搜索跳转）。
//
// ⚠️ 与批 256/257 的差别是**症状的形状**：hub 那条链抛出去会 `reportStartupStage('failed')`，聊天窗这边
// 外层 catch 只 `console.error('[ChatView] onMounted init failed:')` —— 用户看到的是一个**看起来完全正常**
// 的聊天室：历史在、能发消息，但 IM 消息进来不再插会话、媒体任务卡永远不出现、从搜索点进来的那条消息
// 也不再落位。所以断言读的是「谁注册了 + 链尾两件事做没做」，而不是任何错误提示。
//
// 夹具纪律（承批 256 第二条坑、批 257 的 `mockListen.mockReset()`）：`tests/setup.ts` 的根 `beforeEach`
// 会把 `mockListen` 复位成成功形状，本文件仍显式复位一次 —— 会 reject 的替身只要有一条用例没复位就渗给下一条。
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { ref, nextTick } from 'vue'
import { mount, flushPromises, type VueWrapper } from '@vue/test-utils'
import ChatView from '@/views/ChatView.vue'
import { EVENT } from '@/types/events'
import { mockListen } from '../../mocks/tauri-event'

const ok = () => Promise.resolve(vi.fn())
const mocks = vi.hoisted(() => ({
  configGet: vi.fn(() => Promise.resolve(null)),
  configSet: vi.fn(() => Promise.resolve()),
  loadChatHistory: vi.fn(() => Promise.resolve()),
  initSessionListener: vi.fn(() => Promise.resolve()),
  destroySessionListener: vi.fn(),
  initAgentProgress: vi.fn(() => Promise.resolve()),
  seedMediaTasks: vi.fn(() => Promise.resolve()),
  applyMediaProgress: vi.fn(),
  loadTtsConfig: vi.fn(() => Promise.resolve()),
  loadSkills: vi.fn(() => Promise.resolve()),
  loadMcpConfigs: vi.fn(() => Promise.resolve()),
}))

vi.mock('@/composables/useRustConfig', () => ({
  useRustConfig: vi.fn(() => ({ get: mocks.configGet, set: mocks.configSet })),
  clearConfigCache: vi.fn(),
}))
vi.mock('@/composables/useChat', () => ({
  useChat: vi.fn(() => ({
    chatInputText: ref(''), chatHistory: ref([]), bubbleMessage: ref(''),
    isSending: ref(false), liveEntryId: ref(null), isThinking: ref(false),
    agentMode: ref('minimal'), setAgentMode: vi.fn(),
    sendMessage: vi.fn(() => Promise.resolve()), cancelChat: vi.fn(),
    clearChatHistory: vi.fn(() => Promise.resolve(true)),
    loadChatHistory: mocks.loadChatHistory,
    initSessionListener: mocks.initSessionListener, destroySessionListener: mocks.destroySessionListener,
    loadSkills: mocks.loadSkills, loadMcpConfigs: mocks.loadMcpConfigs,
    clearBubbleMessage: vi.fn(), pollClaimedTurns: vi.fn(),
  })),
}))
vi.mock('@/composables/useTTS', () => ({
  useTTS: vi.fn(() => ({ stopTTS: vi.fn(), isPlayingTTS: ref(false), loadTtsConfig: mocks.loadTtsConfig })),
}))
vi.mock('@/composables/useAgentProgress', () => ({
  useAgentProgress: vi.fn(() => ({
    step: ref(null), tool: ref(null), stepPercent: ref(0),
    init: mocks.initAgentProgress, destroy: vi.fn(),
  })),
}))
vi.mock('@/composables/useMediaTasks', () => ({
  useMediaTasks: vi.fn(() => ({
    tasks: ref([]), applyProgress: mocks.applyMediaProgress,
    seed: mocks.seedMediaTasks, cancel: vi.fn(() => Promise.resolve(null)),
  })),
}))
vi.mock('@/composables/useVoiceInput', () => ({
  useVoiceInput: vi.fn(() => ({ isAutoVoiceMode: ref(false), isRecording: ref(false), toggleVoice: vi.fn(), stopAutoVoice: vi.fn() })),
}))
vi.mock('@/composables/useConfirm', () => ({
  useConfirm: vi.fn(() => ({ confirm: vi.fn(() => Promise.resolve(false)), notify: vi.fn(() => Promise.resolve()) })),
}))
vi.mock('@/composables/useForkSession', () => ({ useForkSession: vi.fn(() => ({ forkSession: vi.fn() })) }))
vi.mock('@/composables/useDrag', () => ({ useDrag: vi.fn(() => ({ startDrag: vi.fn() })) }))
vi.mock('@/core/Database', () => ({ clearHistoryDB: vi.fn(() => Promise.resolve()) }))
vi.mock('@/api/rpc', () => ({ isConfigDegradedError: vi.fn(() => false) }))
vi.mock('@/core/SkillManager', () => ({ SKILLS_LIST_KEY: 'skills.list' }))

/** 链上 7 路 `listen()` 的**发起顺序**（2026-11-05 增 sticker://chat，分母 6 → 7） */
const CHAIN: string[] = [
  EVENT.CONFIG_CHANGED,
  EVENT.IM_MESSAGE,
  EVENT.IM_STATUS_CHANGED,
  EVENT.CONTEXT_COMPACTED,
  EVENT.MEDIA_GENERATED,
  EVENT.STICKER_CHAT,
  EVENT.MEDIA_TASK_PROGRESS,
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
const configGets = () => mocks.configGet.mock.calls.map(c => String(c[0]))
const configSets = () => mocks.configSet.mock.calls.map(c => String(c[0]))
/** 链尾两件事：它们排在全部订阅之后，链一断就一件都收不到 */
function tailFacts() {
  return {
    seed: mocks.seedMediaTasks.mock.calls.length,
    jumpRead: configGets().filter(k => k === 'chat.searchJump').length,
  }
}
/** 搜索跳转三件（排在最尾，`loadChatHistory` 带 sessionId 那一路） */
function jumpFacts() {
  return {
    cleared: configSets().filter(k => k === 'chat.searchJump').length,
    activeSet: configSets().filter(k => k === 'session.activeId').length,
    loaded: mocks.loadChatHistory.mock.calls.filter(c => c[0] === 'S7').length,
  }
}
/** 登记器那句 warn 是注册失败的唯一留痕口径 */
function registerFailures(): string[] {
  return (warn!.mock.calls as unknown as unknown[][]).map(c => String(c[0])).filter(m => m.includes('事件监听注册失败'))
}

async function mountChat() {
  view = mount(ChatView, { shallow: true })
  await flushPromises()
  await nextTick()
  await flushPromises()
  return view
}

describe('聊天主窗挂载链：一处订阅注册失败只作废那一订阅', () => {
  beforeEach(() => {
    warn = spyWarn()
    vi.spyOn(console, 'error').mockImplementation(() => {})
    mockListen.mockReset()
    mockListen.mockImplementation(ok)
    for (const fn of [mocks.configGet, mocks.configSet, mocks.loadChatHistory, mocks.initSessionListener,
      mocks.initAgentProgress, mocks.seedMediaTasks, mocks.applyMediaProgress, mocks.loadTtsConfig,
      mocks.loadSkills, mocks.loadMcpConfigs]) {
      fn.mockReset()
    }
    mocks.configGet.mockImplementation(() => Promise.resolve(null))
    mocks.configSet.mockImplementation(() => Promise.resolve())
    mocks.loadChatHistory.mockImplementation(() => Promise.resolve())
    mocks.initSessionListener.mockImplementation(() => Promise.resolve())
    mocks.initAgentProgress.mockImplementation(() => Promise.resolve())
    mocks.seedMediaTasks.mockImplementation(() => Promise.resolve())
  })

  afterEach(() => {
    view?.unmount()
    view = null
    vi.restoreAllMocks()
  })

  it('⓪ 全部注册成功 ⇒ 6 路监听按序发起 + 链尾两件事到位（分母）', async () => {
    await mountChat()
    expect(listenNames()).toEqual(CHAIN)
    expect(tailFacts()).toEqual({ seed: 1, jumpRead: 1 })
    expect(registerFailures()).toEqual([])
  })

  it('① 链首 `config://changed` 注册失败 ⇒ 其后 5 路照订、链尾两件事照做', async () => {
    mockListen.mockImplementation((name: string) =>
      name === EVENT.CONFIG_CHANGED ? Promise.reject(new Error('ACL 拒绝')) : ok())

    await mountChat()

    for (const name of CHAIN.slice(1)) {
      expect(listenNames(), `一路注册失败带走了 ${name}`).toContain(name)
    }
    expect(tailFacts(), '链首的注册失败顺带掐掉了链尾的台账补拉与跳转读取').toEqual({ seed: 1, jumpRead: 1 })
    expect(registerFailures(), '注册失败的留痕只能由登记器发一条').toHaveLength(1)
  })

  it('② 链中段 `im://status-changed` 注册失败 ⇒ 其后两路媒体 + 压缩提示全照订', async () => {
    mockListen.mockImplementation((name: string) =>
      name === EVENT.IM_STATUS_CHANGED ? Promise.reject(new Error('event 插件未就绪')) : ok())

    await mountChat()

    expect(listenNames()).toEqual(CHAIN, 'IM 通道状态一路抛 ⇒ 后面的媒体两路与压缩提示没人收')
    expect(tailFacts().seed, '中途的注册失败掐死了媒体台账').toBe(1)
    expect(registerFailures()).toHaveLength(1)
  })

  it('③ 链尾 `media://task-progress` 注册失败 ⇒ 它之后的 `seedMediaTasks()` 仍执行', async () => {
    mockListen.mockImplementation((name: string) =>
      name === EVENT.MEDIA_TASK_PROGRESS ? Promise.reject(new Error('窗口正在销毁')) : ok())

    await mountChat()

    expect(mocks.seedMediaTasks, '订阅注册失败不该顺带掐掉链尾的台账补拉（重开窗口就永远看不到那张卡）')
      .toHaveBeenCalledTimes(1)
    expect(registerFailures()).toHaveLength(1)
  })

  it('④ 链上有注册失败 ⇒ 「跳到搜的那条消息」三件照做（清跳转位 + 落 activeId + 按会话载入历史）', async () => {
    mocks.configGet.mockImplementation(async (key: string) => {
      if (key === 'chat.searchJump') return { messageId: 12, sessionId: 'S7' }
      return null
    })
    mockListen.mockImplementation((name: string) =>
      name === EVENT.IM_MESSAGE ? Promise.reject(new Error('ACL 拒绝')) : ok())

    await mountChat()

    expect(jumpFacts(), '一次注册失败把搜索跳转整段带走了').toEqual({ cleared: 1, activeSet: 1, loaded: 1 })
    expect(tailFacts().seed).toBe(1)
  })

  it('⑤ 两路各挂 ⇒ 两条留痕、互不掩盖（失败半径 = 那一订阅，不是那一次挂载）', async () => {
    const failing = new Set([EVENT.CONFIG_CHANGED, EVENT.MEDIA_GENERATED])
    mockListen.mockImplementation((name: string) => (failing.has(String(name)) ? Promise.reject(new Error('ACL 被拒')) : ok()))

    await mountChat()

    // ⚠️ 这里读的是**有没有发起注册**（`listen()` 被调用过），成败由登记器那句留痕单独判 ——
    // 断言「链没断」只看发起，看不出某一路的注册结果，两件事别混在一条断言里。
    expect(listenNames()).toEqual(CHAIN)
    expect(registerFailures()).toHaveLength(2)
    expect(tailFacts()).toEqual({ seed: 1, jumpRead: 1 })
  })

  it('⑥ 注册比卸载慢 ⇒ 迟到的监听立即释放（X-1 竞态）', async () => {
    const gates = Array.from({ length: 7 }, () => deferred())
    let i = 0
    mockListen.mockImplementation(() => gates[i++].promise)

    const host = await mountChat()
    host.unmount()
    view = null

    const unlisteners = gates.map(() => vi.fn())
    gates.forEach((g, n) => { g.resolve(unlisteners[n]) })
    await flushPromises()

    expect(mockListen).toHaveBeenCalledTimes(7)
    unlisteners.forEach((unlisten, n) => {
      expect(unlisten, `第 ${n} 路迟到的监听没有立即释放 ⇒ 每次重挂载叠一份泄漏`).toHaveBeenCalledTimes(1)
    })
  })

  // Step 3：互不依赖的只读（侧栏状态 / 搜索跳转位 / 会话列表）并行拉取，搜索跳转在 initSessionListener 之前立会话
  describe('首屏挂载并行化（Step 3）', () => {
    it('四次配置读同时发出：任何一次还没返回时其余已在路上，监听器不先于它们注册', async () => {
      mocks.configGet.mockImplementation(() => new Promise(() => {})) // 永不返回
      mount(ChatView, { shallow: true }).unmount()
      view = null
      expect(configGets().sort()).toEqual(['chat.searchJump', 'chat.sessions', 'chat.sidebarOpen', 'session.activeId'])
      expect(mocks.initSessionListener).not.toHaveBeenCalled()
    })

    it('搜索跳转：先把目标会话写为当前会话，再注册会话监听；目标会话历史只载入一次', async () => {
      mocks.configGet.mockImplementation(async (key: string) =>
        (key === 'chat.searchJump' ? { messageId: 12, sessionId: 'S7' } : null))
      await mountChat()

      const order = (fn: { mock: { invocationCallOrder: number[] } }) => fn.mock.invocationCallOrder[0]
      const activeSetAt = mocks.configSet.mock.invocationCallOrder[
        mocks.configSet.mock.calls.findIndex(c => c[0] === 'session.activeId')
      ]
      expect(activeSetAt, '跳转位写回要先于会话监听注册').toBeLessThan(order(mocks.initSessionListener))
      expect(order(mocks.loadChatHistory), '目标会话历史要在会话监听注册之前就发起，而不是等到链尾')
        .toBeLessThan(order(mocks.initSessionListener))
      expect(mocks.loadChatHistory.mock.calls.filter(c => c[0] === 'S7')).toHaveLength(1)
      expect(mocks.loadChatHistory).toHaveBeenCalledTimes(1)
    })

    it('没有搜索跳转位：不写配置、不额外载入历史（历史由 useChat 自己载）', async () => {
      await mountChat()
      expect(mocks.configSet).not.toHaveBeenCalled()
      expect(mocks.loadChatHistory).not.toHaveBeenCalled()
      expect(mocks.initSessionListener).toHaveBeenCalledTimes(1)
    })

    it('会话列表读失败不带走侧栏状态、搜索跳转和后面的订阅注册', async () => {
      mocks.configGet.mockImplementation(async (key: string) => {
        if (key === 'chat.sessions') throw new Error('database is locked')
        if (key === 'chat.sidebarOpen') return false
        return null
      })
      await mountChat()
      expect(mocks.initSessionListener).toHaveBeenCalledTimes(1)
      expect(listenNames()).toEqual(CHAIN)
      expect(tailFacts()).toEqual({ seed: 1, jumpRead: 1 })
    })
  })
})
