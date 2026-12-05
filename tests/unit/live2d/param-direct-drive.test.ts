// tests/unit/live2d/param-direct-drive.test.ts
// live2d_act parameter 动作的前端执行体：归一化 [-1,1]、时长 ≤10s、钳制、缓入缓出自动释放
import { describe, it, expect } from 'vitest'
import {
  DRIVE_MAX_MS,
  DRIVE_MIN_MS,
  DRIVE_MAX_ACTIVE,
  sanitizeRequest,
  envelopeAt,
  DirectDrive,
} from '@/live2d/param-direct-drive'

const ANGLE = { min: -30, def: 0, max: 30 }

describe('sanitizeRequest（钳制）', () => {
  it('value 钳到 [-1,1]，duration 钳到 [MIN, MAX=10000]', () => {
    expect(sanitizeRequest({ id: 'ParamAngleX', value: 5, durationMs: 99_999 })).toEqual({
      ok: true, id: 'ParamAngleX', value: 1, durationMs: DRIVE_MAX_MS,
    })
    expect(sanitizeRequest({ id: 'ParamAngleX', value: -5, durationMs: 1 })).toEqual({
      ok: true, id: 'ParamAngleX', value: -1, durationMs: DRIVE_MIN_MS,
    })
    expect(DRIVE_MAX_MS).toBe(10_000)
  })

  it('缺省 duration 取温和默认值（不是 0、不是最大）', () => {
    const r = sanitizeRequest({ id: 'ParamAngleX', value: 0.5 })
    expect(r.ok && r.durationMs).toBeGreaterThanOrEqual(DRIVE_MIN_MS)
    expect(r.ok && r.durationMs).toBeLessThan(DRIVE_MAX_MS)
  })

  it('非法输入被拒绝并说明原因：缺 id / value 非有限数 / duration 非有限数', () => {
    for (const bad of [
      { value: 0.5 },
      { id: 'ParamAngleX' },
      { id: 'ParamAngleX', value: NaN },
      { id: 'ParamAngleX', value: '0.5' },
      { id: 'ParamAngleX', value: 0.5, durationMs: Infinity },
      { id: 'ParamAngleX', value: 0.5, durationMs: 'long' },
    ]) {
      const r = sanitizeRequest(bad as never)
      expect(r.ok, JSON.stringify(bad)).toBe(false)
      if (!r.ok) expect(r.reason.length).toBeGreaterThan(0)
    }
  })
})

describe('envelopeAt（缓入 → 保持 → 缓出）', () => {
  it('起点 0、保持段 1、终点 0；全程 ∈ [0,1] 且连续（相邻采样差有界）', () => {
    const d = 2000
    expect(envelopeAt(0, d)).toBe(0)
    expect(envelopeAt(d / 2, d)).toBe(1)
    expect(envelopeAt(d, d)).toBe(0)
    expect(envelopeAt(d + 500, d)).toBe(0)
    let prev = 0
    for (let t = 0; t <= d; t += 16) {
      const e = envelopeAt(t, d)
      expect(e).toBeGreaterThanOrEqual(0)
      expect(e).toBeLessThanOrEqual(1)
      expect(Math.abs(e - prev)).toBeLessThan(0.2) // 无阶跃
      prev = e
    }
  })

  it('短时长：缓入 + 缓出不超过总时长（攻/释各 ≤ 一半以内），峰值仍为 1 附近', () => {
    const d = DRIVE_MIN_MS
    let peak = 0
    for (let t = 0; t <= d; t += 5) peak = Math.max(peak, envelopeAt(t, d))
    expect(peak).toBeGreaterThan(0.9)
  })
})

describe('DirectDrive（自动释放）', () => {
  it('按模型实际范围折算：±45 的头与 ±30 的头，同一 v 幅度不同', () => {
    const a = new DirectDrive()
    const b = new DirectDrive()
    a.start('ParamAngleX', 1, 2000, { min: -30, def: 0, max: 30 }, 0)
    b.start('ParamAngleX', 1, 2000, { min: -45, def: 0, max: 45 }, 0)
    expect(a.sample(1000)[0].delta).toBeCloseTo(30, 6)
    expect(b.sample(1000)[0].delta).toBeCloseTo(45, 6)
  })

  it('负值方向相反；到时自动释放（不再产出）并出队', () => {
    const d = new DirectDrive()
    d.start('ParamAngleX', -1, 1000, ANGLE, 0)
    expect(d.sample(500)[0].delta).toBeCloseTo(-30, 6)
    expect(d.isActive('ParamAngleX')).toBe(true)
    expect(d.sample(1000)).toEqual([])
    expect(d.isActive('ParamAngleX')).toBe(false)
    expect(d.sample(5000)).toEqual([])
  })

  it('越界在 sample 前就被钳制：value=5 的最大输出不超过 1×范围', () => {
    const d = new DirectDrive()
    const r = sanitizeRequest({ id: 'ParamAngleX', value: 5, durationMs: 1000 })
    if (!r.ok) throw new Error('should be ok')
    d.start(r.id, r.value, r.durationMs, ANGLE, 0)
    let max = 0
    for (let t = 0; t <= 1000; t += 10) for (const s of d.sample(t)) max = Math.max(max, Math.abs(s.delta))
    expect(max).toBeLessThanOrEqual(30 + 1e-9)
  })

  it('同 id 再次下发：从当前电平平滑接续（无跳变），而不是从 0 重来或叠加两份', () => {
    const d = new DirectDrive()
    d.start('ParamAngleX', 1, 4000, ANGLE, 0)
    const before = d.sample(1500)[0].delta // 保持段 = 30
    d.start('ParamAngleX', -1, 4000, ANGLE, 1500)
    const first = d.sample(1500)[0].delta
    expect(Math.abs(first - before)).toBeLessThan(1) // 起点 ≈ 上一电平
    expect(d.activeIds()).toEqual(['ParamAngleX'])
  })

  it('并发上限：超过 DRIVE_MAX_ACTIVE 个不同参数时拒绝新的（返回 false），已有的不受影响', () => {
    const d = new DirectDrive()
    for (let i = 0; i < DRIVE_MAX_ACTIVE; i++) expect(d.start(`P${i}`, 1, 5000, ANGLE, 0)).toBe(true)
    expect(d.start('Overflow', 1, 5000, ANGLE, 0)).toBe(false)
    expect(d.start('P0', 0.5, 5000, ANGLE, 0)).toBe(true) // 已有 id 的更新不算新增
    expect(d.activeIds().length).toBe(DRIVE_MAX_ACTIVE)
  })

  it('无可写空间（单边参数的负向）→ 不入队，返回 false', () => {
    const d = new DirectDrive()
    expect(d.start('ParamCheek', -1, 1000, { min: 0, def: 0, max: 1 }, 0)).toBe(false)
    expect(d.activeIds()).toEqual([])
  })

  it('clear 立即清空（模型换装 / 销毁路径）', () => {
    const d = new DirectDrive()
    d.start('ParamAngleX', 1, 5000, ANGLE, 0)
    d.clear()
    expect(d.sample(100)).toEqual([])
  })
})
