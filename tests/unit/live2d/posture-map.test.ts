// tests/unit/live2d/posture-map.test.ts
// 姿态层映射纯函数（docs/Live2D标准参数参考.md 约束 4/幅度小）：
//   心境 valence/arousal + 亲密度 + 精力 → 归一化通道目标；活动叠加；指数平滑。
import { describe, it, expect } from 'vitest'
import {
  NEUTRAL_POSTURE,
  CHANNEL_CAPS,
  mapPosture,
  mapActivity,
  composeTargets,
  resolveActivity,
  easeToward,
  breathValue,
  type PostureInput,
  type PoseTargets,
} from '@/live2d/posture-map'

const at = (p: Partial<PostureInput>): PostureInput => ({ ...NEUTRAL_POSTURE, ...p })

describe('mapPosture（心境 → 通道目标）', () => {
  it('中性心境（后端默认基线）→ 各通道近零：不改变作者的静止姿态', () => {
    const t = mapPosture(NEUTRAL_POSTURE)
    for (const k of ['headPitch', 'headTilt', 'bodyLean', 'brow', 'mouthForm', 'eyeSmile', 'cheek', 'eyeOpen', 'bodySway'] as const) {
      expect(Math.abs(t[k]), k).toBeLessThan(0.05)
    }
  })

  it('低落：头略低、身体塌、眉嘴下垂；呼吸更慢更浅', () => {
    const base = mapPosture(NEUTRAL_POSTURE)
    const sad = mapPosture(at({ valence: -0.7, arousal: 0.1, energy: 0.5 }))
    expect(sad.headPitch).toBeLessThan(-0.1)
    expect(sad.bodyLean).toBeLessThan(-0.1)
    expect(sad.brow).toBeLessThan(-0.1)
    expect(sad.mouthForm).toBeLessThan(-0.1)
    expect(sad.breathHz).toBeLessThan(base.breathHz)
    expect(sad.breathAmp).toBeLessThan(base.breathAmp)
    expect(sad.eyeSmile).toBe(0)
  })

  it('高唤醒：更有活力（身体摆动更大、呼吸更快更深）', () => {
    const calm = mapPosture(at({ arousal: 0.2 }))
    const lively = mapPosture(at({ arousal: 0.9 }))
    expect(lively.bodySway).toBeGreaterThan(calm.bodySway)
    expect(lively.breathHz).toBeGreaterThan(calm.breathHz)
    expect(lively.breathAmp).toBeGreaterThan(calm.breathAmp)
  })

  it('愉悦：嘴角上扬、笑眼、挑眉；高亲密度：歪头 + 脸颊泛红', () => {
    const happy = mapPosture(at({ valence: 0.8, intimacy: 0.9 }))
    expect(happy.mouthForm).toBeGreaterThan(0.2)
    expect(happy.eyeSmile).toBeGreaterThan(0.2)
    expect(happy.brow).toBeGreaterThan(0)
    expect(happy.headTilt).toBeGreaterThan(0.1)
    expect(happy.cheek).toBeGreaterThan(0.1)
    // 生疏：不脸红
    expect(mapPosture(at({ intimacy: 0.1 })).cheek).toBe(0)
  })

  it('所有通道有界（单边通道 ≥0，双边 ∈ [-1,1]，呼吸频率落在安全带）；极端/NaN 输入不外泄', () => {
    const extremes: PostureInput[] = [
      { valence: 99, arousal: 99, intimacy: 99, energy: 99 },
      { valence: -99, arousal: -99, intimacy: -99, energy: -99 },
      { valence: NaN, arousal: NaN, intimacy: NaN, energy: NaN },
    ]
    for (const input of extremes) {
      const t = mapPosture(input)
      for (const [k, v] of Object.entries(t)) expect(Number.isFinite(v), `${k}=${v}`).toBe(true)
      expect(t.eyeSmile).toBeGreaterThanOrEqual(0)
      expect(t.cheek).toBeGreaterThanOrEqual(0)
      expect(t.eyeOpen).toBeLessThanOrEqual(0)
      for (const k of ['headPitch', 'headTilt', 'bodyLean', 'brow', 'mouthForm'] as const) {
        expect(Math.abs(t[k])).toBeLessThanOrEqual(1)
      }
      expect(t.breathHz).toBeGreaterThanOrEqual(0.12)
      expect(t.breathHz).toBeLessThanOrEqual(0.38)
    }
  })

  it('幅度上限很小：任一通道满幅也只占参数范围的一小部分（≤0.6）', () => {
    for (const [ch, cap] of Object.entries(CHANNEL_CAPS)) expect(cap, ch).toBeLessThanOrEqual(0.6)
  })
})

