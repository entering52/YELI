// tests/unit/composables/useLipsync.test.ts
// 随机口型定时器生命周期（2026-09-20 审计：纯文字模式无播放门禁）
//
// 背景：docs/口型播放门禁审计_20260920.md 缺口 1
//   - startRandomAnimation 立刻起 150ms setInterval 持续写 ParamMouthOpenY，不等播放证据
//   - 纯文字模式（isTtsEnabled=false）没有音频却持续动嘴 —— 这是**有意设计**，保留
//   - 但定时器必须能被所有终止路径兜底停掉，否则会泄漏到下一回合
//
// 本文件验证的是 useLipsync 这一层（真实 setInterval），不 mock 掉定时器本身。
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest'

// 控制器间谍：只关心「applyRandom / close 被调用几次」，不碰真实 Live2D
const controllerSpies = vi.hoisted(() => ({
  instances: [] as Array<{
    playVolumes: ReturnType<typeof vi.fn>
    close: ReturnType<typeof vi.fn>
    applyRandom: ReturnType<typeof vi.fn>
    destroy: ReturnType<typeof vi.fn>
  }>,
}))
vi.mock('@/live2d/lipsync', () => ({
  LipsyncController: class {
    playVolumes = vi.fn()
    close = vi.fn()
    applyRandom = vi.fn()
    destroy = vi.fn()
    constructor() {
      controllerSpies.instances.push(this as never)
    }
  },
  mapVolumeToMouth: (v: number) => v,
}))

import { useLipsync } from '@/composables/useLipsync'

describe('useLipsync 随机口型定时器生命周期', () => {
  beforeEach(() => {
    vi.useFakeTimers()
    controllerSpies.instances.length = 0
  })

  afterEach(() => {
    vi.useRealTimers()
  })

  it('startRandomAnimation 后定时器处于运行态，并周期性调用 applyRandom', () => {
    const lipsync = useLipsync()
    lipsync.createController({} as never)
    const ctrl = controllerSpies.instances[0]!

    lipsync.startRandomAnimation()
    expect(lipsync.isRandomAnimating()).toBe(true)

    vi.advanceTimersByTime(450) // 150ms × 3
    expect(ctrl.applyRandom).toHaveBeenCalledTimes(3)
  })

  it('stopRandomAnimation 后定时器停止，不再写参数（防泄漏到下一回合）', () => {
    const lipsync = useLipsync()
    lipsync.createController({} as never)
    const ctrl = controllerSpies.instances[0]!

    lipsync.startRandomAnimation()
    vi.advanceTimersByTime(300)
    const callsBefore = ctrl.applyRandom.mock.calls.length

    lipsync.stopRandomAnimation()
    expect(lipsync.isRandomAnimating()).toBe(false)

    vi.advanceTimersByTime(3000) // 停表后长时间推进，不得再有调用
    expect(ctrl.applyRandom.mock.calls.length).toBe(callsBefore)
  })

  it('stopRandomAnimation 幂等：重复调用不报错、不重复收口', () => {
    const lipsync = useLipsync()
    lipsync.createController({} as never)
    const ctrl = controllerSpies.instances[0]!

    lipsync.startRandomAnimation()
    // start 自身会先 stopRandomAnimation() 收口一次（useLipsync.ts:43），故基数为 1
    expect(ctrl.close).toHaveBeenCalledTimes(1)

    lipsync.stopRandomAnimation()
    lipsync.stopRandomAnimation()
    lipsync.stopRandomAnimation()

    expect(lipsync.isRandomAnimating()).toBe(false)
    // 每次 stop 都无条件 close(false)（有意：applyRandom 会留下非零值，
    // 只在计时器存在时收口会让嘴型卡在张开态）；幂等性由 close 内部保证
    // （lipsync.ts 已归零时早返回，不重复启动 lerp）
    expect(ctrl.close).toHaveBeenCalledTimes(4)
  })

  it('重复 start 只保留一个定时器（不叠加）', () => {
    const lipsync = useLipsync()
    lipsync.createController({} as never)
    const ctrl = controllerSpies.instances[0]!

    lipsync.startRandomAnimation()
    lipsync.startRandomAnimation()
    lipsync.startRandomAnimation()

    vi.advanceTimersByTime(450)
    // 三个定时器叠加会得到 9 次调用；正确实现应为 3 次
    expect(ctrl.applyRandom).toHaveBeenCalledTimes(3)
  })

  it('destroyController 一并停表并清空控制器', () => {
    const lipsync = useLipsync()
    lipsync.createController({} as never)
    const ctrl = controllerSpies.instances[0]!

    lipsync.startRandomAnimation()
    lipsync.destroyController()

    expect(lipsync.isRandomAnimating()).toBe(false)
    expect(ctrl.destroy).toHaveBeenCalled()

    vi.advanceTimersByTime(3000)
    expect(ctrl.applyRandom).not.toHaveBeenCalled()
  })

  it('无控制器时 start 不抛错且不留下定时器', () => {
    const lipsync = useLipsync()
    expect(() => lipsync.startRandomAnimation()).not.toThrow()
    expect(lipsync.isRandomAnimating()).toBe(false)
  })
})
