import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { effectScope, nextTick } from 'vue'
import { useSuccessFlash, FLASH_MS } from '../useSuccessFlash'

describe('useSuccessFlash', () => {
  beforeEach(() => {
    vi.useFakeTimers()
  })
  afterEach(() => {
    vi.useRealTimers()
  })

  function make() {
    const scope = effectScope()
    const api = scope.run(() => useSuccessFlash())!
    return { scope, ...api }
  }

  it('flash 之后约 1.5 秒内为真，到点自动摘掉', async () => {
    const { isFlashing, flash } = make()
    expect(isFlashing('save')).toBe(false)
    flash('save')
    await nextTick()
    expect(isFlashing('save')).toBe(true)
    vi.advanceTimersByTime(FLASH_MS - 1)
    expect(isFlashing('save')).toBe(true)
    vi.advanceTimersByTime(1)
    expect(isFlashing('save')).toBe(false)
  })

  it('时长与 CSS 的 --duration-confirm 同为 1500ms', () => {
    expect(FLASH_MS).toBe(1500)
  })

  it('不同 key 互不影响（保存 / 测试各自独立）', async () => {
    const { isFlashing, flash } = make()
    flash('save')
    await nextTick()
    expect(isFlashing('save')).toBe(true)
    expect(isFlashing('test')).toBe(false)
  })

  it('同一个 key 连续成功：先摘后挂以重启动画，并从第二次起重新计时', async () => {
    const { isFlashing, flash } = make()
    flash('save')
    await nextTick()
    vi.advanceTimersByTime(1000)
    expect(isFlashing('save')).toBe(true)

    flash('save')
    // 同一同步段内先被摘掉——CSS 才会在下一帧重新挂上 .is-confirmed 并重放动画
    expect(isFlashing('save')).toBe(false)
    await nextTick()
    expect(isFlashing('save')).toBe(true)

    // 第一次的计时器不能把第二轮提前摘掉：距第一次已过 1000 + 600 = 1600ms
    vi.advanceTimersByTime(600)
    expect(isFlashing('save')).toBe(true)
    vi.advanceTimersByTime(FLASH_MS - 600)
    expect(isFlashing('save')).toBe(false)
  })

  it('紧挨着连调两次 flash 不会留下孤儿计时器', async () => {
    const { isFlashing, flash } = make()
    flash('save')
    flash('save')
    await nextTick()
    expect(isFlashing('save')).toBe(true)
    vi.advanceTimersByTime(FLASH_MS)
    expect(isFlashing('save')).toBe(false)
    expect(vi.getTimerCount()).toBe(0)
  })

  it('作用域销毁时清掉计时器', async () => {
    const { scope, flash } = make()
    flash('save')
    await nextTick()
    expect(vi.getTimerCount()).toBe(1)
    scope.stop()
    expect(vi.getTimerCount()).toBe(0)
  })
})
