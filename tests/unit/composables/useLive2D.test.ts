// useLive2D：SDK 与 Live2DManager 按需加载（2026-12-08 起 index.html 不再同步注入 SDK）。
// 关键不变量：无模型 / 非渲染场景下，SDK 与渲染栈（Live2DManager → pixi + cubism4）一个字节都不碰；
// 有模型才走 loadLive2DSDK → 动态 import → new Live2DManager；运行期启用模型（MODEL_CHANGED）可冷启动懒加载。
import { describe, it, expect, beforeEach, vi } from 'vitest'
import { mockInvoke } from '../../mocks/tauri-core'
import { mockListen } from '../../mocks/tauri-event'

type FakeManager = {
  loadModel: ReturnType<typeof vi.fn>
  clearModel: ReturnType<typeof vi.fn>
  destroyApp: ReturnType<typeof vi.fn>
  setScale: ReturnType<typeof vi.fn>
  setPosition: ReturnType<typeof vi.fn>
  startTicker: ReturnType<typeof vi.fn>
  applyFraming: ReturnType<typeof vi.fn>
  getModel: ReturnType<typeof vi.fn>
}

const h = vi.hoisted(() => ({
  config: {} as Record<string, unknown>,
  cfgSet: vi.fn(),
  loadSdk: vi.fn(),
  sdkFailure: vi.fn(),
  /** 记录「SDK 已就绪」与「构造 Live2DManager」的先后（动态 import 必须排在 SDK 之后） */
  events: [] as string[],
  managers: [] as unknown[],
}))

vi.mock('@/composables/useRustConfig', () => ({
  useRustConfig: () => ({
    get: async (key: string) => (key in h.config ? h.config[key] : null),
    set: h.cfgSet,
  }),
}))
vi.mock('@/core/live2dSdk', () => ({
  loadLive2DSDK: h.loadSdk,
  getSdkFailureReason: h.sdkFailure,
}))
vi.mock('@/core/Live2DManager', () => ({
  Live2DManager: vi.fn(function () {
    h.events.push('construct')
    const manager = {
      loadModel: vi.fn(async () => {}),
      clearModel: vi.fn(),
      destroyApp: vi.fn(),
      setScale: vi.fn(),
      setPosition: vi.fn(),
      startTicker: vi.fn(),
      applyFraming: vi.fn(),
      getModel: vi.fn(() => null),
    }
    h.managers.push(manager)
    return manager
  }),
}))

import { useLive2D } from '@/composables/useLive2D'
import { createUnlistenRegistry } from '@/composables/useTauriEvents'
import { Live2DManager } from '@/core/Live2DManager'

const MODEL_A = { id: 'a', name: 'A', path: 'asset://a/model3.json', defScale: 0.2, defX: 10, defY: 20 }
const MODEL_B = { id: 'b', name: 'B', path: 'asset://b/model3.json', defScale: 0.3, defX: 1, defY: 2 }

const ctor = Live2DManager as unknown as ReturnType<typeof vi.fn>
const managers = () => h.managers as FakeManager[]

function withCanvas(l2d: ReturnType<typeof useLive2D>) {
  ;(l2d.live2dCanvas as unknown as { value: HTMLCanvasElement }).value = {} as HTMLCanvasElement
  return l2d
}

/** 注册换装监听并返回其回调（触发 MODEL_CHANGED 用） */
async function captureModelChanged(l2d: ReturnType<typeof useLive2D>, bubble: (msg: string) => void = () => {}) {
  let handler: ((e: { payload: unknown }) => Promise<void>) | null = null
  mockListen.mockImplementation((_event: string, cb: (e: { payload: unknown }) => Promise<void>) => {
    handler = cb
    return Promise.resolve(vi.fn())
  })
  await l2d.setupModelChangeListener(createUnlistenRegistry(), bubble)
  return (payload: unknown) => handler!({ payload })
}

