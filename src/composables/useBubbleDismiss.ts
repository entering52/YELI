// src/composables/useBubbleDismiss.ts
// L5 — 角色气泡的「手动关闭」状态（hub 与 deskpet 共用）
//
// 关闭按钮只把当下这一轮藏起来：
//   · 关闭时若有轮次键（流式回合 id / 桌宠转发轮次），这一轮后续 chunk、状态文案到来都保持隐藏；
//   · 轮次换成别的键 → 新的一轮，恢复显示；
//   · 轮次结束（键变 null）→ 降级为「文本抑制」：只藏关闭那一刻 / 收尾那一刻的同一段文字，
//     收尾瞬间残留的同轮文本不会闪回，此后任何不同的新气泡（独立提示、下一句回复）照常弹出；
//   · 关闭时没有轮次（普通提示气泡）→ 直接文本抑制，内容一变即恢复。
import { computed, shallowRef, watch, type Ref } from 'vue'

interface Suppression {
  round: string | null
  text: string
}

export function useBubbleDismiss(message: Ref<string>, roundKey: Ref<string | null>) {
  const suppressed = shallowRef<Suppression | null>(null)

  watch(roundKey, key => {
    const s = suppressed.value
    if (!s || s.round === null || key === s.round) return
    suppressed.value = key === null ? { round: null, text: message.value } : null
  })

  watch(message, text => {
    const s = suppressed.value
    if (s && s.round === null && text !== s.text) suppressed.value = null
  })

  const visible = computed(() => {
    if (!message.value) return false
    const s = suppressed.value
    if (!s) return true
    if (s.round !== null) return roundKey.value !== s.round
    return message.value !== s.text
  })

  function dismiss(): void {
    suppressed.value = { round: roundKey.value, text: message.value }
  }

  return { visible, dismiss }
}
