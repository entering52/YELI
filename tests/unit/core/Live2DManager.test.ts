import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest'
import { mockEmit, mockEmitTo, mockListen } from '../../mocks/tauri-event'
import { mockGetCurrentWindow } from '../../mocks/tauri-window'

// Mock pixi-live2d-display before the import chain triggers Cubism runtime error
// config / MotionPriority 也是 Live2DManager 的运行时依赖（clearModel 会同步
// preserveExpressionOnMotion，playMotion 默认参数取 MotionPriority.NORMAL），
// mock 必须一并提供，否则 vitest 抛 "No config export is defined"
vi.mock('pixi-live2d-display/cubism4', () => ({
  Live2DModel: { from: vi.fn() },
  MotionPriority: { NONE: 0, IDLE: 1, NORMAL: 2, FORCE: 3 },
  config: { preserveExpressionOnMotion: false },
}))

// Mock pixi.js: Application 最小实现（无真实 WebGL）
vi.mock('pixi.js', () => {
  const app = function () {
    return {
      view: {} as HTMLCanvasElement,
      stage: { addChild: vi.fn(), removeChild: vi.fn(), children: [] },
      renderer: { render: vi.fn(), resize: vi.fn(), resolution: 1 },
      ticker: { maxFPS: 30, start: vi.fn(), stop: vi.fn(), add: vi.fn(), remove: vi.fn() },
      destroy: vi.fn(),
    }
  }
  return {
    Application: vi.fn(app),
    utils: { TextureCache: {}, BaseTextureCache: {}, clearTextureCache: vi.fn() },
  }
})

// Mock config 读取：控制 mouse_tracking.enabled
vi.mock('@/api/config', () => ({
  configGet: vi.fn(),
}))
import { configGet } from '@/api/config'

import { Live2DManager } from '@/core/Live2DManager'
import { Live2DModel } from 'pixi-live2d-display/cubism4'
import * as PIXI from 'pixi.js'
import { EVENT } from '@/types/events'

const makeModel = () => ({
  scale: { set: vi.fn() },
  x: 0,
  y: 0,
  interactive: false,
  cursor: '',
  focus: vi.fn(),
  motion: vi.fn(),
  internalModel: { motionManager: { definitions: {} }, focusController: { focus: vi.fn() } },
  destroy: vi.fn(),
})

const makeCanvas = () => ({ addEventListener: vi.fn() }) as unknown as HTMLCanvasElement

// ================= 预检 fetch 桩 =================
// loadModel 现在先经 preflightModelSettings 拉取入口 JSON 并探测引用文件：
// 入口 URL 返回模型 JSON；其余引用文件按 missing 清单返回 404（其余 200）。
const MODEL_JSON = {
  FileReferences: {
    Moc: 'a.moc3',
    Textures: ['tex/texture_00.png'],
  },
}

const okRes = (json?: unknown) =>
  ({
    ok: true,
    ...(json !== undefined ? { json: async () => json } : {}),
    body: { cancel: async () => {} },
  }) as unknown as Response

const stubPreflightFetch = (opts: { json?: unknown; missing?: string[] } = {}) => {
  const { json = MODEL_JSON, missing = [] } = opts
  vi.stubGlobal(
    'fetch',
    vi.fn(async (url: string) => {
      const u = String(url)
      if (u.endsWith('.model3.json')) return okRes(json)
      const isMissing = missing.some(m => u.endsWith(m))
      return { ok: !isMissing, body: { cancel: async () => {} } } as unknown as Response
    }),
  )
}

let toggleHandler: ((e: { payload: unknown }) => void) | null = null
let mouseMoveHandler: ((e: { payload: unknown }) => void) | null = null
let unlisteners: Array<() => void>

