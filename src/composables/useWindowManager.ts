// L5 — bounded native window creation and explicit user-driven reuse.
// Rules: no cross-WebView ready events; close-to-hide is not destruction.
import { ref, readonly, type Ref } from 'vue'
import type { WebviewOptions } from '@tauri-apps/api/webview'
import type { WindowOptions } from '@tauri-apps/api/window'
import { WebviewWindow } from '@tauri-apps/api/webviewWindow'
import { withPrewarmMarker } from '@/core/windowStartup'
import { restoreWindowPosition } from '@/api/window'

type WindowOptions_ = Omit<WebviewOptions, 'x' | 'y' | 'width' | 'height'> & WindowOptions

export interface UseWindowManagerOptions {
  windowOptions: WindowOptions_
  onCreated?: (win: WebviewWindow) => void | Promise<void>
}

function bounded<T>(work: Promise<T>, timeoutMs: number, message: string): Promise<T> {
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error(message)), timeoutMs)
    work.then(resolve, reject).finally(() => clearTimeout(timer))
  })
}

export function createWebviewWindow(label: string, options: WindowOptions_): Promise<WebviewWindow> {
  console.info(`[window:${label}] create`)
  return new Promise((resolve, reject) => {
    let settled = false
    const unlisteners: Array<() => void> = []
    const cleanup = () => {
      clearTimeout(timer)
      unlisteners.splice(0).forEach(unlisten => unlisten())
    }
    const fail = (error: unknown) => {
      if (settled) return
      settled = true
      cleanup()
      reject(error)
    }
    const timer = setTimeout(() => fail(new Error(`Window ${label} creation timed out (10s)`)), 10_000)
    const retain = (registration: Promise<() => void>) => {
      void registration.then(unlisten => {
        if (settled) unlisten()
        else unlisteners.push(unlisten)
      }, fail)
    }
    try {
      const win = new WebviewWindow(label, options)
      // These are SDK instance-local constructor notifications, not a frontend ready handshake.
      // Register synchronously before yielding so even a fast create invoke cannot be missed.
      retain(win.once('tauri://created', async () => {
        if (settled) return
        settled = true
        cleanup()
        console.info(`[window:${label}] created`)
        // 建窗后回到上次关机记住的坐标。`WindowOptions_` 类型本身就剔掉了 x/y，
        // 所以这里是所有经本收口创建的窗口**唯一**的定位落点；Rust 侧没有存档时
        // 保持创建默认位置不动（window_manager.rs::restore_position 的 None 分支）。
        // 必须 await 后再 resolve：yeli_window 首次建窗带位置参数时，调用方的 applyPosition
        // 要在存档回位落地之后执行，否则可能被稍后完成的 restoreWindowPosition 覆盖。
        await restoreWindowPosition(label).catch((e) => { console.warn(`[window:${label}] restoreWindowPosition 失败:`, e) })
        resolve(win)
      }))
      retain(win.once('tauri://error', event => fail(event.payload)))
    } catch (error) { fail(error) }
  })
}

// ── 窗口实例缓存 ──
// close-to-hide 的窗口仍存活，但 getByLabel 对隐藏窗口的查找不可靠，
// 导致重开时误判"不存在"→ 创建同名窗口失败。改为创建/查得后缓存实例，
// 监听 tauri://destroyed 清除缓存；重开优先走缓存 show()+setFocus()。
const windowCache = new Map<string, WebviewWindow>()

// 预热进行中（in-flight）登记：同 label 的预热只跑一份，且 open() 撞上预热时先等它落地再走缓存激活。
// 否则预热的 createWebviewWindow 还没 resolve（缓存里还没有），open() 会再建一个同名窗口，
// 两次 new WebviewWindow 同 label ⇒ 后一个被 Rust 拒绝，用户看到「打开窗口失败」。
const inFlightPrewarms = new Map<string, Promise<void>>()

/** open() 最多等预热这么久；与 createWebviewWindow 自身的建窗超时同档，预热卡死不得连带卡死 open()。 */
const PREWARM_WAIT_MS = 10_000

/** 仅供测试重置模块级缓存 */
export function _resetWindowCacheForTests(): void {
  windowCache.clear()
  inFlightPrewarms.clear()
  for (const t of tracked.values()) t.dispose()
  tracked.clear()
  for (const timer of refreshTimers.values()) clearTimeout(timer)
  refreshTimers.clear()
  visibleStates.clear()
}

