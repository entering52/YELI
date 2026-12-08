<script setup lang="ts">
// 目标卡（goal://state 驱动暂停/恢复/取消；暂停态展示 pause_reason 类别与原因）
// + 拆解待确认卡（goal://decomposition → 确认/编辑/删除/直接开始）。
// 两张卡互斥出现；所有动作都以事件抛回外壳，由 useAgentSpace 落地。
import type { ActiveGoal, GoalPending } from './types'
import { UI_TARGET, UI_SPLIT, UI_X } from './icons'

defineProps<{
  activeGoal: ActiveGoal | null
  goalPending: GoalPending | null
  /** 当前计划的目标原文（todoState.plan_goal） */
  planGoal: string | null
  cancellingGoalIds: ReadonlySet<string>
  /** L2 目标状态 / 暂停原因类别 → 中文标签（来自 useAgentSpace） */
  statusLabel: (status: string) => string
  reasonLabel: (reason: string) => string
}>()

const emit = defineEmits<{
  pause: [goalId: string]
  resume: [goalId: string]
  cancel: [goalId: string]
  /** 本地编辑某一步的标题（确认时才提交） */
  editStep: [step: GoalPending['steps'][number], title: string]
  removeStep: [stepId: string]
  /** autoStart = true → 「直接开始」 */
  confirm: [autoStart: boolean]
}>()
</script>

<template>
  <!-- ── 目标卡（goal://state 驱动暂停/恢复/取消；暂停态展示 pause_reason 类别与原因）── -->
  <div v-if="activeGoal" class="goal-card">
    <div class="goal-row">
      <span class="goal-icon icon-wrap" v-html="UI_TARGET"></span>
      <span class="goal-name" :title="planGoal ?? '当前目标'">
        {{ planGoal ?? '当前目标' }}
      </span>
      <span
        class="goal-chip"
        :class="activeGoal.status === 'Paused' ? 'paused' : 'running'"
      >{{ statusLabel(activeGoal.status) }}</span>
    </div>
    <div v-if="activeGoal.reason" class="goal-pause-note">
      <span class="tag">{{ reasonLabel(activeGoal.reason.pauseReason) }}</span>
      <span class="msg" :title="activeGoal.reason.message">{{ activeGoal.reason.message }}</span>
    </div>
    <div class="goal-actions">
      <template v-if="activeGoal.status === 'Paused'">
        <button class="gbtn primary" @click="emit('resume', activeGoal.goalId)">恢复</button>
      </template>
      <template v-else-if="activeGoal.status === 'Running' || activeGoal.status === 'Active'">
        <button class="gbtn ghost" @click="emit('pause', activeGoal.goalId)">暂停</button>
      </template>
      <button
        v-if="activeGoal.status !== 'Completed' && activeGoal.status !== 'Cancelled'"
        class="gbtn danger"
        :disabled="cancellingGoalIds.has(activeGoal.goalId)"
        :aria-busy="cancellingGoalIds.has(activeGoal.goalId)"
        @click="emit('cancel', activeGoal.goalId)"
      >{{ cancellingGoalIds.has(activeGoal.goalId) ? '请求中…' : '取消' }}</button>
    </div>
  </div>

  <!-- ── 拆解待确认卡（goal://decomposition → 确认/编辑/删除/直接开始）── -->
  <div v-if="goalPending" class="pending-card">
    <div class="pending-head">
      <span class="pending-title">
        <span class="icon-wrap" v-html="UI_SPLIT"></span>
        目标拆解 · 待确认
      </span>
      <span class="pending-count">{{ goalPending.steps.length }} 步</span>
    </div>
    <div class="pending-goal">{{ goalPending.goal }}</div>
    <div class="pending-steps">
      <div v-for="(s, i) in goalPending.steps" :key="s.id" class="pending-step">
        <span class="pending-idx">{{ i + 1 }}</span>
        <input
          class="pending-input"
          :value="s.title"
          :placeholder="`步骤 ${i + 1}`"
          @input="emit('editStep', s, ($event.target as HTMLInputElement).value)"
        />
        <button
          class="pending-del"
          title="删除步骤"
          aria-label="删除步骤"
          @click="emit('removeStep', s.id)"
        >
          <span class="icon-wrap" v-html="UI_X"></span>
        </button>
      </div>
    </div>
    <div class="goal-actions">
      <button
        class="gbtn primary"
        :disabled="goalPending.steps.length === 0"
        @click="emit('confirm', false)"
      >确认执行</button>
      <button
        class="gbtn ghost"
        :disabled="goalPending.steps.length === 0"
        @click="emit('confirm', true)"
      >直接开始</button>
      <button class="gbtn danger" :disabled="cancellingGoalIds.has(goalPending.goalId)" :aria-busy="cancellingGoalIds.has(goalPending.goalId)" @click="emit('cancel', goalPending.goalId)">{{ cancellingGoalIds.has(goalPending.goalId) ? '请求中…' : '取消' }}</button>
    </div>
  </div>
