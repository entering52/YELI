<script setup lang="ts">
// L6 — 确认弹窗的倒计时条（ToolConfirmPopup / AskQuestionPopup 共用）
// 只负责展示：剩余时间与总时长由 useConfirmQueue 按 Rust 下发的 timeoutSecs 算好传入。
// 颜色全走语义 token：常态 info → ≤10s warning → ≤5s danger；reduced-motion 下不做过渡。
import { computed } from 'vue'
import { CONFIRM_URGENT_MS, formatRemaining } from '@/composables/useConfirmQueue'

const props = defineProps<{
  /** 剩余毫秒；null = 本请求没有可用的超时信息，整条不渲染 */
  remainingMs: number | null
  totalMs: number | null
}>()

const visible = computed(() => props.remainingMs !== null && props.totalMs !== null && props.totalMs > 0)
const ratio = computed(() =>
  visible.value ? Math.min(1, Math.max(0, (props.remainingMs as number) / (props.totalMs as number))) : 0,
)
const tone = computed(() => {
  const ms = props.remainingMs ?? Infinity
  if (ms <= CONFIRM_URGENT_MS / 2) return 'danger'
  if (ms <= CONFIRM_URGENT_MS) return 'warning'
  return 'normal'
})
const label = computed(() => (visible.value ? formatRemaining(props.remainingMs as number) : ''))
</script>

<template>
  <div v-if="visible" class="confirm-countdown" :class="`tone-${tone}`" role="timer" :aria-label="`剩余 ${label}，超时按拒绝处理`">
    <div class="cd-track" aria-hidden="true">
      <div class="cd-fill" :style="{ transform: `scaleX(${ratio})` }"></div>
    </div>
    <span class="cd-text">剩余 {{ label }}</span>
  </div>
</template>

<style scoped>
.confirm-countdown {
  --cd-color: var(--status-info);
  /* 底色 / 文字色的默认值；宿主弹窗可用更高优先级的选择器在本元素上覆盖（AskQuestionPopup 的终端调色板） */
  --cd-track: var(--border-subtle);
  --cd-text: var(--text-secondary);
  display: flex;
  align-items: center;
  gap: var(--spacing-sm);
  margin: 0 0 var(--spacing-md);
}
.confirm-countdown.tone-warning { --cd-color: var(--status-warning); }
.confirm-countdown.tone-danger { --cd-color: var(--status-danger); }

.cd-track {
  flex: 1;
  height: 3px;
  overflow: hidden;
  border-radius: var(--radius-full);
  background: var(--cd-track);
}
.cd-fill {
  height: 100%;
  background: var(--cd-color);
  transform-origin: left center;
  transition:
    transform 250ms linear,
    background-color var(--duration-fast) var(--ease-out);
}
.cd-text {
  flex-shrink: 0;
  min-width: 52px;
  text-align: right;
  font-family: var(--font-mono);
  font-size: 11px;
  font-variant-numeric: tabular-nums;
  color: var(--cd-text);
}
.tone-warning .cd-text,
.tone-danger .cd-text {
  color: var(--cd-color);
  font-weight: 600;
}

@media (prefers-reduced-motion: reduce) {
  .cd-fill { transition: none; }
}
</style>
