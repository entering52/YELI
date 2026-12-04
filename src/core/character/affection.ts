import type { CharacterState, InteractionInput } from './types'

export const TIER_CONFIGS = [
  { max: 25, tier: 'stranger', resistance: 0.85 },
  { max: 50, tier: 'acquaintance', resistance: 0.70 },
  { max: 75, tier: 'companion', resistance: 0.55 },
  { max: 100, tier: 'bonded', resistance: 0.40 },
] as const

/**
 * 热度折扣（边际递减）的时间窗口与除数。
 *
 * 参考 astrbot_plugin_fish_heart 的实测调优：同一类正向交互 10 分钟内第 n+1 次，
 * 增益按 `1/(1+n/12)` 缩水——连发 30 条会从线性叠加变成明显收敛，
 * 打的是"刷好感"这个具体漏洞（单条消息本身还是所有其它扣算都不动，只是边际收益会随
 * 短时内重复次数衰减）。**只对净正的 raw force 生效**——负向（冲撞/辱骂）不打折，
 * 重复冲撞不应该因热度衰减只交"折扣价"，这是和 fish_heart「负向不打折」同一个设计原则。
 */
const HEAT_WINDOW_MS = 10 * 60 * 1000
const HEAT_SOFTEN_DIVISOR = 12
/** 状态里最多保留这么多条最近正向时间戳（内存/存档上限，超过窗口将被自然裁剪，这个其实是第二道兜底）。 */
const MAX_RECENT_POSITIVE_RECORDS = 200

export function getAffectionTier(score: number): { tier: string; resistance: number } {
  // 阈值数据唯一真相来源：TIER_CONFIGS（此前函数内硬编码第二份，易漂移）
  const cfg = TIER_CONFIGS.find(c => score <= c.max) ?? TIER_CONFIGS[TIER_CONFIGS.length - 1]
  return { tier: cfg.tier, resistance: cfg.resistance }
}

export function calculateDepthScore(state: CharacterState): number {
  return state.affection.score / 100
}

export function applyAffection(state: CharacterState, input: InteractionInput): CharacterState {
  const promptForce = input.role === 'user' ? 1 : 0.5

  const positiveWords = ['谢谢', '喜欢', '好', '棒', '厉害', '可爱', '乖', '爱']
  const negativeWords = ['讨厌', '烦', '滚', '闭嘴', '笨', '蠢', '差劲', '无聊', '走开']
  let wordForce = 0
  for (const word of positiveWords) {
    const regex = new RegExp(word, 'g')
    const matches = input.content.match(regex)
    if (matches) {
      wordForce += matches.length * 0.1
    }
  }
  for (const word of negativeWords) {
    const regex = new RegExp(word, 'g')
    const matches = input.content.match(regex)
    if (matches) {
      wordForce -= matches.length * 0.15
    }
  }

  const emotionalForce = Math.min(input.content.length / 100, 2)
  const resistance = state.affection.resistance
  const now = input.timestamp ?? Date.now()

  // 热度折扣：只在本次 raw force 净正时生效——负向事件不打折（不让重复冲撞因衰减而变便宜）。
  // 先按时间窗口裁剪旧记录：老 state.json 没有这个字段时回退为空数组。
  const priorPositiveAt = (state.interaction.recent_positive_at ?? []).filter(
    t => now - t < HEAT_WINDOW_MS,
  )
  const rawForce = promptForce + wordForce + emotionalForce
  const isPositive = rawForce > 0
  const heatFactor = isPositive ? 1 / (1 + priorPositiveAt.length / HEAT_SOFTEN_DIVISOR) : 1
  const dampedForce = rawForce * heatFactor
  // Resistance dampens: higher resistance → smaller delta
  const delta = dampedForce * (1 - resistance)

  const updatedPositiveAt = isPositive
    ? [...priorPositiveAt, now].slice(-MAX_RECENT_POSITIVE_RECORDS)
    : priorPositiveAt

  // 浮点存储：整数舍入曾导致 delta<0.5 全被抹掉（209 条消息累计 48.5 分却卡在 0）
  const newScore = Math.max(0, Math.min(100, state.affection.score + delta))
  const tierInfo = getAffectionTier(newScore)

  const updatedInteraction = {
    ...state.interaction,
    total_messages: state.interaction.total_messages + 1,
    last_interaction_at: now,
    recent_delta_affection: delta,
    cumulative_delta: state.interaction.cumulative_delta + delta,
    recent_positive_at: updatedPositiveAt,
  }

  const updatedState: CharacterState = {
    ...state,
    affection: {
      ...state.affection,
      score: newScore,
      tier: tierInfo.tier as CharacterState['affection']['tier'],
      resistance: tierInfo.resistance,
    },
    interaction: updatedInteraction,
  }

  return checkWallBreaks(updatedState, delta)
}

export function checkWallBreaks(state: CharacterState, delta: number): CharacterState {
  let { guard, affection, interaction } = state

  const guardLevels = ['open', 'cautious', 'guarded', 'fortress'] as const
  const sensitivityLevels = ['stoic', 'balanced', 'sensitive', 'raw'] as const

  if (delta > 15 && guard.level !== 'fortress') {
    const currentIdx = guardLevels.indexOf(guard.level)
    // 防护降一级: move toward open (more vulnerable)
    const newLevel = guardLevels[Math.max(currentIdx - 1, 0)]
    guard = {
      ...guard,
      level: newLevel,
      wall_breaks_history: [
        ...guard.wall_breaks_history,
        { timestamp: Date.now(), reason: 'strong affection spike', delta },
      ],
    }
    affection = {
      ...affection,
      wall_breaks: [
        ...affection.wall_breaks,
        { timestamp: Date.now(), reason: 'strong affection spike', delta },
      ],
    }
  }

  if (interaction.cumulative_delta > 40) {
    const currentIdx = sensitivityLevels.indexOf(guard.sensitivity)
    if (currentIdx < 3) {
      guard = {
        ...guard,
        sensitivity: sensitivityLevels[currentIdx + 1],
      }
    }
  }

  const depthScore = affection.score / 100
  if (depthScore > 0.75) {
    guard = {
      ...guard,
      level: 'open',
      wall_breaks_history: [],
    }
    affection = {
      ...affection,
      wall_breaks: [],
    }
  }

  if (delta < -15 && affection.score > 50) {
    const currentIdx = guardLevels.indexOf(guard.level)
    // 撤退: guard rebuilds, move toward fortress
    const newLevel = guardLevels[Math.min(currentIdx + 1, 3)]
    guard = {
      ...guard,
      level: newLevel,
      wall_breaks_history: [
        ...guard.wall_breaks_history,
        { timestamp: Date.now(), reason: 'retreat', delta },
      ],
    }
    affection = {
      ...affection,
      wall_breaks: [
        ...affection.wall_breaks,
        { timestamp: Date.now(), reason: 'retreat', delta },
      ],
    }
  }

  return {
    ...state,
    guard,
    affection,
  }
}
