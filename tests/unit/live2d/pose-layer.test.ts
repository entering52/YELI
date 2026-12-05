// tests/unit/live2d/pose-layer.test.ts
// 姿态层 + 状态层 + 参数直驱的挂载层（假模型）：
//   缺参数静默跳过 / 禁写参数拒绝 / 动作曲线占用 / Cubism2 整体禁用 / 钳制与自动释放
import { describe, it, expect, beforeEach, vi } from 'vitest'
import { mockExists } from '../../mocks/tauri-fs'
import { PoseLayer, getPoseLayer, getParameterCatalogForReply, type PoseModelLike } from '@/live2d/pose-layer'
import { InteractionMotionController } from '@/live2d/interaction-motion'
import type { Live2DModel } from 'pixi-live2d-display/cubism4'
import { registerExpressionSource } from '@/live2d/pose-context'
import { setPosture, noteTaskStatus, touchActivity, resetPostureStore } from '@/live2d/posture-store'

type Range = [number, number, number] // [min, def, max]
const STD: Record<string, Range> = {
  ParamAngleX: [-30, 0, 30], ParamAngleY: [-30, 0, 30], ParamAngleZ: [-30, 0, 30],
  ParamBodyAngleY: [-10, 0, 10], ParamBodyAngleZ: [-10, 0, 10], ParamBreath: [0, 0, 1],
  ParamBrowLY: [-1, 0, 1], ParamBrowRY: [-1, 0, 1], ParamMouthForm: [-1, 0, 1], ParamMouthOpenY: [0, 0, 1],
  ParamEyeLOpen: [0, 1, 1], ParamEyeROpen: [0, 1, 1], ParamEyeLSmile: [0, 0, 1], ParamEyeRSmile: [0, 0, 1],
  ParamCheek: [0, 0, 1], ParamHairFront: [-1, 0, 1], ParamBustY: [-1, 0, 1],
}

interface FakeOpts {
  params?: Record<string, Range>
  eyeBlinkIds?: string[]
  lipSyncIds?: string[]
  url?: string
  cdi?: unknown
  motionSyncFile?: boolean
  cubism2?: boolean
}

function fakeModel(opts: FakeOpts = {}) {
  const params = opts.params ?? STD
  const ids = Object.keys(params)
  const writes: Array<{ id: string; value: number; weight?: number }> = []
  const indexCalls: string[] = []
  const handlers: Record<string, Array<(...a: unknown[]) => void>> = {}
  const motionGroups: Record<string, unknown[]> = {}
  const url = opts.url ?? 'http://host/models/a/a.model3.json'
  const coreModel = opts.cubism2
    ? { setParamFloat: () => {} }
    : {
        _parameterIds: ids,
        getParameterCount: () => ids.length,
        getParameterMinimumValue: (i: number) => params[ids[i]][0],
        getParameterDefaultValue: (i: number) => params[ids[i]][1],
        getParameterMaximumValue: (i: number) => params[ids[i]][2],
        getParameterIndex: (id: string) => { indexCalls.push(id); return ids.indexOf(id) },
        addParameterValueById: (id: string, value: number, weight?: number) => { writes.push({ id, value, weight }) },
      }
  const internalModel = {
    coreModel,
    eyeBlinkIds: opts.eyeBlinkIds ?? [],
    lipSyncIds: opts.lipSyncIds ?? [],
    settings: {
      url: opts.cubism2 ? 'http://host/models/a/a.model.json' : url,
      json: {
        Groups: opts.lipSyncIds?.length ? [{ Target: 'Parameter', Name: 'LipSync', Ids: opts.lipSyncIds }] : [],
        FileReferences: opts.cdi ? { DisplayInfo: 'a.cdi3.json' } : {},
      },
    },
    motionManager: {
      motionGroups,
      on: (ev: string, fn: (...a: unknown[]) => void) => { (handlers[ev] ??= []).push(fn) },
      off: (ev: string, fn: (...a: unknown[]) => void) => { handlers[ev] = (handlers[ev] ?? []).filter((f) => f !== fn) },
    },
  }
  const model = { internalModel } as unknown as PoseModelLike
  const fetcher = async (u: string): Promise<unknown | null> => {
    if (u.endsWith('a.cdi3.json')) return opts.cdi ?? null
    if (u.endsWith('a.motionsync3.json')) return opts.motionSyncFile ? {} : null
    return null
  }
  return {
    model, writes, indexCalls, motionGroups,
    fetcher,
    emit: (ev: string, ...a: unknown[]) => (handlers[ev] ?? []).forEach((f) => f(...a)),
    handlerCount: (ev: string) => (handlers[ev] ?? []).length,
    frames: (layer: PoseLayer, n: number, state: 'idle' | 'speaking' | 'thinking' = 'idle', dt = 16.7) => {
      for (let i = 0; i < n; i++) layer.apply(dt, state)
    },
    last: (id: string) => [...writes].reverse().find((w) => w.id === id)?.value,
    idsWritten: () => new Set(writes.map((w) => w.id)),
  }
}

