import { describe, it, expect, beforeEach, vi } from 'vitest'
import { mockInvoke } from '../../mocks/tauri-core'
import { mockStore, mockLoad } from '../../mocks/tauri-store'
import { mockListen } from '../../mocks/tauri-event'

// Mock pixi-live2d-display before the import chain triggers Cubism runtime error
vi.mock('pixi-live2d-display/cubism4', () => ({
  Live2DModel: { from: vi.fn() },
}))
vi.mock('pixi.js', () => {
  const actual = { utils: { TextureCache: {}, BaseTextureCache: {}, clearTextureCache: vi.fn() } }
  return { ...actual, Application: vi.fn(() => ({
    view: {} as HTMLCanvasElement,
    stage: { addChild: vi.fn(), removeChild: vi.fn(), children: [] },
    renderer: { render: vi.fn(), resize: vi.fn(), resolution: 1 },
    ticker: { maxFPS: 30, start: vi.fn(), stop: vi.fn() },
  })) }
})

vi.mock('@/core/Live2DManager', () => ({
  Live2DManager: vi.fn(function () {
    return {
      loadModel: vi.fn(async () => {}),
      clearModel: vi.fn(),
      destroyApp: vi.fn(),
      setScale: vi.fn(),
      setPosition: vi.fn(),
      getMotionList: vi.fn(() => ({})),
      playSpecificMotion: vi.fn(),
      getModel: vi.fn(() => null),
    }
  }),
}))

import { useLive2D } from '@/composables/useLive2D'
import { createUnlistenRegistry } from '@/composables/useTauriEvents'

