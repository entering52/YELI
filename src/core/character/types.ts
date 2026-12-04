export interface AffectionState {
  score: number
  tier: 'stranger' | 'acquaintance' | 'companion' | 'bonded'
  resistance: number
  floor: number
  trust_distance: number
  wall_breaks: WallBreakEntry[]
}

export interface WallBreakEntry {
  timestamp: number
  reason: string
  delta: number
}

export interface GuardState {
  level: 'open' | 'cautious' | 'guarded' | 'fortress'
  modifier: number
  topology: GuardTopology
  sensitivity: 'stoic' | 'balanced' | 'sensitive' | 'raw'
  wall_breaks_history: WallBreakEntry[]
}

export interface GuardTopology {
  tactical_analysis: number
  vulnerability: number
  power_dynamics: number
  self_as_construct: number
  relationships: number
  past_weakness: number
  mortality_grief: number
  existential_cost: number
}

export interface EntropyState {
  last_session_at: number | null
  days_since_last: number
  last_decay_applied_at: number | null
}

export interface InteractionState {
  total_messages: number
  total_sessions: number
  last_interaction_at: number | null
  recent_delta_affection: number
  cumulative_delta: number
  /** 最近一次"热度窗口"（applyAffection 边际递减）内净正交互的时间戳，按时间剩裁，只为计算折扣因子存在。 */
  recent_positive_at: number[]
}

export interface CharacterState {
  version: number
  affection: AffectionState
  guard: GuardState
  entropy: EntropyState
  interaction: InteractionState
}

export interface InteractionInput {
  content: string
  role: 'user' | 'assistant'
  timestamp?: number
}
