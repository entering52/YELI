import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest'
import { setActivePinia, createPinia } from 'pinia'
import { defineComponent } from 'vue'
import { mount, flushPromises, type VueWrapper } from '@vue/test-utils'
import type { TaskStatusEvent, TaskProgressEvent } from '@/core/delegation/types'
import { mockInvoke } from '../../mocks/tauri-core'

const mocks = vi.hoisted(() => {
  const callbacks: {
    status: ((event: TaskStatusEvent) => void) | null
    progress: ((event: TaskProgressEvent) => void) | null
  } = { status: null, progress: null }

  const mockUnlistenStatus = vi.fn()
  const mockUnlistenProgress = vi.fn()

  return {
    callbacks,
    mockUnlistenStatus,
    mockUnlistenProgress,
    mockSubscribeStatus: vi.fn((cb: (event: TaskStatusEvent) => void) => {
      callbacks.status = cb
      return Promise.resolve(mockUnlistenStatus)
    }),
    mockSubscribeProgress: vi.fn((cb: (event: TaskProgressEvent) => void) => {
      callbacks.progress = cb
      return Promise.resolve(mockUnlistenProgress)
    }),
    mockListTasks: vi.fn(),
    mockRcGet: vi.fn(),
    mockRcSet: vi.fn(),
    mockListAgents: vi.fn(),
    // 挂载时拉取活跃委托（无子代理运行 → 空数组，不产生委托卡）
    mockListActiveDelegations: vi.fn().mockResolvedValue([]),
  }
})

vi.mock('@/api/orchestrator', () => ({ getPendingTaskView: vi.fn(() => Promise.resolve(null)) }))
// 订阅函数：捕获回调 + 返回可控 unlisten（便于断言清理路径）
vi.mock('@/core/orchestrator/delegation', () => ({
  subscribeToTaskStatus: mocks.mockSubscribeStatus,
  subscribeToTaskProgress: mocks.mockSubscribeProgress,
  subscribeToTaskTranscript: vi.fn(() => Promise.resolve(vi.fn())),
  subscribeToTaskSession: vi.fn(() => Promise.resolve(vi.fn())),
  listDelegationRecords: vi.fn(() => Promise.resolve([])),
  readDelegationTranscript: vi.fn(() => Promise.resolve([])),
  openNativeHint: vi.fn(),
  listActiveDelegations: mocks.mockListActiveDelegations,
}))

// 任务树：onMounted 的 reloadTaskTree 会调用
vi.mock('@/core/task/tree', () => ({
  listTasks: mocks.mockListTasks,
}))

vi.mock('@/composables/useRustConfig', () => ({
  useRustConfig: vi.fn(() => ({
    get: mocks.mockRcGet,
    set: mocks.mockRcSet,
  })),
}))

// agentMeta.loadAvailableAgents 依赖 getIpcBridge().orchestratorListAgents
vi.mock('@/core/ipc', () => ({
  getIpcBridge: vi.fn(() => ({
    orchestratorListAgents: mocks.mockListAgents,
  })),
}))

import { useAgentSpace } from '@/composables/useAgentSpace'
import DelegationPanel from '@/views/hub/DelegationPanel.vue'
import { useDelegationStore } from '@/stores'
import type { ActiveDelegation } from '@/stores'

function makeDelegation(overrides: Partial<ActiveDelegation> = {}): ActiveDelegation {
  return {
    taskId: 'task-1',
    adapterName: 'opencode',
    objective: '测试委托',
    status: 'running',
    startedAt: Date.now(),
    elapsedSecs: 0,
    summary: null,
    progress: null,
    ...overrides,
  }
}

function mountAgentSpace(): { wrapper: VueWrapper; getResult: () => ReturnType<typeof useAgentSpace> } {
  let result: ReturnType<typeof useAgentSpace> | undefined
  const wrapper = mount(defineComponent({
    setup() {
      result = useAgentSpace()
      return () => null
    },
  }))

  function getResult(): ReturnType<typeof useAgentSpace> {
    if (!result) throw new Error('composable 未挂载')
    return result
  }

  return { wrapper, getResult }
}

