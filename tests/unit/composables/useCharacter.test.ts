import { describe, it, expect, vi } from 'vitest'
import { useCharacter } from '@/composables/useCharacter'

// 2026-09-22：athenaeum 记忆系统已移除（职责由 Rust anima 接管），故不再 vi.mock 它
// 2026-12-01：drift.ts/dream.ts/anchor.ts/blindspot.ts 已删除（模板拼句生成假内心独白，
// 从未被 prompt/UI 消费），不再需要 mock 它们。
vi.mock('@/core/character', () => ({
  initCharacterSystem: vi.fn(),
  saveCharacterState: vi.fn(),
  loadCharacterState: vi.fn(),
  seedCharacterFromPersona: vi.fn(),
}))
vi.mock('@/core/character/affection', () => ({ applyAffection: vi.fn(() => ({ state: {} })) }))
vi.mock('@/core/character/entropy', () => ({ applySessionGap: vi.fn(), calculateDaysSince: vi.fn(() => 0) }))

describe('useCharacter', () => {
  it('initial state has null characterState and zero affection', () => {
    const char = useCharacter()

    expect(char.characterState.value).toBeNull()
    expect(char.isInitialized.value).toBe(false)
    expect(char.affectionScore.value).toBe(0)
    expect(char.affectionTier.value).toBe('stranger')
    expect(char.companionDays.value).toBe(0)
  })

  it('getAffectionInfo returns default values when no state', () => {
    const char = useCharacter()
    const info = char.getAffectionInfo()

    expect(info).toEqual({
      score: 0,
      tier: 'stranger',
      resistance: 0.85,
    })
  })
})
