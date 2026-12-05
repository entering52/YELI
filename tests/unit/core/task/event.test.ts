import { describe, it, expect } from 'vitest'
import { replayEvents, renderTaskTree } from '@/core/task/event'
import { mockInvoke } from '../../../mocks/tauri-core'
import type { TaskEventRow } from '@/core/task/types'

describe('replayEvents', () => {
  it('created event results in open status', () => {
    const events: TaskEventRow[] = [
      { id: 1, sessionId: 's1', taskId: 'T1', at: 100, kind: 'created', summary: 'do something' },
    ]
    const { status } = replayEvents(events)
    expect(status).toBe('open')
  })

  it('created+started+done results in done status', () => {
    const events: TaskEventRow[] = [
      { id: 1, sessionId: 's1', taskId: 'T1', at: 100, kind: 'created', summary: 'do something' },
      { id: 2, sessionId: 's1', taskId: 'T1', at: 200, kind: 'started' },
      { id: 3, sessionId: 's1', taskId: 'T1', at: 300, kind: 'done', summary: 'done' },
    ]
    const { status, summary } = replayEvents(events)
    expect(status).toBe('done')
    expect(summary).toBe('do something')
  })
})

describe('renderTaskTree', () => {
  it('returns placeholder for empty task list', async () => {
    // 阶段三 Commit 2：listTasks 走 rpc_handler 的 taskList 命令（不再经 plugin-sql 的 select），
    // 所以这里驱动 invoke，而不是 DB mock。
    mockInvoke.mockReset()
    mockInvoke.mockResolvedValue([])
    const result = await renderTaskTree('session-empty')
    expect(result).toBe('*暂无任务*')
    expect(mockInvoke).toHaveBeenCalledWith('rpc_handler', { cmd: { type: 'taskList', sessionId: 'session-empty' } })
  })
})
