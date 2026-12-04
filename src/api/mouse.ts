import { invoke } from '@tauri-apps/api/core'

/** Toggle global mouse tracking for Live2D gaze following */
export function toggleMouseTracking(enabled: boolean): Promise<void> {
  return invoke('toggle_mouse_tracking', { enabled })
}
