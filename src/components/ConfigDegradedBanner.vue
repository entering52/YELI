<script setup lang="ts">
import { configDegraded, configWriteFailed } from '@/api/rpc'

// 定位策略：Hub（绝对定位叠加层）用 fixed + top 偏移避开顶部控件；
// Settings 用静态块放 content 顶部。默认 fixed。
withDefaults(defineProps<{ fixed?: boolean; top?: number }>(), { fixed: true, top: 0 })
</script>

<template>
  <Transition name="banner-in">
    <div
      v-if="configDegraded"
      class="config-degraded-banner"
      :class="{ 'is-fixed': fixed }"
      :style="fixed ? { top: `${top}px` } : undefined"
      role="alert"
    >
      <span class="banner-icon" aria-hidden="true">⚠️</span>
      <span class="banner-text">配置存储不可用（ConfigManager 初始化失败）——当前以默认配置运行，设置修改可能无法保存。请检查 yeli_rust.json 或重启应用。</span>
      <p v-if="configWriteFailed" class="banner-sub">最近一次保存未生效——配置存储不可用，修改仅对本次运行生效。</p>
    </div>
  </Transition>
</template>

<style scoped>
.config-degraded-banner {
  display: flex;
  flex-wrap: wrap; /* 副行（保存未生效）换到独立一行 */
  align-items: center;
  justify-content: center;
  gap: 8px;
  padding: 8px 16px;
  background: var(--surface-2);
  color: var(--text-primary);
  border-bottom: 2px solid var(--status-warning);
  font-size: 12px;
  line-height: 1.5;
  box-shadow: var(--shadow-md);
}
.config-degraded-banner.is-fixed {
  position: fixed;
  left: 0;
  right: 0;
  z-index: 999;
}
.banner-icon {
  color: var(--status-warning);
  flex-shrink: 0;
  font-size: 14px;
}
.banner-text {
  max-width: 760px;
}
.banner-sub {
  flex: 0 0 100%; /* 独占一行，位于主行下方 */
  margin: 0; /* 去掉 <p> 默认上下边距，避免与主行间距冲突（间距由容器 gap 承担） */
  font-size: 11px;
  color: var(--text-tertiary);
  text-align: center;
}
.banner-in-enter-active,
.banner-in-leave-active {
  transition: transform 0.3s ease, opacity 0.3s ease;
}
.banner-in-enter-from,
.banner-in-leave-to {
  transform: translateY(-100%);
  opacity: 0;
}
</style>