const motionWith = (...curveIds: string[]) => ({ _motionData: { curves: curveIds.map((id) => ({ type: 1, id })) } })

beforeEach(() => resetPostureStore())

describe('姿态层可选资源探测', () => {
  it('asset motionsync3.json 确认缺失时不发起 fetch', async () => {
    mockExists.mockResolvedValue(false)
    const fetchSpy = vi.fn()
    vi.stubGlobal('fetch', fetchSpy)
    const f = fakeModel({ url: 'http://asset.localhost/C:/Users/Test/AppData/Roaming/com.fg.yeli/models/My%20Model/a.model3.json' })
    const layer = new PoseLayer(f.model)
    try {
      await layer.whenReady()
      expect(mockExists).toHaveBeenCalledWith('C:/Users/Test/AppData/Roaming/com.fg.yeli/models/My Model/a.motionsync3.json')
      expect(fetchSpy).not.toHaveBeenCalled()
    } finally {
      layer.destroy()
      vi.unstubAllGlobals()
    }
  })
})

describe('姿态层：缺参数静默跳过 / 永不写物理参数 / 幅度小', () => {
  it('模型只有 ParamAngleY/Z：只写这两个，缺的不报错，也不去碰库的 getParameterIndex（它对未知 id 有副作用）', async () => {
    const f = fakeModel({ params: { ParamAngleY: STD.ParamAngleY, ParamAngleZ: STD.ParamAngleZ } })
    const layer = new PoseLayer(f.model, { fetcher: f.fetcher })
    await layer.whenReady()
    setPosture({ valence: 0.9, arousal: 0.9, intimacy: 0.95, energy: 0.2 })
    expect(() => f.frames(layer, 400)).not.toThrow()
    expect([...f.idsWritten()].every((id) => id === 'ParamAngleY' || id === 'ParamAngleZ')).toBe(true)
    expect(f.writes.length).toBeGreaterThan(0)
    expect(f.indexCalls).toEqual([])
  })

  it('低落心境：头部下压（ParamAngleY 负偏移），幅度 ≤ 范围的 22%（不是 ±30 写死也不会大动作）', async () => {
    const f = fakeModel()
    const layer = new PoseLayer(f.model, { fetcher: f.fetcher })
    await layer.whenReady()
    setPosture({ valence: -0.9, arousal: 0.1, intimacy: 0.5, energy: 0.5 })
    f.frames(layer, 600)
    const pitch = f.last('ParamAngleY')!
    expect(pitch).toBeLessThan(-0.5)
    expect(Math.abs(pitch)).toBeLessThanOrEqual(0.22 * 30 + 1e-6)
  })

  it('范围按模型实际 min/max：头 ±45 的模型同一心境下偏移更大', async () => {
    const wide = fakeModel({ params: { ...STD, ParamAngleY: [-45, 0, 45] } })
    const norm = fakeModel()
    for (const f of [wide, norm]) {
      const layer = new PoseLayer(f.model, { fetcher: f.fetcher })
      await layer.whenReady()
      setPosture({ valence: -0.9, arousal: 0.1, intimacy: 0.5, energy: 0.5 })
      f.frames(layer, 600)
    }
    expect(Math.abs(wide.last('ParamAngleY')!)).toBeGreaterThan(Math.abs(norm.last('ParamAngleY')!) * 1.3)
  })

  it('头发 / 胸部参数、嘴开合从不被姿态层写入（任何心境 / 活动 / 说话态）', async () => {
    const f = fakeModel()
    const layer = new PoseLayer(f.model, { fetcher: f.fetcher })
    await layer.whenReady()
    for (const p of [
      { valence: 0.9, arousal: 0.9, intimacy: 0.9, energy: 0.9 },
      { valence: -0.9, arousal: 0.0, intimacy: 0.1, energy: 0.05 },
    ]) {
      setPosture(p)
      f.frames(layer, 300, 'idle')
      f.frames(layer, 300, 'speaking')
      f.frames(layer, 300, 'thinking')
    }
    const written = f.idsWritten()
    expect(written.has('ParamHairFront')).toBe(false)
    expect(written.has('ParamBustY')).toBe(false)
    expect(written.has('ParamMouthOpenY')).toBe(false)
  })

  it('输出平滑：目标阶跃时相邻帧写入差很小（无瞬移）', async () => {
    const f = fakeModel()
    const layer = new PoseLayer(f.model, { fetcher: f.fetcher })
    await layer.whenReady()
    setPosture({ valence: 0.1, arousal: 0.3, intimacy: 0.5, energy: 0.8 })
    f.frames(layer, 120)
    f.writes.length = 0
    setPosture({ valence: -0.9, arousal: 0.3, intimacy: 0.5, energy: 0.8 })
    const series: number[] = []
    for (let i = 0; i < 200; i++) { layer.apply(16.7, 'idle'); series.push(f.last('ParamAngleY') ?? 0) }
    for (let i = 1; i < series.length; i++) expect(Math.abs(series[i] - series[i - 1])).toBeLessThan(0.15)
  })

  it('所有写入值有限（NaN 载荷 / 极端 dt 不污染核心参数）', async () => {
    const f = fakeModel()
    const layer = new PoseLayer(f.model, { fetcher: f.fetcher })
    await layer.whenReady()
    setPosture({ valence: NaN, arousal: NaN, intimacy: NaN, energy: NaN })
    layer.apply(NaN, 'idle')
    layer.apply(1e9, 'idle')
    layer.apply(-5, 'speaking')
    f.frames(layer, 50)
    expect(f.writes.every((w) => Number.isFinite(w.value))).toBe(true)
  })
})

