// 设置页「水合期」：首次读取配置完成前，开关不播过渡动画。
//
// 问题：各设置页在异步读配置返回前，开关用 ref(true)/ref(false) 的默认值渲染首帧；配置与默认值相反时，
// 返回的那一刻 `.switch` / `.toggle-track` 的 CSS 过渡会让圆点「从默认态滑向真实态」，看上去像闪烁。
// 做法：页面根节点挂 `:class="{ 'settings-hydrating': hydrating }"`（样式见 styles/settings-shared.css，
// 水合期内 transition: none）；配置读取包进 hydrate()，读完才解除，之后用户手点照常有阻尼动画。
//
// 释放时机（顺序不能换）：
//   ① task 结束（真实值已写进 ref，成功/失败/抛错都算「结束」）
//   ② await nextTick()      —— 真实值提交到 DOM（此时仍带 settings-hydrating，圆点无过渡地落到真实位置）
//   ③ 读一次布局属性         —— 强制浏览器按「带类名 + 真实值」同步算一次样式。过渡取决于变化后的样式：
//                             若 ② 与解除类名落在同一帧，浏览器只会看到「默认态 → 真实态 + 已解除」一次变化，
//                             过渡照样播放；先强制算一遍，之后解除类名就没有属性变化可过渡了
//   ④ hydrating = false
//
// 多个读取（keys）：页面有若干独立的 load*（例如情绪联动页由外壳分别调用两个）时，keys 里的每一项都读完才解除，
//   不会因为第一个读完就提前放开；解除之后再次 hydrate（例如每次切回该 Tab 的刷新）会重新进入水合期，
//   期间值变化同样不播动画，读完再放开。
//
// 失败语义：hydrate 原样返回 task 的结果 / 原样抛出 task 的错误，不吞、不改；失败也会计入「已读完」
// （值停在默认态，没有「滑向真实态」可言，继续禁动画只会让之后的手点失去反馈）。
import { nextTick, onScopeDispose, ref } from 'vue'

const DEFAULT_KEY = 'init'

export function useSettingsHydration(keys: readonly string[] = [DEFAULT_KEY]) {
  /** 水合期标记：为 true 时页面根节点带 settings-hydrating（开关无过渡）。初值 true——首帧就处于水合期 */
  const hydrating = ref(true)

  const waiting = new Set(keys)
  let inflight = 0
  /** 释放令牌：新的 hydrate 开始后，尚未落地的旧释放作废 */
  let epoch = 0
  let disposed = false

  async function release(): Promise<void> {
    const mine = ++epoch
    await nextTick()
    // 强制同步算一次样式（理由见文件头 ③）；读取结果无用，void 掉
    if (typeof document !== 'undefined') void document.documentElement.offsetWidth
    if (mine === epoch && !disposed && inflight === 0 && waiting.size === 0) hydrating.value = false
  }

  /**
   * 包住一次配置读取。`key` 对应构造时的 keys 项；单读取页面省略即可。
   * 返回 / 抛出与 task 完全一致。
   */
  async function hydrate<T>(task: () => T | Promise<T>, key: string = DEFAULT_KEY): Promise<T> {
    inflight++
    epoch++
    hydrating.value = true
    try {
      return await task()
    } finally {
      inflight--
      waiting.delete(key)
      if (inflight === 0 && waiting.size === 0) void release()
    }
  }

  onScopeDispose(() => {
    disposed = true
  })

  return { hydrating, hydrate }
}
