// tests/unit/live2d/expression.test.ts
// 双通道表情系统单测（docs/Live2D驱动接入设计.md 测试规范）
// - 预设目录解析/校验（缺文件报错、通道校验、model 软校验）
// - exp3 清洗（ParamMouthOpenY 剔除 B2、Fade 缺省补 0.12s）
// - 双通道独立生效互不覆盖（B1）、含口型参数的表情不影响口型（B2）
// - 淡入收敛（0.12s）、stop/destroy、事件 payload、motion 缓存
import { describe, it, expect, vi } from 'vitest'
import { mockExists } from '../../mocks/tauri-fs'

// cubism4 模块顶层校验 window.Live2DCubismCore（dist/cubism4.es.js L5188）：
// jsdom 有 window 但无 Cubism runtime，静态 import 会被 hoisting 提前触发校验抛错，
// 必须先 stubGlobal 再动态 import
vi.stubGlobal('Live2DCubismCore', {})

const {
  parsePresetDirectory,
  softCheckModelName,
  sanitizeExpressionJson,
  loadPresetDirectory,
  loadPresetDirectoryDetailed,
  derivePresetsFromExpressionDefinitions,
  DualExpressionController,
  EXPRESSION_FADE_S,
} = await import('@/live2d/expression')
type ParsedPresetDirectory = import('@/live2d/expression').ParsedPresetDirectory

// ── fake model ──

interface ParamCall { id: string; value: number; weight: number }

function createFakeModel(opts?: { name?: string; url?: string }) {
  const calls: ParamCall[] = []
  const coreModel = {
    addParameterValueById: (id: string, value: number, weight: number) => { calls.push({ id, value, weight }) },
    setParameterValueById: (id: string, value: number, weight: number) => { calls.push({ id, value, weight }) },
    multiplyParameterValueById: (id: string, value: number, weight: number) => { calls.push({ id, value, weight }) },
  }
  const faceStartMotion = vi.fn()
  const faceReset = vi.fn()
  const faceManager = {
    queueManager: { startMotion: faceStartMotion },
    resetExpression: faceReset,
    definitions: [] as Array<{ Name?: string; File?: string }>,
  }
  // 简易事件 emitter（真实 InternalModel 基于 @pixi/utils EventEmitter，语义相同）
  const listeners = new Map<string, Array<() => void>>()
  const internalModel = {
    coreModel,
    settings: {
      name: opts?.name ?? 'TestModel',
      url: opts?.url ?? 'http://x/models/hiyori.model3.json',
      expressions: [],
    },
    motionManager: { expressionManager: faceManager },
    on: (evt: string, cb: () => void) => {
      const arr = listeners.get(evt) ?? []
      arr.push(cb)
      listeners.set(evt, arr)
    },
    off: (evt: string, cb: () => void) => {
      const arr = (listeners.get(evt) ?? []).filter(f => f !== cb)
      listeners.set(evt, arr)
    },
  }
  const model = { internalModel } as never
  return {
    model,
    calls,
    faceStartMotion,
    faceReset,
    /** 模拟 InternalModel.update 帧序中的 beforeModelUpdate 派发 */
    fireBeforeModelUpdate: () => { for (const cb of listeners.get('beforeModelUpdate') ?? []) cb() },
  }
}

/** 伪造 exp3 JSON（Add 混合） */
function exp3(parameters: Array<{ Id: string; Value: number; Blend?: string }>, fade?: { FadeInTime?: number; FadeOutTime?: number }) {
  return { Type: 'Live2D Expression', Parameters: parameters, ...fade }
}

/** 可步进秒时钟 */
function secondsClock() {
  let t = 100
  return { now: () => t, advance: (s: number) => { t += s } }
}

// ── 预设目录解析 ──

