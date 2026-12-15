// L5/L6 — per-WebView retained readiness and first-display policy.
// Rules: no cross-window ready events; hub/float retain their native display owners.
import { nextTick } from 'vue'
import type { Window } from '@tauri-apps/api/window'
import { WINDOW_LABELS, isFloatOverlayLabel } from './windowLabels'

export type ViewOutcome = 'ready' | 'failed'
let complete: (outcome: ViewOutcome) => void
const readiness = new Promise<ViewOutcome>(resolve => { complete = resolve })
let settled = false
let showing: Promise<void> | null = null

/**
 * 启动期预创建窗口的 URL 标记。带此标记的窗口由 hub 显式激活（useWindowManager
 * 的复用路径）显示，**不自行 show**——否则预创建即等于立刻弹出。标记随 url
 * 在建窗时写入，不经事件握手，无 emit/once 时序竞态。
 */
export const PREWARM_PARAM = 'yeli-prewarm'

/** 给预创建窗口的 url 附加标记（保留原有 query）。 */
export function withPrewarmMarker(url: string): string {
  const [path, query = ''] = url.split('?')
  const params = new URLSearchParams(query)
  params.set(PREWARM_PARAM, '1')
  return `${path}?${params.toString()}`
}

/** 当前窗口是否为启动期预创建（据此跳过首帧自显示）。 */
export function isPrewarmedWindow(): boolean {
  try {
    return new URLSearchParams(window.location.search).has(PREWARM_PARAM)
  } catch {
    return false
  }
}

export function markViewMounted(outcome: ViewOutcome): void {
  if (settled) return
  settled = true
  complete(outcome)
}

export function waitForView(timeoutMs = 12_000): Promise<ViewOutcome> {
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error('View mount timed out')), timeoutMs)
    void readiness.then(outcome => { clearTimeout(timer); resolve(outcome) })
  })
}

export function showInitialWindow(win: Pick<Window, 'label' | 'show'>): Promise<void> {
  if (win.label === WINDOW_LABELS.hub || isFloatOverlayLabel(win.label)) return Promise.resolve()
  // 预创建窗口：首次显示由 hub 的激活路径负责，自显示会让预热变成「提前弹出」。
  if (isPrewarmedWindow()) return Promise.resolve()
  if (showing) return showing
  showing = (async () => {
    const key = `yeli:window-shown:${win.label}`
    try {
      if (sessionStorage.getItem(key)) return
    } catch (error) {
      console.warn(`[window:${win.label}] display marker unavailable`, error)
      // A reload must not resurrect an intentionally hidden window when storage fails.
      if (performance.getEntriesByType('navigation').some(entry => (entry as PerformanceNavigationTiming).type === 'reload')) return
    }
    await nextTick()
    // Hidden WebViews may throttle rAF; this is a bounded paint opportunity, not a ready event.
    await new Promise<void>(resolve => {
      let frame = 0
      const finish = () => { clearTimeout(timer); cancelAnimationFrame(frame); resolve() }
      const timer = setTimeout(finish, 200)
      frame = requestAnimationFrame(finish)
    })
    await win.show()
    try { sessionStorage.setItem(key, '1') }
    catch (error) { console.warn(`[window:${win.label}] cannot persist display marker`, error) }
    console.info(`[window:${win.label}] initial show`)
  })().catch(error => {
    showing = null
    throw error
  })
  return showing
}
