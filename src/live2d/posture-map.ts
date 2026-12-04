// src/live2d/posture-map.ts
// 姿态层 / 状态层的映射纯函数（无 DOM、无模型、无 Tauri 依赖，可单测）。
//
// 数据源：后端 `anima://posture`（session_loop/posture.rs，复用 <world> 块的心境/亲密度/精力）。
// 输出：**归一化通道目标**（[-1,1] 或 [0,1]），不含任何参数 ID / 角度——
//   落到具体参数、按模型实际 min/max 折算由 pose-layer.ts 负责（docs/Live2D标准参数参考.md 约束 4）。
// 设计取向：
//   - 以「后端默认基线」为中性点（MoodState::new = v0.1 / a0.3；精力 0.8；亲密度 0.5）——
//     基线心境下各通道≈0，不改变作者的静止姿态，只有心境偏离基线才出现可见变化。
//   - 幅度极小：每通道另有 CHANNEL_CAPS 上限（占参数范围的比例），满幅也只是「微表情」。
//   - 平滑：指数平滑（easeToward），状态切换不瞬移。

import type { InteractionState } from '@/live2d/interaction-motion'

export interface PostureInput {
  /** [-1,1]，+ 愉悦 */
  valence: number
  /** [0,1]，+ 兴奋 */
  arousal: number
  /** [0,1] 与本地用户的亲密度 */
  intimacy: number
  /** [0,1] 精力 = 1 − 疲劳 */
  energy: number
}

/** 无事件时的中性基线（与后端 MoodState::new 默认心境一致；精力取常态 0.8） */
export const NEUTRAL_POSTURE: PostureInput = { valence: 0.1, arousal: 0.3, intimacy: 0.5, energy: 0.8 }

export interface PoseTargets {
  /** + 抬头 → ParamAngleY */
  headPitch: number
  /** + 向屏幕右倾 → ParamAngleZ */
  headTilt: number
  /** + 挺直 / - 塌 → ParamBodyAngleY */
  bodyLean: number
  /** [0,1] 身体轻摆幅度 → ParamBodyAngleZ（正弦） */
  bodySway: number
  /** [0,1] 呼吸幅度 → ParamBreath（正弦） */
  breathAmp: number
  /** 呼吸频率（Hz，安全带 0.12–0.38） */
  breathHz: number
  /** + 挑眉 → ParamBrowLY/RY */
  brow: number
  /** + 笑 / - 沮丧 → ParamMouthForm */
  mouthForm: number
  /** [0,1] → ParamEyeLSmile/RSmile */
  eyeSmile: number
  /** [0,1] → ParamCheek */
  cheek: number
  /** [-1,0] 眼睑下垂 → ParamEyeLOpen/ROpen 负偏移（仅模型未声明 EyeBlink 且不被曲线占用时才会落地） */
  eyeOpen: number
}

/** 每通道满幅占「参数可用范围」的比例上限（≤0.6：微表情，不是动作） */
export const CHANNEL_CAPS = {
  headPitch: 0.22,
  headTilt: 0.18,
  bodyLean: 0.35,
  bodySway: 0.3,
  breath: 0.35,
  brow: 0.35,
  mouthForm: 0.5,
  eyeSmile: 0.6,
  cheek: 0.6,
  eyeOpen: 0.5,
} as const

const HZ_MIN = 0.12
const HZ_MAX = 0.38

const fin = (x: number, fallback: number): number => (Number.isFinite(x) ? x : fallback)
const clamp = (x: number, lo: number, hi: number): number => Math.min(hi, Math.max(lo, x))
const c1 = (x: number): number => clamp(x, -1, 1)
const c01 = (x: number): number => clamp(x, 0, 1)

/** 心境/亲密度/精力 → 通道目标（纯函数；NaN 一律按中性处理） */
export function mapPosture(input: PostureInput): PoseTargets {
  const v = clamp(fin(input.valence, NEUTRAL_POSTURE.valence), -1, 1)
  const a = c01(fin(input.arousal, NEUTRAL_POSTURE.arousal))
  const i = c01(fin(input.intimacy, NEUTRAL_POSTURE.intimacy))
  const e = c01(fin(input.energy, NEUTRAL_POSTURE.energy))
  // 相对基线的偏离
  const dv = v - NEUTRAL_POSTURE.valence
  const da = a - NEUTRAL_POSTURE.arousal
  const di = i - NEUTRAL_POSTURE.intimacy
  const de = e - NEUTRAL_POSTURE.energy
  return {
    // 低落/疲惫 → 头略低；愉悦 → 略抬
    headPitch: c1(0.8 * dv + 0.5 * de),
    // 越亲近越歪头（向右）；生疏时微向左
    headTilt: c1(0.6 * di),
    bodyLean: c1(0.7 * dv + 0.6 * de),
    // 高唤醒更有活力：身体更爱晃；低唤醒不晃
    bodySway: c01(1.5 * Math.max(0, da)),
    // 呼吸：唤醒度高 → 更深更快；心境低/精力差 → 更浅更慢
    breathAmp: c01(0.35 + 0.9 * da + 0.25 * dv + 0.2 * de),
    breathHz: clamp(0.2 + 0.3 * da + 0.06 * dv + 0.04 * de, HZ_MIN, HZ_MAX),
    brow: c1(0.7 * dv + 0.3 * da),
    mouthForm: c1(0.9 * dv + 0.3 * di),
    eyeSmile: c01(1.2 * Math.max(0, v - 0.3) + 0.4 * Math.max(0, i - 0.7)),
    cheek: c01(0.8 * Math.max(0, i - 0.6) + 0.5 * Math.max(0, v - 0.5)),
    eyeOpen: -c01((0.3 - e) / 0.3) * 0.6,
  }
}

