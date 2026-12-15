// 真实 AgentSpaceView 模板 + 真实 useAgentSpace/API/登记器；仅隔离无关子系统与 IPC。
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { defineComponent, h, nextTick } from 'vue'
import { createPinia, setActivePinia } from 'pinia'
import { flushPromises, mount, type VueWrapper } from '@vue/test-utils'
import type { EventCallback } from '@tauri-apps/api/event'
import { mockInvoke } from '../../mocks/tauri-core'
import { mockListen } from '../../mocks/tauri-event'
import { EVENT } from '@/types/events'
import type { DesktopSafetyStatus } from '@/api/goal'
import { useAgentSpace } from '@/composables/useAgentSpace'
import { useConfirm } from '@/composables/useConfirm'
import AgentSpaceView from '@/views/AgentSpaceView.vue'
import AppConfirmDialog from '@/components/AppConfirmDialog.vue'

const mocks = vi.hoisted(() => ({ status: vi.fn(), cancel: vi.fn(), listTasks: vi.fn() }))
vi.mock('@/composables/useRustConfig', () => ({
  useRustConfig: () => ({ get: vi.fn().mockResolvedValue(null) }),
}))
vi.mock('@/core/task/tree', () => ({ listTasks: mocks.listTasks }))
vi.mock('@/core/orchestrator/delegation', () => ({
  subscribeToTaskStatus: vi.fn(() => Promise.resolve(vi.fn())),
  subscribeToTaskProgress: vi.fn(() => Promise.resolve(vi.fn())),
  subscribeToTaskTranscript: vi.fn(() => Promise.resolve(vi.fn())),
  subscribeToTaskSession: vi.fn(() => Promise.resolve(vi.fn())),
  listDelegationRecords: vi.fn().mockResolvedValue([]),
  readDelegationTranscript: vi.fn().mockResolvedValue([]),
  openNativeHint: vi.fn(),
  listActiveDelegations: vi.fn().mockResolvedValue([]),
  cancelDelegation: vi.fn(),
}))
vi.mock('@/core/delegation/agentMeta', async importOriginal => ({
  ...await importOriginal<typeof import('@/core/delegation/agentMeta')>(),
  loadAvailableAgents: vi.fn().mockResolvedValue([]),
}))
vi.mock('@/api/tools', () => ({ getTodoState: vi.fn().mockResolvedValue(null), todoEdit: vi.fn() }))
vi.mock('@/composables/useAgentProgress', async () => {
  const { ref } = await import('vue')
  return { useAgentProgress: () => ({ step: ref(null), tool: ref(null), init: vi.fn().mockResolvedValue(undefined), destroy: vi.fn() }) }
})
vi.mock('@/composables/useAgentState', async () => {
  const { ref } = await import('vue')
  return { useAgentState: () => ({ agentState: ref('idle'), init: vi.fn().mockResolvedValue(undefined), destroy: vi.fn() }) }
})
vi.mock('@/composables/useEvolution', async () => {
  const { ref } = await import('vue')
  return { useEvolution: () => ({
    proposals: ref([]), lastReport: ref(null), loading: ref(false), adopting: ref(null),
    init: vi.fn().mockResolvedValue(undefined), destroy: vi.fn(),
  }) }
})
vi.mock('@/components/TerminalPanel.vue', () => ({ default: { render: () => null } }))

