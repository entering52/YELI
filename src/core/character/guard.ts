import type { GuardTopology } from './types'

export function computeGuardAverage(topology: GuardTopology): number {
  const domains = Object.values(topology)
  const sum = domains.reduce((acc, val) => acc + val, 0)
  return sum / domains.length
}

export function computeGuardLevel(average: number): 'open' | 'cautious' | 'guarded' | 'fortress' {
  if (average < 0.25) return 'open'
  if (average < 0.5) return 'cautious'
  if (average < 0.75) return 'guarded'
  return 'fortress'
}
