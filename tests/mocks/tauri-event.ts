import { vi } from 'vitest'

export const mockEmit = vi.fn()
// 定向事件（settings 深链）：与 emit 同为 fire-and-forget，返回 Promise<void>
export const mockEmitTo = vi.fn(() => Promise.resolve())
// 默认实现返回一个 unlisten 函数，与真实 @tauri-apps/api/event 的 listen 一致。
// 之前是裸 vi.fn()（返回 undefined），导致 IMLifecycle.stop() 对 unlisteners 里的 undefined
// 调用 fn() 时报 "fn is not a function" 的 unhandled rejection。
export const mockListen = vi.fn(() => vi.fn())
