<!-- 通用可折叠卡片 (v2.0)
     职责: 记忆管理页面的统一可折叠容器，点击标题栏展开/收起内容
     规则: T0-T6 字号 / 语义 Token / CollapseReveal 高度揭示过渡 -->
<script setup lang="ts">
import { ref } from 'vue'
import CollapseReveal from './CollapseReveal.vue'

const props = withDefaults(
  defineProps<{
    title: string
    icon?: string
    desc?: string
    defaultOpen?: boolean
    badge?: string
  }>(),
  { defaultOpen: false },
)

const open = ref(props.defaultOpen)

function toggle() {
  open.value = !open.value
}
</script>

<template>
  <div class="collapsible-card" :class="{ open }">
    <header class="card-head" @click="toggle" @keydown.enter.prevent="toggle" @keydown.space.prevent="toggle" tabindex="0" role="button" :aria-expanded="open">
      <div class="head-left">
        <span v-if="icon" class="head-icon">{{ icon }}</span>
        <div>
          <h4 class="card-title">{{ title }}</h4>
          <p v-if="desc" class="card-desc">{{ desc }}</p>
        </div>
      </div>
      <div class="head-right">
        <span v-if="badge" class="card-badge">{{ badge }}</span>
        <svg class="chevron" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.5" stroke-linecap="round" stroke-linejoin="round">
          <polyline points="6 9 12 15 18 9" />
        </svg>
      </div>
    </header>
    <CollapseReveal :open="open">
      <div class="card-body">
        <slot />
      </div>
    </CollapseReveal>
  </div>
</template>

<style scoped>
.collapsible-card {
  background: var(--glass-bg);
  backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  -webkit-backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  border: var(--glass-border);
  border-radius: var(--radius-lg);
  box-shadow: var(--glass-shadow);
  margin-bottom: var(--spacing-md);
  overflow: hidden;
  transition: box-shadow var(--duration-fast) var(--ease-out);
}

.collapsible-card.open {
  box-shadow: var(--glass-shadow), 0 0 0 0.5px var(--starmap-glass-border);
}

.card-head {
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: var(--spacing-sm);
  padding: var(--spacing-md);
  cursor: pointer;
  user-select: none;
  -webkit-user-select: none;
  transition: background var(--duration-fast) var(--ease-out);
}
.card-head:hover {
  background: var(--interactive-hover);
}
.card-head:active {
  background: var(--interactive-pressed);
}

.head-left {
  display: flex;
  align-items: center;
  gap: var(--spacing-sm);
  min-width: 0;
}
.head-icon {
  font-size: 16px;
  flex-shrink: 0;
  line-height: 1;
}
.head-right {
  display: flex;
  align-items: center;
  gap: var(--spacing-sm);
  flex-shrink: 0;
}

.card-title {
  font-size: 13px;
  font-weight: 700;
  color: var(--text-primary);
  margin: 0;
}
.card-desc {
  font-size: 11px;
  color: var(--text-tertiary);
  margin: 2px 0 0;
  line-height: 1.4;
}

.card-badge {
  font-size: 10px;
  font-weight: 600;
  color: var(--yeli-accent, var(--clr-primary));
  background: var(--yeli-accent-soft, var(--settings-accent-bg));
  border-radius: var(--radius-full);
  padding: 3px 10px;
}

.chevron {
  color: var(--text-tertiary);
  transition: transform var(--duration-fast) var(--ease-out);
  flex-shrink: 0;
}
.collapsible-card.open .chevron {
  transform: rotate(180deg);
}

.card-body {
  padding: 0 var(--spacing-md) var(--spacing-md);
}
.collapsible-card, .collapsible-card.open { border: 0; border-bottom: 1px solid var(--border-default); border-radius: 0; background: transparent; box-shadow: none; backdrop-filter: none; margin-bottom: 8px; }
.card-head { min-height: 48px; box-sizing: border-box; padding: 16px 0; }
.card-head:focus-visible { outline: 2px solid var(--border-focus); outline-offset: -2px; }
.card-body { padding: 0 0 20px; }
.card-title { font-weight: 600; }
.card-desc { font-size: 12px; color: var(--text-secondary); }
</style>