function deferred<T>() {
  let resolve!: (value: T) => void
  let reject!: (error: unknown) => void
  const promise = new Promise<T>((yes, no) => { resolve = yes; reject = no })
  return { promise, resolve, reject }
}
function snapshot(patch: Partial<DesktopSafetyStatus> = {}): DesktopSafetyStatus {
  return { available: true, enabled: false, reason: null, targets: [], ...patch }
}
const targets = [{ goalId: 'desktop-1', app: 'notepad.exe' }, { goalId: 'desktop-2', app: null }]
const callbacks = new Map<string, EventCallback<unknown>>()
const unlisteners: Array<ReturnType<typeof vi.fn>> = []
let wrapper: VueWrapper | null = null
function fire(event: string, payload: unknown = {}) {
  const callback = callbacks.get(event)
  expect(callback, `${event} 必须有真实消费者`).toBeDefined()
  callback!({ event, id: 1, payload })
}
function mountComposable() {
  let api!: ReturnType<typeof useAgentSpace>
  wrapper = mount(defineComponent({ setup() {
    api = useAgentSpace()
    return () => h(AppConfirmDialog)
  } }))
  return api
}
function mountView() {
  wrapper = mount(defineComponent({ setup: () => () => [h(AgentSpaceView), h(AppConfirmDialog)] }), {
    global: { stubs: { TaskTreeNode: true, WindowControls: true, ConfigDegradedBanner: true } },
  })
  return wrapper
}
const safety = () => wrapper!.get('.desktop-safety')
// 标题行第一个按钮现在是说明提示图标（ⓘ），刷新按钮用自己的类名取
const refreshButton = () => safety().get('.desktop-safety-refresh')

beforeEach(() => {
  setActivePinia(createPinia())
  callbacks.clear()
  unlisteners.length = 0
  mocks.status.mockReset().mockResolvedValue(snapshot())
  mocks.cancel.mockReset().mockResolvedValue(undefined)
  mocks.listTasks.mockReset().mockResolvedValue([])
  mockInvoke.mockImplementation((command: string) => {
    if (command === 'cua_emergency_status') return mocks.status()
    if (command === 'goal_cancel') return mocks.cancel()
    if (command === 'git_history_list') return Promise.resolve([])
    throw new Error(`未预期的 IPC: ${command}`)
  })
  mockListen.mockImplementation((event: string, callback: EventCallback<unknown>) => {
    callbacks.set(event, callback)
    const off = vi.fn()
    unlisteners.push(off)
    return Promise.resolve(off)
  })
  vi.spyOn(console, 'warn').mockImplementation(() => {})
  vi.spyOn(console, 'error').mockImplementation(() => {})
})
afterEach(() => {
  useConfirm().settle(false)
  wrapper?.unmount()
  wrapper = null
  vi.restoreAllMocks()
})