describe('parsePresetDirectory（目录解析与校验）', () => {
  it('非对象 → 报错', () => {
    expect(() => parsePresetDirectory(null)).toThrow()
    expect(() => parsePresetDirectory('x')).toThrow()
  })

  it('缺 presets 对象 → 报错', () => {
    expect(() => parsePresetDirectory({})).toThrow(/presets/)
    expect(() => parsePresetDirectory({ presets: [] })).toThrow(/presets/)
  })

  it('预设缺 face/gesture 双通道文件 → 报错（缺文件报错）', () => {
    expect(() => parsePresetDirectory({ presets: { p1: {} } })).toThrow(/p1/)
    expect(() => parsePresetDirectory({ presets: { p1: { face: null, gesture: null } } })).toThrow(/p1/)
  })

  it('通道值非字符串/空串 → 报错（通道校验）', () => {
    expect(() => parsePresetDirectory({ presets: { p1: { face: 123 } } })).toThrow(/face/)
    expect(() => parsePresetDirectory({ presets: { p1: { face: '  ' } } })).toThrow(/face/)
    expect(() => parsePresetDirectory({ presets: { p1: { gesture: [] } } })).toThrow(/gesture/)
  })

  it('正常解析：单通道/双通道共存，model 可省略', () => {
    const parsed = parsePresetDirectory({
      model: 'Hiyori',
      presets: {
        happy: { face: 'f1.exp3.json', gesture: 'g1.exp3.json' },
        shy: { gesture: 'g2.exp3.json' },
      },
    })
    expect(parsed.modelName).toBe('Hiyori')
    expect(parsed.presets.happy).toEqual({ face: 'f1.exp3.json', gesture: 'g1.exp3.json' })
    expect(parsed.presets.shy).toEqual({ gesture: 'g2.exp3.json' })
  })

  it('通道文件名去首尾空白', () => {
    const parsed = parsePresetDirectory({ presets: { p: { face: ' a.exp3.json ' } } })
    expect(parsed.presets.p?.face).toBe('a.exp3.json')
  })
})

describe('softCheckModelName（模型名软校验，无 SHA-256）', () => {
  const dir = (modelName?: string): ParsedPresetDirectory =>
    ({ modelName, presets: {} })

  it('目录声明与模型一致 → 通过（null）', () => {
    expect(softCheckModelName(dir('Hiyori'), 'Hiyori')).toBeNull()
  })

  it('不一致 → 返回告警文案（不抛错）', () => {
    const warn = softCheckModelName(dir('A'), 'B')
    expect(warn).toBeTruthy()
    expect(String(warn)).toContain('A')
  })

  it('目录省略 model 或模型无名 → 无法校验（null）', () => {
    expect(softCheckModelName(dir(), 'Hiyori')).toBeNull()
    expect(softCheckModelName(dir('Hiyori'), undefined)).toBeNull()
  })
})

// ── exp3 清洗 ──

describe('sanitizeExpressionJson（应用前清洗）', () => {
  it('剔除 ParamMouthOpenY（B2：口型只跟播放时钟）', () => {
    const out = sanitizeExpressionJson(exp3([
      { Id: 'ParamMouthOpenY', Value: 1 },
      { Id: 'ParamEyeSmile', Value: 1 },
    ]))
    expect(out.Parameters.map(p => p.Id)).toEqual(['ParamEyeSmile'])
  })

  it('Fade 缺省补 0.12s；显式声明保留原值', () => {
    const def = sanitizeExpressionJson(exp3([{ Id: 'ParamA', Value: 1 }]))
    expect(def.FadeInTime).toBe(EXPRESSION_FADE_S)
    expect(def.FadeOutTime).toBe(EXPRESSION_FADE_S)
    const explicit = sanitizeExpressionJson(exp3([{ Id: 'ParamA', Value: 1 }], { FadeInTime: 0.5, FadeOutTime: 0.8 }))
    expect(explicit.FadeInTime).toBe(0.5)
    expect(explicit.FadeOutTime).toBe(0.8)
  })

  it('Parameters 缺失/非数组 → 容错为空数组', () => {
    expect(sanitizeExpressionJson({}).Parameters).toEqual([])
    expect(sanitizeExpressionJson({ Parameters: 'x' }).Parameters).toEqual([])
  })

  it('非对象 → 报错', () => {
    expect(() => sanitizeExpressionJson('x')).toThrow()
  })
})

