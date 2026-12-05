import { describe, it, expect } from 'vitest'
import { applyAffection } from '@/core/character/affection'
import type { CharacterState, InteractionInput } from '@/core/character/types'

/**
 * 最小合法 CharacterState（不经 index.ts，避免拉入 tauri fs 依赖）。
 * 默认停在 score=10（stranger 档，resistance=0.85），远离 25 的档位边界——
 * 本文件所有用例的单次 delta 都在 0.2 以内，5 次累加也不会跨档，
 * 避免"resistance 因跨档变化"把热度折扣的效果盖掉。
 */
function baseState(overrides?: Partial<CharacterState['interaction']>): CharacterState {
  return {
    version: 1,
    affection: {
      score: 10,
      tier: 'stranger',
      resistance: 0.85,
      floor: 0,
      trust_distance: 1.0,
      wall_breaks: [],
    },
    guard: {
      level: 'open',
      modifier: 1.0,
      topology: {
        tactical_analysis: 0,
        vulnerability: 0,
        power_dynamics: 0,
        self_as_construct: 0,
        relationships: 0,
        past_weakness: 0,
        mortality_grief: 0,
        existential_cost: 0,
      },
      sensitivity: 'balanced',
      wall_breaks_history: [],
    },
    entropy: { last_session_at: null, days_since_last: 0, last_decay_applied_at: null },
    interaction: {
      total_messages: 0,
      total_sessions: 0,
      last_interaction_at: null,
      recent_delta_affection: 0,
      cumulative_delta: 0,
      recent_positive_at: [],
      ...overrides,
    },
  }
}

function userMsg(content: string, timestamp: number): InteractionInput {
  return { content, role: 'user', timestamp }
}

describe('applyAffection — 热度折扣（边际递减）', () => {
  it('窗口内首次正向交互没有折扣（n=0 → factor=1）', () => {
    const state = baseState()
    const t0 = 1_000_000
    const result = applyAffection(state, userMsg('你好呀', t0))

    // "你好呀" 含关键词"好"（positiveWords 命中一次 +0.1）+ promptForce(1) + emotionalForce(3/100)
    // 未打折时：raw=1.13，resistance=0.85 → delta = 1.13 * 0.15
    expect(result.interaction.recent_delta_affection).toBeCloseTo(1.13 * 0.15, 6)
    expect(result.interaction.recent_positive_at).toEqual([t0])
  })

  it('窗口内快速重复正向交互的边际收益持续递减', () => {
    let state = baseState()
    const deltas: number[] = []
    const t0 = 1_000_000
    // 连续 5 次同样的话，每次间隔 1 秒（远小于 10 分钟窗口），应全部落在同一热度窗口内
    for (let i = 0; i < 5; i++) {
      state = applyAffection(state, userMsg('谢谢你', t0 + i * 1000))
      deltas.push(state.interaction.recent_delta_affection)
    }
    // 每一条的边际收益必须严格小于前一条（1/(1+n/12) 单调递减）
    for (let i = 1; i < deltas.length; i++) {
      expect(deltas[i]).toBeLessThan(deltas[i - 1])
    }
    // 第 5 条（n=4）相对第 1 条（n=0）应正好缩水为 1/(1+4/12) 倍——与具体 raw force 大小无关
    const ratio = deltas[4] / deltas[0]
    expect(ratio).toBeCloseTo(1 / (1 + 4 / 12), 6)
  })

  it('超出热度窗口（10 分钟）的旧记录不计入折扣因子', () => {
    const t0 = 1_000_000
    // 预置 3 条"10 分钟前"的正向记录（超出窗口，应被过滤掉，不产生折扣）
    const staleState = baseState({
      recent_positive_at: [t0 - 11 * 60 * 1000, t0 - 20 * 60 * 1000, t0 - 30 * 60 * 1000],
    })
    const freshState = baseState({ recent_positive_at: [] })

    const staleResult = applyAffection(staleState, userMsg('你好呀', t0))
    const freshResult = applyAffection(freshState, userMsg('你好呀', t0))

    // 两者都应该是 n=0（factor=1）的满额收益，彼此相等
    expect(staleResult.interaction.recent_delta_affection).toBeCloseTo(
      freshResult.interaction.recent_delta_affection,
      6,
    )
    // 超窗记录应被裁剪掉，不会在新数组里继续存在
    expect(staleResult.interaction.recent_positive_at).toEqual([t0])
  })

  it('负向交互（净负 raw force）不受热度折扣影响，重复冲撞不会变便宜', () => {
    let state = baseState()
    const t0 = 1_000_000
    const deltas: number[] = []
    // "滚" ×8：wordForce = -1.2，加上 promptForce(1) + emotionalForce(0.08) 后 raw = -0.12（净负）
    for (let i = 0; i < 4; i++) {
      state = applyAffection(state, userMsg('滚滚滚滚滚滚滚滚', t0 + i * 1000))
      deltas.push(state.interaction.recent_delta_affection)
    }
    // 负向事件不进入 recent_positive_at，彼此 delta 应完全相等（没有任何折扣/递减）
    for (let i = 1; i < deltas.length; i++) {
      expect(deltas[i]).toBeCloseTo(deltas[0], 6)
    }
    expect(deltas[0]).toBeLessThan(0)
    expect(state.interaction.recent_positive_at).toEqual([])
  })

  it('缺少 recent_positive_at 字段的旧 state.json 不会崩溃（回退为空数组）', () => {
    const state = baseState()
    // 模拟迁移前写入的旧存档：没有这个字段
    // @ts-expect-error 故意构造缺字段的旧存档形态
    delete state.interaction.recent_positive_at
    expect(() => applyAffection(state, userMsg('你好', 1_000_000))).not.toThrow()
  })
})
