// L5: 启动期预创建三个常规窗口——只 mock 原生窗口边界，跑真实 composable。
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

const floatApi = vi.hoisted(() => ({ prewarmFloatOverlay: vi.fn() }))
vi.mock('@/api/window', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/api/window')>()),
  prewarmFloatOverlay: floatApi.prewarmFloatOverlay,
}))

const native = vi.hoisted(() => ({
  getByLabel: vi.fn(),
  spawned: [] as Array<{ label: string; options: Record<string, unknown> }>,
  failLabels: new Set<string>(),
}))
vi.mock('@tauri-apps/api/webviewWindow', () => ({
  WebviewWindow: class {
    static getByLabel = native.getByLabel
    handlers = new Map<string, (event: { payload: unknown }) => void>()
    label: string
    constructor(label: string, options: Record<string, unknown>) {
      this.label = label
      native.spawned.push({ label, options })
      // 建窗通知是实例级构造回调：微任务里补发，等价于真实的 tauri://created
      queueMicrotask(() => {
        const name = native.failLabels.has(label) ? 'tauri://error' : 'tauri://created'
        this.handlers.get(name)?.({ payload: native.failLabels.has(label) ? 'native failure' : undefined })
      })
    }
    setShadow() { return Promise.resolve() }
    once(name: string, callback: (event: { payload: unknown }) => void) {
      this.handlers.set(name, callback)
      return Promise.resolve(() => { this.handlers.delete(name) })
    }
  },
}))

import { prewarmAuxWindows } from '../../../src/composables/useAuxWindows'
import { _resetWindowCacheForTests } from '../../../src/composables/useWindowManager'
import { WINDOW_LABELS } from '../../../src/core/windowLabels'
import { WINDOW_SIZES } from '../../../src/core/windowSizes'

describe('auxiliary window prewarm', () => {
  beforeEach(() => {
    native.spawned.length = 0
    native.failLabels.clear()
    native.getByLabel.mockReset().mockResolvedValue(null)
    floatApi.prewarmFloatOverlay.mockReset().mockResolvedValue(true)
    _resetWindowCacheForTests()
    vi.spyOn(console, 'info').mockImplementation(() => {})
    vi.spyOn(console, 'warn').mockImplementation(() => {})
  })
  afterEach(() => { vi.restoreAllMocks() })

  it('precreates settings, chat-room and agent-space hidden, with the prewarm marker', async () => {
    await prewarmAuxWindows()
    expect(native.spawned.map(s => s.label)).toEqual([
      WINDOW_LABELS.settings, WINDOW_LABELS.chatRoom, WINDOW_LABELS.agentSpace,
    ])
    for (const { options } of native.spawned) {
      expect(options.visible).toBe(false)
      expect(options.url).toBe('/?yeli-prewarm=1')
    }
    const [settings, chatRoom, agent] = native.spawned.map(s => s.options)
    expect(settings).toMatchObject({ title: '夜璃 设置中心', ...WINDOW_SIZES.settings })
    expect(chatRoom).toMatchObject({ title: '夜璃 聊天室', ...WINDOW_SIZES.chatRoom })
    expect(agent).toMatchObject({ title: '夜璃 Agent Space', ...WINDOW_SIZES.agentSpace })
  })

  it('is idempotent — a second pass creates nothing', async () => {
    await prewarmAuxWindows()
    await prewarmAuxWindows()
    expect(native.spawned).toHaveLength(3)
  })

  it('keeps prewarming the rest when one window fails', async () => {
    native.failLabels.add(WINDOW_LABELS.chatRoom)
    await prewarmAuxWindows()
    expect(native.spawned.map(s => s.label)).toEqual([
      WINDOW_LABELS.settings, WINDOW_LABELS.chatRoom, WINDOW_LABELS.agentSpace,
    ])
  })

  it('adopts an already-open window instead of duplicating it', async () => {
    native.getByLabel.mockResolvedValue({})
    await prewarmAuxWindows()
    expect(native.spawned).toHaveLength(0)
  })

  it('prewarms the float overlay last, after all three regular windows are done', async () => {
    const order: string[] = []
    floatApi.prewarmFloatOverlay.mockImplementation(async () => { order.push('float'); return true })
    native.getByLabel.mockImplementation(async (label: string) => { order.push(`probe:${label}`); return null })
    await prewarmAuxWindows()
    expect(floatApi.prewarmFloatOverlay).toHaveBeenCalledTimes(1)
    expect(native.spawned).toHaveLength(3)
    expect(order.at(-1)).toBe('float')
  })

  it('a float overlay prewarm failure only warns and never throws', async () => {
    floatApi.prewarmFloatOverlay.mockRejectedValue(new Error('acl denied'))
    await expect(prewarmAuxWindows()).resolves.toBeUndefined()
    expect(console.warn).toHaveBeenCalledWith(`[window:${WINDOW_LABELS.floatOverlay}] prewarm failed:`, expect.any(Error))
    expect(native.spawned).toHaveLength(3)
  })

  it('still prewarms the float overlay when a regular window failed', async () => {
    native.failLabels.add(WINDOW_LABELS.settings)
    await prewarmAuxWindows()
    expect(floatApi.prewarmFloatOverlay).toHaveBeenCalledTimes(1)
  })
})
