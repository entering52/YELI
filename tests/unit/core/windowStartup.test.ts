// L5/L6 — readiness and display policy, without a native WebView.
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

describe('window startup', () => {
  beforeEach(() => {
    vi.resetModules()
    vi.useFakeTimers()
    sessionStorage.clear()
    window.history.replaceState({}, '', '/')
  })
  afterEach(() => {
    vi.useRealTimers()
    vi.restoreAllMocks()
    window.history.replaceState({}, '', '/')
  })

  it('retains readiness reported before the waiter subscribes', async () => {
    const startup = await import('../../../src/core/windowStartup')
    startup.markViewMounted('ready')
    await expect(startup.waitForView()).resolves.toBe('ready')
    expect(vi.getTimerCount()).toBe(0)
  })

  it('waits for the view and preserves the first terminal outcome', async () => {
    const startup = await import('../../../src/core/windowStartup')
    const complete = vi.fn()
    const waiting = startup.waitForView().then(complete)
    await vi.advanceTimersByTimeAsync(100)
    expect(complete).not.toHaveBeenCalled()
    startup.markViewMounted('failed')
    startup.markViewMounted('ready')
    await waiting
    expect(complete).toHaveBeenCalledWith('failed')
  })

  it('bounds a view that never mounts', async () => {
    const startup = await import('../../../src/core/windowStartup')
    const result = expect(startup.waitForView()).rejects.toThrow('View mount timed out')
    await vi.advanceTimersByTimeAsync(12_000)
    await result
  })

  it.each(['settings', 'chat-room', 'agent-space'])('shows %s once and does not resurrect it after reload', async label => {
    let startup = await import('../../../src/core/windowStartup')
    const show = vi.fn().mockResolvedValue(undefined)
    const first = startup.showInitialWindow({ label, show })
    const duplicate = startup.showInitialWindow({ label, show })
    await vi.advanceTimersByTimeAsync(200)
    await Promise.all([first, duplicate])
    expect(show).toHaveBeenCalledTimes(1)
    // A new JS module context in the same WebView retains sessionStorage.
    vi.resetModules()
    startup = await import('../../../src/core/windowStartup')
    await startup.showInitialWindow({ label, show })
    expect(show).toHaveBeenCalledTimes(1)
  })

  it.each(['hub', 'float-overlay', 'float-overlay-1', 'float-overlay-7'])('never takes over native-owned %s visibility', async label => {
    const startup = await import('../../../src/core/windowStartup')
    const show = vi.fn()
    await startup.showInitialWindow({ label, show })
    expect(show).not.toHaveBeenCalled()
  })

  it('does not persist a failed show and permits a later retry', async () => {
    const startup = await import('../../../src/core/windowStartup')
    const show = vi.fn().mockRejectedValueOnce(new Error('native failure')).mockResolvedValue(undefined)
    const rejected = expect(startup.showInitialWindow({ label: 'settings', show })).rejects.toThrow('native failure')
    await vi.advanceTimersByTimeAsync(200)
    await rejected
    expect(sessionStorage.getItem('yeli:window-shown:settings')).toBeNull()
    const retry = startup.showInitialWindow({ label: 'settings', show })
    await vi.advanceTimersByTimeAsync(200)
    await retry
    expect(show).toHaveBeenCalledTimes(2)
  })

  it('leaves a prewarmed window hidden until the hub activates it', async () => {
    window.history.replaceState({}, '', '/?yeli-prewarm=1')
    const startup = await import('../../../src/core/windowStartup')
    expect(startup.isPrewarmedWindow()).toBe(true)
    const show = vi.fn()
    await startup.showInitialWindow({ label: 'settings', show })
    await vi.advanceTimersByTimeAsync(200)
    expect(show).not.toHaveBeenCalled()
    // 未显示 → 不写标记：hub 激活后重载仍按普通窗口处理
    expect(sessionStorage.getItem('yeli:window-shown:settings')).toBeNull()
  })

  it('marks prewarm urls without dropping an existing query', async () => {
    const startup = await import('../../../src/core/windowStartup')
    expect(startup.withPrewarmMarker('/')).toBe('/?yeli-prewarm=1')
    expect(startup.withPrewarmMarker('/?a=1')).toBe('/?a=1&yeli-prewarm=1')
    expect(startup.isPrewarmedWindow()).toBe(false)
  })
})