beforeEach(() => {
  toggleHandler = null
  mouseMoveHandler = null
  unlisteners = []
  // 捕获指定事件的 handler 与对应 unlisten 函数
  mockListen.mockImplementation((event: string, cb: (e: { payload: unknown }) => void) => {
    if (event === EVENT.MOUSE_MOVE_TOGGLE) toggleHandler = cb
    if (event === EVENT.GLOBAL_MOUSE_MOVE) mouseMoveHandler = cb
    const unlisten = vi.fn()
    unlisteners.push(unlisten)
    return Promise.resolve(unlisten)
  })
  ;(configGet as unknown as ReturnType<typeof vi.fn>).mockReset()
  ;(Live2DModel.from as unknown as ReturnType<typeof vi.fn>).mockReset()
  ;(PIXI.Application as unknown as ReturnType<typeof vi.fn>).mockClear()
  mockEmit.mockReset()
})

/** 取最新一次 new PIXI.Application 的 mock 实例（断言 stage.addChild 用） */
const lastApp = () =>
  (PIXI.Application as unknown as ReturnType<typeof vi.fn>).mock.results.at(-1)!.value as {
    stage: { addChild: ReturnType<typeof vi.fn> }
  }

/** 排空微任务队列（无定时器参与，一次宏任务足够） */
const flushMicrotasks = () => new Promise(r => setTimeout(r, 0))

afterEach(() => {
  vi.unstubAllGlobals()
})

