import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest'
import { setActivePinia, createPinia } from 'pinia'
import { useDelegationStore } from '@/stores'
import type { ActiveDelegation } from '@/stores'
import type { DelegationSessionRecord, TaskTranscriptEvent } from '@/core/delegation/types'

/** 构造一条合法的 ActiveDelegation，测试里按需 override 字段 */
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

describe('delegationStore', () => {
  beforeEach(() => {
    setActivePinia(createPinia())
  })

  afterEach(() => {
    vi.useRealTimers()
  })

  it('addDelegation 添加任务且 progress 默认为 null', () => {
    const store = useDelegationStore()
    store.addDelegation(makeDelegation())

    expect(store.activeDelegations).toHaveLength(1)
    expect(store.activeDelegations[0].taskId).toBe('task-1')
    expect(store.activeDelegations[0].progress).toBeNull()
    expect(store.activeDelegations[0].status).toBe('running')
  })

  it('addDelegation 可追加多条且保持插入顺序', () => {
    const store = useDelegationStore()
    store.addDelegation(makeDelegation({ taskId: 'a' }))
    store.addDelegation(makeDelegation({ taskId: 'b' }))

    expect(store.activeDelegations.map(d => d.taskId)).toEqual(['a', 'b'])
  })

  it('updateStatus 更新状态与摘要', () => {
    const store = useDelegationStore()
    store.addDelegation(makeDelegation({ summary: '原始摘要' }))
    store.updateStatus('task-1', 'completed', '任务完成')

    expect(store.activeDelegations[0].status).toBe('completed')
    expect(store.activeDelegations[0].summary).toBe('任务完成')
  })

  it('updateStatus 不带 summary 时保留原摘要', () => {
    const store = useDelegationStore()
    store.addDelegation(makeDelegation({ summary: '原始摘要' }))
    store.updateStatus('task-1', 'failed')

    expect(store.activeDelegations[0].status).toBe('failed')
    expect(store.activeDelegations[0].summary).toBe('原始摘要')
  })

  it('updateStatus 不存在的 taskId 静默忽略不抛错', () => {
    const store = useDelegationStore()
    store.addDelegation(makeDelegation())

    expect(() => store.updateStatus('no-such-task', 'completed')).not.toThrow()
    expect(store.activeDelegations).toHaveLength(1)
    expect(store.activeDelegations[0].status).toBe('running')
  })

  it('本窗口未登记的任务失败：补卡用事件里的真实 adapter，拿不到就是 unknown（不再冒充 opencode）', () => {
    const store = useDelegationStore()
    store.updateStatus('t-claude', 'failed', 'Claude CLI 未登录', undefined, 'claude')
    store.updateStatus('t-anon', 'failed', 'boom')

    expect(store.activeDelegations.map(d => [d.taskId, d.adapterName, d.summary])).toEqual([
      ['t-claude', 'claude', 'Claude CLI 未登录'],
      ['t-anon', 'unknown', 'boom'],
    ])
    expect(store.activeDelegations.every(d => d.status === 'failed')).toBe(true)
  })

  it('ingestDispatchFailure 按档案登记派发前失败：真实 adapter/目标/原因；非 dispatch 或已登记的不重复', () => {
    const store = useDelegationStore()
    const record = {
      task_id: 'd-1', session_id: 's', origin_thread_id: 'th-1', adapter_name: 'deepseek', objective: '整理依赖',
      workspace_root: 'D:/nope', status: 'failed', started_at: 42, finished_at: 42, native_session_id: null,
      native_background_id: null, native_log_path: null, summary: 'cwd 不存在: D:/nope', transcript_path: null,
      errors: ['cwd 不存在: D:/nope'], failure_stage: 'dispatch',
    }
    store.ingestDispatchFailure(record)
    store.ingestDispatchFailure(record)
    store.ingestDispatchFailure({ ...record, task_id: 'r-1', failure_stage: 'runtime' })

    expect(store.activeDelegations).toHaveLength(1)
    expect(store.activeDelegations[0]).toMatchObject({
      taskId: 'd-1', adapterName: 'deepseek', objective: '整理依赖', status: 'failed',
      summary: 'cwd 不存在: D:/nope', startedAt: 42, originThreadId: 'th-1',
    })
  })

  it('磁盘快照推进终态时带上 errors / diagnostic / failure_stage，且不用空值抹掉已有诊断', () => {
    const store = useDelegationStore()
    const base = {
      task_id: 'm-1', session_id: 's', origin_thread_id: null, adapter_name: 'claude', objective: 'o',
      workspace_root: 'D:/w', started_at: 1, native_session_id: null, native_background_id: null,
      native_log_path: null, summary: null, transcript_path: null, errors: [] as string[],
    }
    store.upsertRecord({ ...base, status: 'running' })
    store.setRecords([{ ...base, status: 'failed', finished_at: 5, summary: 'exit 1', errors: ['exit 1', 'stderr: x'], diagnostic: 'tail', failure_stage: 'launch' }])
    expect(store.sessionRecords['m-1']).toMatchObject({ status: 'failed', errors: ['exit 1', 'stderr: x'], diagnostic: 'tail', failure_stage: 'launch' })

    store.setRecords([{ ...base, status: 'failed', finished_at: 9, summary: 'exit 1' }])
    expect(store.sessionRecords['m-1']).toMatchObject({ errors: ['exit 1', 'stderr: x'], diagnostic: 'tail', failure_stage: 'launch' })
  })

  it('updateProgress 存在任务时写入 progress', () => {
    const store = useDelegationStore()
    store.addDelegation(makeDelegation())

    store.updateProgress('task-1', '{"update_kind":"tool_call","tool":"x"}')
    expect(store.activeDelegations[0].progress).toBe('{"update_kind":"tool_call","tool":"x"}')
  })

  it('updateProgress 不存在任务时静默忽略不抛错', () => {
    const store = useDelegationStore()
    store.addDelegation(makeDelegation())

    expect(() => store.updateProgress('no-such-task', 'payload')).not.toThrow()
    expect(store.activeDelegations).toHaveLength(1)
    expect(store.activeDelegations[0].progress).toBeNull()
  })

  it('removeDelegation 移除指定任务', () => {
    const store = useDelegationStore()
    store.addDelegation(makeDelegation({ taskId: 'a' }))
    store.addDelegation(makeDelegation({ taskId: 'b' }))

    store.removeDelegation('a')

    expect(store.activeDelegations.map(d => d.taskId)).toEqual(['b'])
  })

  it('clearFinished 只保留 running 状态任务', () => {
    const store = useDelegationStore()
    store.addDelegation(makeDelegation({ taskId: 'run-1' }))
    store.addDelegation(makeDelegation({ taskId: 'done-1', status: 'completed' }))
    store.addDelegation(makeDelegation({ taskId: 'fail-1', status: 'failed' }))

    store.clearFinished()

    expect(store.activeDelegations.map(d => d.taskId)).toEqual(['run-1'])
  })

  it('clearFinished 无运行任务时清空且不抛错', () => {
    const store = useDelegationStore()
    store.addDelegation(makeDelegation({ taskId: 'done-1', status: 'completed' }))

    expect(() => store.clearFinished()).not.toThrow()
    expect(store.activeDelegations).toHaveLength(0)
  })

  it('startElapsedTimer 每秒更新 running 任务的 elapsedSecs', () => {
    vi.useFakeTimers({ now: new Date('2026-01-01T00:00:00.000Z') })
    const now = Date.now()
    const store = useDelegationStore()
    store.addDelegation(makeDelegation({ taskId: 't1', startedAt: now - 5000 }))

    vi.advanceTimersByTime(1000)
    expect(store.activeDelegations[0].elapsedSecs).toBe(6)

    vi.advanceTimersByTime(2000)
    expect(store.activeDelegations[0].elapsedSecs).toBe(8)
  })

  it('startElapsedTimer 不更新非 running 任务的 elapsedSecs', () => {
    vi.useFakeTimers({ now: new Date('2026-01-01T00:00:00.000Z') })
    const now = Date.now()
    const store = useDelegationStore()
    store.addDelegation(makeDelegation({ taskId: 't1', status: 'completed', startedAt: now - 5000 }))

    vi.advanceTimersByTime(1000)
    expect(store.activeDelegations[0].elapsedSecs).toBe(0)
  })
})

