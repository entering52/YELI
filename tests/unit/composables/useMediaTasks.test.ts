// useMediaTasks 的状态机契约（2026-09-25 视频任务卡）。
// 钉的是"卡片会不会说谎"这一类问题：迟到的进度不能复活已收的卡、进度缺失不能画成 0%、
// 取消未受理不能静默收起——这三条每一条都对应一个用户可见的谎。
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { ref } from 'vue'

const { listTasks, cancelTask } = vi.hoisted(() => ({ listTasks: vi.fn(), cancelTask: vi.fn() }))
vi.mock('@/api/media', () => ({
  mediaListTasks: () => listTasks(),
  mediaCancelTask: (id: string) => cancelTask(id),
}))

import {
  useMediaTasks,
  applyProgress,
  seed,
  cancel,
  __resetMediaTasksForTest,
  DONE_LINGER_MS,
  FAILURE_LINGER_MS,
} from '@/composables/useMediaTasks'
import type { MediaTask } from '@bindings/MediaTask'

const base = {
  vendorTaskId: null,
  specId: 'agnes',
  prompt: '一只小熊猫',
  transportFailures: 0,
  assetIds: [],
  createdAt: 1_700_000_000,
  updatedAt: 1_700_000_001,
  error: null,
}

/** `MediaTask`（codegen 产物）形态：seed 的输入 */
const row = (taskId: string, over: Partial<MediaTask> = {}): MediaTask => ({
  taskId,
  capability: 'text_to_video',
  model: 'agnes-video-v2',
  sessionId: 's-1',
  status: 'running',
  progress: 30,
  ...base,
  ...over,
})

