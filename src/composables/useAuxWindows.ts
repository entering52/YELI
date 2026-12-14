// L5 — 常规辅助窗口（设置 / 聊天室 / Agent Space）的单一真相源。
// hub 的打开入口与启动期预创建共用同一份规格：尺寸、装饰、位置恢复只写一处，
// 避免两条路径各自演化出不同窗口（尺寸/标题/透明属性漂移）。
import type { WebviewWindow } from '@tauri-apps/api/webviewWindow'
import { getCurrentInstance, onMounted, onUnmounted } from 'vue'
import { getCurrentWindow } from '@tauri-apps/api/window'
import { useWindowManager, prewarmWindow, refreshWindowVisibility } from '@/composables/useWindowManager'
import type { UseWindowManagerOptions } from '@/composables/useWindowManager'
import { WINDOW_LABELS } from '@/core/windowLabels'
import { WINDOW_SIZES } from '@/core/windowSizes'
import { prewarmFloatOverlay } from '@/api/window'
import { listen } from '@tauri-apps/api/event'
import { EVENT } from '@/types/events'
import { useDeskPet } from '@/composables/useDeskPet'
import { handleYeliWindowControl, type YeliWindowControlPayload } from '@/composables/useYeliWindowControl'

interface AuxWindowSpec extends UseWindowManagerOptions {
  label: string
}

/** 创建期公共收尾：去系统阴影。**位置恢复不在此处** —— 它已由建窗收口
 *  `useWindowManager.ts::createWebviewWindow()` 统一负责（真机日志实测：写在这里会变成
 *  每个窗口恢复两次，评审 §7.48）。新增常规窗口只需继续用 `onCreated: afterCreate`。 */
async function afterCreate(win: WebviewWindow): Promise<void> {
  setTimeout(() => { win.setShadow(false).catch((e) => { console.warn(`[window] ${win.label} setShadow(false) 失败，可能残留系统阴影边框:`, e); }) }, 100)
}

const SETTINGS_SPEC: AuxWindowSpec = {
  label: WINDOW_LABELS.settings,
  windowOptions: { title: '夜璃 设置中心', ...WINDOW_SIZES.settings, decorations: false, transparent: true, resizable: false, center: true, visible: false },
  onCreated: afterCreate,
}

const CHAT_ROOM_SPEC: AuxWindowSpec = {
  label: WINDOW_LABELS.chatRoom,
  windowOptions: { title: '夜璃 聊天室', ...WINDOW_SIZES.chatRoom, decorations: false, transparent: true, resizable: true, center: true, visible: false },
  onCreated: afterCreate,
}

const AGENT_SPACE_SPEC: AuxWindowSpec = {
  label: WINDOW_LABELS.agentSpace,
  windowOptions: { title: '夜璃 Agent Space', ...WINDOW_SIZES.agentSpace, decorations: false, transparent: true, resizable: false, center: true, visible: false },
  onCreated: afterCreate,
}

/** 预创建顺序：先设置（最常用），后聊天室/Agent Space。 */
const AUX_WINDOW_SPECS: readonly AuxWindowSpec[] = [SETTINGS_SPEC, CHAT_ROOM_SPEC, AGENT_SPACE_SPEC]

/** 三个常规窗口的打开入口 + 真实可见状态（`visible`，只读）。在组件内调用时顺带订阅「本窗重新获得焦点」：
 *  主窗失焦期间别的窗口被隐藏 / 最小化，回到主窗时统一重读一次，快捷按钮的高亮不会停在过时状态。 */
export function useAuxWindows() {
  const settings = useWindowManager(SETTINGS_SPEC.label, '/', SETTINGS_SPEC)
  const chatRoom = useWindowManager(CHAT_ROOM_SPEC.label, '/', CHAT_ROOM_SPEC)
  const agent = useWindowManager(AGENT_SPACE_SPEC.label, '/', AGENT_SPACE_SPEC)
  const { createDeskPetWindow, closeDeskPetWindow } = useDeskPet()
  if (getCurrentInstance()) {
    let unlisten: (() => void) | null = null
    let unlistenControl: (() => void) | null = null
    let gone = false
    onMounted(() => {
      try {
        void getCurrentWindow().onFocusChanged(({ payload }) => { if (payload) refreshWindowVisibility() })
          .then(u => { if (gone) u(); else unlisten = u }, (e) => { console.warn('[window] 主窗焦点订阅失败，快捷按钮高亮只随目标窗口自身事件更新:', e) })
      } catch (e) { console.warn('[window] 主窗焦点订阅不可用:', e) }
      try {
        const deps = {
          openSettings: () => settings.open(),
          openChatRoom: () => chatRoom.open(),
          openAgent: () => agent.open(),
          createDeskPet: createDeskPetWindow,
          closeDeskPet: closeDeskPetWindow,
        }
        void listen<YeliWindowControlPayload>(EVENT.YELI_WINDOW_CONTROL, (event) => {
          void handleYeliWindowControl(event.payload, deps).catch((e) => { console.warn('[window-control] 处理失败:', e) })
        }).then(u => { if (gone) u(); else unlistenControl = u }, (e) => { console.warn('[window-control] 事件订阅失败:', e) })
      } catch (e) { console.warn('[window-control] 事件订阅不可用:', e) }
    })
    onUnmounted(() => { gone = true; unlisten?.(); unlistenControl?.() })
  }
  return { settings, chatRoom, agent }
}

/**
 * 启动期预创建三个常规窗口（隐藏 + 入缓存）。串行执行：同时拉起 3 个 WebView2
 * 会与 Live2D 首帧抢 CPU，逐个建窗把尖峰摊平。单个失败只记日志——预创建是
 * 提速措施，失败时首次点击退回原来的建窗路径，功能不受影响。
 *
 * 末尾再预热 float-overlay（show_float 浮窗）：它由 Rust 建窗（不在上面的 spec 里），隐藏创建、
 * 不 show、不占频率额度；放最后是因为它最不常用，且 WebView2 冷启动同样要摊开。失败只 warn。
 */
export async function prewarmAuxWindows(): Promise<void> {
  for (const spec of AUX_WINDOW_SPECS) {
    try {
      await prewarmWindow(spec.label, '/', spec)
      console.info(`[window:${spec.label}] prewarmed`)
    } catch (error) {
      console.warn(`[window:${spec.label}] prewarm failed:`, error)
    }
  }
  try {
    if (await prewarmFloatOverlay()) console.info(`[window:${WINDOW_LABELS.floatOverlay}] prewarmed`)
  } catch (error) {
    console.warn(`[window:${WINDOW_LABELS.floatOverlay}] prewarm failed:`, error)
  }
}