// ── 真实可见状态（2026-12-10 P2：主窗快捷按钮高亮的唯一依据）──
// 按 label 共享一份 ref：「已创建、显示中、未最小化」才为 true；隐藏 / 最小化 / 销毁 / 未创建都是 false。
// 事件驱动、不轮询：目标窗口的 focus / blur / resize（最小化与还原都会触发）/ close-requested / destroyed
// 到达后，合并 60ms 再向原生读一次 isVisible + isMinimized。合并的原因：关闭请求与随后的 hide 顺序不定，
// 立刻读可能读到「还开着」。窗口在主窗失焦时被外部隐藏这类漏网情况，由主窗重新获得焦点时统一重读兜住。
const visibleStates = new Map<string, Ref<boolean>>()
const tracked = new Map<string, { win: WebviewWindow; dispose: () => void }>()
const refreshTimers = new Map<string, ReturnType<typeof setTimeout>>()
const VISIBILITY_SETTLE_MS = 60

function visibleRef(label: string): Ref<boolean> {
  let r = visibleStates.get(label)
  if (!r) {
    r = ref(false)
    visibleStates.set(label, r)
  }
  return r
}

async function readVisibility(label: string, win: WebviewWindow): Promise<void> {
  try {
    const [visible, minimized] = await Promise.all([win.isVisible(), win.isMinimized()])
    if (tracked.get(label)?.win !== win) return
    visibleRef(label).value = visible && !minimized
  } catch {
    // 窗口已销毁 / 未授权 / 测试替身没有这两个方法：读不到就算没开着，绝不保留可能过时的 true
    if (tracked.get(label)?.win === win) visibleRef(label).value = false
  }
}

function scheduleVisibilityRead(label: string): void {
  const prev = refreshTimers.get(label)
  if (prev) clearTimeout(prev)
  refreshTimers.set(label, setTimeout(() => {
    refreshTimers.delete(label)
    const t = tracked.get(label)
    if (t) void readVisibility(label, t.win)
  }, VISIBILITY_SETTLE_MS))
}

function untrack(label: string, win: WebviewWindow): void {
  const t = tracked.get(label)
  if (t?.win !== win) return
  t.dispose()
  tracked.delete(label)
  visibleRef(label).value = false
}

function trackVisibility(label: string, win: WebviewWindow): void {
  if (tracked.get(label)?.win === win) return
  tracked.get(label)?.dispose()
  const unlisteners: Array<() => void> = []
  let disposed = false
  tracked.set(label, {
    win,
    dispose: () => {
      disposed = true
      unlisteners.splice(0).forEach(u => u())
    },
  })
  if (typeof win.listen !== 'function') return
  const on = (event: string, handler: () => void) => {
    try {
      void win.listen(event, handler).then(u => { if (disposed) u(); else unlisteners.push(u) }, () => {})
    } catch { /* 监听注册同步失败：这一路放弃，主窗重新聚焦时的统一重读仍会纠正 */ }
  }
  for (const event of ['tauri://focus', 'tauri://blur', 'tauri://resize']) on(event, () => scheduleVisibilityRead(label))
  // 关闭请求在这几个窗口上一律被换成 hide：先置 false（按钮立刻熄灭），稍后再读一次真实状态
  on('tauri://close-requested', () => {
    visibleRef(label).value = false
    scheduleVisibilityRead(label)
  })
  on('tauri://destroyed', () => untrack(label, win))
  void readVisibility(label, win)
}

/** 重读全部已跟踪窗口的可见状态（主窗重新获得焦点时调用，兜住漏掉的状态变化） */
export function refreshWindowVisibility(): void {
  for (const label of tracked.keys()) scheduleVisibilityRead(label)
}

/** 某个窗口当前是否真的开着（只读；未创建的 label 也返回一个 false） */
export function windowVisible(label: string): Readonly<Ref<boolean>> {
  return readonly(visibleRef(label))
}

function cacheWindow(label: string, win: WebviewWindow): void {
  windowCache.set(label, win)
  trackVisibility(label, win)
  try {
    void win.once('tauri://destroyed', () => {
      if (windowCache.get(label) === win) windowCache.delete(label)
    }).catch(() => {
      // 监听注册失败（窗口可能已销毁）——放弃缓存
      if (windowCache.get(label) === win) windowCache.delete(label)
    })
  } catch {
    // once 同步失败不阻断激活流程
  }
}

// unminimize 是「最小化态下 show 变 no-op」的预防性前置，best-effort：
// 它需要单独的 capability 授权，被拒时若向上抛会吃掉整条激活链（窗口再也显示不出来）。
// 全库其余调用点（DeskPetView.vue / SettingsView.vue）同此约定。
async function activateWindow(win: WebviewWindow): Promise<void> {
  await win.unminimize().catch((e) => { console.warn(`[window] unminimize 被拒（缺 capability），继续 show/focus：${win.label}`, e); })
  await win.show()
  await win.setFocus()
  // show + focus 都成功了：按钮立刻点亮（随后的 focus 事件会再向原生核实一次）
  if (tracked.get(win.label)?.win === win) visibleRef(win.label).value = true
}

