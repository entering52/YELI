<script setup lang="ts">
// hub 模型状态覆盖层：loading / error 两态收在一处。
// empty（库里没有可用模型）刻意不渲染任何东西——画布与壁纸保持干净，
// 「无模型」这一事实由顶部 StatusBar 的文案表达。
// 只负责呈现与 emit，重试加载由 HubView 绑定（可单测、无副作用）。
import type { ModelLoadState } from '@/live2d'

defineProps<{
  /** idle/ready/empty 不渲染覆盖层；loading/error 各有文案，不能折叠成同一句 */
  state: ModelLoadState
}>()
defineEmits<{ retry: [] }>()
</script>

<template>
  <Transition name="status-fade">
    <div v-if="state === 'loading'" class="model-overlay" role="status">
      <div class="loading-spinner"></div>
      <span class="overlay-text">模型加载中...</span>
    </div>

    <div v-else-if="state === 'error'" class="model-overlay" role="alert">
      <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="32" height="32" class="error-icon" aria-hidden="true">
        <path d="M12 2C6.48 2 2 6.48 2 12s4.48 10 10 10 10-4.48 10-10S17.52 2 12 2zm1 15h-2v-2h2v2zm0-4h-2V7h2v6z" fill="var(--text-label)"/>
      </svg>
      <span class="overlay-text">模型加载失败</span>
      <button class="retry-btn" @click="$emit('retry')">重试</button>
    </div>
  </Transition>
</template>

<style scoped>
.status-fade-enter-active,
.status-fade-leave-active {
  transition: opacity 0.3s ease;
}
.status-fade-enter-from,
.status-fade-leave-to {
  opacity: 0;
}

/* 透明背景：渲染前不出现灰色容器，仅显示加载/错误指示 */
.model-overlay {
  position: absolute;
  inset: 0;
  z-index: 5;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 12px;
  padding: 0 24px;
  text-align: center;
  background: transparent;
  /* 覆盖层本体不挡 Live2D 交互，只有按钮截获点击 */
  pointer-events: none;
}

.overlay-text {
  font-size: 13px;
  color: var(--text-label);
  font-family: var(--font-family-primary);
}

.loading-spinner {
  width: 28px;
  height: 28px;
  border: 2px solid var(--border-subtle);
  border-top-color: var(--interactive-primary);
  border-radius: var(--radius-full);
  animation: spin 0.8s linear infinite;
}

@keyframes spin {
  to { transform: rotate(360deg); }
}

.error-icon {
  opacity: 0.6;
}

.retry-btn {
  margin-top: 4px;
  padding: 6px 18px;
  border-radius: var(--radius-full);
  background: var(--btn-glass-bg);
  border: 0.5px solid var(--border-strong);
  color: var(--text-primary);
  font-size: 12px;
  font-family: var(--font-family-primary);
  cursor: pointer;
  transition: all 0.2s;
  pointer-events: auto;
}

.retry-btn:hover {
  background: var(--btn-glass-hover);
  border-color: var(--border-focus);
}
</style>
