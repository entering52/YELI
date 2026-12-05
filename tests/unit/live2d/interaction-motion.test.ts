// tests/unit/live2d/interaction-motion.test.ts
// 程序化驱动单测（docs/Live2D驱动接入设计.md 测试规范）
// - 目标值：idle/speaking 幅度、thinking 偏侧、work 专注姿态
// - 指数平滑：头 τ=0.22s 无瞬移；眨眼 τ=0.035s 快速收敛
// - 注意力反应：beginAttention 后 pitch 点头曲线 + 眨眼曲线
// - 部位开关：关闭归零
// - 挂载层：updateFocus wrap 写入 Cubism 参数、destroy 还原
import { describe, it, expect, vi } from 'vitest'
// interaction-motion.mjs 是纯逻辑（无 cubism4 运行时 import），静态 import 安全
import { InteractionMotion, InteractionMotionController, ATTENTION_DURATION_S } from '@/live2d/interaction-motion'
import type { InteractionSampleInput, InteractionValues } from '@/live2d/interaction-motion'
import type { Live2DModel } from 'pixi-live2d-display/cubism4'

/** 固定帧时钟（60fps：delta=16.67ms）步进 elapsed/now */
function frameClock() {
  let t = 0
  const step = (ms: number): void => { t += ms }
  return {
    step,
    input: (state: InteractionSampleInput['state'], extra: Partial<InteractionSampleInput> = {}): InteractionSampleInput => ({
      now: t,
      delta: 16.67,
      elapsed: t,
      state,
      ...extra,
    }),
    now: () => t,
  }
}

describe('InteractionMotion（纯逻辑：目标值与平滑）', () => {
  it('idle 待机微动：yaw 目标幅度 ±2，长时间收敛后不超界', () => {
    const motion = new InteractionMotion()
    const clock = frameClock()
    const maxYaw = 2.5 // 平滑后略超目标不显著；取安全界
    for (let i = 0; i < 600; i++) {
      clock.step(16.67)
      const v = motion.sample(clock.input('idle'))
      expect(Math.abs(v.yaw)).toBeLessThanOrEqual(maxYaw)
    }
  })

  it('speaking 微动幅度 ×3.5：yaw 目标 7，收敛后显著大于 idle', () => {
    const idle = new InteractionMotion()
    const speaking = new InteractionMotion()
    const c1 = frameClock()
    const c2 = frameClock()
    let idleMax = 0
    let speakMax = 0
    for (let i = 0; i < 1200; i++) {
      c1.step(16.67); c2.step(16.67)
      idleMax = Math.max(idleMax, Math.abs(idle.sample(c1.input('idle')).yaw))
      speakMax = Math.max(speakMax, Math.abs(speaking.sample(c2.input('speaking')).yaw))
    }
    expect(idleMax).toBeLessThan(3)
    expect(speakMax).toBeGreaterThan(5)
  })

  it('thinking：头偏一侧（yaw > 0）且 pitch 下压', () => {
    const motion = new InteractionMotion()
    const clock = frameClock()
    let v: InteractionValues | null = null
    for (let i = 0; i < 600; i++) {
      clock.step(16.67)
      v = motion.sample(clock.input('thinking'))
    }
    expect(v!.yaw).toBeGreaterThan(2)
    expect(v!.pitch).toBeLessThan(0)
  })

  it('work 专注姿态：pitch 深低头（≈-8）+ 固定眨眼 0.16', () => {
    const motion = new InteractionMotion()
    const clock = frameClock()
    let v: InteractionValues | null = null
    for (let i = 0; i < 600; i++) {
      clock.step(16.67)
      v = motion.sample(clock.input('idle', { work: true }))
    }
    expect(v!.pitch).toBeLessThan(-6)
    expect(v!.blink).toBeCloseTo(0.16, 2)
  })

  it('指数平滑无瞬移：单帧后 values 远小于目标（头 τ=0.22s）', () => {
    const motion = new InteractionMotion()
    const clock = frameClock()
    clock.step(16.67)
    const v = motion.sample(clock.input('idle'))
    // 一帧 16.67ms 的平滑因子 ≈ 1-exp(-0.0167/0.22) ≈ 0.073 → 单帧增量 < 目标 × 0.08
    const factor = 1 - Math.exp(-0.0167 / 0.22)
    expect(Math.abs(v.yaw)).toBeLessThan(2 * factor + 1e-9)
    expect(Math.abs(v.yaw)).toBeGreaterThan(0) // 已开始趋近
  })

  it('眨眼 τ=0.035s：注意力眨眼一帧内快速闭合', () => {
    const motion = new InteractionMotion()
    const clock = frameClock()
    clock.step(16.67)
    motion.start(clock.now())
    clock.step(16.67)
    const v = motion.sample(clock.input('idle'))
    // eye 曲线峰值 1 @ 0.09-0.16s；τ=0.035 下 16.67ms 平滑因子 ≈ 0.38，数帧内逼近峰值
    let blink = v.blink
    for (let i = 0; i < 3; i++) {
      clock.step(16.67)
      blink = motion.sample(clock.input('idle')).blink
    }
    expect(blink).toBeGreaterThan(0.5)
  })

  it('注意力反应：beginAttention 后 pitch 含点头分量（tap*12 下压）', () => {
    const motion = new InteractionMotion()
    const clock = frameClock()
    for (let i = 0; i < 300; i++) { clock.step(16.67); motion.sample(clock.input('idle')) }
    motion.start(clock.now())
    clock.step(16.67) // age ≈ 0.017s，tap 曲线向 -1 走
    const before = motion.values.pitch
    clock.step(16.67) // age ≈ 0.033s
    const v = motion.sample(clock.input('idle'))
    expect(v.pitch).toBeLessThan(before) // 点头下压
  })

  it('注意力 0.9s 后自动过期', () => {
    const motion = new InteractionMotion()
    const clock = frameClock()
    clock.step(1000)
    motion.start(clock.now())
    expect(motion.isAttending(clock.now())).toBe(true)
    clock.step(ATTENTION_DURATION_S * 1000 + 50)
    motion.sample(clock.input('idle'))
    expect(motion.isAttending(clock.now())).toBe(false)
  })

  it('部位开关：head=false 时 yaw/pitch/roll/gaze 归零，body 保留', () => {
    const motion = new InteractionMotion()
    const clock = frameClock()
    let v: InteractionValues | null = null
    for (let i = 0; i < 300; i++) {
      clock.step(16.67)
      v = motion.sample(clock.input('idle', { head: false }))
    }
    expect(v!.yaw).toBe(0)
    expect(v!.pitch).toBe(0)
    expect(v!.roll).toBe(0)
    expect(v!.gazeX).toBe(0)
    // body 通道不受 head 开关影响（幅度可能为小值，但通道活跃）
    expect(Number.isFinite(v!.body)).toBe(true)
  })

  it('reducedMotion：work 姿态运动冻结（正弦周期归零）', () => {
    const motion = new InteractionMotion()
    const clock = frameClock()
    let v: InteractionValues | null = null
    for (let i = 0; i < 300; i++) {
      clock.step(16.67)
      v = motion.sample(clock.input('idle', { work: true, reducedMotion: true }))
    }
    expect(v!.yaw).toBeCloseTo(1.5, 2)   // cycle=0 → sin(0) 项消失，只剩常量
    expect(v!.pitch).toBeCloseTo(-8, 2)
  })
})

