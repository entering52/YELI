// tests/helpers/subscriptionAnchor.ts
// 「订阅注册不许在调用点 await」这条口径的**共用尺子**（批 258 从批 256 的 `awaitFedTrack` 与
// 批 257 的 `awaitsSubscription` 两份重复实现合并而来 —— 逐窗搬的时候只在锚的文件列表里加一个名字，
// 不再复制断言）。
//
// 抓两种形状：
// ① **直接形**：`track(` 的实参列表里第一个 token 就是 `await`（跨行也算，生产代码就是 `track(` 换行再 `await listen(…)`）。
// ② **中转形**：`const off = await listen(…)` 之后再 `track(off)` —— 它在调用点照样等注册完成，失败照样抛回挂载链，
//    但 `track(` 后面跟的是变量名，① 看不见。
//
// ⚠️ 尺子只在这两份文件（本 helper + 锚）里出现 ⇒ 判据口径改一处就全窗生效。行尾注释里的 `await listen` 不算，
//    所以采集前先剥注释。
const VUE_LIFECYCLE = new Set([
  'onMounted', 'onUnmounted', 'onBeforeMount', 'onBeforeUnmount',
  'onUpdated', 'onBeforeUpdate', 'onErrorCaptured', 'onRenderTracked',
  'onRenderTriggered', 'onServerPrefetch',
])

/** 订阅入口名的形状：`listen` / `onXxx`（`@/api/events` 那批包装）/ `subscribeXxx`（委托那两条）。
 *  ⚠️ 刻意不含 `setupModelChangeListener` —— 它是 `useLive2D` 的内部注册（批 257 在册），不是这里要管的调用点。 */
function isSubscriptionEntry(name: string): boolean {
  const bare = name.split('.').pop() ?? name
  if (VUE_LIFECYCLE.has(bare)) return false
  return /(^|\.)listen$/i.test(name) || /^on[A-Z]/.test(bare) || /subscribe/i.test(bare)
}

/** 返回「先 await 订阅结果再交给登记器」的位置（`:行号 原文`），干净文件返回空数组。
 *  两种形状命中同一个 `await` 时只记一条（按 await token 的下标去重）。 */
export function awaitsSubscription(source: string): string[] {
  const clean = source.replace(/\/\/[^\n]*/g, '')
  const hits = new Map<number, string>()
  const line = (index: number) => clean.slice(0, index).split('\n').length
  const text = (index: number, raw: string) => `${line(index)}: ${raw.replace(/\s+/g, ' ').trim()}`
  for (const m of clean.matchAll(/\btrack\(\s*await\s+/g)) {
    const at = m.index + m[0].indexOf('await')
    hits.set(at, text(at, m[0]))
  }
  for (const m of clean.matchAll(/await\s+([\w.]+)\s*(?:<[^>]*>)?\s*\(/g)) {
    if (hits.has(m.index)) continue
    if (isSubscriptionEntry(m[1])) hits.set(m.index, text(m.index, m[0]))
  }
  return [...hits.entries()].sort((a, b) => a[0] - b[0]).map(([, t]) => t)
}

/** 这个文件里到底有没有登记器调用（锚的分母守卫：改名/搬空的文件不许让「零 await」变成恒真）。 */
export function hasRegistryTrack(source: string): number {
  return (source.replace(/\/\/[^\n]*/g, '').match(/\btrack\(/g) ?? []).length
}
