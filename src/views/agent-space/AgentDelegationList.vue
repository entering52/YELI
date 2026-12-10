<script setup lang="ts">
// 委托执行（ProcessManager 子代理；绑定 todo 的行直接显示 todo 标题，running 优先）。
import { computed, ref } from 'vue'
import { agentMeta, canOpenNative, delegationStatusLabel } from '@/core/delegation/agentMeta'
import { truncateText } from '@/core/text'
import type { DelegationItem, DelegationRecord, TodoState } from './types'
import { UI_SPARKLES, UI_BOT, UI_TERMINAL } from './icons'
import { fmtClock, deleStatusClass, progressSummary } from './format'

const props = defineProps<{
  delegations: DelegationItem[]
  /** 用来给绑定了 todo 的委托显示 todo 标题（todo.exec_task_id === taskId，打通 todo ↔ 委托栏） */
  todoState: TodoState | null
  /** 落盘档案：决定「原生界面」是否可用（按 Agent 能力 + 原生会话指针） */
  records: DelegationRecord[]
}>()

const emit = defineEmits<{
  openNative: [taskId: string]
  /** 切到实时页并选中该任务（失败原因、errors、诊断在那里完整展示） */
  inspect: [taskId: string]
  /** 外壳负责二次确认 + 真正停止（实时 Tab 也共用那一条） */
  stop: [taskId: string]
}>()

const activeCount = computed(() => props.delegations.filter(d => d.status === 'running').length)

function nativeAvailable(taskId: string): boolean {
  return canOpenNative(props.records.find(r => r.task_id === taskId))
}

/** 失败/超时卡的结果摘要可点击展开全文（按 taskId 独立记录） */
const expanded = ref(new Set<string>())
function toggleSummary(taskId: string) {
  const next = new Set(expanded.value)
  if (next.has(taskId)) next.delete(taskId)
  else next.add(taskId)
  expanded.value = next
}
const isProblem = (status: string) => status === 'failed' || status === 'timeout'

/** 委托排序：running 优先，其余按开始时间降序（最新的在上面） */
const sortedDelegations = computed(() => {
  const rank = (s: string) => (s === 'running' ? 0 : 1)
  return [...props.delegations].sort((a, b) => rank(a.status) - rank(b.status) || b.startedAt - a.startedAt)
})

/** 委托 taskId 绑定的 todo 标题 */
function boundTodoTitle(taskId: string): string | null {
  const st = props.todoState
  if (!st) return null
  const hit = [...st.steps, ...st.todos].find(t => t.exec_task_id === taskId)
  return hit?.title ?? null
}
</script>

<template>
  <!-- ── 委托执行（ProcessManager 子代理；绑定 todo 的行直接显示 todo 标题，running 优先）── -->
  <div v-if="sortedDelegations.length > 0" class="sec">
    <div class="sec-head">
      <span class="sec-title">
        <span class="icon-wrap" v-html="UI_BOT"></span>
        委托执行
      </span>
      <span class="sec-count" :class="{ hot: activeCount > 0 }">
        {{ activeCount > 0 ? activeCount + ' 活跃' : sortedDelegations.length + ' 条' }}
      </span>
    </div>
    <div
      v-for="d in sortedDelegations"
      :key="d.taskId"
      class="dele-card"
      :class="d.status === 'running' ? 'running' : 'stopped'"
    >
      <div class="dele-row1">
        <span class="dele-avatar" aria-hidden="true">
          <span class="icon-wrap" v-html="agentMeta(d.adapterName).icon === 'terminal' ? UI_TERMINAL : UI_BOT"></span>
        </span>
        <span class="dele-name">{{ agentMeta(d.adapterName).label }}</span>
        <span class="dele-status" :class="deleStatusClass(d.status)">{{ delegationStatusLabel(d.status) }}</span>
        <span class="dele-timer">{{ fmtClock(d.elapsedSecs) }}</span>
      </div>
      <div class="dele-objective" :title="boundTodoTitle(d.taskId) ?? d.objective">
        <span class="icon-wrap" v-html="UI_SPARKLES"></span>
        <span>{{ boundTodoTitle(d.taskId) ?? truncateText(d.objective, 34) }}</span>
      </div>
      <div class="dele-activity">
        <template v-if="d.status === 'running'">
          <span class="prompt">❯</span>
          <span class="act-text">来自线程：{{ d.originThreadId || '未绑定' }} · {{ progressSummary(d.progress) ?? '执行中…' }}</span>
        </template>
        <template v-else>
          <span class="prompt dim">·</span>
          <span class="act-text">来自线程：{{ d.originThreadId || '未绑定' }} · {{ isProblem(d.status) && d.summary ? '原因见下方' : d.summary ? truncateText(d.summary, 44) : '已结束 · 输出已保留' }}</span>
        </template>
      </div>
      <button
        v-if="isProblem(d.status) && d.summary"
        type="button"
        class="dele-summary"
        :class="{ open: expanded.has(d.taskId) }"
        :aria-expanded="expanded.has(d.taskId)"
        :title="expanded.has(d.taskId) ? '收起' : '展开完整原因'"
        @click="toggleSummary(d.taskId)"
      >{{ d.summary }}</button>
      <div class="dele-actions">
        <button class="dele-act" title="在实时页查看该任务的记录与失败原因" @click="emit('inspect', d.taskId)">详情</button>
        <button v-if="nativeAvailable(d.taskId)" class="dele-act" title="打开该 Agent 的原生工作界面" @click="emit('openNative', d.taskId)">原生界面</button>
        <button v-if="d.status === 'running'" class="dele-stop" title="停止此委托" @click="emit('stop', d.taskId)">停止</button>
      </div>
    </div>
  </div>
