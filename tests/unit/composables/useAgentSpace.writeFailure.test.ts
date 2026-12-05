// tests/unit/composables/useAgentSpace.writeFailure.test.ts
// 批次 254：Agent 工作空间的写操作失败必须**上屏**。
// 判据走 `useConfirm()` 的**模块单例**（不是 mock 掉 notify）—— AppConfirmDialog 渲染的正是
// 这份 `active`，所以「单例里有 alert 请求」等价于「用户真的看得到这句」。
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest'
import { setActivePinia, createPinia } from 'pinia'
import { defineComponent } from 'vue'
import { mount, flushPromises, type VueWrapper } from '@vue/test-utils'

const mocks = vi.hoisted(() => ({
  todoEdit: vi.fn(),
  getTodoState: vi.fn(),
  goalConfirmSteps: vi.fn(),
  goalPause: vi.fn(),
  goalResume: vi.fn(),
  goalCancel: vi.fn(),
  cancelDelegation: vi.fn(),
  listTasks: vi.fn(),
  rcGet: vi.fn(),
  listAgents: vi.fn(),
}))

vi.mock('@/api/tools', () => ({
  todoEdit: mocks.todoEdit,
  getTodoState: mocks.getTodoState,
}))
vi.mock('@/api/goal', () => ({
  goalConfirmSteps: mocks.goalConfirmSteps,
  goalPause: mocks.goalPause,
  goalResume: mocks.goalResume,
  goalCancel: mocks.goalCancel,
  getDesktopSafetyStatus: vi.fn().mockResolvedValue({ available: true, reason: null, enabled: false, targets: [] }),
}))
vi.mock('@/core/orchestrator/delegation', () => ({
  subscribeToTaskStatus: vi.fn(() => Promise.resolve(vi.fn())),
  subscribeToTaskProgress: vi.fn(() => Promise.resolve(vi.fn())),
  subscribeToTaskTranscript: vi.fn(() => Promise.resolve(vi.fn())),
  subscribeToTaskSession: vi.fn(() => Promise.resolve(vi.fn())),
  listDelegationRecords: vi.fn(() => Promise.resolve([])),
  readDelegationTranscript: vi.fn(() => Promise.resolve([])),
  openNativeHint: vi.fn(),
  listActiveDelegations: vi.fn(() => Promise.resolve([])),
  cancelDelegation: mocks.cancelDelegation,
}))
vi.mock('@/core/task/tree', () => ({ listTasks: mocks.listTasks }))
vi.mock('@/composables/useRustConfig', () => ({
  useRustConfig: vi.fn(() => ({ get: mocks.rcGet })),
}))
vi.mock('@/core/ipc', () => ({
  getIpcBridge: vi.fn(() => ({ orchestratorListAgents: mocks.listAgents })),
}))

import { useAgentSpace } from '@/composables/useAgentSpace'
import { useConfirm } from '@/composables/useConfirm'

const dlg = useConfirm()

/** 弹窗若挂着必须收掉，否则单态 active 会把后一条用例的 notify 顶掉（重复请求旧的按取消结算） */
function clearDialog() {
  if (dlg.active.value) dlg.settle(true)
}

let wrapper: VueWrapper | null = null
let result: ReturnType<typeof useAgentSpace> | undefined

function mountAgentSpace() {
  wrapper = mount(defineComponent({
    setup() {
      result = useAgentSpace()
      return () => null
    },
  }))
  if (!result) throw new Error('composable 未挂载')
  return result
}

