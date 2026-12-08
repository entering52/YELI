// L5: mock only the native window boundary, exercise the real manager.
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

const native = vi.hoisted(() => ({
  getByLabel: vi.fn(),
  spawned: [] as Array<{ label: string; options: Record<string, unknown> }>,
  created: [] as Array<{
    fire: (name: string, payload?: unknown) => void
    unminimize?: () => Promise<void>
    show?: () => Promise<void>
    setFocus?: () => Promise<void>
  }>,
}))
vi.mock('@tauri-apps/api/webviewWindow', () => ({
  WebviewWindow: class {
    static getByLabel = native.getByLabel
    handlers = new Map<string, (event: { payload: unknown }) => void>()
    constructor(label: string, options: Record<string, unknown>) {
      native.spawned.push({ label, options })
      native.created.push(this)
    }
    fire(name: string, payload?: unknown) { this.handlers.get(name)?.({ payload }) }
    once(name: string, callback: (event: { payload: unknown }) => void) {
      this.handlers.set(name, callback)
      return Promise.resolve(() => { this.handlers.delete(name) })
    }
  },
}))
import { useWindowManager, prewarmWindow, _resetWindowCacheForTests } from '../../../src/composables/useWindowManager'

async function microtasks() { for (let i = 0; i < 10; i++) await Promise.resolve() }