// ─── 重构新增 API：实时 transcript 合并 + 会话档案（2026-11-14 对抗性补充）───
// 全部为纯前端 store 单测（mock 数据），不涉及真实 agent / Rust / 落盘。

function makeEvent(overrides: Partial<TaskTranscriptEvent> = {}): TaskTranscriptEvent {
  return {
    task_id: 'task-1',
    session_id: 'sess-1',
    seq: 0,
    kind: 'text',
    ...overrides,
  } as TaskTranscriptEvent
}

function makeRecord(overrides: Partial<DelegationSessionRecord> = {}): DelegationSessionRecord {
  return {
    task_id: 'task-1',
    session_id: 'sess-1',
    adapter_name: 'command_code',
    objective: '测试委托',
    workspace_root: 'D:/repo',
    status: 'running',
    started_at: 1000,
    ...overrides,
  } as DelegationSessionRecord
}

describe('delegationStore — transcript 合并与上限', () => {
  beforeEach(() => setActivePinia(createPinia()))

  it('连续 text 合并为一条并拼接内容', () => {
    const store = useDelegationStore()
    store.appendTranscript(makeEvent({ seq: 1, kind: 'text', text: '你好' }))
    store.appendTranscript(makeEvent({ seq: 2, kind: 'text', text: '，世界' }))
    store.appendTranscript(makeEvent({ seq: 3, kind: 'text', text: '！' }))

    const list = store.transcriptOf('task-1')
    expect(list).toHaveLength(1)
    expect(list[0].kind).toBe('text')
    expect(list[0].text).toBe('你好，世界！')
  })

  it('text 被 tool 打断后新开一条，不跨工具合并', () => {
    const store = useDelegationStore()
    store.appendTranscript(makeEvent({ seq: 1, kind: 'text', text: '前' }))
    store.appendTranscript(makeEvent({ seq: 2, kind: 'tool_call', tool_call_id: 't1', title: 'Bash' }))
    store.appendTranscript(makeEvent({ seq: 3, kind: 'text', text: '后' }))

    const list = store.transcriptOf('task-1')
    expect(list).toHaveLength(3)
    expect(list[0].text).toBe('前')
    expect(list[2].text).toBe('后')
  })

  it('合并文本超过 64KB 时另起一条，避免单条无界增长', () => {
    const store = useDelegationStore()
    store.appendTranscript(makeEvent({ seq: 1, kind: 'text', text: '甲'.repeat(40000) }))
    store.appendTranscript(makeEvent({ seq: 2, kind: 'text', text: '乙'.repeat(40000) }))

    const list = store.transcriptOf('task-1')
    expect(list).toHaveLength(2)
    expect(list[0].text).toHaveLength(40000)
    expect(list[1].text).toHaveLength(40000)
  })

  it('tool_call + tool_update 同 id 合并为一条', () => {
    const store = useDelegationStore()
    store.appendTranscript(makeEvent({ seq: 1, kind: 'tool_call', tool_call_id: 't1', title: 'Bash', status: 'running', input: 'ls' }))
    store.appendTranscript(makeEvent({ seq: 2, kind: 'tool_update', tool_call_id: 't1', status: 'completed', output: 'file.txt' }))

    const list = store.transcriptOf('task-1')
    expect(list).toHaveLength(1)
    expect(list[0].status).toBe('completed')
    expect(list[0].output).toBe('file.txt')
    expect(list[0].title).toBe('Bash')
    expect(list[0].input).toBe('ls')
  })

  it('tool_update 以 truthy 值覆盖 status/title/input/output', () => {
    const store = useDelegationStore()
    store.appendTranscript(makeEvent({ seq: 1, kind: 'tool_call', tool_call_id: 't1', title: '旧', status: 'running', input: '旧入参', output: '旧输出' }))
    store.appendTranscript(makeEvent({ seq: 2, kind: 'tool_update', tool_call_id: 't1', title: '新', status: 'failed', input: '新入参', output: '新输出' }))

    const item = store.transcriptOf('task-1')[0]
    expect(item.title).toBe('新')
    expect(item.status).toBe('failed')
    expect(item.input).toBe('新入参')
    expect(item.output).toBe('新输出')
  })

  it('tool_update 的 falsy 字段（空串/缺省）保留原值', () => {
    const store = useDelegationStore()
    store.appendTranscript(makeEvent({ seq: 1, kind: 'tool_call', tool_call_id: 't1', title: 'Bash', status: 'running', input: 'ls', output: 'orig' }))
    store.appendTranscript(makeEvent({ seq: 2, kind: 'tool_update', tool_call_id: 't1', title: '', status: '', input: '', output: '' }))

    const item = store.transcriptOf('task-1')[0]
    expect(item.title).toBe('Bash')
    expect(item.status).toBe('running')
    expect(item.input).toBe('ls')
    expect(item.output).toBe('orig')
  })

  it('不同 tool_call_id 不合并，各自成条', () => {
    const store = useDelegationStore()
    store.appendTranscript(makeEvent({ seq: 1, kind: 'tool_call', tool_call_id: 't1', title: 'A' }))
    store.appendTranscript(makeEvent({ seq: 2, kind: 'tool_call', tool_call_id: 't2', title: 'B' }))

    expect(store.transcriptOf('task-1')).toHaveLength(2)
  })

  it('超过 800 条丢弃最旧（上限按条目数，非字节）', () => {
    const store = useDelegationStore()
    for (let i = 0; i <= 800; i++) {
      store.appendTranscript(makeEvent({ seq: i, kind: 'tool_call', tool_call_id: `tc-${i}`, title: `T${i}` }))
    }
    const list = store.transcriptOf('task-1')
    expect(list).toHaveLength(800)
    expect(list[0].tool_call_id).toBe('tc-1')
    expect(list[list.length - 1].tool_call_id).toBe('tc-800')
  })

  it('setTranscript / transcriptOf 往返；未知任务返回空数组', () => {
    const store = useDelegationStore()
    const events = [makeEvent({ seq: 1, kind: 'text', text: 'x' })]
    store.setTranscript('task-1', events)

    expect(store.transcriptOf('task-1')).toHaveLength(1)
    expect(store.transcriptOf('no-such-task')).toEqual([])
  })

  it('mergeTranscript 回放与实时流按 seq 去重，text 前缀合并且不重复', () => {
    const store = useDelegationStore()
    store.appendTranscript(makeEvent({ seq: 3, kind: 'text', text: '实时' }))
    store.mergeTranscript('task-1', [
      makeEvent({ seq: 1, kind: 'text', text: '回放前' }),
      makeEvent({ seq: 2, kind: 'text', text: '半段' }),
      makeEvent({ seq: 3, kind: 'text', text: '实时' }),
    ])

    const list = store.transcriptOf('task-1')
    expect(list).toHaveLength(1)
    expect(list[0].kind).toBe('text')
    expect(list[0].text).toBe('回放前半段实时')
    expect(list[0].seq).toBe(1)
  })

  it('mergeTranscript 首次回放同时应用 tool_call 与其后的 tool_update', () => {
    const store = useDelegationStore()
    store.mergeTranscript('task-1', [
      makeEvent({ seq: 1, kind: 'tool_call', tool_call_id: 't1', title: 'Bash', status: 'running', input: 'ls' }),
      makeEvent({ seq: 2, kind: 'tool_update', tool_call_id: 't1', status: 'completed', output: 'file.txt' }),
    ])

    const list = store.transcriptOf('task-1')
    expect(list).toHaveLength(1)
    expect(list[0].status).toBe('completed')
    expect(list[0].output).toBe('file.txt')
    expect(list[0].title).toBe('Bash')
    expect(list[0].input).toBe('ls')
  })

  it('mergeTranscript 穿插回放按 seq 重建 text 顺序（AB + 11C ⇒ ACB）', () => {
    const store = useDelegationStore()
    store.appendTranscript(makeEvent({ seq: 10, kind: 'text', text: 'A' }))
    store.appendTranscript(makeEvent({ seq: 12, kind: 'text', text: 'B' }))
    expect(store.transcriptOf('task-1')[0].text).toBe('AB')

    store.mergeTranscript('task-1', [makeEvent({ seq: 11, kind: 'text', text: 'C' })])

    expect(store.transcriptOf('task-1')[0].text).toBe('ACB')
  })

  it('mergeTranscript 不用较旧回放倒退已有 tool 状态', () => {
    const store = useDelegationStore()
    store.appendTranscript(makeEvent({ seq: 10, kind: 'tool_call', tool_call_id: 't1', title: 'Bash', status: 'completed', output: 'done' }))

    store.mergeTranscript('task-1', [
      makeEvent({ seq: 8, kind: 'tool_update', tool_call_id: 't1', status: 'running', output: 'old' }),
    ])

    const list = store.transcriptOf('task-1')
    expect(list).toHaveLength(1)
    expect(list[0].status).toBe('completed')
    expect(list[0].output).toBe('done')
  })

  it('mergeTranscript 保持 seq 顺序并应用 800 条上限', () => {
    const store = useDelegationStore()
    store.appendTranscript(makeEvent({ seq: 900, kind: 'system', text: 'tail' }))
    store.mergeTranscript('task-1', [
      makeEvent({ seq: 2, kind: 'system', text: 'early' }),
      makeEvent({ seq: 1, kind: 'system', text: 'earliest' }),
    ])

    const list = store.transcriptOf('task-1')
    expect(list.map(e => e.seq)).toEqual([1, 2, 900])
  })

  it('长流窗口有界：被裁掉的旧 seq 回放不再重新增长', () => {
    const store = useDelegationStore()
    for (let i = 1; i <= 900; i++) {
      store.appendTranscript(makeEvent({ seq: i, kind: 'system', text: `s${i}` }))
    }
    let list = store.transcriptOf('task-1')
    expect(list).toHaveLength(800)
    expect(list[0].seq).toBe(101)

    store.mergeTranscript('task-1', [makeEvent({ seq: 1, kind: 'system', text: 'old' })])
    list = store.transcriptOf('task-1')
    expect(list).toHaveLength(800)
    expect(list[0].seq).toBe(101)

    store.appendTranscript(makeEvent({ seq: 901, kind: 'system', text: 's901' }))
    list = store.transcriptOf('task-1')
    expect(list).toHaveLength(800)
    expect(list[0].seq).toBe(102)
    expect(list[list.length - 1].seq).toBe(901)
  })
})

