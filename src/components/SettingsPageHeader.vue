<script setup lang="ts">
/**
 * 设置页统一头部（2026-12-07 UI 优化 Step 1）。
 *
 * 此前每个设置页各写各的头：SettingsView 内联页用 13px 的 `.page-title`，views/settings/* 用裸 `<h2>`（浏览器默认 24px）、
 * `.settings-title`（16px）、`.pm-title`，副标题有的是 `.desc`、有的是 `.page-desc`，还有的没有。切一次 Tab 标题就跳一档字号。
 * 这里把「标题 + 副标题 + 右侧操作区 + 底部极细分割线」收成唯一一份。
 *
 * - 标题：22px / 600；副标题：13px / --text-secondary；底部一条 0.5px 的 --border-subtle 分割线。
 * - 右侧 #actions 插槽放页面级主操作（保存 / 新增 / 总开关 / 返回），不放页内分区的操作。
 * - 只负责头部：页面外框的内边距由 SettingsView 的 .settings-content 统一提供，页面自己不要再加。
 */
defineProps<{
  title: string
  desc?: string
}>()
</script>

<template>
  <header class="settings-page-header">
    <div class="sph-text">
      <h2 class="sph-title">{{ title }}</h2>
      <p v-if="desc" class="sph-desc">{{ desc }}</p>
    </div>
    <div v-if="$slots.actions" class="sph-actions">
      <slot name="actions" />
    </div>
  </header>
</template>

<style scoped>
.settings-page-header {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: var(--spacing-md);
  margin: 0 0 var(--spacing-lg);
  padding-bottom: var(--spacing-md);
  border-bottom: 0.5px solid var(--border-subtle);
}

.sph-text {
  flex: 1;
  min-width: 0;
}

.sph-title {
  margin: 0;
  font-size: 22px;
  font-weight: 600;
  line-height: 1.3;
  letter-spacing: -0.01em;
  color: var(--text-primary);
}

.sph-desc {
  margin: var(--spacing-xs) 0 0;
  font-size: 13px;
  font-weight: 400;
  line-height: 1.5;
  color: var(--text-secondary);
}

/* 操作区与标题首行垂直居中对齐（标题行高 22 × 1.3 ≈ 28.6px，按钮 ≈ 28px） */
.sph-actions {
  display: flex;
  flex-shrink: 0;
  align-items: center;
  gap: var(--spacing-sm);
  min-height: 29px;
}
</style>
