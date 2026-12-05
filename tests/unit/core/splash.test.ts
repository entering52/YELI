// L7 tests: real splash entry with only the IPC boundary mocked.
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { mockInvoke } from '../../mocks/tauri-core'
import { mockGetCurrentWindow } from '../../mocks/tauri-window'

const close = vi.fn()
const startDragging = vi.fn()
const show = vi.fn()

describe('independent splash', () => {
  beforeEach(() => {
    vi.resetModules()
    vi.useFakeTimers()
    document.body.removeAttribute('data-failed')
    close.mockReset().mockResolvedValue(undefined)
    startDragging.mockReset().mockResolvedValue(undefined)
    show.mockReset().mockResolvedValue(undefined)
    mockGetCurrentWindow.mockReturnValue({ label: 'splash', close, startDragging, show } as unknown as ReturnType<typeof mockGetCurrentWindow>)
    document.body.innerHTML = '<header id="titlebar"><span>YELI</span><button id="close" type="button">×</button></header><p id="stage"></p><progress id="progress" max="100" value="0"></progress><p id="detail"></p>'
  })
  afterEach(() => {
    window.dispatchEvent(new Event('pagehide'))
    vi.useRealTimers()
  })

  it('renders retained progress and stops polling at ready', async () => {
    mockInvoke.mockResolvedValueOnce({ stage: 'runtime', theme: 'dark' }).mockResolvedValueOnce({ stage: 'config', theme: 'dark' }).mockResolvedValueOnce({ stage: 'ready', theme: 'dark' })
    await import('../../../src/splash')
    await vi.advanceTimersByTimeAsync(0)
    expect(document.querySelector('progress')?.value).toBe(30)
    await vi.advanceTimersByTimeAsync(200)
    expect(document.querySelector('progress')?.value).toBe(30)
    await vi.advanceTimersByTimeAsync(200)
    expect(document.querySelector('progress')?.value).toBe(100)
    await vi.advanceTimersByTimeAsync(120_000)
    expect(mockInvoke).toHaveBeenCalledTimes(3)
    expect(document.body.hasAttribute('data-failed')).toBe(false)
  })

  it('shows a terminal failure without claiming completion', async () => {
    mockInvoke.mockResolvedValue({ stage: 'failed', theme: 'dark' })
    await import('../../../src/splash')
    await vi.advanceTimersByTimeAsync(0)
    expect(document.querySelector('#stage')?.textContent).toBe('启动未完成')
    expect(document.querySelector('progress')?.value).toBe(0)
    await vi.advanceTimersByTimeAsync(120_000)
    expect(mockInvoke).toHaveBeenCalledTimes(1)
  })

  it('failure message carries the real log dir from the snapshot', async () => {
    mockInvoke.mockResolvedValue({ stage: 'failed', theme: 'dark', logDir: 'C:\\Users\\a\\AppData\\Roaming\\com.fg.yeli\\logs' })
    await import('../../../src/splash')
    await vi.advanceTimersByTimeAsync(0)
    const text = document.querySelector('#detail')?.textContent ?? ''
    expect(text).toContain('com.fg.yeli\\logs')
    expect(text).not.toContain('应用日志中。')
  })

  it('bounds a hung IPC and ignores its late ready response', async () => {
    let complete!: (value: { stage: string; theme: string }) => void
    mockInvoke.mockReturnValue(new Promise(resolve => { complete = resolve }))
    await import('../../../src/splash')
    await vi.advanceTimersByTimeAsync(110_000)
    expect(document.body.hasAttribute('data-failed')).toBe(true)
    complete({ stage: 'ready', theme: 'light' })
    await vi.advanceTimersByTimeAsync(0)
    expect(document.querySelector('progress')?.value).toBe(0)
  })

  it('keeps real progress unchanged during a slow load', async () => {
    mockInvoke.mockResolvedValue({ stage: 'backend', theme: 'dark' })
    await import('../../../src/splash')
    await vi.advanceTimersByTimeAsync(30_000)
    expect(document.querySelector('progress')?.value).toBe(60)
    expect(document.body.hasAttribute('data-failed')).toBe(false)
    mockInvoke.mockResolvedValue({ stage: 'ready', theme: 'dark' })
    await vi.advanceTimersByTimeAsync(200)
    expect(document.querySelector('progress')?.value).toBe(100)
  })

  it('shows the bounded failure state on IPC rejection', async () => {
    const log = vi.spyOn(console, 'error').mockImplementation(() => {})
    mockInvoke.mockRejectedValue(new Error('unavailable'))
    await import('../../../src/splash')
    await vi.advanceTimersByTimeAsync(0)
    expect(document.body.hasAttribute('data-failed')).toBe(true)
    expect(document.querySelector('#detail')?.textContent).not.toContain('unavailable')
    log.mockRestore()
  })

  it('applies the safe light snapshot without a config RPC', async () => {
    mockInvoke.mockResolvedValue({ stage: 'config', theme: 'light' })
    await import('../../../src/splash')
    await vi.advanceTimersByTimeAsync(0)
    expect(document.documentElement.classList.contains('light-theme')).toBe(true)
    expect(mockInvoke).toHaveBeenCalledWith('get_startup_status')
    expect(mockInvoke).toHaveBeenCalledTimes(1)
  })

  it('closes through the native lifecycle even after startup failure', async () => {
    mockInvoke.mockResolvedValue({ stage: 'failed', theme: 'dark' })
    await import('../../../src/splash')
    await vi.advanceTimersByTimeAsync(0)
    const button = document.querySelector<HTMLButtonElement>('#close')!
    button.click()
    button.click()
    await vi.advanceTimersByTimeAsync(0)
    expect(close).toHaveBeenCalledTimes(1)
    expect(button.disabled).toBe(true)
    expect(startDragging).not.toHaveBeenCalled()
  })

  it('allows retry after a rejected native close request', async () => {
    const log = vi.spyOn(console, 'error').mockImplementation(() => {})
    mockInvoke.mockResolvedValue({ stage: 'backend', theme: 'dark' })
    close.mockRejectedValueOnce(new Error('denied'))
    await import('../../../src/splash')
    const button = document.querySelector<HTMLButtonElement>('#close')!
    button.click()
    await vi.advanceTimersByTimeAsync(0)
    expect(button.disabled).toBe(false)
    expect(document.querySelector('#detail')?.textContent).not.toContain('denied')
    button.click()
    await vi.advanceTimersByTimeAsync(0)
    expect(close).toHaveBeenCalledTimes(2)
    log.mockRestore()
  })

  it('drags only the titlebar with the primary button, excluding close', async () => {
    mockInvoke.mockResolvedValue({ stage: 'backend', theme: 'dark' })
    await import('../../../src/splash')
    document.querySelector('#titlebar span')!.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, button: 0 }))
    document.querySelector('#titlebar')!.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, button: 2 }))
    document.querySelector('#close')!.dispatchEvent(new MouseEvent('mousedown', { bubbles: true, button: 0 }))
    await vi.advanceTimersByTimeAsync(0)
    expect(startDragging).toHaveBeenCalledTimes(1)
    expect(close).not.toHaveBeenCalled()
  })

  it('cleans up pending polling when the window unloads', async () => {
    mockInvoke.mockResolvedValue({ stage: 'backend', theme: 'dark' })
    await import('../../../src/splash')
    await vi.advanceTimersByTimeAsync(0)
    window.dispatchEvent(new Event('pagehide'))
    await vi.advanceTimersByTimeAsync(120_000)
    expect(mockInvoke).toHaveBeenCalledTimes(1)
    expect(document.body.hasAttribute('data-failed')).toBe(false)
  })
})