describe('loadPresetDirectory（目录加载失败不阻断）', () => {
  it('loader 抛错（404 等）→ null', async () => {
    const loader = vi.fn().mockRejectedValue(new Error('HTTP 404'))
    expect(await loadPresetDirectory('http://x/expressions.json', loader)).toBeNull()
  })

  it('目录 JSON 非法 → null', async () => {
    const loader = vi.fn().mockResolvedValue({ nope: true })
    expect(await loadPresetDirectory('http://x/expressions.json', loader)).toBeNull()
  })

  it('正常 → 解析结果', async () => {
    const loader = vi.fn().mockResolvedValue({ presets: { happy: { face: 'f.exp3.json' } } })
    const parsed = await loadPresetDirectory('http://x/expressions.json', loader)
    expect(parsed?.presets.happy?.face).toBe('f.exp3.json')
  })
})

// ── 双通道控制器 ──

describe('DualExpressionController', () => {
  const DIRECTORY = parsePresetDirectory({
    model: 'TestModel',
    presets: {
      happy: { face: 'face_happy.exp3.json', gesture: 'gesture_happy.exp3.json' },
      faceOnly: { face: 'face_only.exp3.json' },
      gestureOnly: { gesture: 'gesture_only.exp3.json' },
      mouthy: { gesture: 'gesture_mouthy.exp3.json' },
    },
  })

  /** 构建控制器：loader 按 URL 返回伪造 exp3 */
  function setup(files: Record<string, unknown> = {}) {
    const fake = createFakeModel()
    const clock = secondsClock()
    const loadedUrls: string[] = []
    const loader = vi.fn(async (url: string) => {
      loadedUrls.push(url)
      const file = url.slice(url.lastIndexOf('/') + 1)
      if (!(file in files)) throw new Error(`HTTP 404: ${url}`)
      return files[file]
    })
    const events: Array<{ presetId: string; channel: string; action: string }> = []
    const controller = new DualExpressionController(fake.model, {
      directory: DIRECTORY,
      loader,
      now: clock.now,
      onEvent: (p) => { events.push({ ...p }) },
    })
    return { fake, clock, loader, events, controller, loadedUrls }
  }

  it('setPreset：face 入队内部 expressionManager，gesture 入队独立 manager（B1 双通道）', async () => {
    const files = {
      'face_happy.exp3.json': exp3([{ Id: 'ParamEyeSmile', Value: 1 }]),
      'gesture_happy.exp3.json': exp3([{ Id: 'ParamBodyAngleX', Value: 5 }]),
    }
    const { fake, controller, loadedUrls } = setup(files)
    const ok = await controller.setPreset('happy')
    expect(ok).toBe(true)
    // face 通道：pixi 内部表情队列收到 motion（由 Live2D 内部帧序驱动，不经 coreModel 直写）
    expect(fake.faceStartMotion).toHaveBeenCalledTimes(1)
    // gesture 通道：文件相对模型目录解析（settings.url 同目录约定）
    expect(loadedUrls).toContain('http://x/models/face_happy.exp3.json')
    expect(loadedUrls).toContain('http://x/models/gesture_happy.exp3.json')
    // 触发一帧：gesture 参数经独立 manager 写入 coreModel
    fake.fireBeforeModelUpdate()
    const bodyWrites = fake.calls.filter(c => c.id === 'ParamBodyAngleX')
    expect(bodyWrites.length).toBeGreaterThan(0)
    expect(controller.getCurrentPreset()).toBe('happy')
  })

  it('face-only 与 gesture-only 预设互不牵连另一通道（B1 独立生效）', async () => {
    const files = {
      'face_only.exp3.json': exp3([{ Id: 'ParamEyeSmile', Value: 1 }]),
      'gesture_only.exp3.json': exp3([{ Id: 'ParamBodyAngleX', Value: 5 }]),
    }
    const { fake, controller } = setup(files)
    await controller.setPreset('faceOnly')
    expect(fake.faceStartMotion).toHaveBeenCalledTimes(1)
    fake.fireBeforeModelUpdate()
    // face-only：不加载 gesture 文件、不写身体参数
    expect(fake.calls.filter(c => c.id === 'ParamBodyAngleX')).toHaveLength(0)
    const callsAfterFace = fake.calls.length

    await controller.setPreset('gestureOnly')
    // gesture-only：face 队列不再收到新 motion（保持原表情）
    expect(fake.faceStartMotion).toHaveBeenCalledTimes(1)
    fake.fireBeforeModelUpdate()
    expect(fake.calls.filter(c => c.id === 'ParamBodyAngleX')).not.toHaveLength(0)
    expect(fake.calls.length).toBeGreaterThan(callsAfterFace)
  })

  it('含 ParamMouthOpenY 的表情文件不影响口型（B2）', async () => {
    const files = {
      'gesture_mouthy.exp3.json': exp3([
        { Id: 'ParamMouthOpenY', Value: 1 },
        { Id: 'ParamEyeSmile', Value: 1 },
      ]),
    }
    const { fake, controller } = setup(files)
    await controller.setPreset('mouthy')
    fake.fireBeforeModelUpdate()
    // 口型参数被清洗剔除：coreModel 永远收不到 ParamMouthOpenY 写入
    expect(fake.calls.some(c => c.id === 'ParamMouthOpenY')).toBe(false)
    expect(fake.calls.some(c => c.id === 'ParamEyeSmile')).toBe(true)
  })

  it('淡入收敛：0.12s 内 weight 从 0 → 1（平滑切换）', async () => {
    const files = { 'gesture_only.exp3.json': exp3([{ Id: 'ParamBodyAngleX', Value: 5 }], { FadeInTime: 0.12, FadeOutTime: 0.12 }) }
    const { fake, clock, controller } = setup(files)
    await controller.setPreset('gestureOnly')

    const weightAt = () => {
      fake.calls.length = 0
      fake.fireBeforeModelUpdate()
      const write = fake.calls.find(c => c.id === 'ParamBodyAngleX')
      return write ? write.weight : NaN
    }
    const w0 = weightAt()                       // 首帧：淡入起点
    clock.advance(0.06)
    const wMid = weightAt()                     // 半程
    clock.advance(0.06 + 1e-6)
    const w1 = weightAt()                       // 超过 FadeInTime：满权重

    expect(w0).toBeGreaterThanOrEqual(0)
    expect(w0).toBeLessThan(0.1)
    expect(wMid).toBeGreaterThan(w0)
    expect(wMid).toBeLessThan(1)
    expect(w1).toBeCloseTo(1, 3)
  })

  it('事件 payload：presetId + channel + start/stop', async () => {
    const files = {
      'face_happy.exp3.json': exp3([{ Id: 'ParamEyeSmile', Value: 1 }]),
      'gesture_happy.exp3.json': exp3([{ Id: 'ParamBodyAngleX', Value: 5 }]),
    }
    const { controller, events } = setup(files)
    await controller.setPreset('happy')
    expect(events).toContainEqual({ presetId: 'happy', channel: 'face', action: 'start' })
    expect(events).toContainEqual({ presetId: 'happy', channel: 'gesture', action: 'start' })
    controller.stop()
    expect(events).toContainEqual({ presetId: 'happy', channel: 'face', action: 'stop' })
    expect(events).toContainEqual({ presetId: 'happy', channel: 'gesture', action: 'stop' })
  })

  it('stop：两通道各自 reset 回落默认', async () => {
    const files = {
      'face_happy.exp3.json': exp3([{ Id: 'ParamEyeSmile', Value: 1 }]),
      'gesture_happy.exp3.json': exp3([{ Id: 'ParamBodyAngleX', Value: 5 }]),
    }
    const { fake, controller } = setup(files)
    await controller.setPreset('happy')
    controller.stop()
    expect(fake.faceReset).toHaveBeenCalledTimes(1)
    expect(controller.getCurrentPreset()).toBeNull()
  })

  it('未知预设 → false；重复设置同一预设 → 幂等短路不重复入队', async () => {
    const files = {
      'gesture_only.exp3.json': exp3([{ Id: 'ParamA', Value: 1 }]),
      'face_happy.exp3.json': exp3([{ Id: 'ParamB', Value: 1 }]),
      'gesture_happy.exp3.json': exp3([{ Id: 'ParamC', Value: 1 }]),
    }
    const { fake, controller, loader } = setup(files)
    expect(await controller.setPreset('nonexistent')).toBe(false)
    await controller.setPreset('happy')
    await controller.setPreset('happy')
    // 幂等短路：第二次直接返回，face 队列只入队一次、无新 IO
    expect(fake.faceStartMotion).toHaveBeenCalledTimes(1)
    expect(loader).toHaveBeenCalledTimes(2)
  })

  it('motion 缓存：同一文件二次切换零 IO', async () => {
    const files = {
      'gesture_only.exp3.json': exp3([{ Id: 'ParamA', Value: 1 }]),
      'face_only.exp3.json': exp3([{ Id: 'ParamB', Value: 1 }]),
    }
    const { controller, loader } = setup(files)
    await controller.setPreset('gestureOnly')
    await controller.setPreset('faceOnly')
    await controller.setPreset('gestureOnly')
    expect(loader).toHaveBeenCalledTimes(2) // gesture_only + face_only 各一次
  })

  it('destroy：注销帧回调，setPreset 拒绝，beforeModelUpdate 不再写参数', async () => {
    const files = { 'gesture_only.exp3.json': exp3([{ Id: 'ParamA', Value: 1 }]) }
    const { fake, clock, controller, events } = setup(files)
    await controller.setPreset('gestureOnly')
    fake.fireBeforeModelUpdate()
    const writesBefore = fake.calls.length

    controller.destroy()
    clock.advance(0.5)
    fake.fireBeforeModelUpdate()
    expect(fake.calls.length).toBe(writesBefore) // 帧回调已注销
    expect(await controller.setPreset('gestureOnly')).toBe(false)
    const eventsAfterDestroy = events.length
    controller.stop()
    expect(events.length).toBe(eventsAfterDestroy) // destroy 后 stop 不再发事件
  })
})

