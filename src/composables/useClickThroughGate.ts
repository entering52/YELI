// src/composables/useClickThroughGate.ts
// L5 — 桌宠点击穿透的唯一开关（2026-12-10 P1；P2 加后端同步与重开滞回）
//
// 两个「需要接管鼠标」的理由合在一起判断：指针命中模型，或指针停在气泡上（滚动长文本、点关闭）。
// - 任一成立 ⇒ **立即**关闭穿透；
// - 两者都不成立 ⇒ 等 `reenableDelayMs`（默认 200ms）内一直不成立才重新开穿透。滞回的原因：指针刚从窗外
//   进来、或贴着透明边角掠过时，命中结果会在几十毫秒内来回翻，立刻锁回穿透会让窗口在两态间抖；
// - 只在结果真正变化时调一次 setClickThrough，避免每次 mousemove 都打 IPC。
//
// 后端同步：Windows 上穿透开启后窗口收不到任何鼠标事件，由 Rust 轮询光标（rpc/click_through.rs）：
// - 光标从窗外进入 ⇒ Rust 已自行恢复接收鼠标并发 `deskpet://click-through { clickThrough:false }`
//   ⇒ 调 `syncFromBackend(false)`，只对齐 applied、不再回调 setClickThrough（Rust 已经做了）；
// - 光标停在窗内 ⇒ Rust 发窗口内坐标，宿主做命中测试后照常调 setModelHit。
// 初始假定「穿透中」（与此前 wasHit=false 的语义一致）；卸载时若气泡还占着鼠标，先松开再按模型命中恢复。
import { onUnmounted } from 'vue'

export const CLICK_THROUGH_REENABLE_MS = 200

export function useClickThroughGate(
  apply: (passthrough: boolean) => Promise<void>,
  reenableDelayMs: number = CLICK_THROUGH_REENABLE_MS,
) {
  let modelHit = false
  let bubbleHover = false
  let applied = true
  let reenableTimer: ReturnType<typeof setTimeout> | null = null

  const wanted = () => !(modelHit || bubbleHover)

  function cancelReenable(): void {
    if (reenableTimer) clearTimeout(reenableTimer)
    reenableTimer = null
  }

  function commit(passthrough: boolean): void {
    applied = passthrough
    apply(passthrough).catch(e => {
      console.warn('[deskpet] 点击穿透切换失败，鼠标事件可能卡在上一状态（点不动或挡住桌面）:', e)
    })
  }

  function sync(): void {
    if (!wanted()) {
      // 需要接管鼠标：立即生效，并作废任何在途的「重开穿透」
      cancelReenable()
      if (applied) commit(false)
      return
    }
    if (applied || reenableTimer) return
    reenableTimer = setTimeout(() => {
      reenableTimer = null
      if (wanted() && !applied) commit(true)
    }, reenableDelayMs)
  }

  function setModelHit(hit: boolean): void {
    modelHit = hit
    sync()
  }

  function setBubbleHover(inside: boolean): void {
    bubbleHover = inside
    sync()
  }

  /** Rust 已经改了窗口状态（目前只有「光标进入 ⇒ 恢复接收鼠标」这一种）：对齐 applied，随后按当前命中重新评估 */
  function syncFromBackend(clickThrough: boolean): void {
    cancelReenable()
    applied = clickThrough
    sync()
  }

  onUnmounted(() => {
    cancelReenable()
    if (bubbleHover) {
      bubbleHover = false
      if (wanted() && !applied) commit(true)
    }
  })

  return { setModelHit, setBubbleHover, syncFromBackend }
}
