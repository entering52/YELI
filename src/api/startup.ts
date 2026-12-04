// L5 - narrowly scoped startup IPC. Rules: invoke only in api; bounded waits.
import { invoke } from '@tauri-apps/api/core'
import { getCurrentWindow } from '@tauri-apps/api/window'
import type { StartupSnapshot, StartupStage } from '@/types/startup'

export function closeSplash(): Promise<void> {
  return getCurrentWindow().close()
}

export function dragSplash(): Promise<void> {
  return getCurrentWindow().startDragging()
}

export function showSplash(): Promise<void> {
  return getCurrentWindow().show()
}

export function getStartupStatus(): Promise<StartupSnapshot> {
  return invoke('get_startup_status')
}

// detail 仅在 stage === 'failed' 时有意义：携带前端启动期错误（initTheme /
// chunk 加载失败的 Error.message），Rust 侧截断 500 字符并经 emit_log 脱敏后
// 落进 Startup 日志，与 F12_Error 互相印证。
export function reportStartupStage(
  stage: Extract<StartupStage, 'theme' | 'sdk' | 'view' | 'ready' | 'failed'>,
  detail?: string,
): Promise<void> {
  return invoke('report_startup_stage', { stage, detail })
}