// ── 遗留 #1：失败可诊断 + 无目录时自动派生（2026-09-20）──

describe('loadPresetDirectoryDetailed 失败原因可诊断', () => {
  const missing = () => Promise.reject(new Error('HTTP 404'))
  const broken = () => Promise.reject(new Error('Unexpected token < in JSON'))
  const badShape = () => Promise.resolve({ presets: { x: {} } }) // 缺 face/gesture → 校验抛错

  it('文件不存在 → failure=missing 且保留 URL（供日志提示放置位置）', async () => {
    const res = await loadPresetDirectoryDetailed('http://m/expressions.json', missing)
    expect(res.directory).toBeNull()
    expect(res.failure).toBe('missing')
    expect(res.reason).toContain('404')
    expect(res.url).toBe('http://m/expressions.json')
  })

  it('asset 文件确认缺失时不发起 fetch，避免 Tauri 记录可选资源 404', async () => {
    mockExists.mockResolvedValue(false)
    const fetchSpy = vi.fn()
    vi.stubGlobal('fetch', fetchSpy)
    try {
      const url = 'http://asset.localhost/C:/Users/Test/AppData/Roaming/com.fg.yeli/models/My%20Model/expressions.json'
      const res = await loadPresetDirectoryDetailed(url)
      expect(res.failure).toBe('missing')
      expect(mockExists).toHaveBeenCalledWith('C:/Users/Test/AppData/Roaming/com.fg.yeli/models/My Model/expressions.json')
      expect(fetchSpy).not.toHaveBeenCalled()
    } finally {
      vi.unstubAllGlobals()
    }
  })

  it('JSON/结构非法 → failure=invalid（与「没放文件」区分开）', async () => {
    const res = await loadPresetDirectoryDetailed('http://m/expressions.json', broken)
    expect(res.failure).toBe('invalid')
    expect(res.reason).toContain('Unexpected token')
  })

  it('校验失败（预设缺通道）也算 invalid，且带原始错误文案', async () => {
    const res = await loadPresetDirectoryDetailed('http://m/expressions.json', badShape)
    expect(res.directory).toBeNull()
    expect(res.failure).toBe('invalid')
    expect(res.reason).toContain('face/gesture')
  })

  it('成功后 failure=null 且返回目录（原 loadPresetDirectory 行为不变）', async () => {
    const loader = () => Promise.resolve({ presets: { happy: { face: 'h.exp3.json' } } })
    const res = await loadPresetDirectoryDetailed('http://m/expressions.json', loader)
    expect(res.failure).toBeNull()
    expect(res.reason).toBeNull()
    expect(Object.keys(res.directory!.presets)).toEqual(['happy'])
  })
})