describe('电脑操作看板：真实模板', () => {
  it('已关闭状态、热键真实可用、无登记任务；位置在 NOW 与目标卡之间，零授权编辑控件', async () => {
    mountView()
    await flushPromises()
    fire(EVENT.GOAL_STATE, { goalId: 'normal', status: 'Running', reason: null })
    await flushPromises()
    expect(safety().text()).toContain('默认已开启电脑操作')
    expect(safety().get('.desktop-safety-switch').text()).toBe('已关闭')
    expect(safety().text()).toContain('急停热键可用（已注册）')
    expect(safety().text()).toContain('无登记任务')
    expect(safety().findAll('input, select, [role="switch"]')).toHaveLength(0)
    const blocks = wrapper!.get('.content').element.children
    expect([...blocks].slice(0, 3).map(el => el.className)).toEqual(['now-card is-idle', 'desktop-safety', 'goal-card'])
    expect(mockInvoke).toHaveBeenCalledWith('cua_emergency_status')
    expect(wrapper!.findAll('nav[aria-label="视图切换"] button').map(b => b.text())).toEqual(['工作台', '历史', '终端'])
  })

  it('开启时只显示进程名/按窗口匹配，登记不是正在操作，不渲染额外标题字段', async () => {
    mocks.status.mockResolvedValue(snapshot({ enabled: true, targets: targets.map(t => ({ ...t, title: '机密窗口标题' })) }))
    mountView()
    await flushPromises()
    expect(safety().get('.desktop-safety-switch').text()).toBe('已开启')
    expect(safety().findAll('li').map(li => li.get('span').text())).toEqual(['notepad.exe', '按窗口匹配'])
    expect(safety().text()).toContain('不等于正在操作')
    expect(safety().text()).not.toContain('机密窗口标题')
    expect(safety().findAll('button.danger')).toHaveLength(2)
  })

  it.each([['hub 不存在', false], ['热键注册失败', true], [null, true]])('不可用原因 %s（enabled=%s）明确警告，不报安全或停止', async (reason, enabled) => {
    mocks.status.mockResolvedValue(snapshot({ enabled, available: false, reason }))
    mountView()
    await flushPromises()
    expect(safety().get('.desktop-safety-hotkey').text()).toContain('急停热键不可用')
    expect(safety().get('.desktop-safety-hotkey').text()).toContain(reason || '原因未知')
    expect(safety().text()).toContain('请勿依赖快捷键')
    expect(safety().text()).not.toMatch(/已停止|已安全|急停热键可用/)
  })

  it('查询未返回/失败均为未知，不把默认开启状态当事实；手动重试恢复', async () => {
    const pending = deferred<DesktopSafetyStatus>()
    mocks.status.mockReturnValue(pending.promise)
    mountView()
    await flushPromises()
    expect(safety().get('.desktop-safety-switch').text()).toBe('状态未知')
    expect(safety().text()).toContain('急停可用性未知')
    expect(safety().text()).not.toContain('无登记任务')
    expect(refreshButton().attributes('disabled')).toBeUndefined()
    pending.reject({ message: '只读查询被拒', code: 'DENIED', retryable: false })
    await flushPromises()
    expect(safety().get('[role="alert"]').text()).toContain('只读查询被拒')
    expect(safety().text()).not.toContain('已关闭')
    mocks.status.mockResolvedValue(snapshot({ enabled: true }))
    await refreshButton().trigger('click')
    await flushPromises()
    expect(safety().get('.desktop-safety-switch').text()).toBe('已开启')
    expect(safety().find('[role="alert"]').exists()).toBe(false)
  })

  it('刷新失败保留上次登记和取消入口，但不沿用旧热键可用声明', async () => {
    mocks.status.mockResolvedValue(snapshot({ targets }))
    mountView()
    await flushPromises()
    mocks.status.mockRejectedValue(new Error('连接断开'))
    await refreshButton().trigger('click')
    await flushPromises()
    expect(safety().text()).toContain('上次查询的登记记录')
    expect(safety().findAll('li')).toHaveLength(2)
    expect(safety().text()).toContain('急停可用性未知')
    expect(safety().text()).not.toContain('急停热键可用')
    await safety().get('button.danger').trigger('click')
    await flushPromises()
    expect(mockInvoke).toHaveBeenCalledWith('goal_cancel', { goalId: 'desktop-1' })
    expect(safety().findAll('li')).toHaveLength(2)
    expect(safety().text()).not.toMatch(/已停止|无登记任务/)
  })

  it.each([
    [EVENT.GOAL_STATE, '目标状态'], [EVENT.CONFIG_CHANGED, '配置变化'],
    [EVENT.CUA_HOTKEY_STATUS, '急停热键'], [EVENT.CUA_EMERGENCY, '急停请求'],
  ])('%s 监听失败上屏，初始查询和手动刷新仍可用，成功查询不清除监听错误', async (failedEvent, label) => {
    const normalListen = mockListen.getMockImplementation()!
    mockListen.mockImplementation((event: string, callback: EventCallback<unknown>) =>
      event === failedEvent ? Promise.reject(new Error('事件权限被拒')) : normalListen(event, callback))
    mountView()
    await flushPromises()
    expect(safety().get('[role="alert"]').text()).toContain(`${label}监听失败：事件权限被拒`)
    expect(safety().text()).not.toContain('安全事件监听尚未就绪')
    expect(safety().get('.desktop-safety-switch').text()).toBe('已关闭')
    const calls = mocks.status.mock.calls.length
    await refreshButton().trigger('click')
    await flushPromises()
    expect(mocks.status).toHaveBeenCalledTimes(calls + 1)
    expect(safety().text()).toContain('请手动刷新')
    expect(safety().find('[role="alert"]').exists()).toBe(true)
  })

  it('急停只报收到请求，普通目标仍执行中，不伪造 Cancelled 或瞬停', async () => {
    mocks.status.mockResolvedValue(snapshot({ enabled: true, targets }))
    mountView()
    await flushPromises()
    fire(EVENT.GOAL_STATE, { goalId: 'normal', status: 'Running', reason: null })
    await flushPromises()
    fire(EVENT.CUA_EMERGENCY, { stopped: true }) // 不信任未经契约承诺的载荷状态
    await flushPromises()
    expect(safety().get('[role="status"]').text()).toBe('已收到急停请求，等待执行器在安全检查点停止')
    expect(wrapper!.get('.goal-chip').text()).toBe('执行中')
    expect(safety().text()).not.toMatch(/已停止|瞬停|已取消/)
    expect(safety().findAll('li')).toHaveLength(2)
  })

  it('真实取消按钮 loading/禁用；失败经现有弹窗且不清目标，重试只发 goal_cancel', async () => {
    mocks.status.mockResolvedValue(snapshot({ targets }))
    const gate = deferred<void>()
    mocks.cancel.mockReturnValueOnce(gate.promise)
    mountView()
    await flushPromises()
    fire(EVENT.GOAL_STATE, { goalId: 'desktop-1', status: 'Running', reason: null })
    await flushPromises()
    const cancel = safety().get('button.danger')
    await cancel.trigger('click')
    const goalCancel = wrapper!.get('.goal-card button.danger')
    expect(goalCancel.attributes('disabled')).toBeDefined()
    await goalCancel.trigger('click')
    expect(cancel.text()).toBe('取消请求中…')
    expect(cancel.attributes('disabled')).toBeDefined()
    expect(cancel.attributes('aria-busy')).toBe('true')
    await cancel.trigger('click')
    expect(mocks.cancel).toHaveBeenCalledTimes(1)
    gate.reject(new Error('取消被拒绝'))
    await flushPromises()
    expect(document.body.textContent).toContain('取消目标失败')
    expect(document.body.textContent).toContain('取消被拒绝')
    expect(wrapper!.get('.goal-chip').text()).toBe('执行中')
    expect(safety().text()).not.toMatch(/已停止|已取消/)
    expect(safety().findAll('li')).toHaveLength(2)
    expect(cancel.attributes('disabled')).toBeUndefined()
    useConfirm().settle(true)
    await cancel.trigger('click')
    await flushPromises()
    expect(mocks.cancel).toHaveBeenCalledTimes(2)
    expect(mockInvoke).toHaveBeenCalledWith('goal_cancel', { goalId: 'desktop-1' })
    expect(safety().findAll('li')).toHaveLength(2) // 成功也等后端快照，不乐观清除
    mocks.status.mockResolvedValue(snapshot())
    fire(EVENT.GOAL_STATE, { goalId: 'desktop-1', status: 'Cancelled', reason: null })
    await flushPromises()
    expect(safety().text()).toContain('无登记任务')
  })
})

