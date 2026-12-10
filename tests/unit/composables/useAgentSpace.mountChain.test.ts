// tests/unit/composables/useAgentSpace.mountChain.test.ts
// 批次 256：Agent 工作空间挂载链上「一步订阅抛 ⇒ 后半段整条没命」。
//
// `onMounted` 是一条直线 await 链，六个订阅写成 `listeners.track(await subscribeToTaskStatus(…))`
// / `listeners.track(await listen(…))`。`await` 把一个**本来由登记器负责兜住**的失败搬进了
// 挂载链自己的控制流：`listen()` 拒绝（事件 ACL 被拒、event 插件未就绪、窗口正在销毁、Rust 侧
// 发射器还没建好）⇒ 该点之后的所有步骤**一行都不执行** —— 委托进度订阅、Git 历史监听、todo 快照、
// `todo://changed`、目标拆解与目标状态监听、活跃委托回填。用户看到的是「Agent 空间半死不活：
// 列表有数据但从此不再刷新」，屏幕上照旧一句解释都没有，异常也只是没人接的 rejection。
//
// ⚠️ 讽刺之处在于 `createUnlistenRegistry().track()` **本来就收 Promise**：它 `Promise.resolve`
// 归一化、注册失败走 warn（不静默吞）、dispose 之后迟到的登记立即释放（X-1 竞态收口）。
// 那句 `await` 恰好把这三样设计全部绕过去了 —— 失败提前抛给调用方，而调用方没接。
// 所以本批的修法不是给六处各加 try/catch，而是**把 Promise 原样交给登记器**。
//
// ②「读失败中断挂载」的另一半：批 255 修掉了链首的 `reloadTaskTree`，链上其余的抛点留在本批。
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest'
import { setActivePinia, createPinia } from 'pinia'
import { defineComponent } from 'vue'
import { mount, flushPromises, type VueWrapper } from '@vue/test-utils'
import { EVENT } from '@/types/events'
import { mockListen } from '../../mocks/tauri-event'

const mocks = vi.hoisted(() => ({
  subscribeStatus: vi.fn(() => Promise.resolve(vi.fn())),
  subscribeProgress: vi.fn(() => Promise.resolve(vi.fn())),
  listActiveDelegations: vi.fn(() => Promise.resolve([])),
  cancelDelegation: vi.fn(),
  listTasks: vi.fn(),
  rcGet: vi.fn(),
  listAgents: vi.fn(),
  getTodoState: vi.fn(),
  todoEdit: vi.fn(),
}))

vi.mock('@/api/orchestrator', () => ({ getPendingTaskView: vi.fn(() => Promise.resolve(null)) }))
vi.mock('@/core/orchestrator/delegation', () => ({
  subscribeToTaskStatus: mocks.subscribeStatus,
  subscribeToTaskProgress: mocks.subscribeProgress,
  subscribeToTaskTranscript: vi.fn(() => Promise.resolve(vi.fn())),
  subscribeToTaskSession: vi.fn(() => Promise.resolve(vi.fn())),
  listDelegationRecords: vi.fn(() => Promise.resolve([])),
  readDelegationTranscript: vi.fn(() => Promise.resolve([])),
  openNativeHint: vi.fn(),
  listActiveDelegations: mocks.listActiveDelegations,
  cancelDelegation: mocks.cancelDelegation,
}))
vi.mock('@/core/task/tree', () => ({ listTasks: mocks.listTasks }))
vi.mock('@/composables/useRustConfig', () => ({
  useRustConfig: vi.fn(() => ({ get: mocks.rcGet })),
}))
vi.mock('@/core/ipc', () => ({
  getIpcBridge: vi.fn(() => ({ orchestratorListAgents: mocks.listAgents })),
}))
vi.mock('@/api/tools', () => ({
  todoEdit: mocks.todoEdit,
  getTodoState: mocks.getTodoState,
}))
vi.mock('@/api/goal', () => ({
  goalConfirmSteps: vi.fn(),
  goalPause: vi.fn(),
  goalResume: vi.fn(),
  goalCancel: vi.fn(),
  getDesktopSafetyStatus: vi.fn().mockResolvedValue({ available: true, reason: null, enabled: false, targets: [] }),
}))

