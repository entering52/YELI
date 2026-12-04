<script setup lang="ts">
//! 统一窗口控制按钮（最小化/最大化/关闭）— 主界面样式去边框版
//! 各窗口共用：hub / settings / chat-room / agent-space / anima-starmap
//! 规则：透明底（融入窗口背景）+ hover 毛玻璃浮起 + 危险色关闭，无边框
import { onBeforeUnmount } from 'vue'
import { getCurrentWindow } from '@tauri-apps/api/window'

const props = withDefaults(defineProps<{
  /** 仅可缩放窗口开启（否则最大化按钮无效） */
  maximizable?: boolean
  /** 关关闭语义：close=常规 | hide=隐藏复用（重开秒开）| destroy=真销毁 */
  closeAction?: 'close' | 'hide' | 'destroy'
}>(), {
  maximizable: false,
  closeAction: 'close',
})

const win = getCurrentWindow()

const handleMinimize = () => { void win.minimize().catch((e) => { console.warn('[window-controls] minimize 失败，窗口没最小化:', e); }) }
const handleMaximize = () => { void win.toggleMaximize().catch((e) => { console.warn('[window-controls] toggleMaximize 失败，窗口没在最大化/还原之间切换:', e); }) }
const handleClose = () => {
  const op = props.closeAction === 'hide'
    ? win.hide()
    : props.closeAction === 'destroy'
      ? win.destroy()
      : win.close()
  void op.catch((e) => { console.warn(`[window-controls] ${props.closeAction} 请求失败，按钮点了没反应:`, e); })
}

// hide 语义窗口：原生关闭请求（Alt+F4 / 任务栏关闭）同样转换为 hide，
// 防止绕过按钮直接销毁窗口、丢失状态。
let unlistenCloseRequested: (() => void) | null = null
let controlsDisposed = false
if (props.closeAction === 'hide') {
  void win.onCloseRequested(async (event) => {
    event.preventDefault()
    await win.hide().catch((e) => { console.warn('[window-controls] 原生关闭请求转 hide 失败，窗口可能没隐藏:', e); })
  }).then(unlisten => {
    if (controlsDisposed) unlisten()
    else unlistenCloseRequested = unlisten
  }).catch(() => { /* best-effort */ })
}
onBeforeUnmount(() => {
  controlsDisposed = true
  unlistenCloseRequested?.()
  unlistenCloseRequested = null
})
</script>

<template>
  <div class="window-controls">
    <button class="win-btn" type="button" title="最小化" aria-label="最小化" @click="handleMinimize">
      <svg xmlns="http://www.w3.org/2000/svg" viewBox="1.800 6.600 14 2" width="14" height="14">
        <path d="M1.8,6.6L15.8,6.6L15.8,8.6L1.8,8.6L1.8,6.6Z" fill="var(--icon-fill)"/>
      </svg>
    </button>
    <button v-if="maximizable" class="win-btn" type="button" title="最大化" aria-label="最大化" @click="handleMaximize">
      <svg xmlns="http://www.w3.org/2000/svg" width="14" height="14" viewBox="0 0 16 16">
        <rect x="2" y="2" width="12" height="12" rx="1.5" fill="none" stroke="var(--icon-fill)" stroke-width="1.5"/>
      </svg>
    </button>
    <button class="win-btn close-btn" type="button" title="关闭" aria-label="关闭" @click="handleClose">
      <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 18.414 18.414" width="14" height="14">
        <path d="M9.207,7.793L15.5,1.5C15.891,1.109,16.524,1.109,16.914,1.5C17.305,1.891,17.305,2.524,16.914,2.914L10.621,9.207L16.914,15.5C17.305,15.891,17.305,16.524,16.914,16.914C16.524,17.305,15.891,17.305,15.5,16.914L9.207,10.621L2.914,16.914C2.524,17.305,1.891,17.305,1.5,16.914C1.109,16.524,1.109,15.891,1.5,15.5L7.793,9.207L1.5,2.914C1.109,2.524,1.109,1.891,1.5,1.5C1.891,1.109,2.524,1.109,2.914,1.5L9.207,7.793Z" fill="var(--icon-fill)"/>
      </svg>
    </button>
  </div>
</template>

<style scoped>
/* ── 窗口控制按钮（主界面同款，去边框）── */
.window-controls {
  display: flex;
  gap: 6px;
}
.win-btn {
  width: 28px;
  height: 28px;
  display: flex;
  align-items: center;
  justify-content: center;
  background: transparent;   /* 无底色：纯色背景窗口上不产生灰色块，hover 才浮起 */
  border: none;
  border-radius: var(--radius-md);
  cursor: pointer;
  transition: all 0.25s cubic-bezier(0.4, 0, 0.2, 1);
  -webkit-app-region: no-drag;
  pointer-events: auto;
}
.win-btn:hover {
  background: var(--btn-glass-hover);
  box-shadow:
    var(--glass-highlight) inset,
    0 0 12px rgba(255, 255, 255, 0.05),
    var(--shadow-md);
  transform: translateY(-0.5px);
}
.win-btn:active {
  transform: translateY(0) scale(0.96);
  transition-duration: 0.1s;
}
/* 键盘焦点可见性（无障碍）：焦点环用主题 border-focus token */
.win-btn:focus-visible {
  outline: 2px solid var(--border-focus);
  outline-offset: 2px;
}
.win-btn:focus:not(:focus-visible) {
  outline: none;
}
.win-btn:hover svg path,
.win-btn:hover svg rect {
  fill: var(--text-primary);
  stroke: var(--text-primary);
}
.win-btn.close-btn:hover {
  background: color-mix(in srgb, var(--status-danger) 12%, transparent);
}
.win-btn.close-btn:hover svg path {
  fill: var(--status-danger);
}
</style>