describe('useAgentSpace', () => {
  let activeWrapper: VueWrapper | null = null

  beforeEach(() => {
    setActivePinia(createPinia())
    vi.clearAllMocks()
    mocks.callbacks.status = null
    mocks.callbacks.progress = null
    mocks.mockRcGet.mockImplementation(() => Promise.resolve(undefined))
    mocks.mockListTasks.mockResolvedValue([])
    mocks.mockListAgents.mockResolvedValue([])
    mockInvoke.mockImplementation((command: string) => {
      if (command === 'cua_emergency_status') return Promise.resolve({ available: true, reason: null, enabled: false, targets: [] })
      if (command === 'git_history_list') return Promise.resolve([])
      if (command === 'get_todo_state') return Promise.resolve(null)
      throw new Error(`未预期的 IPC: ${command}`)
    })
  })

  afterEach(() => {
    activeWrapper?.unmount()
    activeWrapper = null
  })

  async function mountWithFlush() {
    const h = mountAgentSpace()
    activeWrapper = h.wrapper
    await flushPromises()
    return h
  }

  it('onMounted 后订阅了 TASK_STATUS 和 TASK_PROGRESS', async () => {
    await mountWithFlush()

    expect(mocks.mockSubscribeStatus).toHaveBeenCalledTimes(1)
    expect(mocks.mockSubscribeProgress).toHaveBeenCalledTimes(1)
    expect(mocks.callbacks.status).not.toBeNull()
    expect(mocks.callbacks.progress).not.toBeNull()
  })

  it('onMounted 期间加载任务树与设置（reloadTaskTree 调用 listTasks）', async () => {
    await mountWithFlush()

    expect(mocks.mockListTasks).toHaveBeenCalledWith('default')
    expect(mocks.mockRcGet).toHaveBeenCalledWith('session.activeId')
  })

  it('触发 tool_call 进度事件 → delegationStore.updateProgress 写入 progress', async () => {
    const store = useDelegationStore()
    store.addDelegation(makeDelegation({ taskId: 'task-1' }))
    expect(store.activeDelegations[0].progress).toBeNull()

    await mountWithFlush()

    const cb = mocks.callbacks.progress
    expect(cb).not.toBeNull()
    cb!({ task_id: 'task-1', session_id: 's1', update_kind: 'tool_call', payload: '{"step":1}' })

    expect(store.activeDelegations[0].progress).toBe('{"step":1}')
  })

  it('tool_call_update 同样更新 progress', async () => {
    const store = useDelegationStore()
    store.addDelegation(makeDelegation({ taskId: 'task-1' }))

    await mountWithFlush()

    mocks.callbacks.progress!({
      task_id: 'task-1',
      session_id: 's1',
      update_kind: 'tool_call_update',
      payload: '{"step":2}',
    })

    expect(store.activeDelegations[0].progress).toBe('{"step":2}')
  })

  it('update_kind 非 tool_call/tool_call_update 时不更新 progress', async () => {
    const store = useDelegationStore()
    store.addDelegation(makeDelegation({ taskId: 'task-1' }))

    await mountWithFlush()

    mocks.callbacks.progress!({ task_id: 'task-1', session_id: 's1', update_kind: 'thought', payload: '思考中' })

    expect(store.activeDelegations[0].progress).toBeNull()
  })

  it('updateProgress 对不存在的 taskId 静默忽略', async () => {
    const store = useDelegationStore()
    store.addDelegation(makeDelegation({ taskId: 'task-1' }))

    await mountWithFlush()

    expect(() => {
      mocks.callbacks.progress!({ task_id: 'ghost', session_id: 's1', update_kind: 'tool_call', payload: '{}' })
    }).not.toThrow()

    expect(store.activeDelegations[0].progress).toBeNull()
  })

  it('onUnmounted 调用所有 unlisten 清理函数', async () => {
    await mountWithFlush()

    expect(mocks.mockUnlistenStatus).not.toHaveBeenCalled()
    expect(mocks.mockUnlistenProgress).not.toHaveBeenCalled()

    activeWrapper!.unmount()

    expect(mocks.mockUnlistenStatus).toHaveBeenCalledTimes(1)
    expect(mocks.mockUnlistenProgress).toHaveBeenCalledTimes(1)
  })

  it('availableAgents 被 loadAvailableAgents 填充并映射 label', async () => {
    mocks.mockListAgents.mockResolvedValue([{ name: 'opencode', default_args: ['acp'] }])

    const { getResult } = await mountWithFlush()

    expect(getResult().availableAgents.value).toEqual([
      { name: 'opencode', default_args: ['acp'], label: 'OpenCode' },
    ])
  })

  it('task-status 终态写入 historyList：目标取委托本身，终态 summary（结果/报错）只进 summary', async () => {
    const { getResult } = await mountWithFlush()

    // started 的 summary 是委托目标（Rust 受理时传 briefing.objective）
    mocks.callbacks.status!({
      task_id: 't-9', adapter_name: 'opencode', session_id: 's1', status: 'started', summary: '修复登录页', result: null,
    })
    mocks.callbacks.status!({
      task_id: 't-9',
      adapter_name: 'opencode',
      session_id: 's1',
      status: 'failed',
      summary: 'Claude CLI 未返回 result 即退出（exit code: 1）',
      result: null,
    })

    expect(getResult().historyList.value).toHaveLength(1)
    expect(getResult().historyList.value[0]).toMatchObject({
      id: 't-9',
      objective: '修复登录页',
      status: '失败',
      adapterName: 'opencode',
      summary: 'Claude CLI 未返回 result 即退出（exit code: 1）',
    })

    // 本窗口与档案都不认识的任务：目标退到 task_id，绝不拿结果文案充当目标
    mocks.callbacks.status!({
      task_id: 't-unknown', adapter_name: 'claude', session_id: 's1', status: 'completed', summary: '任务完成', result: null,
    })
    expect(getResult().historyList.value[0]).toMatchObject({ id: 't-unknown', objective: 't-unknown', summary: '任务完成' })
  })

  it('task-status 缺少 origin_thread_id 时面板显示未绑定且不报错', async () => {
    const store = useDelegationStore()
    await mountWithFlush()

    expect(() => mocks.callbacks.status!({
      task_id: 't-no-origin',
      adapter_name: 'opencode',
      session_id: 's1',
      status: 'started',
      summary: '无来源任务',
      result: null,
    })).not.toThrow()

    const panel = mount(DelegationPanel, { props: { delegations: store.activeDelegations } })
    expect(panel.find('.task-origin').text()).toBe('来自线程：未绑定')
    panel.unmount()
  })

  it('task-status 带 origin_thread_id 时面板只读展示原线程', async () => {
    const store = useDelegationStore()
    await mountWithFlush()

    mocks.callbacks.status!({
      task_id: 't-with-origin',
      adapter_name: 'opencode',
      session_id: 's1',
      origin_thread_id: 'thread-origin-42',
      status: 'started',
      summary: '有来源任务',
      result: null,
    })

    const panel = mount(DelegationPanel, { props: { delegations: store.activeDelegations } })
    expect(panel.find('.task-origin').text()).toBe('来自线程：thread-origin-42')
    expect(store.activeDelegations[0].originThreadId).toBe('thread-origin-42')
    panel.unmount()
  })

  it('task-status 非终态事件不写入 historyList', async () => {
    const { getResult } = await mountWithFlush()

    mocks.callbacks.status!({
      task_id: 't-9',
      adapter_name: 'opencode',
      session_id: 's1',
      status: 'running',
      summary: null,
      result: null,
    })

    expect(getResult().historyList.value).toHaveLength(0)
  })

  it('目标状态和暂停原因文案迁入 composable 后保持原映射，未知值原样展示', async () => {
    const { getResult } = await mountWithFlush()
    const api = getResult()
    expect(['Active', 'Running', 'Paused', 'Completed', 'Cancelled', 'FutureState'].map(api.goalStatusLabel))
      .toEqual(['待开始', '执行中', '已暂停', '已完成', '已取消', 'FutureState'])
    expect(['Preempted', 'UserPaused', 'FailureBlocked', 'FutureReason'].map(api.pauseReasonLabel))
      .toEqual(['被新目标抢占', '用户手动暂停', '连续失败', 'FutureReason'])
  })

  it('switchTab 切换 activeTab', async () => {
    const { getResult } = await mountWithFlush()

    expect(getResult().activeTab.value).toBe('tools')
    getResult().switchTab('history')
    expect(getResult().activeTab.value).toBe('history')
  })
})
