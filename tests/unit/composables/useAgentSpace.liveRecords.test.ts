// R1/R2/R4 守卫：records 快照合并、transcript 回放去重与任务代次、openNative 单飞/复用/清理
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest'
import { setActivePinia, createPinia } from 'pinia'
import { defineComponent } from 'vue'
import { mount, flushPromises, type VueWrapper } from '@vue/test-utils'
import type { DelegationSessionRecord, TaskStatusEvent, TaskTranscriptEvent } from '@/core/delegation/types'

const mocks = vi.hoisted(() => {
  const callbacks: {
    status: ((e: TaskStatusEvent) => void) | null
    session: ((r: DelegationSessionRecord) => void) | null
    transcript: ((e: TaskTranscriptEvent) => void) | null
  } = { status: null, session: null, transcript: null }
  return {
    callbacks,
    subscribeStatus: vi.fn((cb: (e: TaskStatusEvent) => void) => { callbacks.status = cb; return Promise.resolve(vi.fn()) }),
    subscribeProgress: vi.fn(() => Promise.resolve(vi.fn())),
    subscribeTranscript: vi.fn((cb: (e: TaskTranscriptEvent) => void) => { callbacks.transcript = cb; return Promise.resolve(vi.fn()) }),
    subscribeSession: vi.fn((cb: (r: DelegationSessionRecord) => void) => { callbacks.session = cb; return Promise.resolve(vi.fn()) }),
    listRecords: vi.fn(),
    readTranscript: vi.fn(),
    openNativeHint: vi.fn(),
    listActive: vi.fn(() => Promise.resolve([])),
    cancel: vi.fn(),
    listTasks: vi.fn(() => Promise.resolve([])),
    rcGet: vi.fn(() => Promise.resolve(undefined)),
    loadAgents: vi.fn(),
    getTodoState: vi.fn(() => Promise.resolve(null)),
    todoEdit: vi.fn(),
    ptySpawn: vi.fn(),
    ptyWrite: vi.fn(),
    ptyKill: vi.fn(() => Promise.resolve()),
    ptyList: vi.fn(() => Promise.resolve([])),
    openUrl: vi.fn(() => Promise.resolve()),
    notify: vi.fn(() => Promise.resolve()),
    getPendingTaskView: vi.fn(() => Promise.resolve(null as null | { request_id: string; task_id: string; view: 'live' | 'native' })),
  }
})

vi.mock('@/core/orchestrator/delegation', () => ({
  subscribeToTaskStatus: mocks.subscribeStatus,
  subscribeToTaskProgress: mocks.subscribeProgress,
  subscribeToTaskTranscript: mocks.subscribeTranscript,
  subscribeToTaskSession: mocks.subscribeSession,
  listDelegationRecords: mocks.listRecords,
  readDelegationTranscript: mocks.readTranscript,
  openNativeHint: mocks.openNativeHint,
  listActiveDelegations: mocks.listActive,
  cancelDelegation: mocks.cancel,
}))
vi.mock('@/core/task/tree', () => ({ listTasks: mocks.listTasks }))
vi.mock('@/composables/useRustConfig', () => ({ useRustConfig: vi.fn(() => ({ get: mocks.rcGet })) }))
vi.mock('@/core/delegation/agentMeta', () => ({ loadAvailableAgents: mocks.loadAgents }))
vi.mock('@/api/tools', () => ({ getTodoState: mocks.getTodoState, todoEdit: mocks.todoEdit }))
vi.mock('@/api/orchestrator', () => ({ getPendingTaskView: mocks.getPendingTaskView }))
vi.mock('@/api/goal', () => ({
  goalConfirmSteps: vi.fn(),
  goalPause: vi.fn(),
  goalResume: vi.fn(),
  goalCancel: vi.fn(),
  getDesktopSafetyStatus: vi.fn(() => Promise.resolve({ available: true, reason: null, enabled: false, targets: [] })),
}))
vi.mock('@/api/pty', () => ({
  ptySpawn: mocks.ptySpawn,
  ptyWrite: mocks.ptyWrite,
  ptyKill: mocks.ptyKill,
  ptyList: mocks.ptyList,
}))
vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: mocks.openUrl }))
vi.mock('@/composables/useConfirm', () => ({ useConfirm: () => ({ notify: mocks.notify, confirm: vi.fn(() => Promise.resolve(false)) }) }))

