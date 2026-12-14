import { describe, it, expect, beforeEach, vi } from 'vitest'
import { mockEmit, mockListen } from '../../mocks/tauri-event'
import { mockWriteTextFile, mockMkdir, mockExists } from '../../mocks/tauri-fs'
import { mockWebviewWindow } from '../../mocks/tauri-webview'
import { mockGetCurrentWindow } from '../../mocks/tauri-window'
import { mockInvoke } from '../../mocks/tauri-core'
import { useConsole } from '@/composables/useConsole'

/** 冲掉落盘链路里的异步（mkdir → writeTextFile 两跳 + 定时器宏任务） */
const drain = async () => {
  await new Promise((r) => setTimeout(r, 0))
  await new Promise((r) => setTimeout(r, 0))
}

describe('useConsole', () => {
  let c: ReturnType<typeof useConsole>

  beforeEach(async () => {
    localStorage.clear()
    mockEmit.mockReset()
    mockWriteTextFile.mockReset()
    mockMkdir.mockReset()
    mockExists.mockReset()
    mockWebviewWindow.mockReset()
    mockExists.mockResolvedValue(true)
    mockWriteTextFile.mockResolvedValue(undefined)
    mockMkdir.mockResolvedValue(undefined)
    mockEmit.mockResolvedValue(undefined)
    c = useConsole()
    await c.clearLogs()
  })

  it('initial logs are empty', () => {
    expect(c.logs.value).toEqual([])
  })

  it('addLog appends to logs array', async () => {
    mockEmit.mockResolvedValue(undefined)
    await c.addLog('info', 'Test', 'hello')
    expect(c.logs.value.length).toBe(1)
    expect(c.logs.value[0].level).toBe('info')
    expect(c.logs.value[0].message).toBe('hello')
  })

  it('addLog calls emit with log entry', async () => {
    vi.useFakeTimers()
    mockEmit.mockReset()
    mockEmit.mockResolvedValue(undefined)
    await c.addLog('success', 'Test', 'world')
    vi.advanceTimersByTime(100)
    await Promise.resolve()
    expect(mockEmit).toHaveBeenCalledWith('system://log', expect.objectContaining({
      level: 'success',
      source: 'Test',
      message: 'world',
    }))
    vi.useRealTimers()
  })

  it('本地 error/warning 上报 Rust 环形缓冲，info 不上报', async () => {
    mockInvoke.mockResolvedValue(undefined)
    await c.addLog('info', 'Test', 'info-line')
    await c.addLog('warning', 'Test', 'warn-line')
    await c.addLog('error', 'Test', 'err-line')
    expect(mockInvoke.mock.calls.filter(([cmd]) => cmd === 'rpc_handler').length).toBe(2)
    expect(mockInvoke).toHaveBeenCalledWith('rpc_handler', {
      cmd: { type: 'pushConsoleLog', level: 'warning', source: 'Test', message: 'warn-line' },
    })
    expect(mockInvoke).toHaveBeenCalledWith('rpc_handler', {
      cmd: { type: 'pushConsoleLog', level: 'error', source: 'Test', message: 'err-line' },
    })
  })

  it('clearLogs empties logs and calls emit', async () => {
    await c.addLog('info', 'Test', 'a')
    expect(c.logs.value.length).toBe(1)
    await c.clearLogs()
    expect(c.logs.value.length).toBe(0)
    expect(mockEmit).toHaveBeenCalledWith('console://clear-logs')
  })

  it('hijackNativeConsole replaces console methods', () => {
    const origLog = console.log
    const origWarn = console.warn
    const origError = console.error
    mockEmit.mockResolvedValue(undefined)
    c.hijackNativeConsole()
    expect(console.log).not.toBe(origLog)
    expect(console.warn).not.toBe(origWarn)
    expect(console.error).not.toBe(origError)
    console.log = origLog
    console.warn = origWarn
    console.error = origError
  })

  // ── 单写者不变式（2026-09-22 修复「AppLog 每条日志落盘两遍」）──
  // 修复前：非 hub 窗口 addLog 无条件落盘 + hub 的广播监听又落一遍 → 同一条写两次
  //（实测当日 270 条带时间戳行里 91 条字节级重复，含毫秒）。

  it('非 hub 窗口的 addLog 不落盘——避免与 hub 收下的同一条广播写两遍', async () => {
    mockGetCurrentWindow.mockReturnValue({ label: 'chat-room' } as never)
    await drain()
    mockWriteTextFile.mockClear()

    // 必须凑满 20 条触发**立即**刷盘：只写 1~2 条的话落盘挂在 3s 定时器上，
    // 修复前的旧实现也能"通过"——那样这条测试就没有判别力了
    for (let i = 0; i < 20; i++) await c.addLog('info', 'Test', `from-non-hub-${i}`)
    await drain()

    expect(mockWriteTextFile).not.toHaveBeenCalled()
    // 内存态不受影响（hub 仍会从广播里收下它再落盘）
    expect(c.logs.value.some((l) => l.message === 'from-non-hub-0')).toBe(true)
  })

  it('hub 窗口 addLog 满 20 条立即刷盘，且每条只出现一次', async () => {
    mockGetCurrentWindow.mockReturnValue({ label: 'hub' } as never)
    await drain()
    mockWriteTextFile.mockClear()

    for (let i = 0; i < 19; i++) await c.addLog('info', 'Test', `filler-${i}`)
    await c.addLog('info', 'Test', 'dup-check')
    await drain()

    const writes = mockWriteTextFile.mock.calls.filter(([name]) => String(name).startsWith('yeli-'))
    expect(writes.length).toBe(1)
    const text = String(writes[0][1])
    expect(text.match(/dup-check/g)?.length).toBe(1)
    expect(text.match(/filler-0\b/g)?.length).toBe(1)
  })

  it('hub 仍落盘「只经广播到达」的日志（Rust emit_log）——远端入口不得被掐断', async () => {
    mockGetCurrentWindow.mockReturnValue({ label: 'hub' } as never)
    const handlers: Record<string, (e: { payload: unknown }) => void> = {}
    mockListen.mockImplementation((evt: string, cb: (e: { payload: unknown }) => void) => {
      handlers[evt] = cb
      return vi.fn()
    })
    try {
      c.destroyConsoleListener()
      await c.initConsoleListener()
      await drain()
      mockWriteTextFile.mockClear()

      for (let i = 0; i < 20; i++) {
        handlers['system://log']({
          payload: {
            id: `log_rust_${i}`,
            time: '15:00:00.000',
            level: 'info',
            source: 'Runtime',
            message: i === 0 ? 'rust-side-line' : `rust-filler-${i}`,
          },
        })
      }
      await drain()

      const writes = mockWriteTextFile.mock.calls.filter(([name]) => String(name).startsWith('yeli-'))
      expect(writes.length).toBe(1)
      const text = String(writes[0][1])
      expect(text).toContain('rust-side-line')
      // 广播入口同样只写一次
      expect(text.match(/rust-filler-1\b/g)?.length).toBe(1)
    } finally {
      mockListen.mockReset()
      mockListen.mockImplementation(() => vi.fn())
      c.destroyConsoleListener()
    }
  })
})
