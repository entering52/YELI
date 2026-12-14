// L5 前端服务层 — console-room / anima-starmap 共享建窗入口（AboutSettings / MemorySettings /
// yeli_window 事件统一复用，避免三处各写一份尺寸与恢复链）。
import { WebviewWindow } from '@tauri-apps/api/webviewWindow'
import { createWebviewWindow } from '@/composables/useWindowManager'
import { WINDOW_LABELS } from '@/core/windowLabels'
import { WINDOW_SIZES } from '@/core/windowSizes'

async function activateExisting(label: string): Promise<WebviewWindow | null> {
  const existing = await WebviewWindow.getByLabel(label)
  if (!existing) return null
  try {
    await existing.unminimize().catch((e) => { console.warn(`[window] ${label} unminimize 失败，继续走 show/focus:`, e) })
    await existing.show()
    await existing.setFocus()
    return existing
  } catch (e) {
    console.warn(`[window] ${label} 句柄已死，尝试关闭后重建:`, e)
    await existing.close().catch((e2) => { console.error(`[window] ${label} close 失败:`, e2) })
    return null
  }
}

/** 打开（或激活）日志中心 console-room。 */
export async function openConsoleRoomWindow(): Promise<WebviewWindow | null> {
  try {
    const existing = await activateExisting(WINDOW_LABELS.consoleRoom)
    if (existing) return existing
    return await createWebviewWindow(WINDOW_LABELS.consoleRoom, {
      url: '/', title: '夜璃 日志中心',
      ...WINDOW_SIZES.consoleRoom,
      decorations: true, transparent: false,
      resizable: true, center: true, visible: false,
    })
  } catch (e) {
    console.warn('获取日志窗口失败:', e)
    return null
  }
}

/** 打开（或激活）记忆星图 anima-starmap。 */
export async function openStarmapWindow(): Promise<WebviewWindow | null> {
  try {
    const existing = await activateExisting(WINDOW_LABELS.animaStarmap)
    if (existing) return existing
    const win = await createWebviewWindow(WINDOW_LABELS.animaStarmap, {
      url: '/', title: '夜璃 · 记忆星图',
      ...WINDOW_SIZES.animaStarmap,
      decorations: false, transparent: true,
      resizable: true, center: true, visible: false,
      shadow: false,
    })
    setTimeout(() => { void win.setShadow(false).catch((e) => { console.warn('[window] 记忆星图 setShadow(false) 失败，可能残留系统阴影边框:', e) }) }, 100)
    return win
  } catch (e) {
    console.warn('获取记忆星图窗口失败:', e)
    return null
  }
}
