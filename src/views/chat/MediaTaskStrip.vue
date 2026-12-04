<script setup lang="ts">
// 长媒体任务卡（视频）：显示"还在跑什么、跑到哪、能不能停"。
//
// 数据源是 useMediaTasks 的台账（进度事件 + 冷启动补拉合并），本组件不做任何
// 推断：进度为 null 就画**不确定态**，绝不画成 0%（那是在谎称"刚开始"，
// 而真实情况是供应商根本没报数）。
import { computed } from 'vue'
import { mediaCapabilityLabel } from '@/core/chatFlow'
import type { MediaTaskEntry } from '@/composables/useMediaTasks'

const props = defineProps<{
  tasks: MediaTaskEntry[]
  /** cancel() 回传的失败文案（null=无）；由父级持有，因为它要在多张卡之间显示一次 */
  error?: string | null
}>()

const emit = defineEmits<{ cancel: [taskId: string] }>()

const STATUS_TEXT: Record<string, string> = {
  queued: '排队中',
  running: '生成中',
  done: '已完成',
  failed: '失败',
  expired: '超时',
  cancelled: '已取消',
}

const statusText = (t: MediaTaskEntry) => (t.cancelling ? '正在取消…' : STATUS_TEXT[t.status] ?? t.status)
const titleOf = (t: MediaTaskEntry) => mediaCapabilityLabel(t.capability)

/** 已跑了多久。用 createdAt 而不是"进度百分比"来给预期——视频时长与生成耗时不成比例，
 *  进度条本身也可能是全程 null，只有秒数是诚实的。 */
const elapsedOf = (t: MediaTaskEntry): string => {
  const secs = Math.max(0, Math.floor(Date.now() / 1000) - t.createdAt)
  return secs < 60 ? `${secs}s` : `${Math.floor(secs / 60)}m${String(secs % 60).padStart(2, '0')}s`
}

const hasRunning = computed(() => props.tasks.some((t) => !t.cancelling))
</script>

<template>
  <div v-if="tasks.length" class="media-task-strip" role="status" aria-live="polite">
    <div v-for="t in tasks" :key="t.taskId" class="mt-row" :data-status="t.status">
      <span class="mt-icon" aria-hidden="true">🎬</span>
      <span class="mt-title">{{ titleOf(t) }}</span>
      <span class="mt-status">{{ statusText(t) }}</span>
      <span v-if="t.model" class="mt-model">{{ t.model }}</span>
      <span class="mt-elapsed">{{ elapsedOf(t) }}</span>

      <!-- 进度：null 画满宽的不确定条，不画 0% -->
      <span class="mt-bar" :class="{ indeterminate: t.progress === null }">
        <span v-if="t.progress !== null" class="mt-fill" :style="{ width: `${Math.min(100, Math.max(0, t.progress))}%` }" />
      </span>

      <button
        v-if="t.status === 'queued' || t.status === 'running'"
        class="mt-cancel"
        type="button"
        :disabled="t.cancelling"
        :aria-label="`取消${titleOf(t)}任务`"
        @click="emit('cancel', t.taskId)"
      >{{ t.cancelling ? '取消中' : '取消' }}</button>

      <span v-if="t.error" class="mt-error">{{ t.error }}</span>
    </div>
    <p v-if="error" class="mt-notice">{{ error }}</p>
    <p v-else-if="!hasRunning" class="mt-hint">完成后会自动回到对话里，无需等待</p>
  </div>
</template>

<style scoped>
.media-task-strip {
  display: flex; flex-direction: column; gap: 4px;
  padding: 6px 10px;
  border: 0.5px solid var(--border-subtle);
  border-radius: var(--radius-lg);
  background: var(--clr-surface-container-low);
}
.mt-row {
  display: grid;
  grid-template-columns: auto auto auto 1fr auto auto;
  grid-template-areas:
    'icon title status model elapsed cancel'
    'bar bar bar bar bar bar'
    'err err err err err err';
  align-items: center;
  gap: 4px 6px;
  font-size: 10px;
  color: var(--text-secondary);
}
.mt-icon { grid-area: icon; }
.mt-title { grid-area: title; color: var(--text-primary); font-weight: 500; }
.mt-status { grid-area: status; }
.mt-model { grid-area: model; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; color: var(--text-tertiary); }
.mt-elapsed { grid-area: elapsed; font-variant-numeric: tabular-nums; color: var(--text-tertiary); }
.mt-cancel {
  grid-area: cancel;
  padding: 1px 8px; border-radius: var(--radius-full);
  border: 0.5px solid var(--border-subtle);
  background: transparent; color: var(--text-secondary);
  font-size: 10px; font-family: inherit; cursor: pointer;
}
.mt-cancel:hover:not(:disabled) { color: var(--text-primary); background: var(--interactive-hover); }
.mt-cancel:disabled { opacity: 0.55; cursor: progress; }
.mt-error { grid-area: err; color: var(--status-danger); line-height: 1.4; }

.mt-bar {
  grid-area: bar; position: relative; height: 2px; overflow: hidden;
  border-radius: var(--radius-full);
  background: color-mix(in srgb, var(--text-tertiary) 18%, transparent);
}
.mt-fill { position: absolute; inset: 0 auto 0 0; background: var(--interactive-primary); }
/* 供应商没报进度：整条来回游移，明确表达"不知道到哪"而不是"没开始" */
.mt-bar.indeterminate::after {
  content: ''; position: absolute; inset: 0;
  width: 40%;
  background: var(--interactive-primary);
  animation: mt-slide 1.6s ease-in-out infinite;
}
@keyframes mt-slide {
  0% { transform: translateX(-100%); }
  100% { transform: translateX(250%); }
}
.mt-notice { margin: 0; font-size: 10px; color: var(--status-danger); }
.mt-hint { margin: 0; font-size: 10px; color: var(--text-tertiary); }
@media (prefers-reduced-motion: reduce) {
  .mt-bar.indeterminate::after { animation: none; width: 100%; opacity: 0.5; }
}
</style>