describe('状态层：thinking / speaking / busy / sleepy', () => {
  it('长时间空闲（10 分钟无活动）→ sleepy：头低垂 + 身体下沉；有活动则不犯困', async () => {
    let wall = 1_000_000
    const f = fakeModel()
    const layer = new PoseLayer(f.model, { fetcher: f.fetcher, wallNow: () => wall })
    await layer.whenReady()
    touchActivity(wall)
    f.frames(layer, 400)
    const awake = f.last('ParamAngleY') ?? 0
    wall += 11 * 60_000
    f.frames(layer, 400)
    expect(f.last('ParamAngleY')!).toBeLessThan(awake - 0.5)
    expect(f.last('ParamBodyAngleY')!).toBeLessThan(-0.3)
  })

  it('精力极低 → sleepy；委托任务进行中 → 不犯困（busy 压过 sleepy）', async () => {
    const f = fakeModel()
    const layer = new PoseLayer(f.model, { fetcher: f.fetcher })
    await layer.whenReady()
    setPosture({ valence: 0, arousal: 0.3, intimacy: 0.5, energy: 0.05 })
    f.frames(layer, 500)
    const sleepy = f.last('ParamAngleY')!
    expect(sleepy).toBeLessThan(-0.5)
    noteTaskStatus('t1', 'started', Date.now())
    f.frames(layer, 500)
    expect(f.last('ParamAngleY')!).toBeGreaterThan(sleepy + 0.3)
    expect(layer.isBusy()).toBe(true)
  })

  it('speaking：身体轻摆（ParamBodyAngleZ 随时间变号）；嘴开合不写', async () => {
    const f = fakeModel()
    const layer = new PoseLayer(f.model, { fetcher: f.fetcher })
    await layer.whenReady()
    f.frames(layer, 300, 'speaking')
    const zs = f.writes.filter((w) => w.id === 'ParamBodyAngleZ').map((w) => w.value)
    expect(Math.max(...zs)).toBeGreaterThan(0.05)
    expect(Math.min(...zs)).toBeLessThan(-0.05)
    expect(f.idsWritten().has('ParamMouthOpenY')).toBe(false)
  })
})

