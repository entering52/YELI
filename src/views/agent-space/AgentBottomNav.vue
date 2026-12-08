<script setup lang="ts">
// 底部分段导航（工作台 / 历史 / 终端）。跨 tab 注意力徽标：其他页有活动/待审时，在对应 tab 上打呼吸点。
import type { AgentTab, WinPhase } from './types'
import { UI_WRENCH, UI_HISTORY, UI_TERMINAL } from './icons'

defineProps<{
  active: AgentTab
  phase: WinPhase
  /** 待审的进化提案数（非 0 时在「历史」tab 上打点） */
  evoPending: number
}>()
const emit = defineEmits<{ switch: [tab: AgentTab] }>()
</script>

<template>
  <nav class="bottom-nav" :data-active="active" aria-label="视图切换">
    <button
      class="seg-item"
      :class="{ on: active === 'tools' }"
      :aria-current="active === 'tools' ? 'page' : undefined"
      @click="emit('switch', 'tools')"
    >
      <span class="icon-wrap" v-html="UI_WRENCH"></span>
      <span>工作台</span>
      <!-- 不在工作台时：运行中/待确认打点，提示「那边有事发生」 -->
      <span
        v-if="active !== 'tools' && phase !== 'idle'"
        class="seg-dot"
        :class="phase"
        :title="phase === 'pending' ? '有拆解等待确认' : 'Agent 运行中'"
      ></span>
    </button>
    <button
      class="seg-item"
      :class="{ on: active === 'history' }"
      :aria-current="active === 'history' ? 'page' : undefined"
      @click="emit('switch', 'history')"
    >
      <span class="icon-wrap" v-html="UI_HISTORY"></span>
      <span>历史</span>
      <span
        v-if="active !== 'history' && evoPending > 0"
        class="seg-dot"
        title="有进化提案待审"
      ></span>
    </button>
    <button
      class="seg-item"
      :class="{ on: active === 'terminal' }"
      :aria-current="active === 'terminal' ? 'page' : undefined"
      @click="emit('switch', 'terminal')"
    >
      <span class="icon-wrap" v-html="UI_TERMINAL"></span>
      <span>终端</span>
    </button>
  </nav>
</template>

<style scoped>
.bottom-nav {
  position: relative;
  flex-shrink: 0;
  z-index: 20;
  display: grid;
  grid-auto-flow: column;
  grid-auto-columns: minmax(0, 1fr);
  gap: 4px;
  margin: 0 16px 12px;
  padding: 4px;
  border-radius: var(--radius-xl);
  background: var(--surface-0);
  border: 1px solid var(--border-default);
  box-shadow: var(--shadow-sm);
  user-select: none;
}

.seg-item {
  position: relative; z-index: 1;
  /* line-height:1 消除 CJK 默认行高的字形下沉；flex 双向居中 */
  display: flex; align-items: center; justify-content: center; gap: 5px;
  justify-self: stretch;
  line-height: 1;
  font-family: var(--font-family-primary);
  font-size: 12px; font-weight: 600;
  color: var(--text-secondary);
  background: transparent;
  border: none;
  border-radius: var(--radius-lg);
  min-height: 36px;
  padding: 8px 12px;
  cursor: pointer;
  transition: color 0.2s;
  white-space: nowrap;
}

/* 指示器药丸 = 按钮自身背景层（::before 铺满按钮，z-index:-1 置于内容下）
   —— 药丸与按钮严格同盒，内容居中即药丸居中，无独立元素的累积错位 */
.seg-item::before {
  content: '';
  position: absolute; inset: 0;
  border-radius: var(--radius-lg);
  background: var(--interactive-primary);
  opacity: 0;
  transform: scale(0.82);
  transition: opacity 0.22s ease, transform 0.38s var(--ease-spring);
  z-index: -1;
}

.seg-item.on::before { opacity: 1; transform: scale(1); }

.seg-item:hover { color: var(--text-primary); }

.seg-item.on { color: var(--clr-on-primary); }

/* 按下时图标回弹（触觉反馈） */
.seg-item .icon-wrap { transition: transform 0.25s var(--ease-spring); }

.seg-item:active .icon-wrap { transform: scale(0.82); }

/* 跨 tab 注意力徽标：其他页有活动/待审时，在对应 tab 上打呼吸点 */
.seg-dot {
  position: absolute; top: 4.5px; right: 11px;
  width: 5px; height: 5px; border-radius: 50%;
  background: var(--yeli-accent);
  box-shadow: 0 0 6px var(--yeli-accent-glow);
  animation: dot-blink 1.6s ease-in-out infinite;
}

/* 待确认 = 警告色（需要用户行动，与 NOW 卡 confirm chip 同语义） */
.seg-dot.pending {
  background: var(--status-warning);
  box-shadow: 0 0 6px color-mix(in srgb, var(--status-warning) 55%, transparent);
}

@keyframes dot-blink { 50% { opacity: 0.45; } }

@media (max-width: 380px) {
  .bottom-nav { margin: 0 12px 12px; }
}

/* 减少动态偏好：指示器/图标直接跳位，不做缩放与回弹（其余动画时长由 yeli-tokens.css 的全局基线降级） */
@media (prefers-reduced-motion: reduce) {
  .seg-item::before,
  .seg-item .icon-wrap {
    transition: none !important;
  }
}
</style>