describe('window manager', () => {
  beforeEach(() => {
    vi.useFakeTimers()
    native.created.length = 0
    native.spawned.length = 0
    native.getByLabel.mockReset().mockResolvedValue(null)
    _resetWindowCacheForTests()
    vi.spyOn(console, 'warn').mockImplementation(() => {})
  })
  afterEach(() => { vi.useRealTimers(); vi.restoreAllMocks() })

  it('does not create on setup, waits for created and suppresses duplicate opens', async () => {
    const onCreated = vi.fn()
    const manager = useWindowManager('settings', '/', { windowOptions: { visible: false }, onCreated })
    expect(native.created).toHaveLength(0)
    const opened = manager.open()
    await microtasks()
    await manager.open()
    expect(native.created).toHaveLength(1)
    expect(onCreated).not.toHaveBeenCalled()
    native.created[0].fire('tauri://created')
    await opened
    expect(onCreated).toHaveBeenCalledTimes(1)
    expect(manager.isOpening.value).toBe(false)
  })

  it('reports native rejection and allows another attempt', async () => {
    const manager = useWindowManager('settings', '/', { windowOptions: {} })
    const opened = manager.open()
    await microtasks()
    native.created[0].fire('tauri://error', 'native failure')
    await opened
    expect(manager.error.value).toBe('native failure')
    const retry = manager.open()
    await microtasks()
    native.created[1].fire('tauri://created')
    await retry
    expect(manager.error.value).toBeNull()
  })

  it('unlocks after missing creation notification and ignores late success', async () => {
    const onCreated = vi.fn()
    const manager = useWindowManager('settings', '/', { windowOptions: {}, onCreated })
    const opened = manager.open()
    await microtasks()
    await vi.advanceTimersByTimeAsync(10_000)
    await opened
    expect(manager.error.value).toContain('timed out')
    expect(manager.isOpening.value).toBe(false)
    native.created[0].fire('tauri://created')
    expect(onCreated).not.toHaveBeenCalled()
  })

  it('bounds a hanging onCreated callback', async () => {
    const manager = useWindowManager('settings', '/', {
      windowOptions: {}, onCreated: () => new Promise<void>(() => {}),
    })
    const opened = manager.open()
    await microtasks()
    native.created[0].fire('tauri://created')
    await vi.advanceTimersByTimeAsync(5000)
    await opened
    expect(manager.isOpening.value).toBe(false)
    expect(manager.error.value).toContain('initialization timed out')
  })

  it('reuses in unminimize/show/focus order without creating a new window', async () => {
    const calls: string[] = []
    native.getByLabel.mockResolvedValue({
      unminimize: async () => { calls.push('unminimize') },
      show: async () => { calls.push('show') },
      setFocus: async () => { calls.push('focus') },
    })
    const manager = useWindowManager('settings', '/', { windowOptions: {} })
    await manager.open()
    expect(calls).toEqual(['unminimize', 'show', 'focus'])
    expect(native.created).toHaveLength(0)
  })

  it('still activates when the unminimize invoke is denied', async () => {
    // unminimize 需要单独 capability 授权；被拒时不得吃掉整条激活链（否则 hide 语义
    // 的窗口关闭一次后再也显示不出来）。
    const calls: string[] = []
    native.getByLabel.mockResolvedValue({
      unminimize: async () => { calls.push('unminimize'); throw new Error('window.unminimize not allowed') },
      show: async () => { calls.push('show') },
      setFocus: async () => { calls.push('focus') },
    })
    const manager = useWindowManager('settings', '/', { windowOptions: {} })
    await manager.open()
    expect(calls).toEqual(['unminimize', 'show', 'focus'])
    expect(manager.error.value).toBeNull()
  })

  it('reuses cached instance even when native lookup fails', async () => {
    const calls: string[] = []
    native.getByLabel.mockResolvedValue(null)
    const manager = useWindowManager('cached', '/', { windowOptions: {} })
    const first = manager.open()
    await microtasks()
    const inst = native.created[0]
    inst.unminimize = async () => { calls.push('unminimize') }
    inst.show = async () => { calls.push('show') }
    inst.setFocus = async () => { calls.push('focus') }
    native.created[0].fire('tauri://created')
    await first
    // 第二次打开：即便 getByLabel 失败也走缓存激活，不再创建同名窗口
    native.getByLabel.mockRejectedValue(new Error('lookup unavailable'))
    await manager.open()
    expect(calls).toEqual(['unminimize', 'show', 'focus'])
    expect(native.created).toHaveLength(1)
  })

  it('drops cache on tauri://destroyed and recreates the window', async () => {
    native.getByLabel.mockResolvedValue(null)
    const manager = useWindowManager('destroyed', '/', { windowOptions: {} })
    const first = manager.open()
    await microtasks()
    native.created[0].fire('tauri://created')
    await first
    native.created[0].fire('tauri://destroyed')
    const second = manager.open()
    await microtasks()
    native.created[1].fire('tauri://created')
    await second
    expect(native.created).toHaveLength(2)
  })

  it('prewarms hidden with the marker and makes the first open a cache activation', async () => {
    native.getByLabel.mockResolvedValue(null)
    const onCreated = vi.fn()
    const prewarm = prewarmWindow('settings', '/', { windowOptions: { visible: false }, onCreated })
    await microtasks()
    expect(native.spawned).toEqual([
      { label: 'settings', options: { visible: false, url: '/?yeli-prewarm=1' } },
    ])
    native.created[0].fire('tauri://created')
    await prewarm
    expect(onCreated).toHaveBeenCalledTimes(1)

    // 首次点击：已预创建 → 走缓存激活，不再建第二个同名窗口
    const calls: string[] = []
    native.getByLabel.mockRejectedValue(new Error('lookup unavailable'))
    native.created[0].unminimize = async () => { calls.push('unminimize') }
    native.created[0].show = async () => { calls.push('show') }
    native.created[0].setFocus = async () => { calls.push('focus') }
    const manager = useWindowManager('settings', '/', { windowOptions: {} })
    await manager.open()
    expect(calls).toEqual(['unminimize', 'show', 'focus'])
    expect(native.spawned).toHaveLength(1)
  })

  it('prewarm adopts an existing window instead of creating a duplicate', async () => {
    const existing = { unminimize: async () => {}, show: async () => {}, setFocus: async () => {} }
    native.getByLabel.mockResolvedValue(existing)
    await prewarmWindow('chat-room', '/', { windowOptions: {} })
    expect(native.spawned).toHaveLength(0)
    // 已被认领进缓存：后续 open 直接激活，不再查询原生
    native.getByLabel.mockReset().mockRejectedValue(new Error('lookup unavailable'))
    await useWindowManager('chat-room', '/', { windowOptions: {} }).open()
    expect(native.spawned).toHaveLength(0)
  })

  describe('预热 in-flight 去重与 open() 竞态', () => {
    function stubActivation(inst: (typeof native.created)[number], calls: string[]) {
      inst.unminimize = async () => { calls.push('unminimize') }
      inst.show = async () => { calls.push('show') }
      inst.setFocus = async () => { calls.push('focus') }
    }

    it('open() during an in-flight prewarm waits for it instead of creating a duplicate window', async () => {
      const prewarm = prewarmWindow('settings', '/', { windowOptions: { visible: false } })
      await microtasks()
      expect(native.spawned).toHaveLength(1) // 预热已发起建窗，尚未收到 tauri://created

      const calls: string[] = []
      stubActivation(native.created[0], calls)
      const manager = useWindowManager('settings', '/', { windowOptions: {} })
      const opened = manager.open()
      await microtasks()
      expect(native.spawned).toHaveLength(1) // 没有第二次 new WebviewWindow
      expect(calls).toEqual([]) // 还在等预热，未激活
      expect(native.getByLabel).toHaveBeenCalledTimes(1) // 只有预热自己的那次查找

      native.created[0].fire('tauri://created')
      await prewarm
      await opened
      expect(native.spawned).toHaveLength(1)
      expect(calls).toEqual(['unminimize', 'show', 'focus']) // 预热落地后直接激活缓存窗口
      expect(manager.error.value).toBeNull()
      expect(manager.isOpening.value).toBe(false)
    })

    it('dedupes concurrent prewarms of the same label into one native creation', async () => {
      const first = prewarmWindow('settings', '/', { windowOptions: {} })
      const second = prewarmWindow('settings', '/', { windowOptions: {} })
      await microtasks()
      expect(native.spawned).toHaveLength(1)
      native.created[0].fire('tauri://created')
      await Promise.all([first, second])
      expect(native.spawned).toHaveLength(1)
    })

    it('does not block different labels on each other', async () => {
      const a = prewarmWindow('settings', '/', { windowOptions: {} })
      const b = prewarmWindow('chat-room', '/', { windowOptions: {} })
      await microtasks()
      expect(native.spawned.map(s => s.label)).toEqual(['settings', 'chat-room'])
      native.created.forEach(w => w.fire('tauri://created'))
      await Promise.all([a, b])
    })

    it('falls back to the normal open path when the awaited prewarm fails', async () => {
      const prewarm = prewarmWindow('settings', '/', { windowOptions: { visible: false } })
      const prewarmSettled = prewarm.then(() => 'ok', () => 'failed')
      await microtasks()
      const manager = useWindowManager('settings', '/', { windowOptions: {} })
      const opened = manager.open()
      await microtasks()
      expect(native.spawned).toHaveLength(1)

      native.created[0].fire('tauri://error', 'prewarm native failure')
      expect(await prewarmSettled).toBe('failed')
      await vi.advanceTimersByTimeAsync(0) // 冲刷 open() 从等待到建窗的整条微任务链
      // 预热失败不卡死 open()：退回查找 → 建窗（这次不带预热标记）
      expect(native.spawned).toHaveLength(2)
      expect(native.spawned[1].options.url).toBe('/')
      native.created[1].fire('tauri://created')
      await opened
      expect(manager.error.value).toBeNull()
    })

    it('clears the in-flight entry once settled, so a later prewarm can run again', async () => {
      const failed = prewarmWindow('settings', '/', { windowOptions: {} }).catch(() => 'failed')
      await microtasks()
      native.created[0].fire('tauri://error', 'boom')
      expect(await failed).toBe('failed')

      const again = prewarmWindow('settings', '/', { windowOptions: {} })
      await microtasks()
      expect(native.spawned).toHaveLength(2)
      native.created[1].fire('tauri://created')
      await again
    })
  })
})