describe('动作曲线 / 表情 Overwrite 的参数归属', () => {
  it('EyeBlink 组已声明：眼开闭永不被写（即使 sleepy）；未声明才用于眼睑下垂', async () => {
    setPosture({ valence: 0, arousal: 0.3, intimacy: 0.5, energy: 0.05 })
    const owned = fakeModel({ eyeBlinkIds: ['ParamEyeLOpen', 'ParamEyeROpen'] })
    const l1 = new PoseLayer(owned.model, { fetcher: owned.fetcher })
    await l1.whenReady()
    owned.frames(l1, 400)
    expect(owned.idsWritten().has('ParamEyeLOpen')).toBe(false)
    expect(owned.idsWritten().has('ParamEyeROpen')).toBe(false)

    const free = fakeModel({ eyeBlinkIds: [] })
    const l2 = new PoseLayer(free.model, { fetcher: free.fetcher })
    await l2.whenReady()
    free.frames(l2, 400)
    expect(free.last('ParamEyeLOpen')!).toBeLessThan(-0.1) // 叠加负偏移 = 眼睑下垂
  })

  it('动作曲线含 ParamEyeLOpen：该动作期间姿态层跳过它（右眼不受影响），动作结束后恢复', async () => {
    setPosture({ valence: 0, arousal: 0.3, intimacy: 0.5, energy: 0.05 })
    const f = fakeModel({ eyeBlinkIds: [] })
    const layer = new PoseLayer(f.model, { fetcher: f.fetcher })
    await layer.whenReady()
    f.motionGroups.Idle = [motionWith('ParamEyeLOpen', 'ParamAngleX')]
    f.emit('motionStart', 'Idle', 0)
    f.writes.length = 0
    f.frames(layer, 400)
    expect(f.idsWritten().has('ParamEyeLOpen')).toBe(false)
    expect(f.idsWritten().has('ParamEyeROpen')).toBe(true)
    f.emit('motionFinish')
    f.writes.length = 0
    f.frames(layer, 40)
    expect(f.idsWritten().has('ParamEyeLOpen')).toBe(true)
  })

  it('表情对 ParamMouthForm 用 Overwrite：姿态层避开它，其它通道照常', async () => {
    const f = fakeModel()
    registerExpressionSource(f.model, () => [{ _parameters: [{ parameterId: 'ParamMouthForm', blendType: 2 }] }])
    const layer = new PoseLayer(f.model, { fetcher: f.fetcher })
    await layer.whenReady()
    setPosture({ valence: 0.9, arousal: 0.5, intimacy: 0.5, energy: 0.8 })
    f.frames(layer, 300)
    expect(f.idsWritten().has('ParamMouthForm')).toBe(false)
    expect(f.idsWritten().has('ParamBrowLY')).toBe(true)
  })
})

