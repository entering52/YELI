// src/composables/useClickThroughGate.ts
// L5 — 桌宠点击穿透的唯一开关（2026-12-10 P1）
//
// 两个「需要接管鼠标」的理由合在一起判断：指针命中模型，或指针停在气泡上（滚动长文本、点关闭）。
// 任一成立就关闭穿透，两者都不成立才恢复穿透；只在结果变化时调一次 setClickThrough，避免每次 mousemove 打 IPC。
// 初始假定「穿透中」（与此前 wasHit=false 的语义一致）；组件卸载时若气泡还占着鼠标，先松开再按模型命中恢复。
import { onUnmounted } from 'vue'

export function useClickThroughGate(apply: (passthrough: boolean) => Promise<void>) {
  let modelHit = false
  let bubbleHover = false
  let applied = true

  function sync(): void {
    const passthrough = !(modelHit || bubbleHover)
    if (passthrough === applied) return
    applied = passthrough
    apply(passthrough).catch(e => {
      console.warn('[deskpet] 点击穿透切换失败，鼠标事件可能卡在上一状态（点不动或挡住桌面）:', e)
    })
  }

  function setModelHit(hit: boolean): void {
    modelHit = hit
    sync()
  }

  function setBubbleHover(inside: boolean): void {
    bubbleHover = inside
    sync()
  }

  onUnmounted(() => {
    if (bubbleHover) setBubbleHover(false)
  })

  return { setModelHit, setBubbleHover }
}
