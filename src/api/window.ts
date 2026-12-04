import { invoke } from '@tauri-apps/api/core'
import { invokeRpc } from '@/api/rpc'

/** Settings-only action; Rust performs bounded, ordered application shutdown. */
export function requestAppExit(): Promise<void> {
  return invoke<void>('request_app_exit')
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