describe('参数直驱 drive（live2d_act parameter）', () => {
  it('正常下发：钳制 value/duration、按实际范围折算、写入走 addParameterValueById（叠加，不覆盖）', async () => {
    const f = fakeModel()
    const layer = new PoseLayer(f.model, { fetcher: f.fetcher })
    await layer.whenReady()
    const r = layer.drive({ id: 'ParamAngleX', value: 9, durationMs: 99_999 })
    expect(r).toMatchObject({ ok: true, value: 1, durationMs: 10_000 })
    f.writes.length = 0
    f.frames(layer, 3, 'idle', 5000) // 推进到保持段
    const w = f.writes.filter((x) => x.id === 'ParamAngleX')
    expect(w.length).toBeGreaterThan(0)
    expect(Math.max(...w.map((x) => x.value))).toBeLessThanOrEqual(30 + 1e-6)
    expect(w.every((x) => x.weight === undefined || x.weight === 1)).toBe(true)
  })

  it('自动释放：到时间后不再写入该参数；整个过程缓入缓出', async () => {
    const f = fakeModel()
    const layer = new PoseLayer(f.model, { fetcher: f.fetcher })
    await layer.whenReady()
    layer.drive({ id: 'ParamAngleX', value: 1, durationMs: 1000 })
    const series: number[] = []
    for (let i = 0; i < 70; i++) {
      const before = f.writes.length
      layer.apply(16.7, 'idle')
      series.push(f.writes.slice(before).filter((x) => x.id === 'ParamAngleX').reduce((a, x) => a + x.value, 0))
    }
    expect(series[0]).toBeLessThan(2) // 缓入：第一帧远小于满幅
    expect(Math.max(...series)).toBeGreaterThan(25)
    for (let i = 1; i < series.length; i++) expect(Math.abs(series[i] - series[i - 1])).toBeLessThan(8) // 无阶跃
    expect(series.slice(-3).every((v) => v === 0)).toBe(true) // 1.17s > 1s：已释放
    expect(layer.isDriving('ParamAngleX')).toBe(false)
  })

  it('禁写参数拒绝并说明原因：头发 / 胸部 / 非法 id / 模型没有的参数', async () => {
    const f = fakeModel()
    const layer = new PoseLayer(f.model, { fetcher: f.fetcher })
    await layer.whenReady()
    const cases: Array<[string, string]> = [
      ['ParamHairFront', 'physics_owned'],
      ['ParamBustY', 'physics_owned'],
      ['Param@X', 'invalid_id'],
      ['ParamArmLA', 'unknown_param'],
    ]
    for (const [id, code] of cases) {
      const r = layer.drive({ id, value: 0.5, durationMs: 1000 })
      expect(r.ok, id).toBe(false)
      if (!r.ok) { expect(r.code).toBe(code); expect(r.reason.length).toBeGreaterThan(3) }
    }
    expect(f.writes.length).toBe(0)
  })

  it('EyeBlink 声明 → 眼开闭拒绝；LipSync 声明 → 嘴开合拒绝', async () => {
    const f = fakeModel({ eyeBlinkIds: ['ParamEyeLOpen', 'ParamEyeROpen'], lipSyncIds: ['ParamMouthOpenY'] })
    const layer = new PoseLayer(f.model, { fetcher: f.fetcher })
    await layer.whenReady()
    const eye = layer.drive({ id: 'ParamEyeLOpen', value: -1, durationMs: 1000 })
    const mouth = layer.drive({ id: 'ParamMouthOpenY', value: 1, durationMs: 1000 })
    expect(eye).toMatchObject({ ok: false, code: 'blink_owned' })
    expect(mouth).toMatchObject({ ok: false, code: 'lipsync_owned' })
  })

  it('motionsync3.json 存在 → 嘴开合拒绝；探测未完成前保守拒绝（probe_pending）；不存在 → 放行', async () => {
    const present = fakeModel({ motionSyncFile: true })
    const l1 = new PoseLayer(present.model, { fetcher: present.fetcher })
    expect(l1.drive({ id: 'ParamMouthOpenY', value: 1, durationMs: 1000 })).toMatchObject({ ok: false, code: 'probe_pending' })
    await l1.whenReady()
    expect(l1.drive({ id: 'ParamMouthOpenY', value: 1, durationMs: 1000 })).toMatchObject({ ok: false, code: 'lipsync_owned' })

    const absent = fakeModel({ motionSyncFile: false })
    const l2 = new PoseLayer(absent.model, { fetcher: absent.fetcher })
    await l2.whenReady()
    expect(l2.drive({ id: 'ParamMouthOpenY', value: 1, durationMs: 1000 }).ok).toBe(true)
  })

  it('动作曲线含 ParamMouthOpenY / ParamEyeLOpen：该动作期间拒绝（motion_curve），结束后放行', async () => {
    const f = fakeModel()
    const layer = new PoseLayer(f.model, { fetcher: f.fetcher })
    await layer.whenReady()
    f.motionGroups.Talk = [motionWith('ParamMouthOpenY', 'ParamEyeLOpen')]
    f.emit('motionStart', 'Talk', 0)
    expect(layer.drive({ id: 'ParamMouthOpenY', value: 1, durationMs: 1000 })).toMatchObject({ ok: false, code: 'motion_curve' })
    expect(layer.drive({ id: 'ParamEyeLOpen', value: -1, durationMs: 1000 })).toMatchObject({ ok: false, code: 'motion_curve' })
    expect(layer.drive({ id: 'ParamEyeROpen', value: -1, durationMs: 1000 }).ok).toBe(true)
    f.emit('motionFinish')
    expect(layer.drive({ id: 'ParamMouthOpenY', value: 1, durationMs: 1000 }).ok).toBe(true)
  })

  it('说话期间（lipsync 在写嘴）拒绝 ParamMouthOpenY', async () => {
    const f = fakeModel()
    const layer = new PoseLayer(f.model, { fetcher: f.fetcher })
    await layer.whenReady()
    layer.apply(16.7, 'speaking')
    expect(layer.drive({ id: 'ParamMouthOpenY', value: 1, durationMs: 1000 })).toMatchObject({ ok: false, code: 'lipsync_owned' })
  })

  it('直驱中的参数，姿态层不再对同一 id 叠加（避免双写）', async () => {
    const f = fakeModel()
    const layer = new PoseLayer(f.model, { fetcher: f.fetcher })
    await layer.whenReady()
    setPosture({ valence: -0.9, arousal: 0.1, intimacy: 0.5, energy: 0.5 })
    f.frames(layer, 200)
    layer.drive({ id: 'ParamAngleY', value: 1, durationMs: 5000 })
    f.writes.length = 0
    f.frames(layer, 1, 'idle', 3000)
    expect(f.writes.filter((w) => w.id === 'ParamAngleY').length).toBe(1) // 只有直驱那一笔
  })
})

