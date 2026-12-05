// tests/unit/live2d/param-policy.test.ts
// 「参数归谁管」判据（docs/Live2D标准参数参考.md 约束 1/5/7 + 模型文件结构）
import { describe, it, expect } from 'vitest'
import {
  checkParam,
  extractCurveIds,
  collectOverwriteIds,
  parseCdi3,
  normalizedToDelta,
  isCubism2Model,
  type OwnershipContext,
} from '@/live2d/param-policy'

const IDS = [
  'ParamAngleX', 'ParamAngleY', 'ParamEyeLOpen', 'ParamEyeROpen', 'ParamEyeLSmile', 'ParamMouthOpenY',
  'ParamMouthForm', 'ParamCheek', 'ParamHairFront', 'ParamHairSideL', 'ParamBustY', 'ParamBreath',
]
function ctx(over: Partial<OwnershipContext> = {}): OwnershipContext {
  return {
    cubism2: false,
    knownIds: new Set(IDS),
    eyeBlinkDeclared: false,
    lipSyncDeclared: false,
    motionSync: 'absent',
    motionCurveIds: new Set(),
    overwriteIds: new Set(),
    speaking: false,
    ...over,
  }
}
const refusal = (id: string, c: OwnershipContext) => {
  const v = checkParam(id, c)
  return v.ok ? null : v.code
}

describe('checkParam（禁写参数拒绝，附清楚原因）', () => {
  it('普通标准参数放行', () => {
    for (const id of ['ParamAngleX', 'ParamMouthForm', 'ParamCheek', 'ParamEyeLSmile', 'ParamBreath']) {
      expect(checkParam(id, ctx()), id).toEqual({ ok: true })
    }
  })

  it('头发 / 胸部物理参数一律拒绝（与 physics3.json 打架）', () => {
    for (const id of ['ParamHairFront', 'ParamHairSideL', 'ParamBustY']) {
      const v = checkParam(id, ctx())
      expect(v.ok).toBe(false)
      if (!v.ok) {
        expect(v.code).toBe('physics_owned')
        expect(v.reason).toContain('物理')
      }
    }
  })

  it('非法 id（含 @ / 空 / 超长 / 非字符串）：拒绝且不进入后续判定', () => {
    for (const id of ['Param@Angle', '', 'x'.repeat(65), 'Param Angle', 'Param/../X']) {
      expect(refusal(id, ctx()), JSON.stringify(id)).toBe('invalid_id')
    }
    expect(refusal(undefined as unknown as string, ctx())).toBe('invalid_id')
  })

  it('模型没有该参数：拒绝为 unknown_param（缺参数静默跳过的上游判据）', () => {
    expect(refusal('ParamArmLA', ctx())).toBe('unknown_param')
    // 参数表不可得（空集）时同样拒绝，而不是放行去碰库
    expect(refusal('ParamAngleX', ctx({ knownIds: new Set() }))).toBe('unknown_param')
  })

  it('声明 Groups.EyeBlink → 眼开闭归库自动眨眼，拒绝；未声明则放行', () => {
    expect(refusal('ParamEyeLOpen', ctx({ eyeBlinkDeclared: true }))).toBe('blink_owned')
    expect(refusal('ParamEyeROpen', ctx({ eyeBlinkDeclared: true }))).toBe('blink_owned')
    expect(refusal('ParamEyeLOpen', ctx({ eyeBlinkDeclared: false }))).toBeNull()
    // 笑眼不归眨眼管
    expect(refusal('ParamEyeLSmile', ctx({ eyeBlinkDeclared: true }))).toBeNull()
  })

  it('嘴开合有三个可能的主人：LipSync 组 / motionsync3.json / 动作曲线；另加「正在说话」', () => {
    expect(refusal('ParamMouthOpenY', ctx())).toBeNull()
    expect(refusal('ParamMouthOpenY', ctx({ lipSyncDeclared: true }))).toBe('lipsync_owned')
    expect(refusal('ParamMouthOpenY', ctx({ motionSync: 'present' }))).toBe('lipsync_owned')
    expect(refusal('ParamMouthOpenY', ctx({ motionSync: 'unknown' }))).toBe('probe_pending')
    expect(refusal('ParamMouthOpenY', ctx({ speaking: true }))).toBe('lipsync_owned')
    expect(refusal('ParamMouthOpenY', ctx({ motionCurveIds: new Set(['ParamMouthOpenY']) }))).toBe('motion_curve')
    // 嘴形（笑/怒）不是口型，不受这些规则约束
    expect(refusal('ParamMouthForm', ctx({ lipSyncDeclared: true, motionSync: 'present', speaking: true }))).toBeNull()
  })

  it('当前动作曲线含眼开闭 → 动作期间跳过该 id（即便模型未声明 EyeBlink）', () => {
    const c = ctx({ motionCurveIds: new Set(['ParamEyeLOpen']) })
    expect(refusal('ParamEyeLOpen', c)).toBe('motion_curve')
    expect(refusal('ParamEyeROpen', c)).toBeNull() // 只跳过曲线里出现的那个 id
  })

  it('当前表情对该参数 Blend=Overwrite → 避开', () => {
    expect(refusal('ParamMouthForm', ctx({ overwriteIds: new Set(['ParamMouthForm']) }))).toBe('expression_overwrite')
    expect(refusal('ParamCheek', ctx({ overwriteIds: new Set(['ParamMouthForm']) }))).toBeNull()
  })

  it('Cubism 2 模型：整体禁用（ID 体系不同），任何参数都拒绝', () => {
    expect(refusal('ParamAngleX', ctx({ cubism2: true }))).toBe('cubism2')
    expect(refusal('PARAM_ANGLE_X', ctx({ cubism2: true }))).toBe('cubism2')
  })
})

