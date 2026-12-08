// src/live2d/lipsync.ts
// 口型同步控制器 — 消费后端 RMS 音量数组（docs/Live2D驱动接入设计.md 方案1）
// 音量计算只在 Rust（D1）：本控制器按 sliceMs 播放时钟逐片消费 volumes，
// 映射曲线 min(1, sqrt(v) * 1.9)（AAAAGENT cubism-renderer.mjs L219），
// 打断/播放结束 ≤200ms 归零（A2）。
import type { Live2DModel } from 'pixi-live2d-display/cubism4'

const PARAM_MOUTH_OPEN_Y = 'ParamMouthOpenY'

interface CubismCoreModel {
  setParameterValueById(id: string, value: number, weight?: number): void
}

/** 音量 → 嘴型开合度（AAAAGENT 映射曲线；导出供单测边界验证） */
export function mapVolumeToMouth(v: number): number {
  return Math.min(1, Math.sqrt(Math.max(0, v)) * 1.9)
}

/** 可注入时钟：生产用 rAF/performance，测试用手动步进（确定性验证播放时钟） */
export interface LipsyncClock {
  now(): number
  requestFrame(cb: () => void): number
  cancelFrame(id: number): void
}

const defaultClock: LipsyncClock = {
  now: () => performance.now(),
  requestFrame: (cb) => requestAnimationFrame(cb),
  cancelFrame: (id) => cancelAnimationFrame(id),
}

/** 帧间指数平滑系数（60fps 帧距 16ms，α=0.6 → 收敛 τ≈30ms）：防切片边界跳变 */
const FRAME_SMOOTHING = 0.6

export class LipsyncController {
  private model: Live2DModel
  private clock: LipsyncClock
  private currentValue: number = 0
  private lerpRafId: number | null = null
  private closeStartValue: number = 0
  private closeStartTime: number = 0
  /** A2：打断/播放结束后 ≤200ms 归零 */
  private closeDuration: number = 200
  private isClosing: boolean = false
  // ── volumes 播放时钟状态 ──
  private volumes: number[] = []
  private sliceMs: number = 25
  private playStart: number = 0
  private volumeRafId: number | null = null

  constructor(model: Live2DModel, clock: LipsyncClock = defaultClock) {
    this.model = model
    this.clock = clock
  }

  /**
   * 播放后端 RMS 音量数组（TTS 播放期间唯一生产口型驱动）。
   * 从调用时刻起按 sliceMs 逐片消费；数组走完自动平滑归零。
   * 空数组 → 立即归零（调用方负责改走随机口型兜底）。
   */
  public playVolumes(volumes: number[], sliceMs: number = 25): void {
    this.stopVolumeLoop()
    this.cancelLerp()
    this.isClosing = false
    if (!volumes || volumes.length === 0) {
      this.close(true)
      return
    }
    this.volumes = volumes
    this.sliceMs = Math.max(1, sliceMs)
    this.playStart = this.clock.now()
    this.startVolumeLoop()
  }

  /** 停止 volumes 播放时钟（不打参数，由后续 close 决定归零方式） */
  public stopVolumes(): void {
    this.stopVolumeLoop()
    this.volumes = []
  }

  private startVolumeLoop(): void {
    const step = (): void => {
      const elapsed = this.clock.now() - this.playStart
      const totalMs = this.volumes.length * this.sliceMs
      if (elapsed >= totalMs) {
        this.volumeRafId = null
        this.volumes = []
        // 播放时钟走完 → 平滑收口（audio.onended 的 close 亦会兜底）
        this.close(false)
        return
      }
      const index = Math.min(Math.floor(elapsed / this.sliceMs), this.volumes.length - 1)
      const target = mapVolumeToMouth(this.volumes[index])
      this.currentValue += (target - this.currentValue) * FRAME_SMOOTHING
      this.setParam(this.currentValue)
      this.volumeRafId = this.clock.requestFrame(step)
    }
    this.volumeRafId = this.clock.requestFrame(step)
  }

  private stopVolumeLoop(): void {
    if (this.volumeRafId !== null) {
      this.clock.cancelFrame(this.volumeRafId)
      this.volumeRafId = null
    }
  }

  /** 文字模式（无 TTS 音频）：随机口型片段 */
  public applyRandom(): void {
    this.stopVolumeLoop()
    this.cancelLerp()
    this.isClosing = false
    const target = Math.random() * 0.3
    this.currentValue = this.currentValue * 0.7 + target * 0.3
    this.setParam(this.currentValue)
  }

  /** 关闭口型：immediate=true 立即归零，false 平滑 lerp（≤closeDuration） */
  public close(immediate: boolean = false): void {
    this.stopVolumeLoop()
    if (immediate) {
      this.cancelLerp()
      this.isClosing = false
      this.currentValue = 0
      this.setParam(0)
    } else {
      if (this.currentValue <= 0.001) {
        this.currentValue = 0
        this.setParam(0)
        return
      }
      this.isClosing = true
      this.closeStartValue = this.currentValue
      this.closeStartTime = this.clock.now()
      this.startLerp()
    }
  }

  private startLerp(): void {
    if (this.lerpRafId !== null) return
    const lerpStep = (): void => {
      if (!this.isClosing) {
        this.lerpRafId = null
        return
      }
      const elapsed = this.clock.now() - this.closeStartTime
      const t = Math.min(elapsed / this.closeDuration, 1)
      // ease-out cubic
      const eased = 1 - Math.pow(1 - t, 3)
      this.currentValue = this.closeStartValue * (1 - eased)
      this.setParam(this.currentValue)
      if (t >= 1) {
        this.currentValue = 0
        this.setParam(0)
        this.isClosing = false
        this.lerpRafId = null
        return
      }
      this.lerpRafId = this.clock.requestFrame(lerpStep)
    }
    this.lerpRafId = this.clock.requestFrame(lerpStep)
  }

  private cancelLerp(): void {
    if (this.lerpRafId !== null) {
      this.clock.cancelFrame(this.lerpRafId)
      this.lerpRafId = null
    }
  }

  private setParam(value: number): void {
    try {
      const core = this.model.internalModel?.coreModel as CubismCoreModel | null | undefined
      core?.setParameterValueById(PARAM_MOUTH_OPEN_Y, value, 0.5)
    } catch {
      // Ignore parameter errors
    }
  }

  public destroy(): void {
    this.close(true)
  }

  /**
   * 本控制器是否绑定在给定模型上（供 useLive2D 判断换装后是否需要重建）。
   * 换装时旧 controller 仍持已销毁的旧模型引用，若不重建，口型会一直写在旧模型上
   * → 换装后嘴不动（2026-09-20）。
   */
  public isBoundTo(model: Live2DModel): boolean {
    return this.model === model
  }
}

export function createLipsyncController(model: Live2DModel, clock: LipsyncClock = defaultClock): LipsyncController {
  return new LipsyncController(model, clock)
}