describe('useMediaTasks', () => {
  beforeEach(() => {
    vi.useFakeTimers()
    __resetMediaTasksForTest()
    listTasks.mockReset()
    cancelTask.mockReset()
  })
  afterEach(() => {
    __resetMediaTasksForTest()
    vi.useRealTimers()
  })

  it('按会话过滤：别的会话的任务不该串到当前聊天窗口', () => {
    const sid = ref('s-1')
    const { tasks } = useMediaTasks(sid)
    applyProgress({ taskId: 'a', status: 'running', progress: 10, sessionId: 's-1', capability: 'text_to_video', model: 'm' })
    applyProgress({ taskId: 'b', status: 'running', progress: 10, sessionId: 's-2', capability: 'text_to_video', model: 'm' })
    expect(tasks.value.map((t) => t.taskId)).toEqual(['a'])
    sid.value = 's-2'
    expect(tasks.value.map((t) => t.taskId)).toEqual(['b'])
    // 不传会话 = 看全部（任务台账本身是全局的）
    expect(useMediaTasks().tasks.value).toHaveLength(2)
  })

  it('进度为 null 时保留 null，不降级成 0%', () => {
    applyProgress({ taskId: 'a', status: 'running', progress: null, sessionId: 's-1', capability: 'text_to_video', model: 'm' })
    const t = useMediaTasks().tasks.value[0]
    expect(t.progress).toBeNull()
    expect(t.status).toBe('running')
  })

  it('终态之后迟到的 running 被丢弃，卡片不会复活', () => {
    applyProgress({ taskId: 'a', status: 'running', progress: 5, sessionId: 's-1', capability: 'text_to_video', model: 'm' })
    applyProgress({ taskId: 'a', status: 'done', progress: 100, sessionId: 's-1', capability: 'text_to_video', model: 'm' })
    applyProgress({ taskId: 'a', status: 'queued', progress: 0, sessionId: 's-1', capability: 'text_to_video', model: 'm' })
    const t = useMediaTasks().tasks.value[0]
    expect(t.status).toBe('done')
  })

  it('成功卡片快速收起、失败卡片留得久一些（用户要看得见为什么没了）', () => {
    applyProgress({ taskId: 'ok', status: 'done', progress: 100, sessionId: 's-1', capability: 'text_to_video', model: 'm' })
    applyProgress({ taskId: 'bad', status: 'failed', progress: null, sessionId: 's-1', capability: 'text_to_video', model: 'm' })
    vi.advanceTimersByTime(DONE_LINGER_MS)
    expect(useMediaTasks().tasks.value.map((t) => t.taskId)).toEqual(['bad'])
    vi.advanceTimersByTime(FAILURE_LINGER_MS)
    expect(useMediaTasks().tasks.value).toEqual([])
  })

  it('seed 只拉一次台账、不覆盖已有条目，且 seed 带回的能力不会被空事件抹掉', async () => {
    listTasks.mockResolvedValue([row('a'), row('seeded', { capability: 'first_last_frame' })])
    applyProgress({ taskId: 'a', status: 'running', progress: 77, sessionId: 's-1', capability: 'text_to_video', model: 'm' })
    await seed()
    await seed()
    expect(listTasks).toHaveBeenCalledTimes(1)
    const byId = () => Object.fromEntries(useMediaTasks().tasks.value.map((t) => [t.taskId, t]))
    expect(byId().a.progress).toBe(77) // 事件里的实时值赢过冷启动快照
    expect(byId().seeded.capability).toBe('first_last_frame')
    // 迟到的事件没带 capability（空串）时，不能把已知的能力擦成"生成媒体"
    applyProgress({ taskId: 'seeded', status: 'running', progress: 80, sessionId: 's-1', capability: '', model: '' })
    expect(byId().seeded.capability).toBe('first_last_frame')
    expect(byId().seeded.progress).toBe(80)
  })

  it('台账拉不到时清空 store 是错的：事件那一路还在，静默降级', async () => {
    listTasks.mockRejectedValue(new Error('CONFIG_UNAVAILABLE'))
    applyProgress({ taskId: 'a', status: 'running', progress: 40, sessionId: 's-1', capability: 'text_to_video', model: 'm' })
    await expect(seed()).resolves.toBeUndefined()
    expect(useMediaTasks().tasks.value).toHaveLength(1)
  })

  it('取消受理后保留卡片并标 cancelling，等终态事件收卡', async () => {
    applyProgress({ taskId: 'a', status: 'running', progress: 40, sessionId: 's-1', capability: 'text_to_video', model: 'm' })
    cancelTask.mockResolvedValue(true)
    await expect(cancel('a')).resolves.toBeNull()
    let t = useMediaTasks().tasks.value[0]
    expect(t.cancelling).toBe(true)
    expect(t.status).toBe('running') // 真停下来要等下一轮轮询，不能假称已停
    applyProgress({ taskId: 'a', status: 'cancelled', progress: null, sessionId: 's-1', capability: 'text_to_video', model: 'm' })
    t = useMediaTasks().tasks.value[0]
    expect(t.status).toBe('cancelled')
  })

  it('取消失败必须回话并撤掉 cancelling，不能收起卡片假装已停', async () => {
    applyProgress({ taskId: 'a', status: 'running', progress: 40, sessionId: 's-1', capability: 'text_to_video', model: 'm' })
    cancelTask.mockRejectedValue(new Error('ACL_DENIED'))
    const msg = await cancel('a')
    expect(msg).toContain('取消失败')
    expect(msg).toContain('ACL_DENIED')
    const t = useMediaTasks().tasks.value[0]
    expect(t.cancelling).toBe(false)
    expect(t.status).toBe('running')
  })

  // 第一百二十五批：这条文案是要回给用户的，所以后端 `ErrorPayload`（`Result<_, ErrorPayload>` ⇒
  // invoke reject 出的是普通对象）不能变成 `[object Object]`。上面那条用 `new Error(...)`，
  // 恰好走 `instanceof Error` 那一支 ⇒ 护不住这一支。断言取整句 `toBe`（不是 toContain）：
  // 子串满足曾是评审批 95 抓到的口径缺陷。
  it('取消失败时后端给的中文句子要原样回话，不是 [object Object]', async () => {
    applyProgress({ taskId: 'a', status: 'running', progress: 40, sessionId: 's-1', capability: 'text_to_video', model: 'm' })
    cancelTask.mockRejectedValue({ code: 'ACL_ERROR', message: '媒体任务不可取消：会话未授权', retryable: false })
    expect(await cancel('a')).toBe('取消失败：媒体任务不可取消：会话未授权（任务仍在运行）')
  })

  it('取消点上任务恰好已完成：收卡，但不谎称它被取消了', async () => {
    applyProgress({ taskId: 'a', status: 'running', progress: 90, sessionId: 's-1', capability: 'text_to_video', model: 'm' })
    cancelTask.mockResolvedValue(false) // 幂等：那一行已是终态
    await expect(cancel('a')).resolves.toBeNull()
    expect(useMediaTasks().tasks.value).toEqual([])
  })

  it('已终态/未知任务点取消：不发 RPC', async () => {
    applyProgress({ taskId: 'a', status: 'failed', progress: null, sessionId: 's-1', capability: 'text_to_video', model: 'm' })
    expect(await cancel('a')).toBeNull()
    expect(await cancel('nope')).toBeNull()
    expect(cancelTask).not.toHaveBeenCalled()
  })
})