import { mockEmit, mockListen } from '../../mocks/tauri-event'
import { useAgentSpace } from '@/composables/useAgentSpace'
import { useDelegationStore } from '@/stores'

function makeRecord(overrides: Partial<DelegationSessionRecord> = {}): DelegationSessionRecord {
  return {
    task_id: 't1',
    session_id: 's1',
    origin_thread_id: null,
    adapter_name: 'claude',
    objective: '测试委托',
    workspace_root: 'D:/w',
    status: 'running',
    started_at: 1000,
    native_session_id: null,
    native_log_path: null,
    summary: null,
    transcript_path: null,
    ...overrides,
  } as DelegationSessionRecord
}

function makeEvent(overrides: Partial<TaskTranscriptEvent> = {}): TaskTranscriptEvent {
  return { task_id: 't1', session_id: 's1', seq: 1, kind: 'text', text: null, tool_call_id: null, title: null, status: null, input: null, output: null, ...overrides } as TaskTranscriptEvent
}

function deferred<T>() {
  let resolve!: (v: T) => void
  const promise = new Promise<T>(res => { resolve = res })
  return { promise, resolve }
}

let wrapper: VueWrapper | null = null
function mountHost() {
  let api!: ReturnType<typeof useAgentSpace>
  wrapper = mount(defineComponent({
    setup() {
      api = useAgentSpace()
      return () => null
    },
  }))
  return api
}