describe('Live2DManager 鼠标追踪 (全局 poller 驱动)', () => {
  it('loadModel 预检后传入清洗的 settings 对象并禁用窗口内交互', async () => {
    ;(configGet as unknown as ReturnType<typeof vi.fn>).mockResolvedValue(true)
    stubPreflightFetch()
    const manager = new Live2DManager(makeCanvas())
    const model = makeModel()
    ;(Live2DModel.from as unknown as ReturnType<typeof vi.fn>).mockResolvedValue(model)
    await manager.loadModel('a/model.model3.json', 0.1, 0, 0)
    expect(Live2DModel.from).toHaveBeenCalledWith(
      expect.objectContaining({ url: 'a/model.model3.json' }),
      { autoInteract: false },
    )
    expect(mockEmitTo).toHaveBeenCalledWith('hub', EVENT.MODEL_LOADED, { modelUrl: 'a/model.model3.json', source: 'hub' })
    expect(mockEmit).not.toHaveBeenCalledWith(EVENT.MODEL_LOADED, expect.anything())
  })

  it('interactive 恒为 false（窗口内跟踪永久禁用，不随开关变化）', async () => {
    ;(configGet as unknown as ReturnType<typeof vi.fn>).mockResolvedValue(true)
    stubPreflightFetch()
    const manager = new Live2DManager(makeCanvas())
    const model = makeModel()
    ;(Live2DModel.from as unknown as ReturnType<typeof vi.fn>).mockResolvedValue(model)
    await manager.loadModel('a/model.model3.json', 0.1, 0, 0)
    expect(model.interactive).toBe(false)
    toggleHandler!({ payload: true })
    expect(model.interactive).toBe(false)
  })

  // ── 2026-09-21 口型独占（参数仲裁）──
  it('模型 LipSync 组声明了 ParamMouthOpenY → 加载时从库内目标移除（口型独占 yeli）', async () => {
    ;(configGet as unknown as ReturnType<typeof vi.fn>).mockResolvedValue(true)
    stubPreflightFetch()
    const manager = new Live2DManager(makeCanvas())
    const model = makeModel()
    // 模拟库构造后写入的 lipSyncIds（来自 Groups.LipSync.Ids）
    ;(model.internalModel as unknown as { lipSyncIds: string[] }).lipSyncIds = ['ParamMouthOpenY']
    ;(Live2DModel.from as unknown as ReturnType<typeof vi.fn>).mockResolvedValue(model)
    await manager.loadModel('a/model.model3.json', 0.1, 0, 0)
    // 库内不再持有 ParamMouthOpenY → 不会与 yeli 的 LipsyncController 争参数
    expect((model.internalModel as unknown as { lipSyncIds: string[] }).lipSyncIds).not.toContain('ParamMouthOpenY')
  })

  it('模型 LipSync 组为空（如 llny）→ 不干预，lipSyncIds 保持原样', async () => {
    ;(configGet as unknown as ReturnType<typeof vi.fn>).mockResolvedValue(true)
    stubPreflightFetch()
    const manager = new Live2DManager(makeCanvas())
    const model = makeModel()
    ;(model.internalModel as unknown as { lipSyncIds: string[] }).lipSyncIds = []
    ;(Live2DModel.from as unknown as ReturnType<typeof vi.fn>).mockResolvedValue(model)
    await manager.loadModel('a/model.model3.json', 0.1, 0, 0)
    expect((model.internalModel as unknown as { lipSyncIds: string[] }).lipSyncIds).toEqual([])
  })

  it('LipSync 声明了其它参数（非口型）→ 不误伤', async () => {
    ;(configGet as unknown as ReturnType<typeof vi.fn>).mockResolvedValue(true)
    stubPreflightFetch()
    const manager = new Live2DManager(makeCanvas())
    const model = makeModel()
    ;(model.internalModel as unknown as { lipSyncIds: string[] }).lipSyncIds = ['ParamMouthForm']
    ;(Live2DModel.from as unknown as ReturnType<typeof vi.fn>).mockResolvedValue(model)
    await manager.loadModel('a/model.model3.json', 0.1, 0, 0)
    expect((model.internalModel as unknown as { lipSyncIds: string[] }).lipSyncIds).toEqual(['ParamMouthForm'])
  })

  it('toggle 事件关闭 → 视线回正（focusController 方向向量置零）', async () => {
    ;(configGet as unknown as ReturnType<typeof vi.fn>).mockResolvedValue(true)
    stubPreflightFetch()
    const manager = new Live2DManager(makeCanvas())
    const model = makeModel()
    ;(Live2DModel.from as unknown as ReturnType<typeof vi.fn>).mockResolvedValue(model)
    await manager.loadModel('a/model.model3.json', 0.1, 0, 0)
    expect(toggleHandler).toBeTruthy()
    toggleHandler!({ payload: false })
    expect(model.internalModel.focusController.focus).toHaveBeenCalledWith(0, 0, true)
    expect(model.interactive).toBe(false)
  })

  it('GLOBAL_MOUSE_MOVE 在开关关闭时忽略（双保险）', async () => {
    ;(configGet as unknown as ReturnType<typeof vi.fn>).mockResolvedValue(false)
    stubPreflightFetch()
    const manager = new Live2DManager(makeCanvas())
    const model = makeModel()
    ;(Live2DModel.from as unknown as ReturnType<typeof vi.fn>).mockResolvedValue(model)
    await manager.loadModel('a/model.model3.json', 0.1, 0, 0)
    mouseMoveHandler!({ payload: [100, 100] })
    expect(model.focus).not.toHaveBeenCalled()
  })

  it('GLOBAL_MOUSE_MOVE 在开关开启时更新注视位置', async () => {
    ;(configGet as unknown as ReturnType<typeof vi.fn>).mockResolvedValue(true)
    stubPreflightFetch()
    const manager = new Live2DManager(makeCanvas())
    const model = makeModel()
    ;(Live2DModel.from as unknown as ReturnType<typeof vi.fn>).mockResolvedValue(model)
    await manager.loadModel('a/model.model3.json', 0.1, 0, 0)
    const rAF = vi.fn((cb: () => void) => {
      cb()
      return 0
    })
    vi.stubGlobal('requestAnimationFrame', rAF)
    try {
      mouseMoveHandler!({ payload: [100, 100] })
    } finally {
      vi.unstubAllGlobals()
    }
    expect(model.focus).toHaveBeenCalledWith(100, 100)
  })

  it('鼠标静止 500ms 后平滑回正（非 instant——FocusController 缓滑回视而非瞬移弹回）', async () => {
    ;(configGet as unknown as ReturnType<typeof vi.fn>).mockResolvedValue(true)
    stubPreflightFetch()
    const manager = new Live2DManager(makeCanvas())
    const model = makeModel()
    ;(Live2DModel.from as unknown as ReturnType<typeof vi.fn>).mockResolvedValue(model)
    await manager.loadModel('a/model.model3.json', 0.1, 0, 0)
    const rAF = vi.fn((cb: () => void) => {
      cb()
      return 0
    })
    vi.stubGlobal('requestAnimationFrame', rAF)
    // 仅 fake setTimeout/clearTimeout——默认配置会连 requestAnimationFrame 一起接管，
    // 导致 mousePending 门控永远挂起（rAF 回调不执行，model.focus 不被调用）
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
    try {
      mouseMoveHandler!({ payload: [100, 100] })
      expect(model.focus).toHaveBeenCalledWith(100, 100)
      // 未满 500ms 空闲窗口：不回正
      vi.advanceTimersByTime(499)
      expect(model.internalModel.focusController.focus).not.toHaveBeenCalledWith(0, 0, false)
      // 满 500ms：平滑回正（instant=false，开关关闭的瞬移路径才是 true）
      vi.advanceTimersByTime(1)
      expect(model.internalModel.focusController.focus).toHaveBeenCalledWith(0, 0, false)
    } finally {
      vi.useRealTimers()
      vi.unstubAllGlobals()
    }
  })

  it('destroyApp 解除 toggle 监听，避免闭包泄漏', async () => {
    ;(configGet as unknown as ReturnType<typeof vi.fn>).mockResolvedValue(true)
    stubPreflightFetch()
    const manager = new Live2DManager(makeCanvas())
    const model = makeModel()
    ;(Live2DModel.from as unknown as ReturnType<typeof vi.fn>).mockResolvedValue(model)
    await manager.loadModel('a/model.model3.json', 0.1, 0, 0)
    // 构造器注册 toggle（unlisteners[0]）+ 增强调度 CONFIG_CHANGED（unlisteners[1]），
    // loadModel 再注册 mouse-move（unlisteners[2]）
    expect(unlisteners.length).toBe(3)
    manager.destroyApp()
    expect(unlisteners[0]).toHaveBeenCalled()
  })
})

