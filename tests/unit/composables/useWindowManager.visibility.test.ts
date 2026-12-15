// useWindowManager 真实可见状态：随目标窗口 focus / blur / resize / close-requested / destroyed 事件重读
// isVisible + isMinimized；隐藏 / 最小化 / 销毁一律归 false；主窗重新聚焦时统一重读。不轮询。
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

const native = vi.hoisted(() => ({
  getByLabel: vi.fn(),
  restore: vi.fn(() => Promise.resolve()),
  wins: [] as Array<{
    label: string
    visible: boolean
    minimized: boolean
    emit: (name: string) => void
    listenCount: () => number
  }>,
}))
vi.mock('@tauri-apps/api/webviewWindow', () => ({
  WebviewWindow: class {
    static getByLabel = native.getByLabel
    label: string
    visible = false
    minimized = false
    onceHandlers = new Map<string, () => void>()
    listeners = new Map<string, Array<() => void>>()
    constructor(label: string) {
      this.label = label
      native.wins.push(this as never)
      queueMicrotask(() => this.onceHandlers.get('tauri://created')?.())
    }
    once(name: string, cb: () => void) { this.onceHandlers.set(name, cb); return Promise.resolve(() => this.onceHandlers.delete(name)) }
    listen(name: string, cb: () => void) {
      const arr = this.listeners.get(name) ?? []
      arr.push(cb)
      this.listeners.set(name, arr)
      return Promise.resolve(() => { this.listeners.set(name, (this.listeners.get(name) ?? []).filter(f => f !== cb)) })
    }
    emit(name: string) { for (const cb of this.listeners.get(name) ?? []) cb() }
    listenCount() { return [...this.listeners.values()].reduce((n, a) => n + a.length, 0) }
    isVisible() { return Promise.resolve(this.visible) }
    isMinimized() { return Promise.resolve(this.minimized) }
    unminimize() { this.minimized = false; return Promise.resolve() }
    show() { this.visible = true; return Promise.resolve() }
    setFocus() { return Promise.resolve() }
  },
}))
vi.mock('@/api/window', () => ({ restoreWindowPosition: native.restore }))

import {
  createWebviewWindow, prewarmWindow, useWindowManager, windowVisible, refreshWindowVisibility, _resetWindowCacheForTests,
} from '../../../src/composables/useWindowManager'

const opts = { windowOptions: { visible: false } }
async function settle(ms = 80) { await vi.advanceTimersByTimeAsync(ms) }

describe('useWindowManager · 真实可见状态', () => {
  beforeEach(() => {
    vi.useFakeTimers()
    native.wins.length = 0
    native.getByLabel.mockReset().mockResolvedValue(null)
    native.restore.mockReset().mockImplementation(() => Promise.resolve())
    _resetWindowCacheForTests()
  })
  afterEach(() => { vi.useRealTimers() })

  it('未创建 / 预热后隐藏都是 false；open() 激活后为 true', async () => {
    expect(windowVisible('chat-room').value).toBe(false)
    await prewarmWindow('chat-room', '/', opts)
    await settle()
    const m = useWindowManager('chat-room', '/', opts)
    expect(m.visible.value, '预热的隐藏窗不算开着').toBe(false)
    await m.open()
    expect(m.visible.value).toBe(true)
  })

  it('隐藏（blur 后重读）与最小化（resize 后重读）都归 false，还原后回到 true', async () => {
    await prewarmWindow('agent-space', '/', opts)
    const m = useWindowManager('agent-space', '/', opts)
    await m.open()
    const win = native.wins[0]

    win.minimized = true
    win.emit('tauri://resize')
    await settle()
    expect(m.visible.value, '最小化了还亮着').toBe(false)

    win.minimized = false
    win.emit('tauri://resize')
    await settle()
    expect(m.visible.value).toBe(true)

    win.visible = false
    win.emit('tauri://blur')
    await settle()
    expect(m.visible.value, '隐藏了还亮着').toBe(false)
  })

  it('close-requested 立刻熄灭；稍后重读以原生状态为准（防「关闭请求先于 hide 到达」的时序误判）', async () => {
    await prewarmWindow('settings', '/', opts)
    const m = useWindowManager('settings', '/', opts)
    await m.open()
    const win = native.wins[0]
    win.emit('tauri://close-requested')
    expect(m.visible.value).toBe(false)
    win.visible = false // 随后的 hide
    await settle()
    expect(m.visible.value).toBe(false)
  })

  it('destroyed ⇒ false 并注销全部监听', async () => {
    await prewarmWindow('settings', '/', opts)
    const m = useWindowManager('settings', '/', opts)
    await m.open()
    const win = native.wins[0]
    expect(win.listenCount()).toBeGreaterThan(0)
    win.emit('tauri://destroyed')
    expect(m.visible.value).toBe(false)
    expect(win.listenCount(), '销毁后监听没释放').toBe(0)
  })

  it('主窗重新聚焦时统一重读：失焦期间被外部隐藏的窗口按钮会熄灭', async () => {
    await prewarmWindow('chat-room', '/', opts)
    const m = useWindowManager('chat-room', '/', opts)
    await m.open()
    native.wins[0].visible = false // 没有任何事件
    refreshWindowVisibility()
    await settle()
    expect(m.visible.value).toBe(false)
  })

  it('createWebviewWindow 等 restoreWindowPosition 完成后才 resolve（首次建窗定位不被旧存档覆盖）', async () => {
    let release!: () => void
    const restoreDone = new Promise<void>((r) => { release = r })
    native.restore.mockImplementationOnce(() => restoreDone)
    let resolved = false
    const pending = createWebviewWindow('console-room', opts.windowOptions).then((w) => {
      resolved = true
      return w
    })
    await vi.advanceTimersByTimeAsync(0)
    expect(native.restore).toHaveBeenCalledTimes(1)
    expect(native.restore).toHaveBeenCalledWith('console-room')
    expect(resolved, '存档回位尚未完成就 resolve ⇒ applyPosition 会被覆盖').toBe(false)
    release()
    const win = await pending
    expect(win.label).toBe('console-room')
    expect(resolved).toBe(true)
  })

  it('同 label 的多个管理器共享同一份状态（只读）', async () => {
    const a = useWindowManager('settings', '/', opts)
    const b = useWindowManager('settings', '/', opts)
    await a.open()
    await settle()
    native.wins[0].emit('tauri://created')
    await settle()
    native.wins[0].visible = true
    native.wins[0].emit('tauri://focus')
    await settle()
    expect(a.visible.value).toBe(true)
    expect(b.visible.value).toBe(true)
  })
})