describe('extractCurveIds / collectOverwriteIds / parseCdi3', () => {
  it('extractCurveIds：framework 动作对象（_motionData.curves）取 Parameter 曲线 id', () => {
    const motion = {
      _motionData: {
        curves: [
          { type: 0, id: 'EyeBlink' }, // Model 目标
          { type: 1, id: 'ParamMouthOpenY' },
          { type: 1, id: 'ParamAngleX' },
          { type: 2, id: 'PartArmL' }, // 部件不透明度：不算参数
        ],
      },
    }
    const ids = extractCurveIds(motion)
    expect(ids.has('ParamMouthOpenY')).toBe(true)
    expect(ids.has('ParamAngleX')).toBe(true)
    expect(ids.has('PartArmL')).toBe(false)
    // Model 目标 EyeBlink = 动作烧入眨眼 → 眼开闭 id 视为被曲线占用
    expect(ids.has('ParamEyeLOpen') && ids.has('ParamEyeROpen')).toBe(true)
  })

  it('extractCurveIds：原始 motion3.json（Curves[{Target,Id}]）+ Model/LipSync 烧入口型', () => {
    const ids = extractCurveIds({
      Curves: [
        { Target: 'Model', Id: 'LipSync', Segments: [] },
        { Target: 'Parameter', Id: 'ParamEyeLOpen', Segments: [] },
      ],
    })
    expect(ids.has('ParamMouthOpenY')).toBe(true)
    expect(ids.has('ParamEyeLOpen')).toBe(true)
  })

  it('extractCurveIds：垃圾输入返回空集而不抛', () => {
    for (const bad of [null, undefined, 42, 'x', {}, { _motionData: null }, { Curves: 'no' }]) {
      expect(extractCurveIds(bad).size).toBe(0)
    }
  })

  it('collectOverwriteIds：只收 blendType=Overwrite(2)，Add/Multiply 不算', () => {
    const ids = collectOverwriteIds([
      { _parameters: [
        { parameterId: 'ParamMouthForm', blendType: 2 },
        { parameterId: 'ParamCheek', blendType: 0 },
        { parameterId: 'ParamEyeLOpen', blendType: 1 },
      ] },
      null,
      { _parameters: [{ parameterId: 'ParamBrowLY', blendType: 2 }] },
    ])
    expect([...ids].sort()).toEqual(['ParamBrowLY', 'ParamMouthForm'])
  })

  it('parseCdi3：Parameters[{Id,Name}] → id→可读名；缺文件/坏结构返回空表', () => {
    const m = parseCdi3({ Version: 3, Parameters: [{ Id: 'ParamAngleX', GroupId: 'g', Name: '角度 X' }, { Id: 'ParamCheek', Name: '' }, { Name: 'x' }] })
    expect(m.get('ParamAngleX')).toBe('角度 X')
    expect(m.has('ParamCheek')).toBe(false) // 空名不算
    expect(parseCdi3(null).size).toBe(0)
    expect(parseCdi3({ Parameters: 'no' }).size).toBe(0)
  })
})

describe('normalizedToDelta（按模型实际范围归一化，不写死 ±30）', () => {
  it('对称范围：± 半幅（头 ±45 的模型与 ±30 的模型同一个 v 得到不同角度）', () => {
    expect(normalizedToDelta(0.5, { min: -30, def: 0, max: 30 })).toBeCloseTo(15, 9)
    expect(normalizedToDelta(0.5, { min: -45, def: 0, max: 45 })).toBeCloseTo(22.5, 9)
    expect(normalizedToDelta(-1, { min: -10, def: 0, max: 10 })).toBeCloseTo(-10, 9)
  })

  it('非对称 / 单边范围：正向取 max-def、负向取 def-min（0..1 的笑眼可以打满）', () => {
    expect(normalizedToDelta(1, { min: 0, def: 0, max: 1 })).toBe(1)
    expect(normalizedToDelta(-1, { min: 0, def: 0, max: 1 })).toBe(0) // 无负向空间 → 不写
    expect(normalizedToDelta(1, { min: 0, def: 0.5, max: 2 })).toBeCloseTo(1.5, 9)
  })

  it('越界 / NaN 的 v 被钳制，不产生 NaN', () => {
    expect(normalizedToDelta(9, { min: -30, def: 0, max: 30 })).toBe(30)
    expect(normalizedToDelta(NaN, { min: -30, def: 0, max: 30 })).toBe(0)
  })
})

describe('isCubism2Model', () => {
  it('以 .model.json 结尾 / coreModel 缺 addParameterValueById 且有 setParamFloat → Cubism 2', () => {
    expect(isCubism2Model({ internalModel: { settings: { url: 'a/b.model.json' }, coreModel: {} } })).toBe(true)
    expect(isCubism2Model({ internalModel: { settings: {}, coreModel: { setParamFloat: () => {} } } })).toBe(true)
  })
  it('model3.json / 带 addParameterValueById → 不是', () => {
    expect(isCubism2Model({ internalModel: { settings: { url: 'a/b.model3.json' }, coreModel: { addParameterValueById: () => {} } } })).toBe(false)
    expect(isCubism2Model(null)).toBe(false)
  })
})
