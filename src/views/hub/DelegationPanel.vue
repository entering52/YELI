<script setup lang="ts">
// src/views/hub/DelegationPanel.vue
// Phase 4 §5.4 — 委托状态展示面板（HubView 内嵌）
// 三栏布局：目标 agent + 摘要 / 状态徽章 / 耗时或校验

import type { ActiveDelegation } from '@/stores'
import { agentMeta, delegationStatusLabel as statusLabel } from '@/core/delegation/agentMeta'
import { truncateText } from '@/core/text'

defineProps<{
  delegations: ActiveDelegation[]
}>()

const emit = defineEmits<{
  cancel: [taskId: string]
  clear: []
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
    <div v-if="delegations.length > 0" class="delegation-panel">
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
              <button class="cancel-btn" @click="emit('cancel', d.taskId)" title="取消委托">
                <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="10" height="10">
                  <rect x="6" y="5" width="12" height="2" rx="1" fill="currentColor"/>
                </svg>
              </button>
            </template>
            <template v-else>
              <span v-if="d.summary" class="task-elapsed dim">{{ truncateText(d.summary, 16) }}</span>
              <span v-else class="task-elapsed dim">—</span>
            </template>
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
  background: var(--glass-bg);
  border: 0.5px solid var(--panel-border);
  backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  -webkit-backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  border-radius: var(--radius-lg);
  box-shadow:
    var(--panel-shadow-in),
    0 0 12px rgba(255,255,255,0.02),
    var(--panel-shadow-out);
}

/* ── 标题 ── */
.panel-header {
  display: flex;
  align-items: center;
  gap: 6px;
  margin-bottom: 8px;
  color: var(--text-label);
}

.panel-title {
  font-size: 10px;
  font-weight: 600;
  color: var(--text-primary);
  letter-spacing: 0.01em;
  flex: 1;
}

.task-count {
  font-size: 9px;
  font-weight: 400;
  color: var(--text-label);
  font-variant-numeric: tabular-nums;
}

.clear-btn {
  width: 18px;
  height: 18px;
  display: flex;
  align-items: center;
  justify-content: center;
  background: transparent;
  border: 0.5px solid var(--border-sep);
  border-radius: var(--radius-sm);
  cursor: pointer;
  color: var(--text-label);
  transition: all 0.2s ease;
  padding: 0;
}
.clear-btn:hover {
  background: var(--btn-glass-hover);
  color: var(--text-primary);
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
  background: var(--btn-glass);
  border: 0.5px solid transparent;
  transition: all 0.2s ease;
}
.task-row:hover {
  background: var(--btn-glass-hover);
}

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
  color: var(--text-primary);
  letter-spacing: 0.01em;
}

.task-objective {
  font-size: 9px;
  font-weight: 400;
  color: var(--text-secondary);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.task-origin {
  color: var(--text-label);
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

.status-running {
  background: var(--settings-accent-bg);
  color: var(--interactive-primary);
  border: 0.5px solid var(--border-focus);
}

.status-done {
  background: rgba(74, 222, 128, 0.12);
  color: var(--status-success);
  border: 0.5px solid rgba(74, 222, 128, 0.2);
}

.status-fail {
  background: rgba(248, 113, 113, 0.12);
  color: var(--status-danger);
  border: 0.5px solid rgba(248, 113, 113, 0.2);
}

.status-timeout {
  background: rgba(251, 191, 36, 0.12);
  color: var(--status-warning);
  border: 0.5px solid rgba(251, 191, 36, 0.2);
}

.status-cancel {
  background: rgba(156, 163, 175, 0.1);
  color: var(--text-label);
  border: 0.5px solid var(--border-sep);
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
  color: var(--text-primary);
  font-variant-numeric: tabular-nums;
  min-width: 36px;
  text-align: right;
}
.task-elapsed.dim {
  color: var(--text-label);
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
  background: var(--btn-glass);
  border: 0.5px solid var(--border-sep);
  border-radius: var(--radius-sm);
  cursor: pointer;
  color: var(--text-label);
  transition: all 0.2s ease;
  padding: 0;
}
.cancel-btn:hover {
  background: color-mix(in srgb, var(--status-danger) 15%, transparent);
  border-color: color-mix(in srgb, var(--status-danger) 30%, transparent);
  color: var(--status-danger);
}

/* ── 过渡动画 ── */
.panel-fade-enter-active,
.panel-fade-leave-active {
  transition: all 0.25s cubic-bezier(0.4, 0, 0.2, 1);
}
.panel-fade-enter-from,
.panel-fade-leave-to {
  opacity: 0;
  transform: translateY(-6px);
}
</style>