describe('delegationStore — sessionRecords upsert / setRecords', () => {
  beforeEach(() => setActivePinia(createPinia()))

  it('upsertRecord 新增并按 task_id 替换', () => {
    const store = useDelegationStore()
    store.upsertRecord(makeRecord({ task_id: 'a', status: 'running' }))
    store.upsertRecord(makeRecord({ task_id: 'b', status: 'running' }))
    expect(Object.keys(store.sessionRecords)).toHaveLength(2)

    store.upsertRecord(makeRecord({ task_id: 'a', status: 'completed', finished_at: 2000 }))
    expect(Object.keys(store.sessionRecords)).toHaveLength(2)
    expect(store.sessionRecords['a'].status).toBe('completed')
    expect(store.sessionRecords['a'].finished_at).toBe(2000)
  })

  it('setRecords 合并快照：保留事件已写入的更新记录，不被旧快照覆盖', () => {
    const store = useDelegationStore()
    store.upsertRecord(makeRecord({ task_id: 'a', status: 'completed', finished_at: 3000 }))
    store.upsertRecord(makeRecord({ task_id: 'b', status: 'running', started_at: 1000 }))

    // 快照在事件之前取得：a 仍是 running，b 在最旧时刻才出现
    store.setRecords([
      makeRecord({ task_id: 'a', status: 'running', started_at: 500 }),
      makeRecord({ task_id: 'c', status: 'completed', started_at: 900 }),
    ])

    expect(store.sessionRecords['a'].status).toBe('completed')
    expect(store.sessionRecords['a'].finished_at).toBe(3000)
    expect(store.sessionRecords['b'].status).toBe('running')
    expect(store.sessionRecords['c'].status).toBe('completed')
  })

  it('setRecords 空快照不清空已有事件记录', () => {
    const store = useDelegationStore()
    store.upsertRecord(makeRecord({ task_id: 'a' }))
    store.setRecords([])
    expect(Object.keys(store.sessionRecords)).toEqual(['a'])
  })

  it('同代 running 旧快照不覆盖 native 字段，终态仍可推进', () => {
    const store = useDelegationStore()
    store.upsertRecord(makeRecord({
      task_id: 't', status: 'running', started_at: 1000,
      native_session_id: 'ses_1', native_log_path: 'D:/logs/ses_1.jsonl', summary: '实时摘要',
    }))

    store.setRecords([makeRecord({
      task_id: 't', status: 'running', started_at: 1000,
      native_session_id: null, native_log_path: null, summary: null,
    })])
    expect(store.sessionRecords['t'].status).toBe('running')
    expect(store.sessionRecords['t'].native_session_id).toBe('ses_1')
    expect(store.sessionRecords['t'].native_log_path).toBe('D:/logs/ses_1.jsonl')
    expect(store.sessionRecords['t'].summary).toBe('实时摘要')

    store.setRecords([makeRecord({
      task_id: 't', status: 'completed', started_at: 1000, finished_at: 2000,
      native_session_id: null, native_log_path: null, summary: null,
    })])
    expect(store.sessionRecords['t'].status).toBe('completed')
    expect(store.sessionRecords['t'].finished_at).toBe(2000)
    expect(store.sessionRecords['t'].native_session_id).toBe('ses_1')
    expect(store.sessionRecords['t'].summary).toBe('实时摘要')
  })

  it('同时间终态快照不覆盖已有终态记录', () => {
    const store = useDelegationStore()
    store.upsertRecord(makeRecord({
      task_id: 't', status: 'completed', started_at: 1000, finished_at: 2000,
      native_session_id: 'ses_1', native_log_path: 'D:/logs/ses_1.jsonl',
    }))

    store.setRecords([makeRecord({
      task_id: 't', status: 'completed', started_at: 1000, finished_at: 2000,
      native_session_id: null, native_log_path: null,
    })])

    expect(store.sessionRecords['t'].native_session_id).toBe('ses_1')
    expect(store.sessionRecords['t'].native_log_path).toBe('D:/logs/ses_1.jsonl')
  })

  it('旧 running 记录不覆盖较新 completed', () => {
    const store = useDelegationStore()
    store.upsertRecord(makeRecord({ task_id: 't', status: 'completed', finished_at: 2000 }))
    store.upsertRecord(makeRecord({ task_id: 't', status: 'running' }))
    expect(store.sessionRecords['t'].status).toBe('completed')
  })

  it('更旧的终态不覆盖较新的终态', () => {
    const store = useDelegationStore()
    store.upsertRecord(makeRecord({ task_id: 't', status: 'completed', finished_at: 3000 }))
    store.upsertRecord(makeRecord({ task_id: 't', status: 'failed', finished_at: 2000 }))
    expect(store.sessionRecords['t'].status).toBe('completed')
    expect(store.sessionRecords['t'].finished_at).toBe(3000)
  })
})
