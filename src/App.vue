<script setup lang="ts">

import { defineAsyncComponent, defineComponent, onMounted, onUnmounted, h } from 'vue';
import { markViewMounted } from '@/core/windowStartup';
import { reportStartupStage } from '@/api/startup';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { WINDOW_LABELS, isFloatOverlayLabel } from '@/core/windowLabels';
import AppConfirmDialog from '@/components/AppConfirmDialog.vue';

// P7: 异步视图加载兜底——chunk 加载失败/超时不再白屏，给出可感知的加载与错误态。
// 内联极简 loading/error 组件（不新增文件）：loading 复用透明底避免闪烁，error 提供重启指引。
const windowLabel = getCurrentWindow().label;
const LoadingView = () => h('div', { class: 'view-async-state view-loading' }, '加载中…')
// Vue passes both loader errors and its own timeout error into errorComponent.
const ErrorView = defineComponent({
  props: { error: Error },
  setup(props) {
    console.error(`[view:${windowLabel}] async view failed:`, props.error)
    if (windowLabel === WINDOW_LABELS.hub) {
      void reportStartupStage('failed', props.error?.message)
        .catch(error => console.error('[startup] report failed:', error))
    }
    onMounted(() => markViewMounted('failed'))
    return () => h('div', { class: 'view-async-state view-error' }, '视图加载失败，请重启应用')
  },
})

// Wrap the resolved component, not the async shell: mounted means its DOM exists.
function loadView(loader: () => Promise<{ default: import('vue').Component }>) {
  return defineAsyncComponent({
    loader: async () => {
      const { default: view } = await loader()
      return defineComponent({
        setup() {
          onMounted(() => markViewMounted('ready'))
          return () => h(view)
        },
      })
    },
    loadingComponent: LoadingView,
    errorComponent: ErrorView,
    // 90s：对齐 Rust 侧 dev 前端启动看门狗的静默预算量级（startup.rs
    // frontend_timeout，debug 420s / release 45s）。2026-11-03 启动排查实测：
    // `npm run tauri dev` 冷窗口内单模块首次 Vite transform 需 18–35s
    // （main.ts 18.3s / App.vue 34.5s / theme.ts 21.1s），慢机上 Theme→View
    // 的 chunk 链最长可超 45s，旧值会把「慢」误判成「死」并触发不可恢复的
    // reportStartupStage('failed') 终态。10s→45s 那次放宽（2026-10-15，冷缓存
    // chunk 13~17.5s 误杀）是同一机理的前一档。Vue 异步组件迟到解析仍会挂载
    // （loaded 先于 error 判定），超时只是兜底上限，拉长不会掩盖真实错误
    // （loader 抛错即时走 errorComponent）。
    timeout: 90000,
  })
}

const HubView = loadView(() => import('./views/HubView.vue'));
const SettingsView = loadView(() => import('./views/SettingsView.vue'));
const ChatView = loadView(() => import('./views/ChatView.vue'));
const ConsoleView = loadView(() => import('./views/ConsoleView.vue'));
const DeskPetView = loadView(() => import('./views/deskpet/DeskPetView.vue'));
const AgentSpaceView = loadView(() => import('./views/AgentSpaceView.vue'));
const AnimaStarMapView = loadView(() => import('./views/AnimaStarMapView.vue'));
const FloatOverlayView = loadView(() => import('./views/FloatOverlayView.vue'));

// ── 最大化时移除窗口圆角（2026-08-22）──
// 透明圆角窗口（hub/chat/starmap…）贴满屏幕时四角会露出桌面背景；
// 监听 resize 同步 html.window-maximized，全局 CSS 据此将 .window-root 圆角归零。
// 覆盖所有触发路径：标题栏按钮 toggleMaximize、双击标题栏、Aero Snap 拖边、还原。
let unlistenResize: (() => void) | null = null;
onMounted(async () => {
  const win = getCurrentWindow();
  try {
    // 初始同步（窗口可能以最大化状态启动/恢复）
    document.documentElement.classList.toggle('window-maximized', await win.isMaximized());
    unlistenResize = await win.onResized(() => {
      win.isMaximized()
        .then(m => document.documentElement.classList.toggle('window-maximized', m))
        .catch((e) => { console.warn('[app] isMaximized 查询失败，最大化态的样式类可能滞后:', e); });
    });
  } catch { /* 非 Tauri 环境（纯浏览器预览）无窗口 API，忽略 */ }
});
onUnmounted(() => { unlistenResize?.() });
</script>

<template>
  <HubView v-if="windowLabel === WINDOW_LABELS.hub" />
  <SettingsView v-else-if="windowLabel === WINDOW_LABELS.settings" />
  <ChatView v-else-if="windowLabel === WINDOW_LABELS.chatRoom" />
  <ConsoleView v-else-if="windowLabel === WINDOW_LABELS.consoleRoom" />
  <DeskPetView v-else-if="windowLabel === WINDOW_LABELS.deskpet" />
  <AgentSpaceView v-else-if="windowLabel === WINDOW_LABELS.agentSpace" />
  <AnimaStarMapView v-else-if="windowLabel === WINDOW_LABELS.animaStarmap" />
  <FloatOverlayView v-else-if="isFloatOverlayLabel(windowLabel)" />

  <!-- 批 262 刀二：确认/通知弹窗的**唯一挂载点**（窗口外壳级）。
       它此前只挂在 Chat / Settings / AgentSpace 三个视图里 ⇒ 其余窗口一旦调 confirm()
       就**永久挂起**（`useConfirm.request()` 当时没有任何超时）。挂在外壳 = 所有窗口一律覆盖，
       以后新增窗口也不必再记得挂一次。视图层一个都不许再挂（同窗口双挂 = 两个一模一样的弹窗）。 -->
  <AppConfirmDialog />
</template>

<style>
/* 全局基础重置样式 */
html, body {
  margin: 0; padding: 0; height: 100%;
  overflow: hidden;
  user-select: none;
  background-color: transparent !important;
}
#app { height: 100%; }
/* 最大化 → 窗口圆角归零（.window-root 挂在各视图根容器上，见各 View） */
html.window-maximized .window-root { border-radius: 0 !important; }

/* P7: 异步视图加载/错误态样式 */
.view-async-state {
  height: 100%; display: flex; align-items: center; justify-content: center;
  font-size: 13px; color: var(--text-tertiary); user-select: none;
}
.view-error { color: var(--status-danger); }

/* P8: 全局键盘焦点可见样式——弥补聊天主界面缺失的 focus-visible，键盘可访问性基线 */
button:focus-visible,
[role="button"]:focus-visible,
a:focus-visible,
textarea:focus-visible,
input:focus-visible,
select:focus-visible,
[tabindex]:focus-visible {
  outline: 2px solid var(--border-focus);
  outline-offset: 2px;
  border-radius: var(--radius-sm);
}

/* 全局滚动条美化 */
::-webkit-scrollbar { width: 6px; height: 6px; }
::-webkit-scrollbar-track { background: transparent; }
::-webkit-scrollbar-thumb { background: var(--border-default); border-radius: 10px; transition: background 0.3s ease; }
::-webkit-scrollbar-thumb:hover { background: var(--text-tertiary); }
</style>