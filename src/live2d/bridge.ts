// src/live2d/bridge.ts
// 活动 Live2DManager 共享引用（模块级单例，每窗口一个 JS realm）。
// 目的：让不持有 useLive2D 实例的 composable（useTTS 说话态/表情联动）能触达当前 manager。
// 仅 type-only 导入 Live2DManager —— 运行时零依赖（避免意外拉起 cubism4 的
// window.Live2DCubismCore 顶层守卫，node/vitest 环境无需 stub）。
import type { Live2DManager } from '@/core/Live2DManager'

let active: Live2DManager | null = null

/** 由 useLive2D 在 manager 创建后登记 */
export function setActiveManager(manager: Live2DManager | null): void {
  active = manager
}

/** 当前窗口的活动 manager（未初始化/已销毁时返回 null，调用方按需可选链） */
export function getActiveManager(): Live2DManager | null {
  return active
}