describe('useAgentSpace 写操作失败必须上屏（批次 254）', () => {
  // 批 262 刀二：`useConfirm` 现在要求「本窗口有渲染端」才接受请求（无渲染端 ⇒ 立刻结算并留痕）。
  // 这些用例以「模块单例 active 里有请求」作为「用户真的看得到」的判据，故必须先登记一个渲染端。
  let unregisterRenderer: (() => void) | null = null

  beforeEach(async () => {
    unregisterRenderer = dlg.registerRenderer()
    setActivePinia(createPinia())
    vi.clearAllMocks()
    clearDialog()
    mocks.rcGet.mockResolvedValue(undefined)
    mocks.listTasks.mockResolvedValue([])
    mocks.listAgents.mockResolvedValue([])
    mocks.getTodoState.mockResolvedValue(null)
    mocks.todoEdit.mockResolvedValue('ok')
    mocks.goalConfirmSteps.mockResolvedValue(undefined)
    mocks.goalPause.mockResolvedValue(undefined)
    mocks.goalResume.mockResolvedValue(undefined)
    mocks.goalCancel.mockResolvedValue(undefined)
    mocks.cancelDelegation.mockResolvedValue(undefined)
  })

  afterEach(() => {
    wrapper?.unmount()
    wrapper = null
    result = undefined
    clearDialog()
    unregisterRenderer?.()
    unregisterRenderer = null
  })

  /**
   * 每个动作的「标签 ↔ 调用」对照：标签就是弹窗标题的前半截，
   * 用户必须从标题里看出**是哪个动作**失败了（十个动作共用一句「操作失败」等于没说）。
   */
  const CASES: Array<[string, string, (a: ReturnType<typeof useAgentSpace>) => Promise<boolean>, () => void]> = [
    ['新增待办失败', 'TodoStore 拒绝了 add', a => a.todoAdd('红测条目'), () => mocks.todoEdit.mockRejectedValue('TodoStore 拒绝了 add')],
    ['移除待办失败', '找不到 id=t-1 的条目', a => a.todoRemove('t-1'), () => mocks.todoEdit.mockRejectedValue('找不到 id=t-1 的条目')],
    ['更新待办失败', '状态值非法', a => a.todoUpdate('t-1', { status: 'done' }), () => mocks.todoEdit.mockRejectedValue('状态值非法')],
    ['清理已完结失败', '持久化失败', a => a.todoClearCompleted(), () => mocks.todoEdit.mockRejectedValue('持久化失败')],
    ['清空计划失败', '有子代理无法取消', a => a.planClear(), () => mocks.todoEdit.mockRejectedValue('有子代理无法取消')],
    ['停止委托失败', '进程已退出', a => a.stopDelegation('task-9'), () => mocks.cancelDelegation.mockRejectedValue('进程已退出')],
    ['确认目标清单失败', '拆解结果为空', a => a.confirmGoalSteps('g-1', null, false), () => mocks.goalConfirmSteps.mockRejectedValue('拆解结果为空')],
    ['暂停目标失败', '没有活跃目标', a => a.goalPauseAction('g-1'), () => mocks.goalPause.mockRejectedValue('没有活跃目标')],
    ['恢复目标失败', '目标已结束', a => a.goalResumeAction('g-1'), () => mocks.goalResume.mockRejectedValue('目标已结束')],
    ['取消目标失败', '目标不存在', a => a.goalCancelAction('g-1'), () => mocks.goalCancel.mockRejectedValue('目标不存在')],
  ]

  for (const [title, reason, call, arm] of CASES) {
    it(`${title}：弹窗挂起、写明原因、返回 false`, async () => {
      const api = mountAgentSpace()
      await flushPromises()
      arm()

      const ok = await call(api)

      expect(ok).toBe(false)
      const req = dlg.active.value
      expect(req, '失败必须让 AppConfirmDialog 挂起一个弹窗').not.toBeNull()
      expect(req!.kind).toBe('alert')
      expect(req!.options.title).toBe(title)
      // 后端给的原因必须原样上屏：吞掉它 ⇒ 用户只剩一句「失败了」，重试还是盲的
      expect(req!.options.message).toContain(reason)
    })
  }

  it('弹窗正文用的是 getErrorMessage：ErrorPayload 不得露成 [object Object] 或裸 JSON', async () => {
    const api = mountAgentSpace()
    await flushPromises()
    // 后端 ErrorPayload 是 struct ⇒ 过 wire 是普通对象，不是 Error 实例
    mocks.todoEdit.mockRejectedValue({ code: 'DB', message: '数据读写异常', retryable: true })

    await api.todoAdd('红测条目')

    const req = dlg.active.value
    expect(req).not.toBeNull()
    expect(req!.options.message).toContain('数据读写异常（可重试）')
    expect(req!.options.message).not.toContain('[object Object]')
    expect(req!.options.message).not.toContain('"code"')
  })

  it('notify 不许把 handler 挂住：弹窗还没点掉，await 就已经拿到结果', async () => {
    const api = mountAgentSpace()
    await flushPromises()
    mocks.todoEdit.mockRejectedValue('后端拒绝')

    // 若实现写成 `await notify(...)`，这一句会永远挂到用例超时（红）
    const ok = await Promise.race([
      api.todoAdd('红测条目'),
      new Promise<never>(() => {}),
    ])

    expect(ok).toBe(false)
    expect(dlg.active.value).not.toBeNull()
  })

  it('成功路径：返回 true、一个弹窗都不弹', async () => {
    const api = mountAgentSpace()
    await flushPromises()
    mocks.todoEdit.mockResolvedValue('已新增')

    expect(await api.todoAdd('正常条目')).toBe(true)
    expect(await api.todoRemove('t-1')).toBe(true)
    expect(await api.todoUpdate('t-1', { title: '改个名' })).toBe(true)

    expect(dlg.active.value).toBeNull()
  })

  it('确认清单成功才收起待确认卡，失败时卡片留着（否则用户以为已提交）', async () => {
    const api = mountAgentSpace()
    await flushPromises()

    api.goalPending.value = { goalId: 'g-1', goal: '红测目标', steps: [] }
    mocks.goalConfirmSteps.mockRejectedValue('步骤里有一条缺标题')
    expect(await api.confirmGoalSteps('g-1', null, false)).toBe(false)
    expect(api.goalPending.value?.goalId).toBe('g-1')

    clearDialog()
    mocks.goalConfirmSteps.mockResolvedValue(undefined)
    expect(await api.confirmGoalSteps('g-1', null, false)).toBe(true)
    expect(api.goalPending.value).toBeNull()
  })
})