describe('useAgentSpace 记录合并与原生入口', () => {
  beforeEach(() => {
    setActivePinia(createPinia())
    vi.clearAllMocks()
    mocks.callbacks.status = null
    mocks.callbacks.session = null
    mocks.callbacks.transcript = null
    mocks.listRecords.mockResolvedValue([])
    mocks.readTranscript.mockResolvedValue([])
    mocks.loadAgents.mockResolvedValue([])
    mocks.openNativeHint.mockReset()
    mocks.ptySpawn.mockReset()
    mocks.ptyWrite.mockReset().mockResolvedValue(undefined)
    mocks.ptyKill.mockReset().mockResolvedValue(undefined)
    mocks.ptyList.mockReset().mockResolvedValue([])
    mocks.openUrl.mockReset().mockResolvedValue(undefined)
    mocks.notify.mockReset().mockResolvedValue(undefined)
    mocks.getPendingTaskView.mockReset().mockResolvedValue(null)
  })

  afterEach(() => {
    wrapper?.unmount()
    wrapper = null
  })

  it('R1 loadRecords 快照不得覆盖 RPC 期间到达的较新 TASK_SESSION', async () => {
    const gate = deferred<DelegationSessionRecord[]>()
    mocks.listRecords.mockReturnValue(gate.promise)
    mountHost()
    await flushPromises()

    mocks.callbacks.session?.(makeRecord({ status: 'completed', finished_at: 3000 }))
    gate.resolve([makeRecord({ status: 'running', started_at: 1000 })])
    await flushPromises()

    expect(useDelegationStore().sessionRecords['t1'].status).toBe('completed')
  })

  it('取消终态如实进入本窗口执行记录', async () => {
    const api = mountHost()
    await flushPromises()

    mocks.callbacks.status?.({
      task_id: 't1', adapter_name: 'claude', session_id: 's1', status: 'cancelled',
      summary: null, result: null, cancel_source: 'user',
    } as TaskStatusEvent)

    expect(api.historyList.value[0]).toMatchObject({ id: 't1', status: '已取消' })
  })

  it('R2 selectLiveTask 回放按 seq 并入实时流，不丢事件也不重复', async () => {
    const gate = deferred<TaskTranscriptEvent[]>()
    mocks.readTranscript.mockReturnValue(gate.promise)
    const api = mountHost()
    await flushPromises()

    void api.selectLiveTask('t1')
    mocks.callbacks.transcript?.(makeEvent({ seq: 3, text: '实时' }))
    gate.resolve([
      makeEvent({ seq: 1, text: '回放前' }),
      makeEvent({ seq: 2, text: '半段' }),
      makeEvent({ seq: 3, text: '实时' }),
    ])
    await flushPromises()

    const list = useDelegationStore().transcriptOf('t1')
    expect(list).toHaveLength(1)
    expect(list[0].text).toBe('回放前半段实时')
  })

  it('R2 迟到的回放不得写进已切走的任务', async () => {
    const stale = deferred<TaskTranscriptEvent[]>()
    mocks.readTranscript.mockImplementation((taskId: string) =>
      taskId === 't1' ? stale.promise : Promise.resolve([makeEvent({ task_id: 't2', seq: 1, text: 'B' })]),
    )
    const api = mountHost()
    await flushPromises()

    void api.selectLiveTask('t1')
    await api.selectLiveTask('t2')
    stale.resolve([makeEvent({ seq: 1, text: 'A' })])
    await flushPromises()

    expect(api.liveTaskId.value).toBe('t2')
    expect(useDelegationStore().transcriptOf('t1')).toEqual([])
    expect(useDelegationStore().transcriptOf('t2')[0].text).toBe('B')
  })

  it('R4 openNative 同任务单飞并复用 PTY；提示只写已发出续接命令', async () => {
    mocks.openNativeHint.mockResolvedValue({
      kind: 'terminal', program: 'claude', args: ['--resume', 'sid'], cwd: 'D:/w', url: null, launched: false, note: '续接同一会话',
    })
    mocks.ptySpawn.mockResolvedValue({ id: 'pty1' })
    mocks.ptyWrite.mockResolvedValue(undefined)
    const api = mountHost()
    await flushPromises()

    const [a, b] = await Promise.all([api.openNative('t1'), api.openNative('t1')])

    expect([a, b]).toEqual([true, true])
    expect(mocks.ptySpawn).toHaveBeenCalledTimes(1)
    expect(api.pendingTerminalId.value).toBe('pty1')
    expect(api.activeTab.value).toBe('terminal')
    expect(mocks.notify).toHaveBeenCalledWith(expect.objectContaining({ title: '已打开终端并发出命令' }))

    mocks.ptyList.mockResolvedValue([{ id: 'pty1', running: true }])
    await api.openNative('t1')
    expect(mocks.ptySpawn).toHaveBeenCalledTimes(1)
    expect(mocks.notify).toHaveBeenCalledWith(expect.objectContaining({ title: '已打开终端（复用）' }))

    mocks.ptyList.mockRejectedValueOnce(new Error('终端状态读取失败'))
    expect(await api.openNative('t1')).toBe(false)
    expect(mocks.ptySpawn).toHaveBeenCalledTimes(1)

    mocks.ptyList.mockResolvedValue([{ id: 'pty1', running: false }])
    mocks.ptySpawn.mockResolvedValue({ id: 'pty3' })
    await api.openNative('t1')
    expect(mocks.ptySpawn).toHaveBeenCalledTimes(2)
    expect(api.pendingTerminalId.value).toBe('pty3')
  })

  it('R4 ptyWrite 失败只清理本次创建的 PTY，并返回失败', async () => {
    mocks.openNativeHint.mockResolvedValue({
      kind: 'terminal', program: 'claude', args: [], cwd: 'D:/w', url: null, launched: false, note: '续接',
    })
    mocks.ptySpawn.mockResolvedValue({ id: 'pty2' })
    mocks.ptyWrite.mockRejectedValue(new Error('write failed'))
    const api = mountHost()
    await flushPromises()

    expect(await api.openNative('t1')).toBe(false)
    expect(mocks.ptyKill).toHaveBeenCalledWith('pty2')
    expect(api.pendingTerminalId.value).toBe('')
  })

  it('R4 hint 带 url 时按后端指示打开回环页面，不自行改走终端', async () => {
    mocks.openNativeHint.mockResolvedValue({
      kind: 'none', program: null, args: [], cwd: null, url: 'http://127.0.0.1:4096/', launched: false, note: '同会话实时页面',
    })
    const api = mountHost()
    await flushPromises()

    expect(await api.openNative('t1')).toBe(true)
    expect(mocks.openUrl).toHaveBeenCalledWith('http://127.0.0.1:4096/')
    expect(mocks.ptySpawn).not.toHaveBeenCalled()
  })

  it('R4 hint=none 时切到实时记录并显示 note，不私自降级', async () => {
    mocks.openNativeHint.mockResolvedValue({
      kind: 'none', program: null, args: [], cwd: null, url: null, launched: false, note: '运行中无法附着，请查看实时记录',
    })
    const api = mountHost()
    await flushPromises()

    expect(await api.openNative('t2')).toBe(false)
    expect(mocks.ptySpawn).not.toHaveBeenCalled()
    expect(api.activeTab.value).toBe('live')
    expect(api.liveTaskId.value).toBe('t2')
    expect(mocks.notify).toHaveBeenCalledWith(expect.objectContaining({ message: '运行中无法附着，请查看实时记录' }))
  })

  function taskViewChannel() {
    const idx = mockListen.mock.calls.findIndex(c => c[0] === 'orchestrator://task-view')
    expect(idx, '必须订阅 orchestrator://task-view').toBeGreaterThanOrEqual(0)
    return {
      handler: mockListen.mock.calls[idx][1] as (e: { payload: { request_id: string; task_id: string; view: 'live' | 'native' } }) => void,
      unlisten: mockListen.mock.results[idx].value as ReturnType<typeof vi.fn>,
    }
  }

  it('task_view live：加载实时记录后回执 opened=true', async () => {
    mountHost()
    await flushPromises()
    const { handler } = taskViewChannel()

    handler({ payload: { request_id: 'r1', task_id: 't1', view: 'live' } })
    await flushPromises()

    expect(mockEmit).toHaveBeenCalledWith('orchestrator://task-view-result', expect.objectContaining({
      request_id: 'r1', opened: true, note: expect.stringContaining('实时记录'),
    }))
  })

  it('task_view native：按 hint 发出打开动作并回执，不宣称 CLI 已成功', async () => {
    mocks.openNativeHint.mockResolvedValue({
      kind: 'terminal', program: 'claude', args: ['--resume', 'sid'], cwd: 'D:/w', url: null, launched: false, note: '续接',
    })
    mocks.ptySpawn.mockResolvedValue({ id: 'pty-view' })
    mocks.ptyWrite.mockResolvedValue(undefined)
    const api = mountHost()
    await flushPromises()
    const { handler } = taskViewChannel()

    handler({ payload: { request_id: 'r2', task_id: 't1', view: 'native' } })
    await flushPromises()

    expect(api.activeTab.value).toBe('terminal')
    expect(api.pendingTerminalId.value).toBe('pty-view')
    expect(mockEmit).toHaveBeenCalledWith('orchestrator://task-view-result', expect.objectContaining({
      request_id: 'r2', opened: true, note: expect.stringContaining('CLI 是否成功启动未验证'),
    }))
  })

  it('task_view 异常：opened=false 且 note 写明原因', async () => {
    mocks.openNativeHint.mockRejectedValue(new Error('hint down'))
    mountHost()
    await flushPromises()
    const { handler } = taskViewChannel()

    handler({ payload: { request_id: 'r3', task_id: 't1', view: 'native' } })
    await flushPromises()

    expect(mockEmit).toHaveBeenCalledWith('orchestrator://task-view-result', expect.objectContaining({
      request_id: 'r3', opened: false, note: expect.stringContaining('打开原生界面失败'),
    }))
  })

  it('task_view live 回放失败且无档案：opened=false，note 明确', async () => {
    mocks.readTranscript.mockRejectedValue(new Error('read down'))
    mountHost()
    await flushPromises()
    const { handler } = taskViewChannel()

    handler({ payload: { request_id: 'r4', task_id: 't1', view: 'live' } })
    await flushPromises()

    expect(mockEmit).toHaveBeenCalledWith('orchestrator://task-view-result', expect.objectContaining({
      request_id: 'r4', opened: false, note: expect.stringContaining('实时记录加载失败'),
    }))
  })

  it('task_view 冷启动握手：订阅 task-view 之后才拉 Rust 暂存，拉到就跳过去并回执', async () => {
    let listenedBeforePull: boolean | null = null
    mocks.getPendingTaskView.mockImplementation(() => {
      listenedBeforePull = mockListen.mock.calls.some(c => c[0] === 'orchestrator://task-view')
      return Promise.resolve({ request_id: 'cold-1', task_id: 't-cold', view: 'live' })
    })
    const api = mountHost()
    await flushPromises()

    expect(listenedBeforePull, '必须先订阅再拉取：反过来会把挂载过程中到达的事件漏掉').toBe(true)
    expect(mocks.getPendingTaskView).toHaveBeenCalledTimes(1)
    expect(api.activeTab.value).toBe('live')
    expect(api.liveTaskId.value).toBe('t-cold')
    expect(mockEmit).toHaveBeenCalledWith('orchestrator://task-view-result', expect.objectContaining({ request_id: 'cold-1', opened: true }))
  })

  it('task_view 同一 request_id 经暂存与事件各到一次：只处理、只回执一次', async () => {
    mocks.getPendingTaskView.mockResolvedValue({ request_id: 'dup-1', task_id: 't1', view: 'live' })
    mountHost()
    await flushPromises()
    const { handler } = taskViewChannel()

    handler({ payload: { request_id: 'dup-1', task_id: 't1', view: 'live' } })
    await flushPromises()

    const receipts = mockEmit.mock.calls.filter(c => c[0] === 'orchestrator://task-view-result')
    expect(receipts).toHaveLength(1)
  })

  it('task_view 订阅随窗口卸载', async () => {
    mountHost()
    await flushPromises()
    const { unlisten } = taskViewChannel()

    wrapper?.unmount()
    wrapper = null

    expect(unlisten).toHaveBeenCalled()
  })

  it('R5 可用区只取 available=true，未就绪项单列并保留后端失败原因；focus 与切回工作台会刷新', async () => {
    mocks.loadAgents.mockResolvedValue([
      { name: 'opencode', command: 'opencode', default_args: ['acp'], available: true, kind: 'acp', install_hint: '', label: 'OpenCode' },
      { name: 'command_code', command: 'cmd', default_args: ['acp'], available: false, kind: 'acp', install_hint: 'C:\\npm\\cmd.cmd --version 失败：退出码 1。安装 Command Code CLI', label: 'Command Code' },
    ])
    const api = mountHost()
    await flushPromises()

    expect(api.availableAgentList.value.map(a => a.name)).toEqual(['opencode'])
    expect(api.unavailableAgentList.value.map(a => [a.name, a.install_hint])).toEqual([
      ['command_code', 'C:\\npm\\cmd.cmd --version 失败：退出码 1。安装 Command Code CLI'],
    ])
    expect(mocks.loadAgents).toHaveBeenCalledTimes(1)

    window.dispatchEvent(new Event('focus'))
    await flushPromises()
    expect(mocks.loadAgents).toHaveBeenCalledTimes(2)

    api.switchTab('history')
    await flushPromises()
    api.switchTab('tools')
    await flushPromises()
    expect(mocks.loadAgents).toHaveBeenCalledTimes(3)
  })
})
