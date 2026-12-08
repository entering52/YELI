// 空闲调度：requestIdleCallback 优先，没有则定时器兜底；取消后绝不执行。
import { afterEach, describe, expect, it, vi } from 'vitest'
import { runWhenIdle } from '@/core/idle'

describe('runWhenIdle', () => {
  afterEach(() => { vi.useRealTimers(); vi.unstubAllGlobals() })

  it('uses requestIdleCallback with the timeout and runs the task once when idle fires', () => {
    const queue: Array<() => void> = []
    const ric = vi.fn((cb: () => void) => queue.push(cb))
    vi.stubGlobal('requestIdleCallback', ric)
    vi.stubGlobal('cancelIdleCallback', vi.fn())
    const task = vi.fn()
    runWhenIdle(task)
    expect(ric).toHaveBeenCalledWith(expect.any(Function), { timeout: 3000 })
    expect(task).not.toHaveBeenCalled()
    queue[0]()
    expect(task).toHaveBeenCalledTimes(1)
  })

  it('cancel() hands the idle id back to cancelIdleCallback', () => {
    vi.stubGlobal('requestIdleCallback', vi.fn(() => 42))
    const cancel = vi.fn()
    vi.stubGlobal('cancelIdleCallback', cancel)
    runWhenIdle(vi.fn())()
    expect(cancel).toHaveBeenCalledWith(42)
  })

  it('falls back to a timer (default 800ms) without requestIdleCallback', () => {
    vi.useFakeTimers()
    vi.stubGlobal('requestIdleCallback', undefined)
    const task = vi.fn()
    runWhenIdle(task)
    vi.advanceTimersByTime(799)
    expect(task).not.toHaveBeenCalled()
    vi.advanceTimersByTime(1)
    expect(task).toHaveBeenCalledTimes(1)
  })

  it('cancel() stops the fallback timer', () => {
    vi.useFakeTimers()
    vi.stubGlobal('requestIdleCallback', undefined)
    const task = vi.fn()
    const cancel = runWhenIdle(task, { fallbackMs: 100 })
    cancel()
    vi.advanceTimersByTime(1000)
    expect(task).not.toHaveBeenCalled()
  })
})