</template>

<style scoped>
/* ═══ 委托执行卡 ═══ */
.dele-card {
  position: relative;
  background: var(--surface-0);
  border: 1px solid var(--border-subtle);
  border-radius: var(--radius-lg);
  padding: 16px;
  overflow: hidden;
  transition: border-color 0.3s;
}

.dele-card.running {
  border-color: color-mix(in srgb, var(--status-info) 25%, transparent);
}

.dele-card.running::after {
  content: '';
  position: absolute;
  left: 0; right: 0; bottom: 0; height: 2px;
  background: linear-gradient(90deg, transparent, var(--status-info), transparent);
  background-size: 50% 100%;
  animation: dele-stream 1.8s linear infinite;
  opacity: 0.7;
}

@keyframes dele-stream {
  0% { background-position: 200% 0; }
  100% { background-position: -200% 0; }
}

.dele-row1 {
  display: flex; align-items: center; gap: 7px;
  margin-bottom: 5px;
}

.dele-avatar {
  width: 32px; height: 32px; flex-shrink: 0;
  display: grid; place-items: center;
  border-radius: 7px;
  font-size: 10px; font-weight: 700;
  border: 1px solid var(--border-subtle);
}

.dele-card.running .dele-avatar {
  color: var(--status-info);
  background: color-mix(in srgb, var(--status-info) 9%, transparent);
  border-color: color-mix(in srgb, var(--status-info) 25%, transparent);
}

.dele-card.stopped .dele-avatar {
  color: var(--text-tertiary);
  background: var(--interactive-hover);
}

.dele-name {
  font-size: 13px; font-weight: 600;
  color: var(--text-primary);
  min-width: 0; overflow-wrap: anywhere;
}

.dele-status {
  margin-left: auto;
  display: inline-flex; align-items: center; gap: 4px;
  font-size: 9.5px; font-weight: 700;
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
}

.dele-status::before {
  content: '';
  width: 5px; height: 5px; border-radius: 50%;
  background: currentColor;
}

.dele-status.st-run { color: var(--status-info); }

.dele-status.st-run::before { animation: dot-pulse 1.2s ease-in-out infinite; }

.dele-status.st-done { color: var(--status-success); }

.dele-status.st-fail { color: var(--clr-error); }

.dele-status.st-dim { color: var(--text-tertiary); }

.dele-timer {
  font-family: var(--font-mono);
  font-size: 10px; font-weight: 500;
  color: var(--text-tertiary);
  font-variant-numeric: tabular-nums;
}

.dele-objective {
  display: flex; align-items: center; gap: 5px;
  font-size: 11px; font-weight: 600;
  color: var(--text-primary);
  white-space: nowrap; overflow: hidden;
  margin-bottom: 5px;
}

.dele-objective .icon-wrap { color: var(--yeli-text-accent); flex-shrink: 0; width: 10px; height: 10px; }

.dele-objective > span:last-child { overflow: hidden; text-overflow: ellipsis; }

.dele-activity {
  display: flex; align-items: center; gap: 6px;
  font-family: var(--font-mono);
  font-size: 10px;
  color: var(--text-secondary);
  white-space: nowrap; overflow: hidden;
  padding: 6px 0 0;
}

.dele-activity .prompt { color: var(--status-info); flex-shrink: 0; }

.dele-activity .prompt.dim { color: var(--text-tertiary); }

.dele-activity .act-text { overflow: hidden; text-overflow: ellipsis; }

.dele-card.stopped .dele-activity { color: var(--text-tertiary); }

/* 失败原因：默认两行截断，点击展开全文（长路径自动换行、可选中复制） */
.dele-summary {
  display: -webkit-box;
  -webkit-line-clamp: 2;
  -webkit-box-orient: vertical;
  overflow: hidden;
  width: 100%;
  margin-top: 8px;
  padding: 6px 8px;
  text-align: left;
  font: inherit;
  font-size: 10.5px;
  line-height: 1.5;
  white-space: pre-wrap;
  overflow-wrap: anywhere;
  user-select: text;
  color: var(--clr-error);
  background: color-mix(in srgb, var(--clr-error) 8%, transparent);
  border: 1px solid color-mix(in srgb, var(--clr-error) 18%, transparent);
  border-radius: 6px;
  cursor: pointer;
}

.dele-summary.open { display: block; -webkit-line-clamp: unset; }

.dele-stop {
  position: absolute;
  right: 10px; bottom: 9px;
  font-family: var(--font-family-primary);
  font-size: 9.5px; font-weight: 700;
  color: var(--clr-error);
  background: color-mix(in srgb, var(--clr-error) 12%, transparent);
  border: 1px solid color-mix(in srgb, var(--clr-error) 22%, transparent);
  border-radius: 6px;
  padding: 2.5px 10px;
  cursor: pointer;
  transition: color var(--duration-fast), background-color var(--duration-fast), border-color var(--duration-fast);
}

.dele-stop:hover { background: color-mix(in srgb, var(--clr-error) 24%, transparent); }

/* 委托卡操作组：观察（实时记录）/ 原生界面 / 停止 */
.dele-actions { display: flex; justify-content: flex-end; gap: 8px; margin-top: 12px; padding-top: 10px; border-top: 1px solid var(--border-subtle); }

.dele-actions .dele-stop { position: static; }

.dele-actions :is(.dele-stop, .dele-act) { min-height: 28px; font-size: 11px; padding: 4px 10px; }
</style>