import { useAgentSpace } from '@/composables/useAgentSpace'

/** 安全链先于任务树启动，原 GOAL_STATE 合并到安全链，其他订阅顺序不变。 */
const LISTEN_EVENTS = [
  EVENT.GOAL_STATE,
  EVENT.CONFIG_CHANGED,
  EVENT.CUA_HOTKEY_STATUS,
  EVENT.CUA_EMERGENCY,
  // 主会话尚未写入 EVENT 常量：task_view 也用 listen 注册，计入挂载链分母
  'orchestrator://task-view',
  EVENT.GIT_HISTORY_CHANGED,
  EVENT.TODO_CHANGED,
  EVENT.GOAL_DECOMPOSITION,
] as const

interface Gate { promise: Promise<() => void>; resolve: (v: () => void) => void }
function deferred(): Gate {
  let resolve!: (v: () => void) => void
  const promise = new Promise<() => void>((res) => { resolve = res })
  return { promise, resolve }
}

let wrapper: VueWrapper | null = null
function spyWarn() { return vi.spyOn(console, 'warn').mockImplementation(() => {}) }
let warn: ReturnType<typeof spyWarn> | null = null

function warnTexts(): string[] {
  return (warn!.mock.calls as unknown as unknown[][]).map(c => String(c[0]))
}

/** 注册失败的留痕：登记器那句 warn 是唯一口径，六处订阅都走它 */
function registerFailures(): string[] {
  return warnTexts().filter(m => m.includes('事件监听注册失败'))
}

function mountHost() {
  let api!: ReturnType<typeof useAgentSpace>
  wrapper = mount(defineComponent({
    setup() {
      api = useAgentSpace()
      return () => null
    },
  }))
  return { api, host: wrapper }
}

/** 挂载链后半段的六件事实：一条订阅抛之后，它们必须照做。 */
function downstreamFacts() {
  const listenEvents = mockListen.mock.calls.map(c => String(c[0]))
  return {
    progressSubscribed: mocks.subscribeProgress.mock.calls.length,
    listenEvents,
    todoSnapshotLoaded: mocks.getTodoState.mock.calls.length,
    activeBackfilled: mocks.listActiveDelegations.mock.calls.length,
  }
}

