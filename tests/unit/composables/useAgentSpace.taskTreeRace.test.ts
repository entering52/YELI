// tests/unit/composables/useAgentSpace.taskTreeRace.test.ts
// 批次 255：任务树重载的两处结构性缺陷。
//
// ① **迟到响应覆盖新状态**：`reloadTaskTree()` 里两个 await（读 session id、读 task 表）之后
//    无条件 `taskTree.value = await listTasks(...)`。而它的调用方有六个入口全是 fire-and-forget
//    （RELOAD_STATES = completed/failed/timeout/cancelled/open/retrying）⇒ 事件风暴时多次在飞，
//    谁后落地谁说话，**而不是谁后发起谁说话**。委托连着完成 + 重新打开时，界面可以停在上一条事件的
//    旧快照上（批 249/250「迟到响应覆盖新状态」同族，与批 252 的「广播抢在响应之前」互为镜像）。
// ② **读失败中断整个挂载**：`onMounted` 第一句就是 `await reloadTaskTree()`，而它没有 catch ⇒
//    任务表读失败（getDB 冷启失败 / 锁表 / session 配置读挂）会把后面**所有**订阅一起带走：
//    委托状态与进度订阅、Git 历史监听、todo 快照、todo://changed、目标拆解与目标状态监听、
//    活跃委托回填。用户看到的是「Agent 空间打开后永远空着、并且再也收不到任何刷新」，
//    而屏幕上没有任何一句话说明为什么 —— 同文件里 `loadTodo`/`loadGitHistory` 的注释写着
//    「读类降级静默（R6.2.3），不中止挂载」，真正会中止挂载的那一处反倒没守这条约定。
//
// ② 只能在这里测：动的是 `onMounted` 的**顺序**，视图层测不到；① 用生产的那个订阅回调驱动
//（不另造平行实现 —— 批 252 的口径）。
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest'
import { setActivePinia, createPinia } from 'pinia'
import { defineComponent } from 'vue'
import { mount, flushPromises, type VueWrapper } from '@vue/test-utils'
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import type { TaskRow } from '@/core/task/types'
import type { TaskStatusEvent } from '@/core/delegation/types'
import { mockListen } from '../../mocks/tauri-event'

const mocks = vi.hoisted(() => {
  const callbacks: { status: ((e: TaskStatusEvent) => void) | null } = { status: null }
  return {
    callbacks,
    subscribeStatus: vi.fn((cb: (e: TaskStatusEvent) => void) => {
      callbacks.status = cb
      return Promise.resolve(vi.fn())
    }),
    subscribeProgress: vi.fn(() => Promise.resolve(vi.fn())),
    listActiveDelegations: vi.fn(() => Promise.resolve([])),
    cancelDelegation: vi.fn(),
    listTasks: vi.fn(),
    rcGet: vi.fn(),
    listAgents: vi.fn(),
    getTodoState: vi.fn(),
    todoEdit: vi.fn(),
  }
})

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

function row(id: string, status: TaskRow['status']): TaskRow {
  return {
    id, sessionId: 'default', parentTaskId: null, status, summary: id,
    owner: null, createdAt: 1, lastEventAt: 1, endedAt: null,
  }
}

function statusEvent(taskId: string, status: TaskStatusEvent['status']): TaskStatusEvent {
  return {
    task_id: taskId, adapter_name: 'opencode', session_id: 'default',
    status, summary: taskId, result: null,
  }
}

interface Gate { promise: Promise<TaskRow[]>; resolve: (r: TaskRow[]) => void; reject: (e: unknown) => void }

function deferred(): Gate {
  let resolve!: (r: TaskRow[]) => void
  let reject!: (e: unknown) => void
  const promise = new Promise<TaskRow[]>((res, rej) => { resolve = res; reject = rej })
  return { promise, resolve, reject }
}

let wrapper: VueWrapper | null = null
function spyWarn() { return vi.spyOn(console, 'warn').mockImplementation(() => {}) }
let warn: ReturnType<typeof spyWarn> | null = null

function reloadWarns(): string[] {
  return warn!.mock.calls.map(c => String(c[0])).filter(m => m.includes('reloadTaskTree'))
}

async function mountAndFlush(): Promise<ReturnType<typeof useAgentSpace>> {
  let api: ReturnType<typeof useAgentSpace> | undefined
  wrapper = mount(defineComponent({
    setup() {
      api = useAgentSpace()
      return () => null
    },
  }))
  await flushPromises()
  if (!api) throw new Error('composable 未挂载')
  return api
}

/** 发一条会触发重载的事件，并在 `listTasks` 上开一扇闸（返回该次重载的闸门）。 */
async function storm(gates: Gate[], taskId: string, status: TaskStatusEvent['status']): Promise<void> {
  const g = deferred()
  gates.push(g)
  mocks.listTasks.mockImplementationOnce(() => g.promise)
  mocks.callbacks.status!(statusEvent(taskId, status))
  await flushPromises() // 让 fire-and-forget 的重载走到 listTasks
}

