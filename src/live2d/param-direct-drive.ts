// src/live2d/param-direct-drive.ts
// live2d_act 的 `parameter` 动作执行体：把 LLM 给的 {id, value∈[-1,1], durationMs≤10000}
// 变成「缓入 → 保持 → 缓出」的叠加偏移，到时自动释放。
// 纯逻辑（无模型依赖）：参数范围由调用方（pose-layer）传入，写入也由调用方完成。
import { normalizedToDelta, type ParamRange } from '@/live2d/param-policy'

export const DRIVE_MAX_MS = 10_000
export const DRIVE_MIN_MS = 200
export const DRIVE_DEFAULT_MS = 1_500
/** 同时直驱的不同参数个数上限（防 LLM 一次性拧满整张脸） */
export const DRIVE_MAX_ACTIVE = 8

const ATTACK_MS = 250
const RELEASE_MS = 500

export type SanitizeResult =
  | { ok: true; id: string; value: number; durationMs: number }
  | { ok: false; reason: string }

/** 钳制入参：value→[-1,1]、duration→[MIN,MAX]；非有限数 / 缺字段 → 拒绝并给原因 */
export function sanitizeRequest(raw: { id?: unknown; value?: unknown; durationMs?: unknown }): SanitizeResult {
  if (typeof raw?.id !== 'string' || !raw.id) return { ok: false, reason: '缺少参数 id' }
  if (typeof raw.value !== 'number' || !Number.isFinite(raw.value)) return { ok: false, reason: 'value 必须是 [-1,1] 内的有限数' }
  let durationMs = DRIVE_DEFAULT_MS
  if (raw.durationMs !== undefined && raw.durationMs !== null) {
    if (typeof raw.durationMs !== 'number' || !Number.isFinite(raw.durationMs)) {
      return { ok: false, reason: 'duration_ms 必须是有限数（毫秒，≤10000）' }
    }
    durationMs = Math.min(DRIVE_MAX_MS, Math.max(DRIVE_MIN_MS, raw.durationMs))
  }
  return { ok: true, id: raw.id, value: Math.min(1, Math.max(-1, raw.value)), durationMs }
}

const smooth = (t: number): number => {
  const x = Math.min(1, Math.max(0, t))
  return x * x * (3 - 2 * x)
}

/** 包络 ∈ [0,1]：缓入 min(250ms, 25%) → 保持 → 缓出 min(500ms, 40%)；t≥duration 为 0 */
export function envelopeAt(elapsedMs: number, durationMs: number): number {
  if (!(durationMs > 0) || !(elapsedMs >= 0) || elapsedMs >= durationMs) return 0
  const attack = Math.min(ATTACK_MS, durationMs * 0.25)
  const release = Math.min(RELEASE_MS, durationMs * 0.4)
  if (elapsedMs < attack) return smooth(elapsedMs / attack)
  if (elapsedMs > durationMs - release) return smooth((durationMs - elapsedMs) / release)
  return 1
}

interface Active {
  value: number
  durationMs: number
  startMs: number
  range: ParamRange
  /** 接管时刻的上一电平（折算后的增量），缓入从它出发而不是从 0（同 id 重下发无跳变） */
  fromDelta: number
}

export class DirectDrive {
  private active = new Map<string, Active>()

  /** 下发（同 id 再次下发 = 平滑接管）。false = 无可写空间 / 超并发上限 */
  public start(id: string, value: number, durationMs: number, range: ParamRange, nowMs: number): boolean {
    if (normalizedToDelta(value, range) === 0) return false
    const prev = this.active.get(id)
    if (!prev && this.active.size >= DRIVE_MAX_ACTIVE) return false
    const fromDelta = prev ? this.levelOf(prev, nowMs) : 0
    this.active.set(id, { value, durationMs, startMs: nowMs, range, fromDelta })
    return true
  }

  private levelOf(a: Active, nowMs: number): number {
    const elapsed = nowMs - a.startMs
    const target = normalizedToDelta(a.value, a.range)
    const env = envelopeAt(elapsed, a.durationMs)
    // 缓入段内把「上一电平」按同一包络渐隐，保证接管瞬间连续
    const attack = Math.min(ATTACK_MS, a.durationMs * 0.25)
    const carry = elapsed < attack ? a.fromDelta * (1 - smooth(elapsed / attack)) : 0
    return env * target + carry
  }

  /** 当前时刻各参数的叠加增量；到时的自动出队 */
  public sample(nowMs: number): Array<{ id: string; delta: number }> {
    const out: Array<{ id: string; delta: number }> = []
    for (const [id, a] of this.active) {
      if (nowMs - a.startMs >= a.durationMs) {
        this.active.delete(id)
        continue
      }
      out.push({ id, delta: this.levelOf(a, nowMs) })
    }
    return out
  }

  public isActive(id: string): boolean {
    return this.active.has(id)
  }

  public activeIds(): string[] {
    return [...this.active.keys()]
  }

  public clear(): void {
    this.active.clear()
  }
}