// ── 状态层 ──

export type ActivityKind = 'none' | 'thinking' | 'speaking' | 'busy' | 'sleepy'

/** 长时间无活动 → sleepy 的阈值（ms） */
export const SLEEPY_IDLE_MS = 10 * 60_000
/** 精力低于该值视为困倦 */
export const SLEEPY_ENERGY = 0.15

export interface ActivityInput {
  interaction: InteractionState
  /** 委托任务运行中 / 工具调用中 */
  busy: boolean
  /** 距上次任何活动的时长 */
  idleMs: number
  /** 节律处于睡眠阶段（nrem/rem） */
  sleeping: boolean
  energy: number
}

/**
 * 当前活动类别（优先级：speaking > thinking > [listening 不叠加] > busy > sleepy > none）。
 * listening 是「用户正在对她说话」，保持注意（不犯困、不叠加动作）。
 */
export function resolveActivity(i: ActivityInput): ActivityKind {
  if (i.interaction === 'speaking') return 'speaking'
  if (i.interaction === 'thinking') return 'thinking'
  if (i.interaction === 'listening') return 'none'
  if (i.busy) return 'busy'
  if (i.sleeping || i.idleMs >= SLEEPY_IDLE_MS || fin(i.energy, 1) <= SLEEPY_ENERGY) return 'sleepy'
  return 'none'
}

/**
 * 活动对通道的叠加量（加到 mapPosture 结果上，再钳制）。
 * - thinking：只加挑眉——凝视上方/头偏已由既有 InteractionMotion('thinking') 承担（gazeX/Y、yaw/roll），不重复写。
 * - speaking：只加身体轻摆——嘴开合归 lipsync，这里不产生任何嘴开合通道。
 * - busy：不叠加——专注低头由既有 `work` 姿态（InteractionMotionController.setWork）承担。
 * - sleepy：低头、歪头、身体下沉、眼睑下垂、呼吸变慢。
 */
export function mapActivity(kind: ActivityKind): Partial<PoseTargets> {
  switch (kind) {
    case 'thinking':
      return { brow: 0.35 }
    case 'speaking':
      return { bodySway: 0.5 }
    case 'sleepy':
      return { headPitch: -0.7, headTilt: 0.4, bodyLean: -0.6, brow: -0.3, eyeOpen: -0.7, breathAmp: -0.1, breathHz: -0.06 }
    default:
      return {}
  }
}

const BOUNDS: Record<keyof PoseTargets, [number, number]> = {
  headPitch: [-1, 1],
  headTilt: [-1, 1],
  bodyLean: [-1, 1],
  bodySway: [0, 1],
  breathAmp: [0, 1],
  breathHz: [HZ_MIN, HZ_MAX],
  brow: [-1, 1],
  mouthForm: [-1, 1],
  eyeSmile: [0, 1],
  cheek: [0, 1],
  eyeOpen: [-1, 0],
}

/** base + overlay（逐通道相加）后钳制到通道边界 */
export function composeTargets(base: PoseTargets, overlay: Partial<PoseTargets>): PoseTargets {
  const out = { ...base }
  for (const key of Object.keys(BOUNDS) as Array<keyof PoseTargets>) {
    const [lo, hi] = BOUNDS[key]
    out[key] = clamp(fin(base[key], 0) + fin(overlay[key] ?? 0, 0), lo, hi)
  }
  return out
}

// ── 平滑 / 呼吸 ──

/**
 * 指数平滑：current += (target − current)·(1 − e^(−dt/τ))。单调、不过冲、与帧率无关。
 * 非法输入：current 非有限按 0；target 非有限则保持 current；τ≤0 直接到位。
 */
export function easeToward(current: number, target: number, dtMs: number, tauMs: number): number {
  const cur = Number.isFinite(current) ? current : 0
  if (!Number.isFinite(target)) return cur
  if (!(tauMs > 0)) return target
  const dt = Number.isFinite(dtMs) ? Math.max(0, dtMs) : 0
  return cur + (target - cur) * (1 - Math.exp(-dt / tauMs))
}

/** 以 0 为中心的呼吸正弦（tSec 秒、amp 幅度、hz 频率） */
export function breathValue(tSec: number, amp: number, hz: number): number {
  if (!(amp > 0)) return 0
  return amp * Math.sin(2 * Math.PI * hz * tSec)
}