describe('useAgentSpace 挂载链：单点订阅失败不许带走后半段（批次 256）', () => {
  beforeEach(() => {
    setActivePinia(createPinia())
    vi.clearAllMocks()
    // ⚠️ clearAllMocks 只清调用记录、**不清实现** ⇒ 上一条用例的 mockRejectedValue 会渗进这一条
    // （第一次跑全量时，①里的 subscribeStatus 拒绝让 ② 多出一条留痕，判据当场误红）。
    // 所以每个会 reject 的替身都在这里显式回到成功形状。
    mocks.subscribeStatus.mockImplementation(() => Promise.resolve(vi.fn()))
    mocks.subscribeProgress.mockImplementation(() => Promise.resolve(vi.fn()))
    mocks.listActiveDelegations.mockImplementation(() => Promise.resolve([]))
    mockListen.mockImplementation(() => Promise.resolve(vi.fn()))
    warn = spyWarn()
    mocks.rcGet.mockResolvedValue(undefined)
    mocks.listTasks.mockResolvedValue([])
    mocks.listAgents.mockResolvedValue([])
    mocks.getTodoState.mockResolvedValue(null)
  })

  afterEach(() => {
    wrapper?.unmount()
    wrapper = null
    warn?.mockRestore()
    warn = null
  })

  it('基线：链跑完时六个订阅 + todo 快照 + 活跃委托回填都在位，且一条失败留痕都没有', async () => {
    mountHost()
    await flushPromises()

    expect(mocks.subscribeStatus).toHaveBeenCalledTimes(1)
    expect(mocks.subscribeProgress).toHaveBeenCalledTimes(1)
    expect(mockListen.mock.calls.map(c => String(c[0])).sort()).toEqual([...LISTEN_EVENTS].sort())
    expect(mocks.getTodoState).toHaveBeenCalledTimes(1)
    expect(mocks.listActiveDelegations).toHaveBeenCalledTimes(1)
    expect(registerFailures(), '一切正常时不许有注册失败留痕').toEqual([])
  })

  it('① 委托状态订阅 reject ⇒ 进度订阅 / 四个监听 / todo 快照 / 活跃委托回填照常', async () => {
    mocks.subscribeStatus.mockRejectedValue('event allowlist denied: orchestrator://task-status-changed')

    mountHost()
    await flushPromises()

    const facts = downstreamFacts()
    expect(facts.progressSubscribed, '第一条订阅抛 ⇒ 后面整条链被 await 掐死，进度订阅从未注册').toBe(1)
    expect(facts.listenEvents, 'Git 历史 / todo://changed / 目标拆解 / 目标状态四个监听全被带走').toEqual([...LISTEN_EVENTS])
    expect(facts.todoSnapshotLoaded, 'todo 快照在链尾，订阅一抛就永远不跑 ⇒ 计划区空白到用户重启').toBe(1)
    expect(facts.activeBackfilled, '窗口打开前就在跑的委托没回填 ⇒ 委托卡整段消失').toBe(1)
    // 失败必须留痕（登记器那一处口径），不是静默吞
    expect(registerFailures(), '订阅注册失败要在 console 留痕').toHaveLength(1)
  })

  it('② 链中间的监听 reject ⇒ 它之后的监听与链尾读取照跑', async () => {
    mockListen.mockImplementation((event: string) =>
      event === EVENT.GIT_HISTORY_CHANGED
        ? Promise.reject(new Error('plugin event not initialized'))
        : Promise.resolve(vi.fn()),
    )

    mountHost()
    await flushPromises()

    const facts = downstreamFacts()
    expect(facts.listenEvents, 'git-history://changed 一抛 ⇒ todo://changed 与两个 goal 监听都没注册').toEqual([...LISTEN_EVENTS])
    expect(facts.todoSnapshotLoaded).toBe(1)
    expect(facts.activeBackfilled).toBe(1)
    expect(registerFailures()).toHaveLength(1)
  })

  it('③ 六个订阅全 reject ⇒ 挂载链仍然跑完，且每处各留痕一次（一条都没被吞）', async () => {
    mocks.subscribeStatus.mockRejectedValue('boom-1')
    mocks.subscribeProgress.mockRejectedValue('boom-2')
    mockListen.mockImplementation((event: string) => Promise.reject(new Error(`boom-${event}`)))

    const { api } = mountHost()
    await flushPromises()

    // 链尾的步骤与订阅失败无关，必须仍然执行
    expect(mocks.getTodoState, '链尾读取被中途的 rejection 掐死').toHaveBeenCalledTimes(1)
    expect(mocks.listActiveDelegations).toHaveBeenCalledTimes(1)
    expect(api.taskTree.value).toEqual([]) // 链首快照照常（批 255：reloadTaskTree 永不 reject）
    expect(mockListen).toHaveBeenCalledTimes(LISTEN_EVENTS.length) // 四个 listen 都真的发起了
    expect(registerFailures(), '每条订阅失败都须留痕一次').toHaveLength(LISTEN_EVENTS.length + 2)
  })

  it('④ 注册比卸载慢 ⇒ 迟到的监听立即释放（X-1 竞态从卸载侧看）', async () => {
    // 改前只有一路监听有机会走到这里（链卡在第一个 await 上）⇒ 这条同样是红的，
    // 红因与①同族，但它是「泄漏」那一面：链没跑完时 dispose 手上是空的。
    const gates = Array.from({ length: LISTEN_EVENTS.length + 2 }, () => deferred())
    let i = 0
    mocks.subscribeStatus.mockImplementation(() => gates[i++].promise)
    mocks.subscribeProgress.mockImplementation(() => gates[i++].promise)
    mockListen.mockImplementation(() => gates[i++].promise)

    const { host } = mountHost()
    await flushPromises()
    host.unmount()
    wrapper = null

    const unlisteners = gates.map(() => vi.fn())
    gates.forEach((g, n) => { g.resolve(unlisteners[n]) })
    await flushPromises()
    expect(mockListen).toHaveBeenCalledTimes(LISTEN_EVENTS.length)
    unlisteners.forEach((unlisten, n) => {
      expect(unlisten, `第 ${n} 路迟到的监听没有立即释放 ⇒ 每次重挂载叠一份泄漏`).toHaveBeenCalledTimes(1)
    })
  })

  // Step 3：任务树与 todo 快照互不依赖，并行发起；但 todo 快照仍要先于 TODO_CHANGED 订阅与活跃委托回填
  it('任务树与 todo 快照并行发起：任务树还没返回时 todo 快照已发出，且订阅 / Git 历史不被任务树卡住', async () => {
    let releaseTree!: (rows: unknown[]) => void
    mocks.listTasks.mockImplementation(() => new Promise<unknown[]>((res) => { releaseTree = res }))
    mountHost()
    await flushPromises()

    expect(mocks.listTasks, '任务树已发起').toHaveBeenCalledTimes(1)
    expect(mocks.getTodoState, '任务树还挂着时 todo 快照已经发出（不再首尾相接）').toHaveBeenCalledTimes(1)
    expect(mocks.subscribeStatus, '委托状态订阅不再等任务树').toHaveBeenCalledTimes(1)
    expect(mockListen.mock.calls.map(c => String(c[0]))).toContain(EVENT.GIT_HISTORY_CHANGED)
    expect(mocks.listActiveDelegations, 'todo 快照落地后即可回填，不等任务树').toHaveBeenCalledTimes(1)
    releaseTree([])
    await flushPromises()
  })

  it('todo 快照结算之前：不订阅 TODO_CHANGED、不回填活跃委托（回调要读 todoState）；结算后两件事照做', async () => {
    let releaseTodo!: (state: null) => void
    mocks.getTodoState.mockImplementation(() => new Promise<null>((res) => { releaseTodo = res }))
    mountHost()
    await flushPromises()

    expect(mocks.getTodoState).toHaveBeenCalledTimes(1)
    expect(mockListen.mock.calls.map(c => String(c[0]))).not.toContain(EVENT.TODO_CHANGED)
    expect(mocks.listActiveDelegations, 'listActiveDelegations 必须在 loadTodo 结算之后').not.toHaveBeenCalled()

    releaseTodo(null)
    await flushPromises()
    expect(mockListen.mock.calls.map(c => String(c[0]))).toContain(EVENT.TODO_CHANGED)
    expect(mocks.listActiveDelegations).toHaveBeenCalledTimes(1)
  })

  it('todo 快照等待期间窗口被卸载：disposed 守卫生效，不再回填活跃委托、不订阅 TODO_CHANGED', async () => {
    let releaseTodo!: (state: null) => void
    mocks.getTodoState.mockImplementation(() => new Promise<null>((res) => { releaseTodo = res }))
    const { host } = mountHost()
    await flushPromises()
    host.unmount()
    wrapper = null

    releaseTodo(null)
    await flushPromises()
    expect(mocks.listActiveDelegations).not.toHaveBeenCalled()
    expect(mockListen.mock.calls.map(c => String(c[0]))).not.toContain(EVENT.TODO_CHANGED)
  })
})

// 源码锚自批 258 起合并成全仓一份：判据在 tests/unit/subscriptionAwaitAnchor.test.ts
// （本批的 useAgentSpace.ts 是那张 MIGRATED 表的第一条），尺子在 tests/helpers/subscriptionAnchor.ts。
// 搬完一扇窗只加一个文件名，不再各文件复制一份断言。
