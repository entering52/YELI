<script setup lang="ts">
// src/components/DelegationLivePanel.vue — 外部 Agent 实时观察面板
// 职责：任务选择 + 状态头 + 实时 transcript 渲染（文本/工具调用/原生会话绑定）
// 安全：所有外部文本一律 v-text / 文本插值渲染，绝不 v-html（防 agent 输出 XSS）。
import { computed, nextTick, ref, watch } from 'vue'
import { agentMeta, delegationStatusLabel as statusLabel } from '@/core/delegation/agentMeta'
import type { DelegationSessionRecord, TaskTranscriptEvent } from '@/core/delegation/types'

const props = defineProps<{
  records: DelegationSessionRecord[]
  liveTaskId: string
  events: TaskTranscriptEvent[]
}>()

const emit = defineEmits<{
  (e: 'select', taskId: string): void
  (e: 'open-native', taskId: string): void
  (e: 'open-url', taskId: string): void
  (e: 'stop', taskId: string): void
}>()

const current = computed(() => props.records.find(r => r.task_id === props.liveTaskId) ?? null)
const running = computed(() => current.value?.status === 'running')
const scrollEl = ref<HTMLElement | null>(null)
/** 用户上翻查看历史时不强制回到底部 */
const stickToBottom = ref(true)

function onSelect(event: Event) {
  const value = (event.target as HTMLSelectElement).value
  if (value) emit('select', value)
}

function onScroll() {
  const el = scrollEl.value
  if (!el) return
  stickToBottom.value = el.scrollHeight - el.scrollTop - el.clientHeight < 60
}

/** text 增量在 store 内原地合并时 events.length 不变，必须看内容体积才会跟随滚动 */
const eventsRevision = computed(() => {
  const size = props.events.reduce(
    (n, e) => n + (e.text?.length ?? 0) + (e.input?.length ?? 0) + (e.output?.length ?? 0),
    0,
  )
  return `${props.events.length}:${size}`
})

watch(
  () => eventsRevision.value,
  async () => {
    if (!stickToBottom.value) return
    await nextTick()
    const el = scrollEl.value
    if (el) el.scrollTop = el.scrollHeight
  },
)

function toolStatusClass(status?: string | null): string {
  if (status === 'completed') return 'ok'
  if (status === 'failed' || status === 'error') return 'bad'
  return 'doing'
}
</script>

<template>
  <div class="live-panel">
    <div class="live-head">
      <select class="live-select" :value="liveTaskId" aria-label="选择委托任务" @change="onSelect">
        <option v-if="records.length === 0 && !liveTaskId" value="">暂无委托任务</option>
        <option v-if="liveTaskId && !current" :value="liveTaskId">{{ liveTaskId }}（档案同步中）</option>
        <option v-for="r in records" :key="r.task_id" :value="r.task_id">
          {{ agentMeta(r.adapter_name).label }} · {{ r.objective.slice(0, 30) || r.task_id }}
        </option>
      </select>
      <span v-if="current" class="live-status" :class="{ run: running }">
        {{ statusLabel(current.status) }}
      </span>
    </div>

    <div v-if="current" class="live-meta">
      <div class="meta-line" :title="current.objective">
        <span class="meta-agent">{{ agentMeta(current.adapter_name).label }}</span>
        <span class="meta-obj">{{ current.objective }}</span>
      </div>
      <div class="meta-sub" :title="current.workspace_root">工作区：{{ current.workspace_root }}</div>
      <div v-if="current.native_session_id" class="meta-sub" :title="current.native_session_id">
        原生会话：{{ current.native_session_id }}
      </div>
      <div v-if="current.native_background_id" class="meta-sub">后台会话：{{ current.native_background_id }}</div>
      <div v-if="current.native_log_path" class="meta-sub" :title="current.native_log_path">
        原生记录：{{ current.native_log_path }}
      </div>
      <div class="meta-sub">实时记录有界：单任务最多 800 条、单条文本 64KB；更早内容见落盘 transcript。</div>
      <div class="live-actions">
        <button class="act-btn primary" @click="emit('open-native', current.task_id)">原生界面</button>
        <button class="act-btn" @click="emit('open-url', current.task_id)">实时页面</button>
        <button v-if="running" class="act-btn danger" @click="emit('stop', current.task_id)">停止</button>
      </div>
    </div>

    <div ref="scrollEl" class="live-scroll" @scroll="onScroll">
      <div v-if="events.length === 0" class="live-empty">
        {{ current ? '暂无实时记录 — 任务产生输出后会实时出现在这里' : liveTaskId ? '档案同步中 — 该任务记录到达后自动显示' : '请选择一个委托任务' }}
      </div>
      <template v-for="event in events" :key="event.seq + '-' + event.kind">
        <div v-if="event.kind === 'text'" class="evt-text">{{ event.text }}</div>
        <div v-else-if="event.kind === 'session'" class="evt-session">
          已绑定外部 Agent 原生会话：{{ event.text }}
        </div>
        <div v-else class="evt-tool">
          <div class="tool-head">
            <span class="tool-title">{{ event.title || event.tool_call_id }}</span>
            <span class="tool-status" :class="toolStatusClass(event.status)">{{ event.status || 'running' }}</span>
          </div>
          <details v-if="event.input" class="tool-detail">
            <summary>入参</summary>
            <pre>{{ event.input }}</pre>
          </details>
          <details v-if="event.output" class="tool-detail" open>
            <summary>输出</summary>
            <pre>{{ event.output }}</pre>
          </details>
        </div>
      </template>
    </div>
  </div>