describe('useLive2D', () => {
  beforeEach(() => {
    h.config = {}
    h.events.length = 0
    h.managers.length = 0
    h.cfgSet.mockReset().mockResolvedValue(undefined)
    h.loadSdk.mockReset().mockImplementation(async () => { h.events.push('sdk') })
    h.sdkFailure.mockReset().mockReturnValue(null)
    ctor.mockClear()
    mockInvoke.mockReset()
    mockListen.mockReset()
  })

  describe('registry', () => {
    it('initial state defaults', () => {
      const l2d = useLive2D()
      expect(l2d.live2dCanvas.value).toBeNull()
      // 空库时 activeModel 为空（null 而非 undefined：StatusPanel 的 model prop 声明为 Object | Null）
      expect(l2d.activeModel.value).toBeNull()
      expect(l2d.getManager()).toBeNull()
    })

    it('loadRegistry reads models + active id and never seeds a builtin model', async () => {
      h.config = { yeli_models: [MODEL_A], yeli_active_id: 'a' }
      const l2d = useLive2D()
      await l2d.loadRegistry()
      expect(l2d.activeModel.value?.id).toBe('a')
      // 打包不带内置模型：不再有 get_builtin_model_path 往返，也不写配置
      expect(mockInvoke).not.toHaveBeenCalled()
      expect(h.cfgSet).not.toHaveBeenCalled()
    })

    it('loadRegistry on an empty library leaves an empty registry (empty-state guidance)', async () => {
      const l2d = useLive2D()
      await l2d.loadRegistry()
      expect(l2d.activeModel.value).toBeNull()
      expect(h.cfgSet).not.toHaveBeenCalled()
    })

    it('onScaleChange / onPosChange persist the registry', async () => {
      h.config = { yeli_models: [MODEL_A], yeli_active_id: 'a' }
      const l2d = useLive2D()
      await l2d.loadRegistry()
      await l2d.onScaleChange()
      await l2d.onPosChange()
      const keys = h.cfgSet.mock.calls.map(c => c[0])
      expect(keys).toEqual(['yeli_models', 'yeli_active_id', 'yeli_models', 'yeli_active_id'])
    })
  })

  describe('initEngine：无模型 = 零加载', () => {
    it('returns early (false) when there is no canvas, without reading the SDK', async () => {
      const l2d = useLive2D()
      const spy = vi.fn()
      expect(await l2d.initEngine(spy)).toBe(false)
      expect(spy).not.toHaveBeenCalled()
      expect(h.loadSdk).not.toHaveBeenCalled()
    })

    it.each([
      ['空库（没有任何配置）', {}],
      ['有激活 id 但模型库为空', { yeli_active_id: 'a', yeli_models: [] }],
      ['有模型库但没有激活 id', { yeli_models: [MODEL_A] }],
      ['激活 id 指向不存在的模型', { yeli_active_id: 'ghost', yeli_models: [MODEL_A] }],
    ])('%s ⇒ 返回 false，不加载 SDK、不构造 Live2DManager（无 WebGL 上下文）', async (_name, config) => {
      h.config = config
      const l2d = withCanvas(useLive2D())
      expect(await l2d.initEngine(vi.fn())).toBe(false)
      expect(h.loadSdk).not.toHaveBeenCalled()
      expect(ctor).not.toHaveBeenCalled()
      expect(l2d.getManager()).toBeNull()
    })

    it('已有 manager 时模型被删光 ⇒ clearModel（不是新建、不是销毁）', async () => {
      h.config = { yeli_active_id: 'a', yeli_models: [MODEL_A] }
      const l2d = withCanvas(useLive2D())
      expect(await l2d.initEngine(vi.fn())).toBe(true)
      h.config = {}
      expect(await l2d.initEngine(vi.fn())).toBe(false)
      expect(managers()[0].clearModel).toHaveBeenCalledTimes(1)
      expect(managers()[0].destroyApp).not.toHaveBeenCalled()
      expect(ctor).toHaveBeenCalledTimes(1)
    })
  })

  describe('initEngine：有模型 = 按需加载', () => {
    beforeEach(() => { h.config = { yeli_active_id: 'a', yeli_models: [MODEL_A, MODEL_B] } })

    it('先 SDK、后动态 import 构造 Live2DManager，再 loadModel，返回 true', async () => {
      const l2d = withCanvas(useLive2D())
      expect(await l2d.initEngine(vi.fn())).toBe(true)
      expect(h.events).toEqual(['sdk', 'construct'])
      expect(managers()[0].loadModel).toHaveBeenCalledWith(MODEL_A.path, 0.2, 10, 20)
      expect(l2d.getManager()).toBe(managers()[0])
    })

    it('defScale=0 是合法值，不能被吞成默认 0.1（?? 而非 ||）', async () => {
      h.config = { yeli_active_id: 'z', yeli_models: [{ id: 'z', name: 'Z', path: 'p', defScale: 0, defX: 0, defY: 0 }] }
      const l2d = withCanvas(useLive2D())
      await l2d.initEngine(vi.fn())
      expect(managers()[0].loadModel).toHaveBeenCalledWith('p', 0, 0, 0)
    })

    it('SDK 加载失败 ⇒ reject（视图置 error 态），绝不 import / 构造 Live2DManager', async () => {
      h.sdkFailure.mockReturnValue('文件缺失')
      const l2d = withCanvas(useLive2D())
      await expect(l2d.initEngine(vi.fn())).rejects.toThrow(/Live2D Core SDK 未能加载：文件缺失/)
      expect(ctor).not.toHaveBeenCalled()
      expect(l2d.getManager()).toBeNull()
    })

    it('模型文件加载失败 ⇒ 清场 + 气泡提示 + 返回 false（error 态由 MODEL_LOAD_ERROR 事件驱动）', async () => {
      const err = vi.spyOn(console, 'error').mockImplementation(() => {})
      const l2d = withCanvas(useLive2D())
      await l2d.initEngine(vi.fn()) // 先建好 manager
      managers()[0].loadModel.mockRejectedValueOnce(new Error('moc3 损坏'))
      const bubble = vi.fn()
      expect(await l2d.initEngine(bubble)).toBe(false)
      expect(managers()[0].clearModel).toHaveBeenCalled()
      expect(bubble).toHaveBeenCalledWith(expect.stringContaining('模型文件好像出错了'))
      err.mockRestore()
    })

    it('重复初始化复用同一实例（L3-2）：不 destroy 再重建，SDK 也只加载一次', async () => {
      const l2d = withCanvas(useLive2D())
      await l2d.initEngine(vi.fn())
      await l2d.initEngine(vi.fn())
      expect(ctor).toHaveBeenCalledTimes(1)
      expect(h.loadSdk).toHaveBeenCalledTimes(1)
      expect(managers()[0].destroyApp).not.toHaveBeenCalled()
      expect(managers()[0].loadModel).toHaveBeenCalledTimes(2)
    })

    it('并发初始化共享同一次加载：只构造一个 Live2DManager', async () => {
      const l2d = withCanvas(useLive2D())
      await Promise.all([l2d.initEngine(vi.fn()), l2d.initEngine(vi.fn())])
      expect(ctor).toHaveBeenCalledTimes(1)
      expect(h.loadSdk).toHaveBeenCalledTimes(1)
    })

    it('加载期间 canvas 被卸载 ⇒ 返回 false，不建 WebGL 上下文', async () => {
      const l2d = withCanvas(useLive2D())
      h.loadSdk.mockImplementation(async () => {
        ;(l2d.live2dCanvas as unknown as { value: HTMLCanvasElement | null }).value = null
      })
      expect(await l2d.initEngine(vi.fn())).toBe(false)
      expect(ctor).not.toHaveBeenCalled()
    })
  })

  describe('setupModelChangeListener', () => {
    it('handles empty model ID（登记成功且由 dispose 统一释放）', async () => {
      const l2d = useLive2D()
      const unlisten = vi.fn()
      mockListen.mockResolvedValue(unlisten)
      const listeners = createUnlistenRegistry()
      await l2d.setupModelChangeListener(listeners, () => {})
      await Promise.resolve()
      listeners.dispose()
      expect(unlisten).toHaveBeenCalledTimes(1)
    })

    it('空 id ⇒ 清除当前模型；还没有 manager 时什么都不加载', async () => {
      h.config = { yeli_active_id: 'a', yeli_models: [MODEL_A] }
      const l2d = withCanvas(useLive2D())
      const fire = await captureModelChanged(l2d)
      await fire('') // 无 manager：不得触发任何加载
      expect(h.loadSdk).not.toHaveBeenCalled()
      await l2d.initEngine(vi.fn())
      await fire('')
      expect(managers()[0].clearModel).toHaveBeenCalled()
    })

    it('模型 id 不在注册表 ⇒ warn 并忽略，不加载 SDK', async () => {
      const l2d = withCanvas(useLive2D())
      const fire = await captureModelChanged(l2d)
      const warn = vi.spyOn(console, 'warn').mockImplementation(() => {})
      await fire('missing_id')
      expect(warn).toHaveBeenCalledWith(expect.stringContaining('missing_id'))
      expect(h.loadSdk).not.toHaveBeenCalled()
      expect(ctor).not.toHaveBeenCalled()
      warn.mockRestore()
    })

    it('热换装（已有 manager）：复用实例、刷新注册表与当前 id，不重复起 ticker', async () => {
      h.config = { yeli_active_id: 'a', yeli_models: [MODEL_A, MODEL_B] }
      const l2d = withCanvas(useLive2D())
      await l2d.initEngine(vi.fn())
      const fire = await captureModelChanged(l2d)
      await fire('b')
      expect(ctor).toHaveBeenCalledTimes(1)
      expect(h.loadSdk).toHaveBeenCalledTimes(1)
      expect(managers()[0].loadModel).toHaveBeenLastCalledWith(MODEL_B.path, 0.3, 1, 2)
      expect(managers()[0].startTicker).not.toHaveBeenCalled()
      expect(l2d.activeModel.value?.id).toBe('b')
    })

    describe('无模型启动后启用模型（冷启动懒加载，无需重启）', () => {
      it('先 SDK、后 Live2DManager、再 loadModel，补启 ticker，注册表与激活 id 同步', async () => {
        const l2d = withCanvas(useLive2D())
        expect(await l2d.initEngine(vi.fn())).toBe(false) // 启动时无模型：零加载
        expect(h.loadSdk).not.toHaveBeenCalled()
        expect(ctor).not.toHaveBeenCalled()

        const fire = await captureModelChanged(l2d)
        h.config = { yeli_active_id: 'a', yeli_models: [MODEL_A] } // 用户在设置页导入并启用
        await fire('a')

        expect(h.events).toEqual(['sdk', 'construct'])
        expect(ctor).toHaveBeenCalledTimes(1)
        expect(l2d.getManager()).toBe(managers()[0])
        expect(managers()[0].loadModel).toHaveBeenCalledWith(MODEL_A.path, 0.2, 10, 20)
        expect(managers()[0].startTicker).toHaveBeenCalledTimes(1)
        expect(l2d.activeModel.value?.id).toBe('a')
        // 取景交给各视图的 MODEL_LOADED 监听（hub=half / 桌宠=fitAndCenter），这里不强套，免得盖掉桌宠取景
        expect(managers()[0].applyFraming).not.toHaveBeenCalled()
      })

      it('同一个 manager 之后再换装：不再冷启动（不重复 SDK / 构造 / 起 ticker）', async () => {
        const l2d = withCanvas(useLive2D())
        await l2d.initEngine(vi.fn())
        const fire = await captureModelChanged(l2d)
        h.config = { yeli_active_id: 'a', yeli_models: [MODEL_A, MODEL_B] }
        await fire('a')
        await fire('b')
        expect(ctor).toHaveBeenCalledTimes(1)
        expect(h.loadSdk).toHaveBeenCalledTimes(1)
        expect(managers()[0].startTicker).toHaveBeenCalledTimes(1)
        expect(managers()[0].loadModel).toHaveBeenCalledTimes(2)
      })

      it('本窗口没有 Live2D 画布 ⇒ warn 并跳过，不加载 SDK', async () => {
        const l2d = useLive2D() // 没有 canvas（例如视图尚未挂载）
        const fire = await captureModelChanged(l2d)
        h.config = { yeli_active_id: 'a', yeli_models: [MODEL_A] }
        const warn = vi.spyOn(console, 'warn').mockImplementation(() => {})
        await fire('a')
        expect(warn).toHaveBeenCalledWith(expect.stringContaining('没有 Live2D 画布'))
        expect(h.loadSdk).not.toHaveBeenCalled()
        expect(ctor).not.toHaveBeenCalled()
        warn.mockRestore()
      })

      it('SDK 加载失败 ⇒ 气泡提示换装失败，不构造 Live2DManager，之后可重试成功', async () => {
        const err = vi.spyOn(console, 'error').mockImplementation(() => {})
        const l2d = withCanvas(useLive2D())
        await l2d.initEngine(vi.fn())
        const bubble = vi.fn()
        const fire = await captureModelChanged(l2d, bubble)
        h.config = { yeli_active_id: 'a', yeli_models: [MODEL_A] }

        h.sdkFailure.mockReturnValue('被 CSP 拦截')
        await fire('a')
        expect(ctor).not.toHaveBeenCalled()
        expect(bubble).toHaveBeenCalledWith(expect.stringContaining('换不上去'))

        h.sdkFailure.mockReturnValue(null) // 修好后再次启用 → 仍是冷启动，能成功
        await fire('a')
        expect(ctor).toHaveBeenCalledTimes(1)
        expect(managers()[0].startTicker).toHaveBeenCalledTimes(1)
        err.mockRestore()
      })
    })
  })
})