describe('Live2DManager 并发加载（世代令牌）', () => {
  it('后发起的加载胜出：先发起的过期模型被销毁且绝不入舞台', async () => {
    ;(configGet as unknown as ReturnType<typeof vi.fn>).mockResolvedValue(true)
    stubPreflightFetch()
    const manager = new Live2DManager(makeCanvas())
    const modelA = makeModel()
    const modelB = makeModel()
    let resolveA!: (m: unknown) => void
    const fromMock = Live2DModel.from as unknown as ReturnType<typeof vi.fn>
    // A 的 from() 挂起（模拟慢加载），B 的立即就绪
    fromMock.mockReturnValueOnce(new Promise(r => { resolveA = r })).mockResolvedValueOnce(modelB)

    const pA = manager.loadModel('a/old.model3.json', 0.1, 0, 0)
    await flushMicrotasks()   // A 已过预检检查点，正卡在 Live2DModel.from
    const pB = manager.loadModel('b/new.model3.json', 0.1, 0, 0)
    await pB
    expect(manager.getModel()).toBe(modelB)

    resolveA(modelA)          // A 这时才返回：它已被 B 取代
    await pA

    expect(modelA.destroy).toHaveBeenCalledWith({ children: true, texture: true, baseTexture: true })
    expect(manager.getModel()).toBe(modelB)              // 当前模型仍是后发起者
    const stage = lastApp().stage
    expect(stage.addChild).toHaveBeenCalledTimes(1)      // 过期模型从未入舞台
    expect(stage.addChild).toHaveBeenCalledWith(modelB)
  })

  it('过期加载的失败被忽略：不广播 MODEL_LOAD_ERROR、不打断已就位的模型', async () => {
    ;(configGet as unknown as ReturnType<typeof vi.fn>).mockResolvedValue(true)
    stubPreflightFetch()
    const manager = new Live2DManager(makeCanvas())
    const modelB = makeModel()
    let rejectA!: (e: Error) => void
    const fromMock = Live2DModel.from as unknown as ReturnType<typeof vi.fn>
    fromMock.mockReturnValueOnce(new Promise((_, rej) => { rejectA = rej })).mockResolvedValueOnce(modelB)

    const pA = manager.loadModel('a/old.model3.json', 0.1, 0, 0)
    await flushMicrotasks()
    const pB = manager.loadModel('b/new.model3.json', 0.1, 0, 0)
    await pB

    rejectA(new Error('旧模型解析失败'))
    await expect(pA).resolves.toBeUndefined()            // 不上抛（错误不属于当前状态）
    expect(mockEmit).not.toHaveBeenCalledWith(EVENT.MODEL_LOAD_ERROR, expect.anything())
    expect(manager.getModel()).toBe(modelB)              // 后一次加载的模型未被清掉
  })

  it('不在飞时 clearModel 作废加载：模型被销毁且不残留', async () => {
    ;(configGet as unknown as ReturnType<typeof vi.fn>).mockResolvedValue(true)
    stubPreflightFetch()
    const manager = new Live2DManager(makeCanvas())
    const model = makeModel()
    let resolveFrom!: (m: unknown) => void
    ;(Live2DModel.from as unknown as ReturnType<typeof vi.fn>).mockReturnValueOnce(
      new Promise(r => { resolveFrom = r }),
    )

    const p = manager.loadModel('a/model.model3.json', 0.1, 0, 0)
    await flushMicrotasks()
    manager.clearModel()                                 // 用户删光模型/切空态
    resolveFrom(model)
    await p

    expect(model.destroy).toHaveBeenCalled()
    expect(manager.getModel()).toBeNull()
    expect(lastApp().stage.addChild).not.toHaveBeenCalled()
  })

  it('clearModel 后 WebGL 上下文恢复不再重载已清空的模型', async () => {
    ;(configGet as unknown as ReturnType<typeof vi.fn>).mockResolvedValue(true)
    stubPreflightFetch()
    const handlers: Record<string, (e: unknown) => void> = {}
    const canvas = {
      addEventListener: vi.fn((ev: string, cb: (e: unknown) => void) => { handlers[ev] = cb }),
    } as unknown as HTMLCanvasElement
    const manager = new Live2DManager(canvas)
    const model = makeModel()
    ;(Live2DModel.from as unknown as ReturnType<typeof vi.fn>).mockResolvedValue(model)
    await manager.loadModel('a/model.model3.json', 0.1, 0, 0)
    expect(Live2DModel.from).toHaveBeenCalledTimes(1)

    manager.clearModel()
    handlers['webglcontextrestored']!({})                // 触发上下文恢复
    await flushMicrotasks()
    expect(Live2DModel.from).toHaveBeenCalledTimes(1)    // _lastModelUrl 已清 → 不重载
  })
})

