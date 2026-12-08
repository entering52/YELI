import { invoke } from '@tauri-apps/api/core'
import { invokeRpc } from '@/api/rpc'

/** Settings-only action; Rust performs bounded, ordered application shutdown. */
export function requestAppExit(): Promise<void> {
  return invoke<void>('request_app_exit')
}

/**
 * float-overlay 空闲预热（hub 窗口专用）：Rust 侧仅在窗口尚不存在时以 visible(false) 建窗，让 WebView2
 * 与 Vue 挂载在后台跑完；绝不 show、不写暂存载荷、不占浮窗频率额度。返回 true = 本次新建。
 */
export function prewarmFloatOverlay(): Promise<boolean> {
  return invoke<boolean>('prewarm_float_window')
}

export function setClickThrough(enabled: boolean): Promise<void> {
  return invokeRpc<void>({ type: 'setClickThrough', enabled })
}

export async function restoreWindowPosition(label: string, defaultX: number | null = null, defaultY: number | null = null): Promise<void> {
  // 非 rpc_handler 专用命令，不经过全局 wrapper
  try {
    await invoke('window_restore_position', { label, defaultX, defaultY })
  } catch { /* best-effort */ }
}
