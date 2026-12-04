import { getCurrentWindow } from '@tauri-apps/api/window'
import { createUnlistenRegistry } from '@/composables/useTauriEvents'

type ManagerLite = { startTicker: () => void; stopTicker: () => void }

/**
 * 窗口级可见性感知渲染开关（R6.2.1 隐藏时暂停渲染）。
 *
 * 语义边界（吸取连续删传模型后黑屏的教训）：
 * - 只有「窗口真正不可见」才暂停 ticker：托盘隐藏（isVisible=false）或最小化（isMinimized=true）
 * - 单纯失焦/被遮挡/焦点丢失 → 保持渲染，绝不暂停
 *   （旧实现 window blur / document.hidden 全都要停 → 用户在设置窗口操作时 hub 被暂停，
 *    期间发生的 loadModel 挂载后无帧可渲染 → 切回主界面看到黑屏/空白）
 * - 恢复双保险：visibilitychange（隐藏→显示）+ 窗口重新聚焦（onFocusChanged=true，
 *   Windows 最小化/还原/托盘显示都会带焦点变化），两者都重新同步窗口状态
 */
export function useVisibilityTicker(getManager: () => ManagerLite | null): () => void {
  const sync = async () => {
    const manager = getManager()
    if (!manager) return
    const win = getCurrentWindow()
    const [visible, minimized] = await Promise.all([
      win.isVisible().catch(() => true),
      win.isMinimized().catch(() => false),
    ])
    if (visible && !minimized) manager.startTicker()
    else manager.stopTicker()
  }

  const onVisibilityChange = () => { void sync() }
  document.addEventListener('visibilitychange', onVisibilityChange)
  void sync()

  const listeners = createUnlistenRegistry()
  // 仅「重新聚焦」时同步（兜底恢复路径）；主动失焦不触发任何暂停
  listeners.track(
    getCurrentWindow().onFocusChanged(({ payload: focused }) => {
      if (focused) void sync()
    }),
  )

  return () => {
    document.removeEventListener('visibilitychange', onVisibilityChange)
    listeners.dispose()
  }
}