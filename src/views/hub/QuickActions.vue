<script setup lang="ts">
// 主窗底部快捷入口：纯展示组件。高亮只看父级传入的真实窗口可见状态（useAuxWindows → useWindowManager.visible），
// 本组件不计时、不轮询、不猜：窗口开着就亮，隐藏 / 最小化 / 关掉就灭。
defineProps<{
  chatOpen: boolean
  agentOpen: boolean
  settingsOpen: boolean
}>()

const emit = defineEmits<{
  openChatRoom: []
  openAgent: []
  openSettings: []
}>()
</script>

<template>
  <div class="quick-actions">
    <!-- 聊天室 -->
    <button
      type="button"
      class="action-btn"
      :class="{ active: chatOpen }"
      :aria-pressed="chatOpen"
      @click="emit('openChatRoom')"
    >
      <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="18" height="18">
        <path d="M18,2H6C4.34,2 3,3.34 3,5V19C3,20.66 4.34,22 6,22H18C19.66,22 21,20.66 21,19V5C21,3.34 19.66,2 18,2ZM19,17C19,17.55 18.55,18 18,18H6C5.45,18 5,17.55 5,17V5C5,4.45 5.45,4 6,4H18C18.55,4 19,4.45 19,5V17ZM7,15H13V13H7V15ZM7,11H17V9H7V11Z" fill="currentColor"/>
      </svg>
      <span class="action-label">聊天室</span>
    </button>

    <!-- agent空间 -->
    <button
      type="button"
      class="action-btn"
      :class="{ active: agentOpen }"
      :aria-pressed="agentOpen"
      @click="emit('openAgent')"
    >
      <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="18" height="18">
        <path d="M14.06,9.02L14.58,9.54L6.41,17.71C6.05,18.07 5.56,18.25 5.07,18.23C4.58,18.21 4.11,17.99 3.78,17.6C3.12,16.82 3.21,15.65 3.98,14.99L12.09,7.82L12.64,8.3L14.06,9.02ZM17.66,5.41C17.27,5.02 16.75,4.8 16.22,4.8C15.69,4.8 15.17,5.02 14.78,5.41L13.54,6.65L17.12,10.23L18.36,8.99C18.75,8.6 18.97,8.08 18.97,7.55C18.97,7.02 18.75,6.5 18.36,6.11L17.66,5.41ZM3,21H21V19H3V21Z" fill="currentColor"/>
      </svg>
      <span class="action-label">Agent 空间</span>
    </button>

    <!-- 设置 -->
    <button
      type="button"
      class="action-btn"
      :class="{ active: settingsOpen }"
      :aria-pressed="settingsOpen"
      @click="emit('openSettings')"
    >
      <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="18" height="18">
        <path d="M3,17V19H9V17H3ZM3,5V7H13V5H3ZM7,11V13H21V11H7ZM3,11V13H5V11H3ZM15,5V7H21V5H15Z" fill="currentColor"/>
      </svg>
      <span class="action-label">设置</span>
    </button>
  </div>
</template>

<style scoped>
.quick-actions {
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 6px;
  padding: 5px 8px;
  background: var(--hud-glass-bg);
  backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  -webkit-backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  border: 1px solid var(--hud-glass-border);
  box-shadow: var(--hud-glass-shadow);
  border-radius: var(--radius-lg);
}

.action-btn {
  position: relative;
  isolation: isolate;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 3px;
  width: 74px;
  height: 48px;
  border: 0.5px solid transparent;
  border-radius: var(--radius-md);
  background: transparent;
  cursor: pointer;
  transition:
    border-color var(--duration-fast) var(--ease-smooth),
    transform var(--duration-normal) var(--ease-spring);
}

/* 选中底色 = 按钮自身背景层（与 AgentBottomNav 的指示器药丸同法）：从 0.82 弹性长到 1，窗口关掉时缩回 */
.action-btn::before {
  content: '';
  position: absolute;
  inset: 0;
  z-index: -1;
  border-radius: inherit;
  background: var(--hud-hover-bg);
  opacity: 0;
  transform: scale(0.82);
  transition:
    opacity var(--duration-fast) var(--ease-smooth),
    transform var(--duration-normal) var(--ease-spring);
}

.action-btn svg {
  width: 16px;
  height: 16px;
  color: var(--hud-text-secondary);
  /* 图标与文字分层：图标单独回弹，文字只变色 */
  transition:
    color var(--duration-fast) var(--ease-smooth),
    transform var(--duration-normal) var(--ease-spring);
}

.action-btn .action-label {
  font-size: 10px;
  font-weight: 500;
  color: var(--hud-text-secondary);
  letter-spacing: 0.02em;
  transition: color var(--duration-fast) var(--ease-smooth);
}

/* Active：窗口真的开着 */
.action-btn.active { border-color: var(--hud-glass-border); }
.action-btn.active::before { opacity: 1; transform: scale(1); }
.action-btn.active svg { transform: translateY(-1px); }

.action-btn.active svg,
.action-btn.active .action-label {
  color: var(--hud-text-primary);
}
.action-btn.active .action-label {
  font-weight: 600;
}

/* Hover */
.action-btn:not(.active):hover { border-color: var(--hud-glass-border); }
.action-btn:not(.active):hover::before { opacity: 0.7; transform: scale(1); }
.action-btn:hover svg { transform: translateY(-1px); }

.action-btn:not(.active):hover svg,
.action-btn:not(.active):hover .action-label {
  color: var(--hud-text-primary);
}

/* 按下：整钮微缩 + 图标更深一档缩放，松开时两层各自按弹簧曲线回弹 */
.action-btn:active { transform: scale(var(--press-scale)); }
.action-btn:active svg { transform: scale(0.84); }
.action-btn:focus-visible { outline: 2px solid var(--border-focus); outline-offset: 2px; }

/* 减少动态：只保留颜色/透明度变化，不缩放、不位移、不回弹 */
@media (prefers-reduced-motion: reduce) {
  .action-btn,
  .action-btn::before,
  .action-btn svg {
    transition: color var(--duration-fast) linear, opacity var(--duration-fast) linear, border-color var(--duration-fast) linear;
  }
  .action-btn::before,
  .action-btn.active::before,
  .action-btn:not(.active):hover::before { transform: none; }
  .action-btn:active,
  .action-btn:active svg,
  .action-btn:hover svg,
  .action-btn.active svg { transform: none; }
}
</style>