/**
 * 启动期预创建：建窗即隐藏（`visible: false`）+ 写入实例缓存，首次点击直接走
 * 缓存激活路径（unminimize→show→focus），省掉 WebView2 冷启动与 SPA 引导。
 * 预创建窗带 `yeli-prewarm` 标记 → 自身的 windowStartup 跳过首帧自显示，
 * 不会在预热时弹出来。已存在/已缓存则原样登记，绝不重复建同名窗口。
 */
export async function prewarmWindow(
  label: string,
  url: string,
  options: UseWindowManagerOptions,
): Promise<void> {
  // 同步登记（async 函数体在首个 await 前同步执行）：紧接着的第二次调用 / open() 一定看得到。
  const pending = inFlightPrewarms.get(label)
  if (pending) return pending
  const run: Promise<void> = doPrewarm(label, url, options).finally(() => {
    // 身份比对：测试重置后同 label 可能已登记了新的一份，别误删。
    if (inFlightPrewarms.get(label) === run) inFlightPrewarms.delete(label)
  })
  inFlightPrewarms.set(label, run)
  return run
}

async function doPrewarm(
  label: string,
  url: string,
  options: UseWindowManagerOptions,
): Promise<void> {
  if (windowCache.has(label)) return
  const existing = await WebviewWindow.getByLabel(label).catch(() => null)
  if (existing) {
    cacheWindow(label, existing)
    return
  }
  const created = await createWebviewWindow(label, {
    ...options.windowOptions,
    url: withPrewarmMarker(url),
  })
  cacheWindow(label, created)
  if (options.onCreated) await options.onCreated(created)
}

export function useWindowManager(label: string, url: string, options: UseWindowManagerOptions) {
  const isOpening = ref(false)
  const error = ref<string | null>(null)
  const visible = windowVisible(label)
  let opening = false

  async function open() {
    if (opening) return
    opening = true
    isOpening.value = true
    error.value = null
    console.info(`[window:${label}] open requested`)
    try {
      // 0. 同 label 预热进行中：等它落地（成功 ⇒ 下面直接命中缓存）。预热失败/超时只记日志，
      //    继续走下面的 缓存 → 查找 → 建窗 原路径，不让一次预热异常卡死 open()。
      const prewarming = inFlightPrewarms.get(label)
      if (prewarming) {
        console.info(`[window:${label}] waiting for in-flight prewarm`)
        await bounded(prewarming, PREWARM_WAIT_MS, 'Window prewarm wait timed out').catch((e) => {
          console.warn(`[window:${label}] 预热未成功，退回常规打开路径:`, e)
        })
      }
      // 1. 缓存实例优先（隐藏窗口仍存活，直接激活）
      const cached = windowCache.get(label)
      if (cached) {
        try {
          console.info(`[window:${label}] reuse (cached)`)
          await bounded(activateWindow(cached), 5000, 'Window activation timed out')
          return
        } catch {
          // 缓存实例已失效（被外部销毁等）——清除后继续查找
          if (windowCache.get(label) === cached) windowCache.delete(label)
        }
      }
      // 2. 兜底查找（窗口可能由早期会话创建而缓存已丢失，如 hub 页面刷新）
      const existing = await bounded(WebviewWindow.getByLabel(label), 5000, 'Window lookup timed out')
      if (existing) {
        console.info(`[window:${label}] reuse`)
        cacheWindow(label, existing)
        await bounded(activateWindow(existing), 5000, 'Window activation timed out')
        return
      }
      // 3. 创建并缓存
      const created = await createWebviewWindow(label, { ...options.windowOptions, url })
      cacheWindow(label, created)
      if (options.onCreated) {
        await bounded(Promise.resolve(options.onCreated(created)), 5000, 'Window initialization timed out')
      }
    } catch (e) {
      // A timeout cannot cancel native creation. Do not close by label: the late window
      // may already be alive/reused, and these windows intercept close as hide anyway.
      // 创建可能因同名隐藏窗口已存在而失败——放弃前强制重查并激活一次。
      try {
        const recovered = await bounded(WebviewWindow.getByLabel(label), 5000, 'Window lookup timed out')
        if (recovered) {
          console.info(`[window:${label}] reuse (recovered)`)
          cacheWindow(label, recovered)
          await bounded(activateWindow(recovered), 5000, 'Window activation timed out')
          return
        }
      } catch { /* 这里刻意不吞：原始错误由紧接着下面的 console.warn 带 err 报出去，此处只是不覆盖 error.value */ }
      const msg = typeof e === 'string' ? e : (e as Error)?.message || '打开窗口失败'
      error.value = msg
      console.warn(`[useWindowManager] ${label}: ${msg}`, e)
    } finally {
      opening = false
      isOpening.value = false
    }
  }
  return { isOpening, error, visible, open }
}