describe('derivePresetsFromExpressionDefinitions（无 expressions.json 时的自动派生）', () => {
  it('表情名与 canonical 情绪同名 → 生成 face-only 预设', () => {
    const dir = derivePresetsFromExpressionDefinitions([
      { Name: 'happy', File: 'exp/happy.exp3.json' },
      { Name: 'Sad', File: 'exp/sad.exp3.json' },
    ])
    expect(dir!.presets).toEqual({
      happy: { face: 'exp/happy.exp3.json' },
      sad: { face: 'exp/sad.exp3.json' },
    })
  })

  it('别名与中文名同样命中（脸红→shy、laugh→happy）', () => {
    const dir = derivePresetsFromExpressionDefinitions([
      { Name: '脸红', File: 'exp/blush.exp3.json' },
      { Name: 'laugh', File: 'exp/laugh.exp3.json' },
    ])
    expect(Object.keys(dir!.presets).sort()).toEqual(['happy', 'shy'])
    expect(dir!.presets.shy!.face).toBe('exp/blush.exp3.json')
  })

  it('无情绪语义的名字（F01..F08）→ 派生为空（返回 null，不猜）', () => {
    expect(derivePresetsFromExpressionDefinitions([
      { Name: 'F01', File: 'expressions/F01.exp3.json' },
      { Name: 'F02', File: 'expressions/F02.exp3.json' },
    ])).toBeNull()
  })

  it('缺 Name/File 的条目跳过；重复 canonical 取先到者', () => {
    const dir = derivePresetsFromExpressionDefinitions([
      { Name: 'happy', File: '' },
      { Name: 'happy' },
      { Name: 'happy', File: 'first.exp3.json' },
      { Name: 'joyful', File: 'second.exp3.json' },
    ])
    expect(Object.keys(dir!.presets)).toEqual(['happy'])
    expect(dir!.presets.happy!.face).toBe('first.exp3.json')
  })

  it('空定义数组 → null（模型无表情）', () => {
    expect(derivePresetsFromExpressionDefinitions([])).toBeNull()
    expect(derivePresetsFromExpressionDefinitions(undefined)).toBeNull()
  })
})

