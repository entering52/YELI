// L5 组合式工具 — Tauri 事件订阅的竞态安全封装（R47：所有事件订阅必须在组件/窗口
// 卸载时 unlisten()，禁止泄漏监听器）。
//
// 修复的竞态（2026-09-16，X-1）：组件在 onMounted 里 `unlisten = await listen(...)`
// 与 onUnmounted 之间存在窗口期——组件若在 listen() resolve 前卸载，onUnmounted 看到
// unlisten === null 空跑；随后 resolve 的监听器被赋给已卸载的组件 → 永久泄漏，每次
// 重挂载叠加一份。此写法曾同时存在于 ToolConfirmPopup / AskQuestionPopup（各自被
// HubView / ChatView 挂载，HMR 或窗口重建即触发重挂载）。
//
// 收口方式：disposed 标记 + 迟到即释放——卸载后才 resolve 的 unlisten 立刻执行，
// 不依赖调用方记得检查。同窗口内 HubView/ChatView 由 App.vue 按 windowLabel 互斥
// 渲染，天然单实例；跨窗口各 JS 上下文独立，各自释放互不影响。
//
// 两个入口，按场景选用：
// 1. `useTauriEvents(register)`——组件 setup 期间同步调用，注册动作在 onMounted、
//    释放在 onUnmounted。适合「挂载即订阅、卸载即释放」的简单组件；
// 2. `createUnlistenRegistry()`——手动 init/destroy 生命周期（useEvolution /
//    useAgentState 等组合式），或异步注册链中途逐条登记（HubView/DeskPetView 的
//    onMounted 长链：`unlisteners.push(await listen(...))`）。调用方自行决定何时
//    dispose；dispose 后迟到的登记立即释放。
import { onMounted, onUnmounted } from 'vue'
import type { UnlistenFn } from '@tauri-apps/api/event'

export interface UnlistenRegistry {
  /**
   * 登记一个或多个（可能尚未 resolve 的）监听注册。
   * - Promise 与已 resolve 的 unlisten 函数都可传入（Promise.resolve 归一化，
   *   兼容测试桩同步返回 unlisten 的情形），也支持同步清理函数（DOM 监听解绑等）；
   * - dispose 之后到达的登记**立即释放**（竞态收口）；
   * - 注册失败的 Promise 走 warn，不静默吞。
   */
  track(...registrations: Array<Promise<UnlistenFn> | UnlistenFn>): void
  /** 释放全部已登记监听器；此后迟到的登记立即释放 */
  dispose(): void
}

/** 竞态安全的 unlisten 登记器（手动 init/destroy 或异步注册链场景） */
export function createUnlistenRegistry(): UnlistenRegistry {
  let disposed = false
  const unlisteners: UnlistenFn[] = []
  return {
    track(...registrations) {
      for (const registration of registrations) {
        // Promise.resolve 归一化：真实 listen 恒返回 Promise；测试桩可能同步给出
        // unlisten 函数，统一走同一条 then 链，无需调用方区分
        void Promise.resolve(registration).then(
          unlisten => {
            if (disposed) unlisten() // 竞态收口：dispose 后才注册完成 → 立即释放
            else unlisteners.push(unlisten)
          },
          err => console.warn('[useTauriEvents] 事件监听注册失败:', err),
        )
      }
    },
    dispose() {
      disposed = true
      unlisteners.splice(0).forEach(unlisten => unlisten())
    },
  }
}

/**
 * 组件级事件订阅（setup 期间同步调用；注册发生在 onMounted，与手写时序一致）：
 *   useTauriEvents(() => [
 *     listen<SomePayload>(EVENT.FOO, e => { ... }),
 *     listen(EVENT.BAR, e => { ... }),
 *   ])
 */
export function useTauriEvents(register: () => Array<Promise<UnlistenFn> | UnlistenFn>): void {
  const registry = createUnlistenRegistry()
  onMounted(() => {
    for (const registration of register()) registry.track(registration)
  })
  onUnmounted(() => {
    registry.dispose()
  })
}
