import type { CharacterState, GuardTopology } from './types'
import { getAffectionTier } from './affection'
import { computeGuardAverage, computeGuardLevel } from './guard'

export function calculateDaysSince(lastTimestamp: number): number {
  return Math.max(0, (Date.now() - lastTimestamp) / 86400000)
}

export function applySessionGap(state: CharacterState, daysSinceLast: number): CharacterState {
  const decayMultiplier = Math.pow(1 - 0.015, daysSinceLast)
  // 浮点存储（与 applyAffection 一致）：舍入会冻结小幅衰减
  const floor = state.affection.score * 0.3
  const newScore = Math.max(floor, Math.min(100, state.affection.score * decayMultiplier))

  const tierInfo = getAffectionTier(newScore)

  const topology = { ...state.guard.topology }
  const keys = Object.keys(topology) as (keyof GuardTopology)[]
  const guardRecoveryFactor = Math.min(daysSinceLast * 0.005, 1.0)

  for (const key of keys) {
    const newVal = topology[key] + (0.7 - topology[key]) * guardRecoveryFactor
    topology[key] = Math.max(0, Math.min(1, newVal))
  }

  const average = computeGuardAverage(topology)
  const guardLevel = computeGuardLevel(average)

  return {
    ...state,
    affection: {
      ...state.affection,
      score: newScore,
      tier: tierInfo.tier as CharacterState['affection']['tier'],
      resistance: tierInfo.resistance,
    },
    guard: {
      ...state.guard,
      topology,
      level: guardLevel,
    },
    entropy: {
      last_session_at: Date.now(),
      days_since_last: daysSinceLast,
      last_decay_applied_at: Date.now(),
    },
  }
}
