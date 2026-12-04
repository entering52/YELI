import { ref } from 'vue'
import { initCharacterSystem, saveCharacterState, loadCharacterState, seedCharacterFromPersona } from '@/core/character'
import { applyAffection } from '@/core/character/affection'
import { applySessionGap, calculateDaysSince } from '@/core/character/entropy'
import type { CharacterState, InteractionInput } from '@/core/character/types'

export function useCharacter() {
  const characterState = ref<CharacterState | null>(null)
  const isInitialized = ref(false)
  const companionDays = ref(0)
  const affectionScore = ref(0)
  const affectionTier = ref('stranger')

  async function initialize(): Promise<void> {
    try {
      // 2026-09-22：不再 `athenaeum.init()`（该记忆系统已移除）——anima 记忆由 Rust 侧
      // AnimaState 自行初始化，前端无需建表。
      const state = await initCharacterSystem()
      characterState.value = state
      affectionScore.value = state.affection.score
      affectionTier.value = state.affection.tier
      isInitialized.value = true
    } catch (e) {
      console.error('[useCharacter] init failed:', e)
    }
  }

  async function onUserMessage(input: InteractionInput): Promise<void> {
    if (!characterState.value) return

    // 1. Check session gap
    const lastSession = characterState.value.entropy.last_session_at
    if (lastSession) {
      const daysGap = calculateDaysSince(lastSession)
      if (daysGap >= 1) {
        characterState.value = applySessionGap(characterState.value, daysGap)
      }
    }

    // 2. Apply affection from user message
    characterState.value = applyAffection(characterState.value, input)

    // 3. Update reactive refs
    affectionScore.value = characterState.value.affection.score
    affectionTier.value = characterState.value.affection.tier

    // 4. Persist
    await saveCharacterState(characterState.value)
  }

  async function onAssistantResponse(input: InteractionInput): Promise<void> {
    if (!characterState.value) return

    characterState.value = applyAffection(characterState.value, input)

    affectionScore.value = characterState.value.affection.score
    affectionTier.value = characterState.value.affection.tier

    await saveCharacterState(characterState.value)
  }

  async function onPersonaChange(prompt: string): Promise<void> {
    if (!characterState.value || !isInitialized.value) return
    try {
      await seedCharacterFromPersona(prompt)
      const updated = await loadCharacterState()
      if (updated) {
        characterState.value = updated
        affectionScore.value = updated.affection.score
        affectionTier.value = updated.affection.tier
      }
    } catch (e) {
      console.warn('[useCharacter] onPersonaChange failed:', e)
    }
  }

  /** 轻量重载（2026-08-24）：从磁盘重读 character state 并同步派生 ref。
   *  useCharacter 是组件级实例（hub / chat-room 各一份），聊天窗口演化写盘后
   *  hub 实例不会自动感知——hub 聚焦时调 refresh 取最新亲密度，主界面显示
   *  与真实数据保持同步（initialize 太重：会重跑全套周期）。 */
  async function refresh(): Promise<void> {
    try {
      const updated = await loadCharacterState()
      if (updated) {
        characterState.value = updated
        affectionScore.value = updated.affection.score
        affectionTier.value = updated.affection.tier
      }
    } catch {
      // 刷新失败保留旧值（磁盘不可用/文件损坏由 initialize 路径处理）
    }
  }

  function getAffectionInfo() {
    if (!characterState.value) return { score: 0, tier: 'stranger', resistance: 0.85 }
    const s = characterState.value.affection
    return { score: s.score, tier: s.tier, resistance: s.resistance }
  }

  return {
    characterState,
    isInitialized,
    companionDays,
    affectionScore,
    affectionTier,
    initialize,
    refresh,
    onUserMessage,
    onAssistantResponse,
    getAffectionInfo,
    onPersonaChange,
  }
}
