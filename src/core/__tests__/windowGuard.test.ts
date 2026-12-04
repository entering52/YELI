import { describe, it, expect, vi, afterEach } from 'vitest'
import { activateWindowSafely, closeWindowQuietly, isWindowGone, waitForCreated } from '../windowGuard'
import type { WebviewWindow } from '@tauri-apps/api/webviewWindow'

/** 最小窗口假体：只实现守卫函数用到的成员。 */
function fakeWin(overrides: Partial<Record<'unminimize' | 'show' | 'setFocus' | 'close', () => Promise<void>>> = {}) {
  const listeners = new Map<string, Array<(e: { payload?: unknown }) => void>>()
  return {
    label: 'test-win',
    once: (event: string, cb: (e: { payload?: unknown }) => void) => {
      const list = listeners.get(event) ?? []
      list.push(cb)
      listeners.set(event, list)
      return Promise.resolve(() => {})
    },
    fire: (event: string, payload?: unknown) => {
      for (const cb of listeners.get(event) ?? []) cb({ payload })
    },
    unminimize: overrides.unminimize ?? (async () => {}),
    show: overrides.show ?? (async () => {}),
    setFocus: overrides.setFocus ?? (async () => {}),
    close: overrides.close ?? (async () => {}),
  } as unknown as WebviewWindow & { fire: (event: string, payload?: unknown) => void }
}

describe('isWindowGone', () => {
  it('识别 tauri WindowNotFound 的三种到达形状', () => {
    expect(isWindowGone('window not found')).toBe(true)
    expect(isWindowGone(new Error('window not found'))).toBe(true)
    expect(isWindowGone('配置读取失败')).toBe(false)
    expect(isWindowGone(null)).toBe(false)
  })
})

describe('waitForCreated（创建中被取用的前置）', () => {
  it('tauri://created 到达后 resolve', async () => {
    const win = fakeWin()
    const p = waitForCreated(win, 1000, 'x')
    win.fire('tauri://created')
    await expect(p).resolves.toBeUndefined()
  })

  it('tauri://error 到达后 reject（创建失败不静默）', async () => {
    const win = fakeWin()
    const p = waitForCreated(win, 1000, 'x')
    win.fire('tauri://error', 'boom')
    await expect(p).rejects.toThrow('boom')
  })

  it('超时 reject：窗口始终未注册时调用方拿到明确失败', async () => {
    vi.useFakeTimers()
    try {
      const win = fakeWin()
      const p = waitForCreated(win, 10_000, '桌宠')
      const assertion = expect(p).rejects.toThrow('桌宠 窗口创建超时')
      vi.advanceTimersByTime(10_001)
      await assertion
    } finally {
      vi.useRealTimers()
    }
  })
})

describe('activateWindowSafely（销毁后被取用）', () => {
  it('正常链路完成并返回 ok', async () => {
    const win = fakeWin()
    await expect(activateWindowSafely(win)).resolves.toBe('ok')
  })

  it('show 落在已销毁窗口上（window not found）→ 返回 gone 而不是抛错', async () => {
    const win = fakeWin({ show: async () => { throw 'window not found' } })
    await expect(activateWindowSafely(win)).resolves.toBe('gone')
  })

  it('非 window-not-found 的真故障照常抛出（不许吞）', async () => {
    const win = fakeWin({ show: async () => { throw new Error('ACL denied') } })
    await expect(activateWindowSafely(win)).rejects.toThrow('ACL denied')
  })

  it('unminimize 失败（缺 capability）不阻断恢复链', async () => {
    const win = fakeWin({ unminimize: async () => { throw new Error('not allowed') } })
    await expect(activateWindowSafely(win)).resolves.toBe('ok')
  })
})

describe('closeWindowQuietly（销毁后被取用）', () => {
  it('正常关闭 → closed', async () => {
    const win = fakeWin({ close: async () => {} })
    await expect(closeWindowQuietly(win)).resolves.toBe('closed')
  })

  it('窗口已不存在 → already-gone，不抛错（2026-10-31 13:00:37 形状）', async () => {
    const win = fakeWin({ close: async () => { throw 'window not found' } })
    await expect(closeWindowQuietly(win)).resolves.toBe('already-gone')
  })

  it('其它关闭失败 → error（留给调用方决定日志）', async () => {
    const win = fakeWin({ close: async () => { throw new Error('denied') } })
    await expect(closeWindowQuietly(win)).resolves.toBe('error')
  })
})

afterEach(() => {
  vi.restoreAllMocks()
})