describe('useLive2D', () => {
  beforeEach(() => {
    mockInvoke.mockReset()
    mockStore.get.mockReset()
    mockStore.set.mockReset()
    mockStore.save.mockReset()
    mockLoad.mockReset()
    mockLoad.mockResolvedValue(mockStore)
    mockListen.mockReset()
  })

  it('initial state defaults', () => {
    const l2d = useLive2D()
    expect(l2d.live2dCanvas.value).toBeNull()
    // L3-3: 默认注册表不再硬编码幻影 default_1 —— 空库时 activeModel 为空，
    // 由 ensureBuiltinModel / 空态引导接管。用 null 而非 undefined：StatusPanel 的
    // model prop 声明为 Object | Null，传 undefined 每次启动刷 Vue 警告（2026-10-22）。
    expect(l2d.activeModel.value).toBeNull()
    expect(l2d.getManager()).toBeNull()
  })

  it('loadRegistry reads from ConfigStore', async () => {
    mockInvoke.mockResolvedValue(null)
    const l2d = useLive2D()
    await l2d.loadRegistry()
    // loadRegistry calls useRustConfig().get() which calls configGet → invoke
    expect(mockInvoke).toHaveBeenCalled()
  })

  it('loadRegistry uses saved values when available', async () => {
    const customModel = { id: 'custom', name: 'Custom', path: 'custom/model.model3.json', defScale: 0.2, defX: 10, defY: 20 }
    mockInvoke
      .mockResolvedValueOnce([customModel])   // ensureBuiltinModel: yeli_models 非空 → 跳过 seed
      .mockResolvedValueOnce([customModel])   // loadRegistry: yeli_models
      .mockResolvedValueOnce('custom')          // loadRegistry: yeli_active_id
    const l2d = useLive2D()
    await l2d.loadRegistry()
    expect(l2d.activeModel.value.id).toBe('custom')
  })

  it('onScaleChange calls setScale and saves', async () => {
    const customModel = { id: 'custom', name: 'Custom', path: 'custom/model.model3.json', defScale: 0.2, defX: 10, defY: 20 }
    mockInvoke
      .mockResolvedValueOnce([customModel]) // ensureBuiltinModel: yeli_models 非空 → 跳过 seed
      .mockResolvedValueOnce([customModel]) // loadRegistry: yeli_models
      .mockResolvedValueOnce('custom')        // loadRegistry: yeli_active_id
      .mockResolvedValue(undefined)           // 后续 saveRegistry 写配置
    const l2d = useLive2D()
    // L3-3: 空注册表时 activeModel 未定义 → onScaleChange early return，
    // 需先 loadRegistry 载入模型使 activeModel 有值
    await l2d.loadRegistry()
    await l2d.onScaleChange()
    // saveRegistry calls useRustConfig().set() twice → invoke
    expect(mockInvoke).toHaveBeenCalled()
  })

  it('onPosChange calls setPosition and saves', async () => {
    const customModel = { id: 'custom', name: 'Custom', path: 'custom/model.model3.json', defScale: 0.2, defX: 10, defY: 20 }
    mockInvoke
      .mockResolvedValueOnce([customModel]) // ensureBuiltinModel: yeli_models 非空 → 跳过 seed
      .mockResolvedValueOnce([customModel]) // loadRegistry: yeli_models
      .mockResolvedValueOnce('custom')        // loadRegistry: yeli_active_id
      .mockResolvedValue(undefined)           // 后续 saveRegistry 写配置
    const l2d = useLive2D()
    await l2d.loadRegistry()
    await l2d.onPosChange()
    expect(mockInvoke).toHaveBeenCalled()
  })

  it('initEngine returns early when no canvas', async () => {
    const l2d = useLive2D()
    const spy = vi.fn()
    expect(l2d.live2dCanvas.value).toBeNull()
    await l2d.initEngine(spy)
    expect(spy).not.toHaveBeenCalled()
  })

  it('initEngine reuses existing manager on re-init (L3-2)', async () => {
    mockInvoke.mockResolvedValue(null)
    const l2d = useLive2D()
    ;(l2d.live2dCanvas as unknown as { value: HTMLCanvasElement }).value = {} as HTMLCanvasElement
    const spy = vi.fn()
    await l2d.initEngine(spy)
    await l2d.initEngine(spy)
    const { Live2DManager } = await import('@/core/Live2DManager')
    const instances = (Live2DManager as unknown as ReturnType<typeof vi.fn>).mock.instances
    // 复用同一实例：不 destroy 再重建（destroyApp → loseContext → 重试必黑屏）
    expect(instances.length).toBe(1)
    expect(instances[0].destroyApp).not.toHaveBeenCalled()
  })

  it('setupModelChangeListener handles empty model ID', async () => {
    const l2d = useLive2D()
    const unlisten = vi.fn()
    mockListen.mockResolvedValue(unlisten)
    const listeners = createUnlistenRegistry()
    await l2d.setupModelChangeListener(listeners, () => {})
    // 登记成功且由 dispose 统一释放（R47：换装订阅不泄漏）
    await Promise.resolve()
    listeners.dispose()
    expect(unlisten).toHaveBeenCalledTimes(1)
  })

  it('setupModelChangeListener clears model on empty ID (Bug 2)', async () => {
    mockInvoke.mockResolvedValue(null)
    const l2d = useLive2D()
    ;(l2d.live2dCanvas as unknown as { value: HTMLCanvasElement }).value = {} as HTMLCanvasElement
    await l2d.initEngine(() => {})
    let handler: ((e: { payload: unknown }) => void) | null = null
    mockListen.mockImplementation((_event: string, cb: (e: { payload: unknown }) => void) => {
      handler = cb
      return Promise.resolve(vi.fn())
    })
    const listeners = createUnlistenRegistry()
    await l2d.setupModelChangeListener(listeners, () => {})
    await handler!({ payload: '' })
    const { Live2DManager } = await import('@/core/Live2DManager')
    const instances = (Live2DManager as unknown as ReturnType<typeof vi.fn>).mock.instances
    expect(instances[0].clearModel).toHaveBeenCalled()
  })

  it('setupModelChangeListener loads model and refreshes registry (Bug 2)', async () => {
    const customModel = { id: 'custom_123', name: 'Custom', path: 'custom/model.model3.json', defScale: 0.2, defX: 10, defY: 20 }
    mockInvoke
      .mockResolvedValueOnce(null)          // initEngine: yeli_active_id → null
      .mockResolvedValueOnce([customModel]) // initEngine: getModelById 读 yeli_models（activeId 空，返回 null）
      .mockResolvedValueOnce([customModel]) // handler: getModelById → yeli_models
      .mockResolvedValueOnce([customModel]) // handler: 刷新注册表 → yeli_models
    const l2d = useLive2D()
    ;(l2d.live2dCanvas as unknown as { value: HTMLCanvasElement }).value = {} as HTMLCanvasElement
    await l2d.initEngine(() => {})
    let handler: ((e: { payload: unknown }) => void) | null = null
    mockListen.mockImplementation((_event: string, cb: (e: { payload: unknown }) => void) => {
      handler = cb
      return Promise.resolve(vi.fn())
    })
    const listeners = createUnlistenRegistry()
    await l2d.setupModelChangeListener(listeners, () => {})
    await handler!({ payload: 'custom_123' })
    // 注册表已刷新 + currentModelId 已更新 → activeModel 指向新模型
    expect(l2d.activeModel.value.id).toBe('custom_123')
  })

  it('setupModelChangeListener warns when model ID not found (Bug 2)', async () => {
    mockInvoke.mockResolvedValue(null)
    const l2d = useLive2D()
    ;(l2d.live2dCanvas as unknown as { value: HTMLCanvasElement }).value = {} as HTMLCanvasElement
    await l2d.initEngine(() => {})
    let handler: ((e: { payload: unknown }) => void) | null = null
    mockListen.mockImplementation((_event: string, cb: (e: { payload: unknown }) => void) => {
      handler = cb
      return Promise.resolve(vi.fn())
    })
    const warnSpy = vi.spyOn(console, 'warn').mockImplementation(() => {})
    const listeners = createUnlistenRegistry()
    await l2d.setupModelChangeListener(listeners, () => {})
    await handler!({ payload: 'missing_id' })
    expect(warnSpy).toHaveBeenCalledWith(expect.stringContaining('missing_id'))
    warnSpy.mockRestore()
  })
})