describe('useAgentSpace 任务树重载：代次守卫 + 读失败不中断挂载（批次 255）', () => {
  beforeEach(() => {
    setActivePinia(createPinia())
    vi.clearAllMocks()
    mocks.callbacks.status = null
    mockListen.mockImplementation(() => vi.fn())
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

  it('成功挂载：任务树取到行，且 onMounted 后半段的订阅全部就位', async () => {
    mocks.listTasks.mockResolvedValue([row('T1', 'open')])
    const api = await mountAndFlush()

    expect(api.taskTree.value.map(t => t.id)).toEqual(['T1'])
    expect(mocks.subscribeStatus).toHaveBeenCalledTimes(1)
    expect(mocks.subscribeProgress).toHaveBeenCalledTimes(1)
    expect(mocks.getTodoState).toHaveBeenCalledTimes(1)
    // 安全链 4 路 + GIT_HISTORY_CHANGED / TODO_CHANGED / GOAL_DECOMPOSITION / orchestrator://task-view
    expect(mockListen).toHaveBeenCalledTimes(8)
  })

  it('② 任务表读失败：onMounted 不许被中断（订阅、todo 快照、活跃委托都得照常注册）', async () => {
    mocks.listTasks.mockRejectedValue('database is locked')
    const api = await mountAndFlush()

    expect(mocks.subscribeStatus, '任务树读失败把整条挂载链带走了：委托状态订阅从未注册').toHaveBeenCalledTimes(1)
    expect(mocks.subscribeProgress).toHaveBeenCalledTimes(1)
    expect(mocks.getTodoState, 'todo 快照在 reloadTaskTree 之后，挂载被中断就永远不跑').toHaveBeenCalledTimes(1)
    expect(mocks.listActiveDelegations).toHaveBeenCalledTimes(1)
    expect(mockListen, '监听器（Git 历史 / todo://changed / 目标拆解 / 目标状态 / task_view）全被中断带走').toHaveBeenCalledTimes(8)
    // 降级静默：留痕但不弹（读类不属「用户按了按钮」那一类，R6.2.3）
    expect(reloadWarns(), '读失败必须在 console 留痕').toHaveLength(1)
    expect(api.taskTree.value).toEqual([])
  })

  it('② 读失败保留上一棵树，不许清空成「暂无任务」', async () => {
    mocks.listTasks.mockResolvedValue([row('T1', 'open'), row('T2', 'done')])
    const api = await mountAndFlush()
    expect(api.taskTree.value).toHaveLength(2)

    mocks.listTasks.mockRejectedValue('database is locked')
    await expect(api.reloadTaskTree()).resolves.toBeUndefined()

    expect(api.taskTree.value.map(t => t.id)).toEqual(['T1', 'T2'])
    expect(reloadWarns()).toHaveLength(1)
  })

  it('① 事件风暴里迟到响应不得覆盖新状态（后发先至 → 认后发）', async () => {
    const api = await mountAndFlush()
    const gates: Gate[] = []

    // completed 与 open 两条事件先后触发两次重载；第一次（g0）比第二次（g1）晚落地
    await storm(gates, 't-a', 'completed')
    await storm(gates, 't-b', 'open')
    expect(gates).toHaveLength(2)

    gates[1].resolve([row('T9', 'open')])
    await flushPromises()
    gates[0].resolve([row('T1', 'done')])
    await flushPromises()

    expect(api.taskTree.value.map(t => t.id), '第一次发起的旧快照覆盖了第二次的新快照').toEqual(['T9'])
  })

  it('① 顺序落地时仍认最新那一次（守卫不是「先到先得」）', async () => {
    const api = await mountAndFlush()
    const gates: Gate[] = []

    await storm(gates, 't-a', 'completed')
    await storm(gates, 't-b', 'retrying')

    gates[0].resolve([row('T1', 'done')])
    await flushPromises()
    gates[1].resolve([row('T9', 'retrying')])
    await flushPromises()

    expect(api.taskTree.value.map(t => t.id)).toEqual(['T9'])
  })

  it('① 被顶掉的迟到失败不再 console.warn（新那次已经成功，日志不该指着没人看得见的那一路）', async () => {
    const api = await mountAndFlush()
    const gates: Gate[] = []

    await storm(gates, 't-a', 'completed')
    await storm(gates, 't-b', 'open')

    gates[1].resolve([row('T9', 'open')])
    await flushPromises()
    gates[0].reject('database is locked')
    await flushPromises()

    expect(api.taskTree.value.map(t => t.id)).toEqual(['T9'])
    expect(reloadWarns(), '迟到且已被取代的那一路既不该覆盖状态、也不该留下失败痕迹').toHaveLength(0)
  })

  it('③ 调用点不许自带 .catch：失败口径只有 composable 内部一处', () => {
    const files = ['src/composables/useAgentSpace.ts', 'src/views/AgentSpaceView.vue']
    // 夹具自检：不带夹具的锚一旦调用点改名就静默恒真
    expect(adHocCatch('x.reloadTaskTree().catch(e => console.warn(e))')).toHaveLength(1)
    expect(adHocCatch('await reloadTaskTree()')).toHaveLength(0)
    expect(adHocCatch('reloadTaskTree() // .catch 早已挪走')).toHaveLength(0)

    for (const f of files) {
      const source = readFileSync(resolve(process.cwd(), f), 'utf8')
      expect(adHocCatch(source), `${f} 里还有调用点自带 .catch ⇒ 错误口径散在两处`).toEqual([])
    }
  })
})

/** 找出「调用 reloadTaskTree 又自己兜错误」的行（行尾注释里的 .catch 不算）。 */
function adHocCatch(source: string): string[] {
  return [...source.matchAll(/[^\n]*reloadTaskTree\([^\n]*/g)]
    .map(m => m[0].replace(/\/\/[^\n]*/g, ''))
    .filter(line => line.includes('.catch('))
}