describe('Cubism 2 模型：姿态层整体禁用', () => {
  it('不写任何参数、drive 拒绝为 cubism2、无目录', async () => {
    const f = fakeModel({ cubism2: true })
    const layer = new PoseLayer(f.model, { fetcher: f.fetcher })
    await layer.whenReady()
    expect(layer.isDisabled()).toBe(true)
    setPosture({ valence: 0.9, arousal: 0.9, intimacy: 0.9, energy: 0.9 })
    f.frames(layer, 200)
    expect(f.writes.length).toBe(0)
    expect(layer.drive({ id: 'PARAM_ANGLE_X', value: 1, durationMs: 1000 })).toMatchObject({ ok: false, code: 'cubism2' })
    expect(layer.getCatalog()).toBeNull()
  })
})

describe('目录（live2d_act list 的参数清单）', () => {
  it('可读名来自 .cdi3.json；无 cdi 时退回 id；被禁参数列入 blocked 并带原因', async () => {
    const f = fakeModel({
      eyeBlinkIds: ['ParamEyeLOpen', 'ParamEyeROpen'],
      cdi: { Version: 3, Parameters: [{ Id: 'ParamAngleX', Name: '角度 X' }] },
    })
    const layer = new PoseLayer(f.model, { fetcher: f.fetcher })
    await layer.whenReady()
    const cat = layer.getCatalog()!
    const ax = cat.parameters.find((p) => p.id === 'ParamAngleX')!
    expect(ax).toMatchObject({ id: 'ParamAngleX', name: '角度 X', min: -30, max: 30 })
    expect(cat.parameters.find((p) => p.id === 'ParamCheek')!.name).toBeUndefined() // 无 cdi 名 → 只有 id
    expect(cat.parameters.some((p) => p.id === 'ParamHairFront')).toBe(false)
    expect(cat.parameters.some((p) => p.id === 'ParamEyeLOpen')).toBe(false)
    expect(cat.blocked.find((b) => b.id === 'ParamHairFront')?.reason).toContain('物理')
    expect(cat.blocked.find((b) => b.id === 'ParamEyeLOpen')?.reason).toContain('眨眼')
  })
})