// ── 2026-09-21：face 通道静默失败修复（llny 案）──
//
// 根因：模型 model3.json 的 FileReferences 未登记 Expressions →
// motionManager.expressionManager === undefined → 此前 faceManager?. 静默 no-op，
// 但 setPreset 仍 return true / emit action:'start' / 写 currentPresetId
// → 幂等早退把后续同情绪触发永久锁死（日志报成功、画面无变化）。
describe('face 通道不可用时的确定性失败（2026-09-21 修复）', () => {
  const FACE_ONLY_DIR = parsePresetDirectory({
    presets: { happy: { face: 'face_happy.exp3.json' } },
  })
  const FACE_AND_GESTURE_DIR = parsePresetDirectory({
    presets: { happy: { face: 'face_happy.exp3.json', gesture: 'g_happy.exp3.json' } },
  })

  /** 构建控制器：可指定模型是否声明 Expressions（即 expressionManager 是否存在） */
  function setupWith(
    directory: ParsedPresetDirectory,
    opts: { declaresExpressions: boolean; files?: Record<string, unknown> },
  ) {
    const fake = createFakeModel()
    if (!opts.declaresExpressions) {
      // 模拟 FileReferences 未登记 Expressions：manager 不存在
      ;(fake.model as unknown as { internalModel: { motionManager: { expressionManager: unknown } } })
        .internalModel.motionManager.expressionManager = undefined
    }
    const files = opts.files ?? {}
    const loader = vi.fn(async (url: string) => {
      const file = url.slice(url.lastIndexOf('/') + 1)
      if (!(file in files)) throw new Error(`HTTP 404: ${url}`)
      return files[file]
    })
    const events: Array<{ presetId: string; channel: string; action: string; reason?: string }> = []
    const controller = new DualExpressionController(fake.model, {
      directory,
      loader,
      now: () => 100,
      onEvent: (p) => { events.push({ ...p }) },
    })
    return { fake, controller, events, loader }
  }

  it('模型未声明 Expressions → 通道可用性 face=false（gesture 恒 true）', () => {
    const { controller } = setupWith(FACE_ONLY_DIR, { declaresExpressions: false })
    expect(controller.getChannelAvailability()).toEqual({ face: false, gesture: true })
    expect(controller.hasUsableChannel()).toBe(true) // gesture 通道仍在
  })

  it('模型声明了 Expressions → face 通道可用', () => {
    const { controller } = setupWith(FACE_ONLY_DIR, { declaresExpressions: true })
    expect(controller.getChannelAvailability().face).toBe(true)
  })

  it('face-only 预设 + 模型无 Expressions → setPreset 返回 false（不再假成功）', async () => {
    const { controller, events, loader } = setupWith(FACE_ONLY_DIR, {
      declaresExpressions: false,
      files: { 'face_happy.exp3.json': exp3([{ Id: 'ParamEyeSmile', Value: 1 }]) },
    })
    const ok = await controller.setPreset('happy')
    expect(ok).toBe(false)
    // 关键：不得写 currentPresetId —— 否则幂等早退会永久锁死后续尝试
    expect(controller.getCurrentPreset()).toBeNull()
    // 且必须上报 error（带原因），而不是悄悄 start
    expect(events).toContainEqual(expect.objectContaining({ channel: 'face', action: 'error' }))
    expect(events.some(e => e.action === 'start')).toBe(false)
    // 通道不可用 → 连文件都不该去加载
    expect(loader).not.toHaveBeenCalled()
  })

  it('失败后重试仍会真正尝试（未被幂等锁死）——这是本次修复的核心断言', async () => {
    const { controller, loader } = setupWith(FACE_ONLY_DIR, {
      declaresExpressions: false,
      files: { 'face_happy.exp3.json': exp3([{ Id: 'ParamEyeSmile', Value: 1 }]) },
    })
    await controller.setPreset('happy')
    await controller.setPreset('happy')
    await controller.setPreset('happy')
    // 每次都是真实尝试（返回 false 而非幂等 true），3 次都走到失败路径
    for (let i = 0; i < 3; i++) {
      expect(await controller.setPreset('happy')).toBe(false)
    }
    expect(controller.getCurrentPreset()).toBeNull()
    void loader
  })

  it('face 不可用但 gesture 可用 → setPreset 成功，且 currentPresetId 正常写入', async () => {
    const { controller, events } = setupWith(FACE_AND_GESTURE_DIR, {
      declaresExpressions: false,
      files: { 'g_happy.exp3.json': exp3([{ Id: 'ParamBodyAngleX', Value: 5 }]) },
    })
    const ok = await controller.setPreset('happy')
    expect(ok).toBe(true)                       // gesture 通道落地 → 整体成功
    expect(controller.getCurrentPreset()).toBe('happy')
    expect(events).toContainEqual(expect.objectContaining({ channel: 'face', action: 'error' }))
    expect(events).toContainEqual(expect.objectContaining({ channel: 'gesture', action: 'start' }))
  })

  it('双通道皆不可用（face 不可用且预设只有 face）→ 每次调用都返回 false，不写状态', async () => {
    const { controller } = setupWith(FACE_ONLY_DIR, { declaresExpressions: false })
    expect(await controller.setPreset('happy')).toBe(false)
    expect(controller.getCurrentPreset()).toBeNull()
    expect(await controller.setPreset('other-nonexistent')).toBe(false)
  })

  it('可用通道下 setPreset 行为不变（回归保护）', async () => {
    const { fake, controller, events } = setupWith(FACE_ONLY_DIR, {
      declaresExpressions: true,
      files: { 'face_happy.exp3.json': exp3([{ Id: 'ParamEyeSmile', Value: 1 }]) },
    })
    expect(await controller.setPreset('happy')).toBe(true)
    expect(fake.faceStartMotion).toHaveBeenCalledTimes(1)
    expect(controller.getCurrentPreset()).toBe('happy')
    expect(events).toContainEqual({ presetId: 'happy', channel: 'face', action: 'start' })
  })
})