</template>

<style scoped>
/* ═══ 目标卡 ═══ */
.goal-card {
  flex-shrink: 0;
  background: var(--surface-0);
  border: 1px solid var(--border-default);
  border-radius: var(--radius-lg);
  padding: 16px;
}

.goal-row {
  display: flex; align-items: center; gap: 8px;
}

.goal-icon { color: var(--yeli-text-accent); flex-shrink: 0; }

.goal-name {
  font-size: 13px; font-weight: 600;
  color: var(--text-secondary);
  white-space: nowrap; overflow: hidden; text-overflow: ellipsis;
  flex: 1; min-width: 0;
}

.goal-chip {
  font-size: 10px; font-weight: 700;
  padding: 2px 8px; border-radius: var(--radius-full);
  flex-shrink: 0;
}

.goal-chip.running { color: var(--yeli-text-accent); background: color-mix(in srgb, var(--yeli-accent) 13%, transparent); }

.goal-chip.paused  { color: var(--status-warning); background: color-mix(in srgb, var(--status-warning) 12%, transparent); }

.goal-pause-note {
  display: flex; align-items: center; gap: 6px;
  margin-top: 7px;
  font-size: 10.5px;
  color: var(--status-warning);
}

.goal-pause-note .tag {
  flex-shrink: 0;
  font-weight: 700;
  background: color-mix(in srgb, var(--status-warning) 12%, transparent);
  border-radius: 4px;
  padding: 1px 6px;
}

.goal-pause-note .msg { opacity: 0.8; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }

.goal-actions {
  display: flex; gap: 6px;
  margin-top: 8px;
}

/* ═══ 拆解待确认卡 ═══ */
.pending-card {
  flex-shrink: 0;
  background: var(--surface-0);
  border: 1px solid color-mix(in srgb, var(--status-warning) 30%, transparent);
  border-radius: var(--radius-xl);
  padding: 16px;
}

.pending-head {
  display: flex; align-items: center; gap: 6px; margin-bottom: 7px;
}

.pending-title {
  display: inline-flex; align-items: center; gap: 6px;
  font-size: 12px; font-weight: 600; letter-spacing: 0.02em;
  color: var(--status-warning);
}

.pending-count {
  margin-left: auto;
  font-size: 10px; font-weight: 600;
  color: var(--text-tertiary);
  font-variant-numeric: tabular-nums;
}

.pending-goal {
  font-size: 13px; font-weight: 600;
  color: var(--text-primary);
  margin-bottom: 8px;
  line-height: 1.5;
}

.pending-steps { display: flex; flex-direction: column; gap: 4px; margin-bottom: 9px; }

.pending-step {
  display: flex; align-items: center; gap: 7px;
}

.pending-idx {
  width: 24px; height: 24px; flex-shrink: 0;
  display: grid; place-items: center;
  font-size: 9.5px; font-weight: 700;
  font-variant-numeric: tabular-nums;
  color: var(--status-warning);
  background: color-mix(in srgb, var(--status-warning) 12%, transparent);
  border-radius: 5px;
}

.pending-input {
  flex: 1; min-width: 0; min-height: 32px;
  font-family: var(--font-family-primary);
  font-size: 12px;
  color: var(--text-primary);
  background: var(--surface-1);
  border: 1px solid var(--border-subtle);
  border-radius: 6px;
  padding: 4px 8px;
  outline: none;
  transition: border-color 0.15s, box-shadow 0.15s;
}

.pending-input:focus {
  border-color: color-mix(in srgb, var(--status-warning) 45%, transparent);
  box-shadow: 0 0 0 2px color-mix(in srgb, var(--status-warning) 10%, transparent);
}

.pending-del {
  width: 28px; height: 28px; flex-shrink: 0;
  display: grid; place-items: center;
  background: transparent; border: none; border-radius: 5px;
  color: var(--text-tertiary);
  cursor: pointer;
  font-size: 11px;
  transition: color var(--duration-fast), background-color var(--duration-fast), border-color var(--duration-fast);
}

.pending-del:hover { color: var(--clr-error); background: color-mix(in srgb, var(--clr-error) 14%, transparent); }

/* 行内图标按钮（tl-act / pending-del）：SVG 光学尺寸 */
.pending-del .icon-wrap { width: 11px; height: 11px; }
</style>