describe('InteractionMotionController 集成（同一挂载点 updateFocus）', () => {
  /** 在 fakeModel 上补 updateFocus / 时钟，模拟库每帧调用 */
  function mounted(opts: FakeOpts = {}) {
    const f = fakeModel(opts)
    const internal = f.model.internalModel as Record<string, unknown>
    let focus = 0
    internal.updateFocus = () => { focus++ }
    internal.deltaTime = 16.7
    internal.elapsedTime = 0
    const controller = new InteractionMotionController(f.model as unknown as Live2DModel)
    const tick = (n = 1) => {
      for (let i = 0; i < n; i++) {
        internal.elapsedTime = (internal.elapsedTime as number) + 16.7
        ;(internal.updateFocus as () => void)()
      }
    }
    return { ...f, controller, tick, focusCalls: () => focus }
  }

  it('姿态层与头/身微动同一帧写入：库 updateFocus 照跑，低落心境 → ParamAngleY 负偏移（叠加，weight=1）', () => {
    const m = mounted()
    setPosture({ valence: -0.9, arousal: 0.1, intimacy: 0.5, energy: 0.5 })
    m.tick(700)
    expect(m.focusCalls()).toBe(700)
    expect(m.controller.getPoseLayer()).not.toBeNull()
    const poseWrites = m.writes.filter((w) => w.id === 'ParamAngleY' && w.weight === 1)
    expect(poseWrites.length).toBeGreaterThan(0)
    expect(poseWrites[poseWrites.length - 1].value).toBeLessThan(-0.5)
    // 既有微动照常（低权重）
    expect(m.writes.some((w) => w.id === 'ParamAngleX' && w.weight !== undefined && w.weight < 1)).toBe(true)
  })

  it('经模型可找到姿态层（getPoseLayer / 目录应答片段），destroy 后不再可达', async () => {
    const m = mounted({ cdi: { Parameters: [{ Id: 'ParamAngleX', Name: '角度 X' }] } })
    const layer = getPoseLayer(m.model)
    expect(layer).toBe(m.controller.getPoseLayer())
    await layer!.whenReady()
    const frag = getParameterCatalogForReply(m.model)
    expect(frag.parameters?.some((p) => p.id === 'ParamAngleX')).toBe(true)
    expect(frag.blocked?.some((b) => b.id === 'ParamHairFront')).toBe(true)
    m.controller.destroy()
    expect(getPoseLayer(m.model)).toBeNull()
    expect(getParameterCatalogForReply(m.model)).toEqual({})
    expect(getParameterCatalogForReply(null)).toEqual({})
  }, 20_000) // 实测 4585ms 贴着默认 5000ms 超时线（全量并行跑时曾超时过一次，隔离重跑通过）：给足余量，避免偏发红灯

  it('busy（委托任务运行中）且空闲 → 复用既有 work 专注姿态（低头）；说话时不被 work 压住摆动', () => {
    const m = mounted()
    noteTaskStatus('task-1', 'started', Date.now())
    m.tick(400)
    const pitchBusy = [...m.writes].reverse().find((w) => w.id === 'ParamAngleY' && w.weight !== undefined && w.weight < 1)!.value
    expect(pitchBusy).toBeLessThan(-1) // work 姿态 pitch≈-8 → ×0.35 ≈ -2.8
    m.controller.setState('speaking')
    m.writes.length = 0
    m.tick(400)
    const yaw = m.writes.filter((w) => w.id === 'ParamAngleX').map((w) => w.value)
    expect(Math.max(...yaw) - Math.min(...yaw)).toBeGreaterThan(1) // speaking 的 yaw 摆动仍在
  })

  it('模型无姿态元数据（精简替身）→ 姿态层惰性：不写任何姿态参数，也不抛', () => {
    const calls: string[] = []
    const internal = {
      deltaTime: 16.7, elapsedTime: 0, eyeBlinkIds: ['ParamEyeLOpen'],
      coreModel: { addParameterValueById: (id: string) => { calls.push(id) } },
      updateFocus: () => {},
    }
    const controller = new InteractionMotionController({ internalModel: internal } as unknown as Live2DModel)
    expect(() => { for (let i = 0; i < 100; i++) { internal.elapsedTime += 16.7; internal.updateFocus() } }).not.toThrow()
    expect(calls.every((id) => ['ParamAngleX', 'ParamAngleY', 'ParamAngleZ', 'ParamBodyAngleX', 'ParamEyeBallX', 'ParamEyeBallY'].includes(id))).toBe(true)
    controller.destroy()
  })

  it('既有眨眼兜底（模型无 EyeBlink 组）在动作曲线烧入该眼参数时同样让位', () => {
    const m = mounted({ eyeBlinkIds: [] })
    m.motionGroups.Idle = [motionWith('ParamEyeLOpen')]
    m.emit('motionStart', 'Idle', 0)
    m.controller.beginAttention() // 触发注意力眨眼意图
    m.tick(10)
    // 既有兜底写的是无 weight 的 -blink；曲线占用的 L 眼不再被它写
    expect(m.writes.some((w) => w.id === 'ParamEyeLOpen' && w.weight === undefined)).toBe(false)
    expect(m.writes.some((w) => w.id === 'ParamEyeROpen' && w.weight === undefined)).toBe(true)
  })
})

describe('生命周期', () => {
  it('destroy 解绑 motionManager 事件并清空直驱，之后 apply/drive 不再写', async () => {
    const f = fakeModel()
    const layer = new PoseLayer(f.model, { fetcher: f.fetcher })
    await layer.whenReady()
    expect(f.handlerCount('motionStart')).toBe(1)
    layer.drive({ id: 'ParamAngleX', value: 1, durationMs: 5000 })
    layer.destroy()
    expect(f.handlerCount('motionStart')).toBe(0)
    expect(f.handlerCount('motionFinish')).toBe(0)
    f.writes.length = 0
    f.frames(layer, 30)
    expect(f.writes.length).toBe(0)
    expect(layer.drive({ id: 'ParamAngleX', value: 1, durationMs: 1000 }).ok).toBe(false)
  })
})