describe('电脑操作安全链：composable 竞态与生命周期', () => {
  it('任务树挂起时安全监听、初始查询与急停仍工作', async () => {
    const tree = deferred<[]>()
    mocks.listTasks.mockReturnValue(tree.promise)
    const api = mountComposable()
    await flushPromises()
    for (const event of [EVENT.GOAL_STATE, EVENT.CONFIG_CHANGED, EVENT.CUA_HOTKEY_STATUS, EVENT.CUA_EMERGENCY]) {
      expect(callbacks.has(event)).toBe(true)
    }
    expect(api.desktopSafetyCurrent.value).toEqual(snapshot())
    fire(EVENT.CUA_EMERGENCY)
    await flushPromises()
    expect(api.desktopEmergencyReceived.value).toBe(true)
    // Step 3：任务树不再是挂载链的闸门——它挂着时 todo 快照与后半段订阅（TODO_CHANGED）照常就位
    expect(callbacks.has(EVENT.TODO_CHANGED)).toBe(true)
    wrapper!.unmount()
    wrapper = null
    // 卸载后任务树迟到落地：不报错、不再产生新订阅（订阅在卸载前已全部已登记、已释放）
    const subscribed = callbacks.size
    tree.resolve([])
    await flushPromises()
    expect(callbacks.size).toBe(subscribed)
  })

  it.each([EVENT.GOAL_STATE, EVENT.CONFIG_CHANGED, EVENT.CUA_HOTKEY_STATUS, EVENT.CUA_EMERGENCY])('%s 刷新真实只读查询', async event => {
    const api = mountComposable()
    await flushPromises()
    const count = mocks.status.mock.calls.length
    mocks.status.mockResolvedValue(snapshot({ enabled: true, available: false, reason: '热键丢失' }))
    fire(event, { goalId: 'g-1', status: 'Running', reason: null })
    await flushPromises()
    expect(mocks.status).toHaveBeenCalledTimes(count + 1)
    expect(api.desktopSafetyCurrent.value?.available).toBe(false)
  })

  it.each(['resolve', 'reject'] as const)('旧查询迟到 %s 不覆盖新快照或制造新错误', async finish => {
    const api = mountComposable()
    await flushPromises()
    const older = deferred<DesktopSafetyStatus>()
    const newer = deferred<DesktopSafetyStatus>()
    mocks.status.mockReturnValueOnce(older.promise).mockReturnValueOnce(newer.promise)
    const first = api.refreshDesktopSafety()
    const second = api.refreshDesktopSafety()
    newer.resolve(snapshot({ enabled: true, targets }))
    await second
    if (finish === 'resolve') older.resolve(snapshot())
    else older.reject(new Error('过期失败'))
    await first
    expect(api.desktopSafetyCurrent.value).toEqual(snapshot({ enabled: true, targets }))
    expect(api.desktopSafetyError.value).toBeNull()
    expect(api.desktopSafetyLoading.value).toBe(false)
  })

  it('旧查询先到也不能结束新查询的 loading；新查询失败不暴露旧可用状态', async () => {
    const api = mountComposable()
    await flushPromises()
    const older = deferred<DesktopSafetyStatus>()
    const newer = deferred<DesktopSafetyStatus>()
    mocks.status.mockReturnValueOnce(older.promise).mockReturnValueOnce(newer.promise)
    const first = api.refreshDesktopSafety()
    const second = api.refreshDesktopSafety()
    older.resolve(snapshot({ enabled: true }))
    await first
    expect(api.desktopSafetyLoading.value).toBe(true)
    expect(api.desktopSafetyCurrent.value).toBeNull()
    newer.reject(new Error('当前查询失败'))
    await second
    expect(api.desktopSafetyCurrent.value).toBeNull()
    expect(api.desktopSafetyError.value).toContain('当前查询失败')
  })

  it('初始快照先返回，迟到监听就绪后补拉一次，关闭事件空窗', async () => {
    const registration = deferred<() => void>()
    const off = vi.fn()
    mockListen.mockImplementation(() => registration.promise)
    const api = mountComposable()
    await flushPromises()
    expect(mocks.status).toHaveBeenCalledTimes(1)
    expect(api.desktopSafetyListenersPending.value).toBe(4)
    mocks.status.mockResolvedValue(snapshot({ enabled: true }))
    registration.resolve(off)
    await flushPromises()
    expect(mocks.status).toHaveBeenCalledTimes(2)
    expect(api.desktopSafetyCurrent.value?.enabled).toBe(true)
  })

  it('取消 composable 同目标重复调用防重入，不乐观修改普通目标或登记列表', async () => {
    mocks.status.mockResolvedValue(snapshot({ targets }))
    const api = mountComposable()
    await flushPromises()
    fire(EVENT.GOAL_STATE, { goalId: 'desktop-1', status: 'Running', reason: null })
    await flushPromises()
    const gate = deferred<void>()
    mocks.cancel.mockReturnValue(gate.promise)
    const first = api.goalCancelAction('desktop-1')
    expect(await api.goalCancelAction('desktop-1')).toBe(false)
    expect(mocks.cancel).toHaveBeenCalledTimes(1)
    gate.reject(new Error('执行器拒绝'))
    expect(await first).toBe(false)
    expect(api.desktopSafety.value?.targets).toEqual(targets)
    expect(api.activeGoal.value?.status).toBe('Running')
    expect(api.cancellingGoalIds.value.size).toBe(0)
  })

  it.each(['resolve', 'reject'] as const)('卸载后查询 %s、事件和主动刷新均不写状态/发新请求，全部监听释放', async finish => {
    const api = mountComposable()
    await flushPromises()
    const gate = deferred<DesktopSafetyStatus>()
    mocks.status.mockReturnValue(gate.promise)
    const refresh = api.refreshDesktopSafety()
    const before = api.desktopSafety.value
    const count = mocks.status.mock.calls.length
    wrapper!.unmount()
    wrapper = null
    if (finish === 'resolve') gate.resolve(snapshot({ enabled: true, targets }))
    else gate.reject(new Error('迟到错误'))
    await refresh
    fire(EVENT.CUA_EMERGENCY)
    fire(EVENT.GOAL_STATE, { goalId: 'late', status: 'Cancelled', reason: null })
    await api.refreshDesktopSafety()
    expect(api.desktopSafety.value).toBe(before)
    expect(api.desktopSafetyError.value).toBeNull()
    expect(api.desktopSafetyLoading.value).toBe(true) // 卸载后 finally 也不能写
    expect(api.desktopEmergencyReceived.value).toBe(false)
    expect(api.activeGoal.value).toBeNull()
    expect(mocks.status).toHaveBeenCalledTimes(count)
    expect(unlisteners).toHaveLength(8)
    unlisteners.forEach(off => expect(off).toHaveBeenCalledTimes(1))
  })

  it('卸载后迟到注册立刻释放，失败不再写可见错误，也不触发补拉', async () => {
    const success = deferred<() => void>()
    const failure = deferred<() => void>()
    mockListen.mockImplementation((event: string) => event === EVENT.CUA_EMERGENCY ? failure.promise : success.promise)
    const api = mountComposable()
    await flushPromises()
    const count = mocks.status.mock.calls.length
    wrapper!.unmount()
    wrapper = null
    const off = vi.fn()
    success.resolve(off)
    failure.reject(new Error('窗口已关闭'))
    await flushPromises()
    expect(off).toHaveBeenCalledTimes(7)
    expect(api.desktopSafetyListenerErrors.value).toEqual([])
    expect(api.desktopSafetyListenersPending.value).toBe(4)
    expect(mocks.status).toHaveBeenCalledTimes(count)
  })

  it.each(['resolve', 'reject'] as const)('卸载后取消 %s 不弹错、不改变 loading 集合，不发查询且拒绝再次取消', async finish => {
    const api = mountComposable()
    await flushPromises()
    const gate = deferred<void>()
    mocks.cancel.mockReturnValue(gate.promise)
    const cancel = api.goalCancelAction('desktop-1')
    const count = mocks.status.mock.calls.length
    wrapper!.unmount()
    wrapper = null
    if (finish === 'resolve') gate.resolve()
    else gate.reject(new Error('迟到取消失败'))
    expect(await cancel).toBe(false)
    expect(api.cancellingGoalIds.value.has('desktop-1')).toBe(true)
    expect(useConfirm().active.value).toBeNull()
    expect(mocks.status).toHaveBeenCalledTimes(count)
    expect(await api.goalCancelAction('desktop-2')).toBe(false)
    expect(mocks.cancel).toHaveBeenCalledTimes(1)
    await nextTick()
  })

})
