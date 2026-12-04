// src/live2d/posture-store.ts
// 状态层信号汇集（纯模块，无 Tauri 依赖）：把后端/其它 composable 已有的事件折成
// pose-layer 每帧读取的快照。监听由 posture-feed.ts 负责，这里只存与算。
//
// 复用的既有事件（不新造通道）：
//   agent://state                      → 工具调用中（busy）、任何非 idle 状态算「有活动」
//   orchestrator://task-status-changed → 委托任务运行中（busy）
// 新增的唯一事件：anima://posture（心境/亲密度/精力）。
// 2026-12-04：不再订阅 anima://rhythm-state（节律模块下线）；犯困只由「久未活动 / 精力低」判定。
import { NEUTRAL_POSTURE, type PostureInput } from '@/live2d/posture-map'

/** 「进行中」信号的过期保护：这么久没有后续事件就不再算忙（防事件丢失后永远忙） */
export const BUSY_STALE_MS = 30 * 60_000
/** tool_calling 状态的过期保护（正常情况下很快被下一个 agent 状态取代） */
const TOOL_STALE_MS = 5 * 60_000

const TERMINAL_TASK = new Set(['completed', 'failed', 'timeout', 'cancelled', 'done', 'error', 'success'])

let posture: PostureInput = { ...NEUTRAL_POSTURE }
let received = false
const tasks = new Map<string, number>() // taskId → 最近一次「进行中」事件时刻
let toolCallingAt: number | null = null
let lastActivityAt = Date.now()

const fin = (x: unknown, fallback: number): number => (typeof x === 'number' && Number.isFinite(x) ? x : fallback)

export function setPosture(p: PostureInput): void {
  posture = {
    valence: Math.min(1, Math.max(-1, fin(p?.valence, NEUTRAL_POSTURE.valence))),
    arousal: Math.min(1, Math.max(0, fin(p?.arousal, NEUTRAL_POSTURE.arousal))),
    intimacy: Math.min(1, Math.max(0, fin(p?.intimacy, NEUTRAL_POSTURE.intimacy))),
    energy: Math.min(1, Math.max(0, fin(p?.energy, NEUTRAL_POSTURE.energy))),
  }
  received = true
}

export function getPostureSnapshot(): { posture: PostureInput; received: boolean } {
  return { posture: { ...posture }, received }
}

export function touchActivity(now: number): void {
  lastActivityAt = now
}

/** agent://state：thinking / tool_calling / speaking / recovering / idle */
export function noteAgentState(state: string, now: number): void {
  if (state === 'tool_calling') toolCallingAt = now
  else toolCallingAt = null
  if (state && state !== 'idle') touchActivity(now)
}

/** orchestrator://task-status-changed：started/running = 进行中；其余终态 = 结束 */
export function noteTaskStatus(taskId: string, status: string, now: number): void {
  if (!taskId) return
  touchActivity(now)
  if (TERMINAL_TASK.has(String(status).toLowerCase())) tasks.delete(taskId)
  else tasks.set(taskId, now)
}

export function getActivitySignals(now: number): { busy: boolean; idleMs: number; sleeping: boolean } {
  let busy = toolCallingAt !== null && now - toolCallingAt < TOOL_STALE_MS
  if (!busy) for (const at of tasks.values()) if (now - at < BUSY_STALE_MS) { busy = true; break }
  // sleeping 恒 false（默认态兜底）：真正的犯困由 idleMs / energy 在 resolveActivity 里判定
  return { busy, idleMs: Math.max(0, now - lastActivityAt), sleeping: false }
}

/** 测试 / 窗口重置用 */
export function resetPostureStore(): void {
  posture = { ...NEUTRAL_POSTURE }
  received = false
  tasks.clear()
  toolCallingAt = null
  lastActivityAt = Date.now()
}
