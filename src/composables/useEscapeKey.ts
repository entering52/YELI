// src/composables/useEscapeKey.ts
// L5 — 弹窗打开期间的窗口级 Escape 兜底（ToolConfirmPopup / AskQuestionPopup 共用）
//
// 卡片自己的 @keydown 只在焦点位于卡片内时收得到按键；用户点了半透明遮罩、焦点落回 body 后，
// Escape 就没人接了——安全门的「不操作 = 拒绝」语义也随之失效。这里在弹窗可见期间把监听挂到 window：
//   · 输入法合成中（isComposing / keyCode 229）的 Escape 是在取消候选词，不是在拒绝，一律忽略；
//   · 卡片内的处理器会 stopPropagation，冒泡不到 window，不会重复触发；
//   · 同一窗口同时开着两个弹窗时，先处理的那个 preventDefault，其余见 defaultPrevented 即跳过——一次按键只取消一个。
import { watch, onUnmounted } from 'vue'

/** 真正的 Escape：不是输入法合成态里的那一下 */
export function isPlainEscape(e: KeyboardEvent): boolean {
  if (e.key !== 'Escape') return false
  return !(e.isComposing || e.keyCode === 229)
}

/** active() 为 true 期间监听 window 级 Escape，触发 onEscape；变为 false 或组件卸载时立即移除 */
export function useEscapeKey(active: () => boolean, onEscape: () => void): void {
  let attached = false
  const handler = (e: KeyboardEvent) => {
    if (e.defaultPrevented || !isPlainEscape(e)) return
    e.preventDefault()
    onEscape()
  }
  const detach = () => {
    if (!attached) return
    window.removeEventListener('keydown', handler)
    attached = false
  }
  watch(active, on => {
    if (on && !attached) {
      window.addEventListener('keydown', handler)
      attached = true
    } else if (!on) {
      detach()
    }
  }, { immediate: true, flush: 'sync' })
  onUnmounted(detach)
}
