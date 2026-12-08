// 空闲期调度：优先 requestIdleCallback，没有则退回定时器。
// 用于「启动后不急、但别抢首帧」的后台活（如辅助窗口预热）——调用方拿到取消函数，卸载时释放。

export interface RunWhenIdleOptions {
  /** requestIdleCallback 的最迟触发时间（持续忙时也保证会跑）。默认 3000ms。 */
  timeout?: number
  /** 没有 requestIdleCallback 时的退化延迟。默认 800ms。 */
  fallbackMs?: number
}

/** 空闲时执行一次 `task`；返回取消函数（已执行或已取消后调用无副作用）。 */
export function runWhenIdle(task: () => void, options: RunWhenIdleOptions = {}): () => void {
  const { timeout = 3000, fallbackMs = 800 } = options
  if (typeof requestIdleCallback === 'function') {
    const id = requestIdleCallback(() => task(), { timeout })
    return () => cancelIdleCallback(id)
  }
  const id = setTimeout(task, fallbackMs)
  return () => clearTimeout(id)
}
