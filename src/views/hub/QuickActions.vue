<script setup lang="ts">
import { ref, onUnmounted } from 'vue'

const emit = defineEmits<{
  openChatRoom: []
  openAgent: []
  openSettings: []
}>()

type QuickActionEvent = 'openChatRoom' | 'openAgent' | 'openSettings'

const activeTab = ref('')

let highlightTimer: ReturnType<typeof setTimeout> | null = null

const handleTab = (tab: string, event: QuickActionEvent) => {
  activeTab.value = tab
  ;(emit as (e: QuickActionEvent) => void)(event)
  if (highlightTimer) clearTimeout(highlightTimer)
  highlightTimer = setTimeout(() => { activeTab.value = '' }, 2000)
}

onUnmounted(() => {
  if (highlightTimer) clearTimeout(highlightTimer)
})
</script>

<template>
  <div class="quick-actions">
    <!-- 聊天室 -->
    <button
      class="action-btn"
      :class="{ active: activeTab === 'chat' }"
      @click="handleTab('chat', 'openChatRoom')"
    >
      <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="18" height="18">
        <path d="M18,2H6C4.34,2 3,3.34 3,5V19C3,20.66 4.34,22 6,22H18C19.66,22 21,20.66 21,19V5C21,3.34 19.66,2 18,2ZM19,17C19,17.55 18.55,18 18,18H6C5.45,18 5,17.55 5,17V5C5,4.45 5.45,4 6,4H18C18.55,4 19,4.45 19,5V17ZM7,15H13V13H7V15ZM7,11H17V9H7V11Z" fill="currentColor"/>
      </svg>
      <span class="action-label">聊天室</span>
    </button>

    <!-- agent空间 -->
    <button
      class="action-btn"
      :class="{ active: activeTab === 'agent' }"
      @click="handleTab('agent', 'openAgent')"
    >
      <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="18" height="18">
        <path d="M14.06,9.02L14.58,9.54L6.41,17.71C6.05,18.07 5.56,18.25 5.07,18.23C4.58,18.21 4.11,17.99 3.78,17.6C3.12,16.82 3.21,15.65 3.98,14.99L12.09,7.82L12.64,8.3L14.06,9.02ZM17.66,5.41C17.27,5.02 16.75,4.8 16.22,4.8C15.69,4.8 15.17,5.02 14.78,5.41L13.54,6.65L17.12,10.23L18.36,8.99C18.75,8.6 18.97,8.08 18.97,7.55C18.97,7.02 18.75,6.5 18.36,6.11L17.66,5.41ZM3,21H21V19H3V21Z" fill="currentColor"/>
      </svg>
      <span class="action-label">Agent 空间</span>
    </button>

    <!-- 设置 -->
    <button
      class="action-btn"
      :class="{ active: activeTab === 'settings' }"
      @click="handleTab('settings', 'openSettings')"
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
  background: var(--glass-bg);
  backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  -webkit-backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  border: 0.5px solid var(--panel-border);
  box-shadow:
    var(--panel-shadow-in),
    0 0 10px rgba(255,255,255,0.02),
    var(--panel-shadow-out);
  border-radius: var(--radius-lg);
}

.action-btn {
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
  transition: all 0.25s cubic-bezier(0.4, 0, 0.2, 1);
}

.action-btn svg {
  width: 16px;
  height: 16px;
  color: var(--text-label);
  transition: color 0.25s cubic-bezier(0.4, 0, 0.2, 1);
}

.action-btn .action-label {
  font-size: 10px;
  font-weight: 500;
  color: var(--text-label);
  letter-spacing: 0.02em;
  transition: all 0.25s cubic-bezier(0.4, 0, 0.2, 1);
}

/* Active state */
.action-btn.active {
  background: var(--panel-bg);
  border-color: var(--panel-border);
  box-shadow:
    var(--panel-shadow-in),
    0 0 8px rgba(255,255,255,0.02);
}

.action-btn.active svg {
  color: var(--text-primary);
}

.action-btn.active .action-label {
  color: var(--text-primary);
  font-weight: 600;
}

/* Hover */
.action-btn:not(.active):hover {
  background: var(--btn-glass-hover);
  border-color: var(--panel-border);
}

.action-btn:not(.active):hover svg {
  color: var(--text-secondary);
}

.action-btn:active {
  transform: scale(0.96);
  transition-duration: 0.1s;
}
.action-btn:not(.active) .action-label,
.action-btn:not(.active) svg { color: var(--text-secondary); }
.action-btn:focus-visible { outline: 2px solid var(--border-focus); outline-offset: 2px; }
</style>
