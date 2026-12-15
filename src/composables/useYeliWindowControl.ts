// L5 — yeli_window 工具触发的窗口控制事件（Rust → hub）。
// 负责：未建窗的 open/focus 建窗、可选位置落位、以及操作后刷新 QuickActions 的可见态。
import { WebviewWindow } from '@tauri-apps/api/webviewWindow'
import { PhysicalPosition, availableMonitors, primaryMonitor } from '@tauri-apps/api/window'
import { refreshWindowVisibility } from '@/composables/useWindowManager'
import { openConsoleRoomWindow, openStarmapWindow } from '@/core/auxWindowOpeners'
import { findWorkAreaContaining, hasPositionRequest, resolveWindowPosition, type WindowPositionRequest } from '@/core/windowPosition'

/** 镜像 Rust `EVENT_YELI_WINDOW_CONTROL` 载荷（字段名与 json! 逐字一致）。 */
export interface YeliWindowControlPayload {
  target: string
  action: string
  position?: string | null
  x?: number | null
  y?: number | null
}

export interface WindowControlDeps {
  openSettings: () => Promise<unknown>
  openChatRoom: () => Promise<unknown>
  openAgent: () => Promise<unknown>
  createDeskPet: () => Promise<unknown>
  closeDeskPet: () => Promise<unknown>
}

async function applyPosition(win: WebviewWindow, payload: WindowPositionRequest): Promise<void> {
  if (!hasPositionRequest(payload)) return
  try {
    const [size, current] = await Promise.all([
      win.outerSize(),
      win.outerPosition().catch(() => null),
    ])
    const fallback = current ? { x: current.x, y: current.y } : { x: 0, y: 0 }
    // 多屏：与 Rust yeli_window 同口径——精确 x 优先按点所在显示器钳制；否则按窗口当前所在屏，
    // 最后才回落主屏（此前只用 primaryMonitor，会把副屏坐标钳回主屏）。
    let areas: Array<{ x: number; y: number; width: number; height: number }> = []
    try {
      areas = (await availableMonitors()).map(m => ({
        x: m.workArea.position.x,
        y: m.workArea.position.y,
        width: m.workArea.size.width,
        height: m.workArea.size.height,
      }))
    } catch (e) {
      console.warn('[window-control] 读取显示器列表失败，回落主屏:', e)
    }
    const exactPoint = payload.x != null ? { x: payload.x, y: payload.y ?? fallback.y } : null
    let work = exactPoint ? findWorkAreaContaining(areas, exactPoint.x, exactPoint.y) : null
    if (!work && current) work = findWorkAreaContaining(areas, current.x, current.y)
    if (!work) {
      const monitor = await primaryMonitor()
      if (!monitor) return
      work = {
        x: monitor.workArea.position.x,
        y: monitor.workArea.position.y,
        width: monitor.workArea.size.width,
        height: monitor.workArea.size.height,
      }
    }
    const pos = resolveWindowPosition(payload, work, size.width, size.height, fallback)
    if (pos) await win.setPosition(new PhysicalPosition(pos.x, pos.y))
  } catch (e) {
    console.warn('[window-control] 位置落位失败:', e)
  }
}

/** 处理 Rust 发来的 `yeli://window-control` 事件。 */
export async function handleYeliWindowControl(
  payload: YeliWindowControlPayload,
  deps: WindowControlDeps,
): Promise<void> {
  if (!payload || typeof payload.target !== 'string') return
  if (payload.action === 'refresh') {
    refreshWindowVisibility()
    return
  }
  if (payload.action === 'close') {
    if (payload.target === 'deskpet') await deps.closeDeskPet()
    refreshWindowVisibility()
    return
  }
  if (payload.action !== 'open' && payload.action !== 'focus') return

  switch (payload.target) {
    case 'settings': await deps.openSettings(); break
    case 'chat-room': await deps.openChatRoom(); break
    case 'agent-space': await deps.openAgent(); break
    case 'deskpet': await deps.createDeskPet(); break
    case 'console-room': await openConsoleRoomWindow(); break
    case 'anima-starmap': await openStarmapWindow(); break
    case 'hub': break
    default: return
  }

  const win = await WebviewWindow.getByLabel(payload.target).catch(() => null)
  if (win) {
    // 仅 open 消费位置参数（与 Rust 侧一致：focus/close 等传位置参数会被拒绝）；
    // 建窗收口已 await 存档回位完成，这里再定位不会被旧存档覆盖。
    if (payload.action === 'open') await applyPosition(win, payload)
    await win.setFocus().catch((e) => { console.warn('[window-control] setFocus 失败:', e) })
  }
  refreshWindowVisibility()
}
