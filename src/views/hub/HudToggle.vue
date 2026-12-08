<script setup lang="ts">
// src/views/hub/HudToggle.vue
// 纯净模式开关：隐去/显示主窗 HUD 浮层（状态栏、左侧面板、外部任务、底部功能栏）。
// 自己不属于任何被隐去的浮层，所以在纯净模式下它仍然可见、可点——它就是「恢复」按钮。
defineProps<{
  /** 纯净模式是否开启（true = HUD 已隐去） */
  pure: boolean
}>()
defineEmits<{ toggle: [] }>()
</script>

<template>
  <button
    class="hud-toggle"
    :class="{ on: pure }"
    type="button"
    :title="pure ? '显示 HUD 浮层' : '隐去 HUD 浮层（纯净模式）'"
    aria-label="纯净模式"
    :aria-pressed="pure"
    @click="$emit('toggle')"
  >
    <!-- 256×256 单色线性图标（与设置窗 / 聊天室同一图标规范）：HUD 显示 = 睁眼，已隐去 = 闭眼带斜线 -->
    <svg viewBox="0 0 256 256" width="14" height="14" aria-hidden="true" fill="none" stroke="currentColor" stroke-width="16" stroke-linecap="round" stroke-linejoin="round">
      <path d="M24,128S64,56,128,56s104,72,104,72-40,72-104,72S24,128,24,128Z" />
      <circle cx="128" cy="128" r="32" />
      <line v-if="pure" x1="48" y1="40" x2="208" y2="216" />
    </svg>
  </button>
</template>

<style scoped>
/* 与窗口控制按钮同高同行；自带 HUD 玻璃底，保证壁纸再亮/再杂，恢复入口也找得到 */
.hud-toggle {
  width: 28px;
  height: 28px;
  display: flex;
  align-items: center;
  justify-content: center;
  padding: 0;
  color: var(--hud-text-secondary);
  background: var(--hud-glass-bg);
  border: 1px solid var(--hud-glass-border);
  border-radius: var(--radius-full);
  backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  -webkit-backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  cursor: pointer;
  -webkit-app-region: no-drag;
  transition:
    background-color var(--duration-fast) var(--ease-smooth),
    color var(--duration-fast) var(--ease-smooth),
    transform var(--duration-instant) var(--ease-out);
}
.hud-toggle:hover {
  background: var(--hud-hover-bg);
  color: var(--hud-text-primary);
}
.hud-toggle:active {
  transform: scale(var(--press-scale));
}
/* 纯净态：图标提亮，提示「当前处于隐去状态」 */
.hud-toggle.on {
  color: var(--hud-text-primary);
}
.hud-toggle:focus-visible {
  outline: 2px solid var(--border-focus);
  outline-offset: 2px;
}
</style>
