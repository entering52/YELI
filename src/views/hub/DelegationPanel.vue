<script setup lang="ts">
// src/views/hub/DelegationPanel.vue
// Phase 4 §5.4 — 委托状态展示面板（HubView 内嵌）
// 三栏布局：目标 agent + 摘要 / 状态徽章 / 耗时或校验

import type { ActiveDelegation } from '@/stores'
import { agentMeta, delegationStatusLabel as statusLabel } from '@/core/delegation/agentMeta'
import { truncateText } from '@/core/text'

defineProps<{
  delegations: ActiveDelegation[]
  /** 纯净模式：整块 HUD 淡出（样式见 styles/hud.css），同时 inert 让键盘焦点不再进入看不见的按钮 */
  hudHidden?: boolean
}>()

const emit = defineEmits<{
  cancel: [taskId: string]
  clear: []
  /** 点击任务行：拉起 Agent 空间并定位到该任务的实时页（失败原因在那里完整展示） */
  inspect: [taskId: string]
}>()

// ─── 辅助函数 ─────────────────────────────────────────────────────

function statusClass(status: string): string {
  switch (status) {
    case 'running': return 'status-running'
    case 'completed': return 'status-done'
    case 'failed': return 'status-fail'
    case 'timeout': return 'status-timeout'
    case 'cancelled': return 'status-cancel'
    default: return ''
  }
}

function formatElapsed(secs: number): string {
  if (secs < 60) return `${secs}s`
  const m = Math.floor(secs / 60)
  const s = secs % 60
  return `${m}m ${s}s`
}

</script>

<template>
  <Transition name="panel-fade">
    <div
      v-if="delegations.length > 0"
      class="delegation-panel hud-fade"
      :class="{ 'hud-off': hudHidden }"
      :inert="hudHidden"
    >
      <!-- 面板标题 -->
      <div class="panel-header">
        <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="12" height="12">
          <path d="M19,3H5C3.9,3,3,3.9,3,5V19C3,20.1,3.9,21,5,21H19C20.1,21,21,20.1,21,19V5C21,3.9,20.1,3,19,3ZM9,17H7V10H9V17ZM13,17H11V7H13V17ZM17,17H15V13H17V17Z" fill="currentColor"/>
        </svg>
        <span class="panel-title">外部任务</span>
        <span class="task-count">{{ delegations.filter(d => d.status === 'running').length }} 活跃</span>
        <button
          v-if="delegations.some(d => d.status !== 'running')"
          class="clear-btn" @click="emit('clear')"
          title="清理已完成"
        >
          <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="10" height="10">
            <path d="M19,6.41L17.59,5L12,10.59L6.41,5L5,6.41L10.59,12L5,17.59L6.41,19L12,13.41L17.59,19L19,17.59L13.41,12Z" fill="currentColor"/>
          </svg>
        </button>
      </div>

      <!-- 委托列表 -->
      <div class="task-list">
        <div
          v-for="d in delegations"
          :key="d.taskId"
          class="task-row"
          :class="statusClass(d.status)"
          role="button"
          tabindex="0"
          :title="d.summary ? `${d.objective}\n${d.summary}` : d.objective"
          :aria-label="`查看任务详情：${agentMeta(d.adapterName).label} ${statusLabel(d.status)}`"
          @click="emit('inspect', d.taskId)"
          @keydown.enter.prevent="emit('inspect', d.taskId)"
          @keydown.space.prevent="emit('inspect', d.taskId)"
        >
          <!-- 目标 agent + 摘要 -->
          <div class="task-meta">
            <span class="task-agent">{{ agentMeta(d.adapterName).label }}</span>
            <span class="task-objective">{{ truncateText(d.objective, 28) }}</span>
            <span class="task-origin" :title="d.originThreadId || '未绑定'">
              来自线程：{{ d.originThreadId || '未绑定' }}
            </span>
          </div>

          <!-- 状态徽章 -->
          <span class="task-status" :class="statusClass(d.status)">
            {{ statusLabel(d.status) }}
          </span>

          <!-- 耗时 / 取消 / 摘要 -->
          <div class="task-right">
            <template v-if="d.status === 'running'">
              <span class="task-elapsed">{{ formatElapsed(d.elapsedSecs) }}</span>
              <button class="cancel-btn" @click.stop="emit('cancel', d.taskId)" @keydown.stop title="取消委托">
                <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="10" height="10">
                  <rect x="6" y="5" width="12" height="2" rx="1" fill="currentColor"/>
                </svg>
              </button>
            </template>
            <template v-else>
              <span v-if="d.summary" class="task-elapsed dim">{{ truncateText(d.summary, 16) }}</span>
              <span v-else class="task-elapsed dim">—</span>
            </template>
            <span class="task-go" aria-hidden="true">详情 ›</span>
          </div>
        </div>
      </div>
    </div>
  </Transition>
</template>

<style scoped>
.delegation-panel {
  position: absolute;
  top: 11.6%;
  right: 1.6%;
  z-index: 10;
  width: 20%;
  pointer-events: auto;
  display: flex;
  flex-direction: column;
  gap: 0;
  padding: 10px 12px;
  background: var(--hud-glass-bg);
  border: 1px solid var(--hud-glass-border);
  backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  -webkit-backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  border-radius: var(--radius-lg);
  box-shadow: var(--hud-glass-shadow);
}

/* ── 标题 ── */
.panel-header {
  display: flex;
  align-items: center;
  gap: 6px;
  margin-bottom: 8px;
  color: var(--hud-text-label);
}

.panel-title {
  font-size: 10px;
  font-weight: 600;
  color: var(--hud-text-primary);
  letter-spacing: 0.01em;
  flex: 1;
}