describe('Live2DManager 模型加载预检（缺失非必要文件降级）', () => {

  it('缺失的物理/姿势/表情/动作/音效被剥离后降级加载', async () => {
    ;(configGet as unknown as ReturnType<typeof vi.fn>).mockResolvedValue(true)
    stubPreflightFetch({
      json: {
        FileReferences: {
          Moc: 'a.moc3',
          Textures: ['tex/texture_00.png'],
          Physics: 'a.physics3.json',
          Pose: 'a.pose3.json',
          Expressions: [
            { Name: 'f01', File: 'expressions/f01.exp3.json' },
            { Name: 'dead', File: 'expressions/dead.exp3.json' },
          ],
          Motions: {
            Idle: [
              { File: 'motions/m01.motion3.json', Sound: 'sounds/missing.ogg' },
              { File: 'motions/dead.motion3.json', Sound: 'sounds/dead.ogg' },
            ],
            TapBody: [{ File: 'motions/dead2.motion3.json' }],
          },
        },
      },
      missing: ['a.physics3.json', 'a.pose3.json', 'expressions/dead.exp3.json', 'motions/dead.motion3.json', 'motions/dead2.motion3.json', 'sounds/missing.ogg'],
    })
    const warnSpy = vi.spyOn(console, 'warn').mockImplementation(() => {})
    const manager = new Live2DManager(makeCanvas())
    const model = makeModel()
    ;(Live2DModel.from as unknown as ReturnType<typeof vi.fn>).mockResolvedValue(model)
    await manager.loadModel('a/model.model3.json', 0.1, 0, 0)

    const fromMock = Live2DModel.from as unknown as ReturnType<typeof vi.fn>
    expect(fromMock).toHaveBeenCalledTimes(1)
    const arg = fromMock.mock.calls[0][0] as { url: string; FileReferences: Record<string, unknown> }
    expect(arg.url).toBe('a/model.model3.json')
    expect(arg.FileReferences.Physics).toBeUndefined()
    expect(arg.FileReferences.Pose).toBeUndefined()
    expect(arg.FileReferences.Expressions).toEqual([{ Name: 'f01', File: 'expressions/f01.exp3.json' }])
    // 死动作条目剔除、缺失音效仅剥离 Sound、整组死亡的 TapBody 删除
    expect(arg.FileReferences.Motions).toEqual({ Idle: [{ File: 'motions/m01.motion3.json' }] })
    // 降级日志提示用户缺失情况
    expect(warnSpy).toHaveBeenCalledWith(expect.stringContaining('非必要文件'))
    warnSpy.mockRestore()
  })

  it('必要文件（模型网格）缺失时精确报错并广播 MODEL_LOAD_ERROR', async () => {
    ;(configGet as unknown as ReturnType<typeof vi.fn>).mockResolvedValue(true)
    stubPreflightFetch({ missing: ['a.moc3'] })
    const manager = new Live2DManager(makeCanvas())
    const model = makeModel()
    ;(Live2DModel.from as unknown as ReturnType<typeof vi.fn>).mockResolvedValue(model)
    await expect(manager.loadModel('a/model.model3.json', 0.1, 0, 0)).rejects.toThrow('a.moc3')
    expect(Live2DModel.from).not.toHaveBeenCalled()
    expect(mockEmitTo).toHaveBeenCalledWith(
      'hub',
      EVENT.MODEL_LOAD_ERROR,
      expect.objectContaining({ message: expect.stringContaining('a.moc3') }),
    )
    expect(mockEmit).not.toHaveBeenCalledWith(EVENT.MODEL_LOAD_ERROR, expect.anything())
  })

  it('Cubism 2 模型（.model.json）给出精确版本报错', async () => {
    ;(configGet as unknown as ReturnType<typeof vi.fn>).mockResolvedValue(true)
    stubPreflightFetch({ json: { model: 'shizuku.moc', textures: ['shizuku.1024/texture_00.png'] } })
    const manager = new Live2DManager(makeCanvas())
    await expect(manager.loadModel('a/model.model3.json', 0.1, 0, 0)).rejects.toThrow('Cubism 2')
    expect(Live2DModel.from).not.toHaveBeenCalled()
  })

  it('预检环境异常（fetch 不可用）时回退直连加载，行为不回归', async () => {
    ;(configGet as unknown as ReturnType<typeof vi.fn>).mockResolvedValue(true)
    vi.stubGlobal('fetch', vi.fn(async () => { throw new TypeError('Failed to fetch') }))
    const warnSpy = vi.spyOn(console, 'warn').mockImplementation(() => {})
    const manager = new Live2DManager(makeCanvas())
    const model = makeModel()
    ;(Live2DModel.from as unknown as ReturnType<typeof vi.fn>).mockResolvedValue(model)
    await manager.loadModel('a/model.model3.json', 0.1, 0, 0)
    expect(Live2DModel.from).toHaveBeenCalledWith('a/model.model3.json', { autoInteract: false })
    warnSpy.mockRestore()
  })
})