// ── 挂载层 ──

describe('InteractionMotionController（updateFocus wrap 挂载）', () => {
  interface ParamCall { id: string; value: number; weight?: number }

  /**
   * fake 模型。
   * @param eyeBlinkIds 模型 Groups.EyeBlink 的 ids：
   *   - 非空（默认）= 库 eyeBlink 掌管眨眼 → yeli 让位（2026-09-21 参数仲裁）
   *   - 空数组     = 模型无眨眼能力 → yeli 兜底写 ParamEye*Open
   */
  function createFakeModel(opts: { eyeBlinkIds?: string[] } = {}) {
    const calls: ParamCall[] = []
    const coreModel = {
      addParameterValueById: (id: string, value: number, weight?: number) => { calls.push({ id, value, weight }) },
    }
    let focusCalls = 0
    const internalModel = {
      deltaTime: 16.67,
      elapsedTime: 0,
      coreModel,
      eyeBlinkIds: opts.eyeBlinkIds ?? ['ParamEyeLOpen', 'ParamEyeROpen'],
      updateFocus: () => { focusCalls++ }, // 模拟库的鼠标视线跟随
    }
    const model = { internalModel } as unknown as Live2DModel
    return {
      model,
      calls,
      getFocusCalls: () => focusCalls,
      /** 模拟一帧：推进时间并触发被 wrap 的 updateFocus */
      tick: (controller: InteractionMotionController) => {
        internalModel.elapsedTime += internalModel.deltaTime
        internalModel.updateFocus()
        return controller
      },
    }
  }

  it('wrap：库 updateFocus 先执行，程序化参数随后叠加写入', () => {
    const fake = createFakeModel()
    const controller = new InteractionMotionController(fake.model)
    for (let i = 0; i < 300; i++) fake.tick(controller)
    expect(fake.getFocusCalls()).toBe(300) // 原函数仍每帧执行
    const ids = new Set(fake.calls.map(c => c.id))
    expect(ids).toContain('ParamAngleX')
    expect(ids).toContain('ParamAngleY')
    expect(ids).toContain('ParamAngleZ')
    expect(ids).toContain('ParamBodyAngleX')
    expect(ids).toContain('ParamEyeBallX')
    expect(ids).toContain('ParamEyeBallY')
    // C2：耳朵/头发零参数写入（全交给 physics）
    expect([...ids].some(id => id.toLowerCase().includes('ear') || id.toLowerCase().includes('hair'))).toBe(false)
  })

  // ── 2026-09-21 参数仲裁 ──

  it('头/身参数以低权重增量写入（不与库 updateFocus 争主控）', () => {
    const fake = createFakeModel()
    const controller = new InteractionMotionController(fake.model)
    for (let i = 0; i < 60; i++) fake.tick(controller)
    const headWrites = fake.calls.filter(c => c.id === 'ParamAngleX' || c.id === 'ParamBodyAngleX')
    expect(headWrites.length).toBeGreaterThan(0)
    // 全部带显式权重且 < 1（库 ±30° 为主控，yeli 只叠加气息）
    expect(headWrites.every(c => typeof c.weight === 'number' && c.weight > 0 && c.weight < 1)).toBe(true)
  })

  it('模型声明 EyeBlink 组 → yeli 完全让位，不写 ParamEye*Open（避免眉毛抖动）', () => {
    const fake = createFakeModel({ eyeBlinkIds: ['ParamEyeLOpen', 'ParamEyeROpen'] })
    const controller = new InteractionMotionController(fake.model)
    expect(controller.isBlinkDelegated()).toBe(true)
    controller.beginAttention() // 即便有注意力眨眼意图
    for (let i = 0; i < 20; i++) fake.tick(controller)
    expect(fake.calls.some(c => c.id === 'ParamEyeLOpen' || c.id === 'ParamEyeROpen')).toBe(false)
  })

  it('模型无 EyeBlink 能力（ids 为空）→ yeli 兜底写眨眼（负偏移）', () => {
    const fake = createFakeModel({ eyeBlinkIds: [] })
    const controller = new InteractionMotionController(fake.model)
    expect(controller.isBlinkDelegated()).toBe(false)
    for (let i = 0; i < 10; i++) fake.tick(controller)
    fake.calls.length = 0
    controller.beginAttention()
    for (let i = 0; i < 6; i++) fake.tick(controller)
    const eyeWrites = fake.calls.filter(c => c.id === 'ParamEyeLOpen')
    expect(eyeWrites.length).toBe(6)
    expect(eyeWrites.some(c => c.value < 0)).toBe(true)
  })

  it('setState("speaking") 驱动幅度增大（ParamAngleX 写入值变大）', () => {
    const idleFake = createFakeModel()
    const speakFake = createFakeModel()
    const idle = new InteractionMotionController(idleFake.model)
    const speaking = new InteractionMotionController(speakFake.model)
    speaking.setState('speaking')
    let idleMax = 0
    let speakMax = 0
    for (let i = 0; i < 1200; i++) {
      idleFake.tick(idle)
      speakFake.tick(speaking)
      for (const c of idleFake.calls) if (c.id === 'ParamAngleX') idleMax = Math.max(idleMax, Math.abs(c.value))
      for (const c of speakFake.calls) if (c.id === 'ParamAngleX') speakMax = Math.max(speakMax, Math.abs(c.value))
    }
    // 权重不改变「speaking 幅度 > idle」的语义（只整体缩放）
    expect(idleMax).toBeLessThan(3)
    expect(speakMax).toBeGreaterThan(5)
  })

  it('destroy：还原 updateFocus，不再写参数', () => {
    const fake = createFakeModel()
    const controller = new InteractionMotionController(fake.model)
    for (let i = 0; i < 10; i++) fake.tick(controller)
    const callsBefore = fake.calls.length
    controller.destroy()
    for (let i = 0; i < 10; i++) fake.tick(controller)
    expect(fake.getFocusCalls()).toBe(20) // 原函数继续执行（10 wrap + 10 还原后）
    expect(fake.calls.length).toBe(callsBefore) // 程序化写入停止
    expect(controller.getState()).toBe('idle')
  })

  it('setEnabled：blink=false 后（无库眨眼能力的模型）眼睛参数写 0', () => {
    const fake = createFakeModel({ eyeBlinkIds: [] })
    const controller = new InteractionMotionController(fake.model)
    controller.beginAttention()
    for (let i = 0; i < 6; i++) fake.tick(controller)
    controller.setEnabled({ blink: false })
    fake.calls.length = 0
    for (let i = 0; i < 6; i++) fake.tick(controller)
    const eyeWrites = fake.calls.filter(c => c.id === 'ParamEyeLOpen')
    expect(eyeWrites.length).toBe(6)
    expect(eyeWrites.every(c => c.value === 0)).toBe(true)
  })

  it('降级：internalModel 无 updateFocus（精简替身/非 cubism4）不抛错，接口仍安全', () => {
    const model = { internalModel: { deltaTime: 16, elapsedTime: 0 } } as unknown as Live2DModel
    let controller!: InteractionMotionController
    expect(() => { controller = new InteractionMotionController(model) }).not.toThrow()
    expect(() => {
      controller.setState('speaking')
      controller.beginAttention()
      controller.setWork(true)
      controller.setEnabled({ head: false })
      controller.destroy()
    }).not.toThrow()
    expect(controller.getState()).toBe('speaking')
  })
})