.task-count {
  font-size: 9px;
  font-weight: 400;
  color: var(--hud-text-label);
  font-variant-numeric: tabular-nums;
}

.clear-btn {
  width: 18px;
  height: 18px;
  display: flex;
  align-items: center;
  justify-content: center;
  background: transparent;
  border: 0.5px solid var(--hud-glass-border);
  border-radius: var(--radius-sm);
  cursor: pointer;
  color: var(--hud-text-label);
  transition:
    background-color var(--duration-fast) var(--ease-smooth),
    color var(--duration-fast) var(--ease-smooth),
    transform var(--duration-instant) var(--ease-out);
  padding: 0;
}
.clear-btn:hover {
  background: var(--hud-hover-bg);
  color: var(--hud-text-primary);
}
.clear-btn:active,
.cancel-btn:active {
  transform: scale(var(--press-scale));
}

/* ── 委托列表 ── */
.task-list {
  display: flex;
  flex-direction: column;
  gap: 3px;
}

.task-row {
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 5px 6px;
  border-radius: var(--radius-md);
  background: var(--hud-control-bg);
  border: 0.5px solid transparent;
  cursor: pointer;
  transition:
    background-color var(--duration-fast) var(--ease-smooth),
    border-color var(--duration-fast) var(--ease-smooth);
}
.task-row:hover {
  background: var(--hud-hover-bg);
  border-color: var(--hud-glass-border);
}
.task-row:focus-visible { outline: 2px solid var(--border-focus); outline-offset: 1px; }

/* 详情提示：失败/超时行常显（最需要点进去的），其余行 hover/聚焦时出现 */
.task-go {
  font-size: 8px;
  color: var(--hud-text-label);
  white-space: nowrap;
  opacity: 0;
  transition: opacity var(--duration-fast) var(--ease-smooth), color var(--duration-fast) var(--ease-smooth);
}
.task-row:hover .task-go,
.task-row:focus-visible .task-go,
.task-row.status-fail .task-go,
.task-row.status-timeout .task-go { opacity: 1; }
.task-row:hover .task-go { color: var(--hud-text-primary); }

/* ── 目标信息 ── */
.task-meta {
  display: flex;
  flex-direction: column;
  gap: 1px;
  flex: 1;
  min-width: 0;
}

.task-agent {
  font-size: 9px;
  font-weight: 600;
  color: var(--hud-text-primary);
  letter-spacing: 0.01em;
}

.task-objective {
  font-size: 9px;
  font-weight: 400;
  color: var(--hud-text-secondary);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.task-origin {
  color: var(--hud-text-label);
  font-size: 8px;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

/* ── 状态徽章 ── */
.task-status {
  font-size: 8px;
  font-weight: 600;
  padding: 1px 6px;
  border-radius: var(--radius-sm);
  flex-shrink: 0;
  letter-spacing: 0.02em;
}

/* 状态徽章：浮在深色 HUD 上，统一用 --hud-status-*（两主题同一档）派生底色与描边 */
.status-running {
  background: color-mix(in srgb, var(--hud-status-accent) 16%, transparent);
  color: var(--hud-status-accent);
  border: 0.5px solid color-mix(in srgb, var(--hud-status-accent) 40%, transparent);
}

.status-done {
  background: color-mix(in srgb, var(--hud-status-success) 14%, transparent);
  color: var(--hud-status-success);
  border: 0.5px solid color-mix(in srgb, var(--hud-status-success) 30%, transparent);
}

.status-fail {
  background: color-mix(in srgb, var(--hud-status-danger) 14%, transparent);
  color: var(--hud-status-danger);
  border: 0.5px solid color-mix(in srgb, var(--hud-status-danger) 30%, transparent);
}

.status-timeout {
  background: color-mix(in srgb, var(--hud-status-warning) 14%, transparent);
  color: var(--hud-status-warning);
  border: 0.5px solid color-mix(in srgb, var(--hud-status-warning) 30%, transparent);
}

.status-cancel {
  background: var(--hud-control-bg);
  color: var(--hud-text-label);
  border: 0.5px solid var(--hud-glass-border);
}

/* ── 耗时 / 操作 ── */
.task-right {
  display: flex;
  align-items: center;
  gap: 4px;
  flex-shrink: 0;
}

.task-elapsed {
  font-size: 9px;
  font-weight: 500;
  color: var(--hud-text-primary);
  font-variant-numeric: tabular-nums;
  min-width: 36px;
  text-align: right;
}
.task-elapsed.dim {
  color: var(--hud-text-label);
  max-width: 72px;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
  min-width: 0;
}

.cancel-btn {
  width: 18px;
  height: 18px;
  display: flex;
  align-items: center;
  justify-content: center;
  background: var(--hud-control-bg);
  border: 0.5px solid var(--hud-glass-border);
  border-radius: var(--radius-sm);
  cursor: pointer;
  color: var(--hud-text-label);
  transition:
    background-color var(--duration-fast) var(--ease-smooth),
    border-color var(--duration-fast) var(--ease-smooth),
    color var(--duration-fast) var(--ease-smooth),
    transform var(--duration-instant) var(--ease-out);
  padding: 0;
}
.cancel-btn:hover {
  background: color-mix(in srgb, var(--hud-status-danger) 18%, transparent);
  border-color: color-mix(in srgb, var(--hud-status-danger) 40%, transparent);
  color: var(--hud-status-danger);
}

/* ── 过渡动画 ── */
.panel-fade-enter-active,
.panel-fade-leave-active {
  transition:
    opacity var(--duration-fast) var(--ease-smooth),
    transform var(--duration-fast) var(--ease-smooth);
}
.panel-fade-enter-from,
.panel-fade-leave-to {
  opacity: 0;
  transform: translateY(-6px);
}
</style>
