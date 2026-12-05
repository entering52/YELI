// tests/unit/live2d/lipsync.test.ts
// 口型同步控制器单测（docs/Live2D驱动接入设计.md 测试规范）
// - 音量映射边界（0/0.25/1、clamp）
// - volumes 播放时钟消费（手动注入 clock，确定性步进）
// - 播放走完/打断 ≤200ms 归零（A2）
import { describe, it, expect, vi, beforeEach } from 'vitest'
import { LipsyncController, mapVolumeToMouth } from '@/live2d/lipsync'
import type { LipsyncClock } from '@/live2d/lipsync'
import type { Live2DModel } from 'pixi-live2d-display/cubism4'

/** 手动时钟：回调队列 + 可步进时间（确定性验证播放时钟，不依赖 fake timers 配置） */
class ManualClock implements LipsyncClock {
  private time = 0
  private nextId = 1
  private queue: Array<{ id: number; cb: () => void }> = []
  private cancelled = new Set<number>()

  now(): number {
    return this.time
  }

  requestFrame(cb: () => void): number {
    const id = this.nextId++
    this.queue.push({ id, cb })
    return id
  }

  cancelFrame(id: number): void {
    this.cancelled.add(id)
  }

  /** 丢弃已取消回调并触发一轮帧 */
  tick(ms: number): void {
    this.time += ms
    this.queue = this.queue.filter(f => !this.cancelled.has(f.id))
    const pending = this.queue
    this.queue = []
    for (const f of pending) f.cb()
  }
}

/** 捕获 setParameterValueById 的假模型 */
function fakeModel() {
  const calls: Array<{ id: string; value: number; weight?: number }> = []
  const model = {
    internalModel: {
      coreModel: {
        setParameterValueById: (id: string, value: number, weight?: number) => {
          calls.push({ id, value, weight })
        },
      },
    },
  }
  return { model: model as unknown as Live2DModel, calls }
}

function lastValue(calls: Array<{ value: number }>): number {
  return calls.length ? calls[calls.length - 1].value : NaN
}

describe('mapVolumeToMouth（AAAAGENT 映射曲线）', () => {
  it('边界：0 → 0', () => {
    expect(mapVolumeToMouth(0)).toBe(0)
  })

  it('常规值：0.25 → sqrt(0.25)*1.9 = 0.95', () => {
    expect(mapVolumeToMouth(0.25)).toBeCloseTo(0.95, 5)
  })

  it('满量程 clamp：1 → min(1, 1.9) = 1', () => {
    expect(mapVolumeToMouth(1)).toBe(1)
  })

  it('负值与超量程：负 → 0；超大 → 1', () => {
    expect(mapVolumeToMouth(-0.5)).toBe(0)
    expect(mapVolumeToMouth(4)).toBe(1)
  })
})

describe('LipsyncController.playVolumes（播放时钟消费）', () => {
  let clock: ManualClock
  let calls: Array<{ id: string; value: number }>

  beforeEach(() => {
    clock = new ManualClock()
    const fake = fakeModel()
    calls = fake.calls as Array<{ id: string; value: number }>
    controller = new LipsyncController(fake.model, clock)
  })

  let controller: LipsyncController

  it('按 sliceMs 逐片消费，参数收敛到映射目标值', () => {
    // volumes: [0, 0.25, 1]，sliceMs=100 → 目标 [0, 0.95, 1]
    controller.playVolumes([0, 0.25, 1], 100)
    // 第 2 片（t=100..200ms）：目标 0.95；8 帧 × α=0.6 → 0.95*(1-0.4^8)≈0.947
    clock.tick(108) // t=108（进入第 2 片），触发排队中的首帧 + 后续 7 帧
    for (let i = 0; i < 7; i++) clock.tick(0)
    const inSecondSlice = lastValue(calls)
    expect(inSecondSlice).toBeGreaterThan(0.85)
    expect(inSecondSlice).toBeLessThanOrEqual(0.95)
  })

  it('全部写 ParamMouthOpenY（口型永远只跟播放时钟，B2 前提）', () => {
    controller.playVolumes([1, 0.5], 50)
    clock.tick(10)
    expect(calls.length).toBeGreaterThan(0)
    expect(calls.every(c => c.id === 'ParamMouthOpenY')).toBe(true)
  })

  it('播放时钟走完 → 自动平滑归零（A2：≤200ms）', () => {
    controller.playVolumes([1], 100)
    // 播放期间拉高嘴型
    clock.tick(80)
    for (let i = 0; i < 5; i++) clock.tick(0)
    expect(lastValue(calls)).toBeGreaterThan(0.5)
    // 走过 totalMs（100ms）→ 触发 close(false)：200ms ease-out 收口
    clock.tick(30)
    for (let i = 0; i < 30; i++) clock.tick(10)
    expect(lastValue(calls)).toBe(0)
  })

  it('打断：close(true) 立即归零且停止后续帧', () => {
    controller.playVolumes([1, 1, 1], 100)
    clock.tick(50)
    for (let i = 0; i < 5; i++) clock.tick(0)
    const before = calls.length
    controller.close(true)
    expect(lastValue(calls)).toBe(0)
    clock.tick(500)
    expect(calls.length).toBe(before + 1) // 只多出 close(true) 的一次置 0
  })

  it('空 volumes → 立即归零不启动播放时钟', () => {
    controller.playVolumes([], 25)
    expect(lastValue(calls)).toBe(0)
    clock.tick(1000)
    expect(calls.length).toBe(1)
  })

  it('sliceMs 下限保护：0 视为 1ms（不 panic、不整除零）', () => {
    expect(() => controller.playVolumes([0.5], 0)).not.toThrow()
  })

  it('applyRandom（文字模式）打断 volumes 播放', () => {
    controller.playVolumes([1, 1, 1], 100)
    clock.tick(50)
    controller.applyRandom()
    const countAtRandom = calls.length
    clock.tick(500)
    // applyRandom 后不应再有 volumes 帧持续写入（只剩随机值本身那一帧）
    expect(calls.length).toBe(countAtRandom)
  })
})