describe('mapActivity / composeTargets / resolveActivity（状态层）', () => {
  const base = mapPosture(NEUTRAL_POSTURE)

  it('sleepy：低头歪头、身体下沉、眼睑下垂、呼吸变慢', () => {
    const t = composeTargets(base, mapActivity('sleepy'))
    expect(t.headPitch).toBeLessThan(-0.3)
    expect(t.bodyLean).toBeLessThan(-0.3)
    expect(t.eyeOpen).toBeLessThan(-0.3)
    expect(t.breathHz).toBeLessThan(base.breathHz)
  })

  it('speaking：只叠加身体轻摆（嘴型留给 lipsync，不产生嘴开合通道）', () => {
    const o = mapActivity('speaking')
    expect(o.bodySway).toBeGreaterThan(0)
    expect(Object.keys(o).some((k) => k.toLowerCase().includes('mouthopen'))).toBe(false)
  })

  it('thinking：挑眉；busy / none：无叠加（busy 由既有 work 姿态承担）', () => {
    expect(mapActivity('thinking').brow).toBeGreaterThan(0)
    expect(mapActivity('busy')).toEqual({})
    expect(mapActivity('none')).toEqual({})
  })

  it('composeTargets 叠加后钳制到通道边界', () => {
    const hi: PoseTargets = { ...base, headPitch: 0.9 }
    const t = composeTargets(hi, { headPitch: 0.9, breathHz: 5, eyeOpen: -5 })
    expect(t.headPitch).toBe(1)
    expect(t.breathHz).toBe(0.38)
    expect(t.eyeOpen).toBe(-1)
  })

  it('resolveActivity 优先级：speaking > thinking > listening(none) > busy > sleepy > none', () => {
    const idle = { interaction: 'idle' as const, busy: false, idleMs: 0, sleeping: false, energy: 0.8 }
    expect(resolveActivity(idle)).toBe('none')
    expect(resolveActivity({ ...idle, interaction: 'speaking', busy: true })).toBe('speaking')
    expect(resolveActivity({ ...idle, interaction: 'thinking', busy: true })).toBe('thinking')
    expect(resolveActivity({ ...idle, interaction: 'listening' })).toBe('none')
    expect(resolveActivity({ ...idle, busy: true, idleMs: 3_600_000 })).toBe('busy')
  })

  it('长时间空闲 / 睡眠阶段 / 极低精力 → sleepy；短空闲不犯困', () => {
    const idle = { interaction: 'idle' as const, busy: false, idleMs: 0, sleeping: false, energy: 0.8 }
    expect(resolveActivity({ ...idle, idleMs: 9 * 60_000 })).toBe('none')
    expect(resolveActivity({ ...idle, idleMs: 11 * 60_000 })).toBe('sleepy')
    expect(resolveActivity({ ...idle, sleeping: true })).toBe('sleepy')
    expect(resolveActivity({ ...idle, energy: 0.1 })).toBe('sleepy')
  })
})

describe('easeToward（指数平滑）/ breathValue', () => {
  it('单调逼近、不过冲、dt=0 不动、大 dt 收敛', () => {
    let v = 0
    const seen: number[] = []
    for (let i = 0; i < 120; i++) { v = easeToward(v, 1, 16.7, 800); seen.push(v) }
    for (let i = 1; i < seen.length; i++) expect(seen[i]).toBeGreaterThanOrEqual(seen[i - 1])
    expect(Math.max(...seen)).toBeLessThanOrEqual(1)
    expect(easeToward(0.3, 1, 0, 800)).toBe(0.3)
    expect(easeToward(0, 1, 60_000, 800)).toBeCloseTo(1, 6)
    expect(easeToward(0, -1, 16.7, 800)).toBeLessThan(0)
  })

  it('一个时间常数后走完约 63%（τ 语义正确）', () => {
    expect(easeToward(0, 1, 800, 800)).toBeCloseTo(1 - Math.exp(-1), 6)
  })

  it('非法输入（NaN / τ≤0）退化为直接到位或保持，绝不产生 NaN', () => {
    expect(Number.isFinite(easeToward(NaN, 1, 16, 800))).toBe(true)
    expect(Number.isFinite(easeToward(0, NaN, 16, 800))).toBe(true)
    expect(easeToward(0, 1, 16, 0)).toBe(1)
  })

  it('breathValue 是以 0 为中心、幅度有界的正弦；amp=0 恒为 0', () => {
    expect(breathValue(0, 0.5, 0.2)).toBeCloseTo(0, 9)
    expect(breathValue(1.25, 0.5, 0.2)).toBeCloseTo(0.5, 9) // 四分之一周期（0.2Hz → 1.25s）峰值
    expect(breathValue(3.7, 0, 0.2)).toBe(0)
  })
})