</template>

<style scoped>
.live-panel { display: flex; flex-direction: column; height: 100%; min-height: 0; gap: 8px; }
.live-head { display: flex; align-items: center; gap: 8px; flex-shrink: 0; }
.live-select {
  flex: 1; min-width: 0; padding: 6px 8px; font-size: 12px;
  color: var(--text-primary); background: color-mix(in srgb, var(--text-primary) 4%, transparent);
  border: 1px solid color-mix(in srgb, var(--text-primary) 16%, transparent); border-radius: 8px;
}
.live-status { font-size: 11px; padding: 2px 8px; border-radius: 999px; background: color-mix(in srgb, var(--text-primary) 10%, transparent); }
.live-status.run { background: color-mix(in srgb, #22d3ee 22%, transparent); }
.live-meta { flex-shrink: 0; display: flex; flex-direction: column; gap: 3px; }
.meta-line { display: flex; gap: 6px; align-items: baseline; min-width: 0; }
.meta-agent { font-size: 12px; font-weight: 600; flex-shrink: 0; }
.meta-obj { font-size: 12px; opacity: 0.85; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.meta-sub { font-size: 11px; opacity: 0.6; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.live-actions { display: flex; gap: 6px; margin-top: 4px; }
.act-btn {
  font-size: 11px; padding: 4px 10px; border-radius: 8px; cursor: pointer;
  border: 1px solid color-mix(in srgb, var(--text-primary) 18%, transparent);
  background: color-mix(in srgb, var(--text-primary) 6%, transparent); color: var(--text-primary);
}
.act-btn.primary { border-color: color-mix(in srgb, #22d3ee 45%, transparent); }
.act-btn.danger { border-color: color-mix(in srgb, #f87171 45%, transparent); }
.live-scroll {
  flex: 1; min-height: 0; overflow-y: auto; display: flex; flex-direction: column; gap: 8px;
  padding: 8px; border-radius: 10px;
  background: color-mix(in srgb, var(--text-primary) 3%, transparent);
}
.live-empty { font-size: 12px; opacity: 0.55; text-align: center; padding: 24px 8px; }
.evt-text { font-size: 12.5px; line-height: 1.65; white-space: pre-wrap; word-break: break-word; }
.evt-session { font-size: 11px; opacity: 0.65; }
.evt-tool {
  border: 1px solid color-mix(in srgb, var(--text-primary) 10%, transparent);
  border-radius: 8px; padding: 6px 8px; display: flex; flex-direction: column; gap: 4px;
}
.tool-head { display: flex; justify-content: space-between; gap: 8px; align-items: center; }
.tool-title { font-size: 12px; font-weight: 600; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.tool-status { font-size: 10px; padding: 1px 6px; border-radius: 999px; flex-shrink: 0; }
.tool-status.ok { background: color-mix(in srgb, #34d399 22%, transparent); }
.tool-status.bad { background: color-mix(in srgb, #f87171 22%, transparent); }
.tool-status.doing { background: color-mix(in srgb, #22d3ee 18%, transparent); }
.tool-detail summary { font-size: 11px; opacity: 0.65; cursor: pointer; }
.tool-detail pre {
  margin: 4px 0 0; font-size: 11px; line-height: 1.5; max-height: 220px; overflow: auto;
  white-space: pre-wrap; word-break: break-all;
}
</style>
