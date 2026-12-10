// useConfirmQueue：按 toolCallId 去重的 FIFO 队列 + 以收到时刻为起点、按 Rust timeoutSecs 计算的倒计时
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest'
import { defineComponent, nextTick } from 'vue'
import { mount, type VueWrapper } from '@vue/test-utils'
import {
  useConfirmQueue,
  formatRemaining,
  remainingMs,
  CONFIRM_EXPIRED_GRACE_MS,
  CONFIRM_TICK_MS,
} from '@/composables/useConfirmQueue'
import type { ToolConfirmRequiredPayload } from '@/types/events'

const req = (id: string, timeoutSecs = 30): ToolConfirmRequiredPayload => ({
  toolCallId: id, name: 'webfetch', args: '{}', riskTier: 'confirm', sessionGrantable: true, timeoutSecs,
})

let wrapper: VueWrapper | null = null
function host() {
  let api!: ReturnType<typeof useConfirmQueue>
  wrapper = mount(defineComponent({ setup() { api = useConfirmQueue(); return () => null } }))
  return api
}

describe('useConfirmQueue', () => {
  beforeEach(() => {
    // 只假装计时器与时钟：flushPromises 依赖的 setImmediate 保持真实
    vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval', 'Date'] })
    vi.setSystemTime(new Date('2026-12-10T10:00:00Z'))
  })
  afterEach(() => {
    wrapper?.unmount()
    wrapper = null
    vi.useRealTimers()
  })

  it('入队不覆盖：队头保持第一个，后到的排在后面；同 toolCallId 不重复入队', () => {
    const q = host()
    expect(q.enqueue(req('a'))).toBe(true)
    expect(q.enqueue(req('b'))).toBe(true)
    expect(q.enqueue(req('a'))).toBe(false)
    expect(q.queue.value.map(i => i.payload.toolCallId)).toEqual(['a', 'b'])
    expect(q.current.value?.payload.toolCallId).toBe('a')
    expect(q.waitingCount.value).toBe(1)
  })

  it('remove 精确移除：队中项不影响队头；移除队头后自动轮到下一条', () => {
    const q = host()
    for (const id of ['a', 'b', 'c']) q.enqueue(req(id))
    q.remove('b')
    expect(q.queue.value.map(i => i.payload.toolCallId)).toEqual(['a', 'c'])
    expect(q.current.value?.payload.toolCallId).toBe('a')
    q.remove('a')
    expect(q.current.value?.payload.toolCallId).toBe('c')
    expect(q.waitingCount.value).toBe(0)
    q.remove('不存在')
    expect(q.queue.value).toHaveLength(1)
  })

  it('倒计时按 receivedAt + timeoutSecs 计算：排在后面的请求等待期间同样流逝', async () => {
    const q = host()
    q.enqueue(req('a', 30))
    vi.advanceTimersByTime(5_000)
    q.enqueue(req('b', 30)) // b 在 a 之后 5s 收到
    expect(q.remaining.value).toBe(25_000)
    expect(q.totalMs.value).toBe(30_000)

    vi.advanceTimersByTime(10_000)
    await nextTick()
    expect(q.remaining.value).toBe(15_000)

    q.remove('a') // 轮到 b：它已经等了 10s，不是从 30s 重新开始
    expect(q.remaining.value).toBe(20_000)
  })

  it('表单态按 600s 计时；非法 timeoutSecs 不计时（remaining=null）也不自动丢弃', () => {
    const q = host()
    q.enqueue(req('form', 600))
    expect(q.totalMs.value).toBe(600_000)
    expect(q.remaining.value).toBe(600_000)
    q.remove('form')
    q.enqueue({ ...req('bad'), timeoutSecs: Number.NaN })
    expect(q.remaining.value).toBeNull()
    expect(q.totalMs.value).toBeNull()
    vi.advanceTimersByTime(3_600_000)
    expect(q.queue.value).toHaveLength(1)
  })

  it('截止后迟迟没收到 resolved：超过宽限期本地丢弃（Rust 早已按拒绝收尾）', () => {
    const q = host()
    q.enqueue(req('a', 30))
    q.enqueue(req('b', 600))
    vi.advanceTimersByTime(30_000 + CONFIRM_EXPIRED_GRACE_MS - CONFIRM_TICK_MS)
    expect(q.queue.value.map(i => i.payload.toolCallId)).toEqual(['a', 'b'])
    vi.advanceTimersByTime(CONFIRM_TICK_MS * 2)
    expect(q.queue.value.map(i => i.payload.toolCallId)).toEqual(['b'])
  })

  it('定时器只在队列非空时存在，清空或卸载立即清理', async () => {
    const q = host()
    expect(vi.getTimerCount()).toBe(0)
    q.enqueue(req('a'))
    await nextTick()
    expect(vi.getTimerCount()).toBe(1)
    q.remove('a')
    await nextTick()
    expect(vi.getTimerCount()).toBe(0)
    q.enqueue(req('b'))
    await nextTick()
    wrapper?.unmount()
    wrapper = null
    expect(vi.getTimerCount()).toBe(0)
  })

  it('formatRemaining / remainingMs 纯函数', () => {
    expect(formatRemaining(30_000)).toBe('30s')
    expect(formatRemaining(9_001)).toBe('10s')
    expect(formatRemaining(600_000)).toBe('10m 0s')
    expect(formatRemaining(95_000)).toBe('1m 35s')
    expect(remainingMs({ payload: req('x', 30), receivedAt: 1_000 }, 40_000)).toBe(0)
  })
})
