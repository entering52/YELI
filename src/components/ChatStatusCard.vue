<!--
  ChatStatusCard — 聊天室「状态卡」（2026-08-15 精简：思考过程与工具调用已移入消息流，
  按 opencode 方式在聊天界面中呈现——reasoning part 折叠块 + ToolBubble 实时气泡）：
  - 错误/提示文案（showError 等业务提示）→ 普通气泡（红字弱化）
  - 目标步骤进行中（agent://progress goal_step_start）→ 步骤卡：🎯 目标 · 步骤 i/n + 进度条 + 当前工具
  - 上下文压缩完成（agent://context-compacted，ChatView 组装文案）→ 弱化提示行（🧠，6s 自动消隐）
  优先级：错误 > 步骤 > 压缩提示。
-->
<script setup lang="ts">
import { computed } from 'vue'
import type { AgentStepProgress, AgentToolProgress } from '@/composables/useAgentProgress'

const props = defineProps<{
  bubble: string
  step: AgentStepProgress | null
  tool: AgentToolProgress | null
  /** 压缩提示文案（null=无；由 ChatView 监听 agent://context-compacted 组装并定时清除） */
  compact: string | null
  stepPercent: (s: AgentStepProgress) => number
}>()

const display = computed<'notice' | 'step' | 'compact' | null>(() => {
  // 1. 错误/提示文案 → 普通气泡（最优先：错误比进度重要）
  if (props.bubble) return 'notice'
  // 2. 目标步骤进行中 → 步骤卡（含当前工具 chip）
  if (props.step) return 'step'
  // 3. 上下文压缩提示 → 弱化信息行（最低优先级：信息性，不抢占错误/步骤）
  if (props.compact) return 'compact'
  return null
})

function toolChipText(tool: AgentToolProgress): string {
  const args = tool.toolArgs ? ` ${tool.toolArgs.slice(0, 60)}` : ''
  return `${tool.toolName}${args}`
}
</script>

<template>
  <transition name="status-fade">
    <div v-if="display" class="chat-status-card" :class="`tier-${display}`">
      <!-- 错误/提示 -->
      <template v-if="display === 'notice'">
        <span class="status-icon">💬</span>
        <span class="status-text">{{ bubble }}</span>
      </template>

      <!-- 上下文压缩提示（信息性弱化行，6s 自动消隐） -->
      <template v-else-if="display === 'compact' && compact">
        <span class="status-icon">🧠</span>
        <span class="status-text">{{ compact }}</span>
      </template>

      <!-- 目标步骤进度卡 -->
      <template v-else-if="display === 'step' && step">
        <div class="status-row">
          <span class="status-icon">🎯</span>
          <span class="status-text">
            {{ step.goalTitle ? `${step.goalTitle} · ` : '' }}正在执行步骤
            <b class="status-step-no">{{ step.stepIndex + 1 }}/{{ step.stepTotal }}</b>
            <span v-if="step.stepTitle">「{{ step.stepTitle }}」</span>
          </span>
        </div>
        <div class="status-track">
          <div class="status-fill" :style="{ width: `${stepPercent(step)}%` }"></div>
        </div>
        <div v-if="tool" class="status-tool">
          <span class="tool-chip">⚙️ {{ toolChipText(tool) }}</span>
        </div>
      </template>
    </div>
  </transition>
</template>

<style scoped>
.chat-status-card {
  margin: 0 16px 8px;
  padding: 10px 14px;
  background: var(--glass-bg);
  border: 0.5px solid var(--border-subtle);
  border-radius: var(--radius-md);
  backdrop-filter: blur(var(--glass-blur));
  -webkit-backdrop-filter: blur(var(--glass-blur));
  box-shadow: var(--panel-shadow-in);
  font-size: 12px;
  line-height: 1.5;
  color: var(--text-primary);
}

/* 错误/提示：红字弱化（区别于普通状态卡）——status-danger 派生，随主题联动 */
.tier-notice {
  border-color: color-mix(in srgb, var(--status-danger) 35%, transparent);
  background: color-mix(in srgb, var(--status-danger) 8%, transparent);
  color: var(--clr-error);
}

/* 压缩提示：accent 调弱化（信息性，非错误）——yeli-accent 派生，随主题联动 */
.tier-compact {
  border-color: color-mix(in srgb, var(--yeli-accent) 25%, transparent);
  background: color-mix(in srgb, var(--yeli-accent) 7%, transparent);
  color: var(--yeli-text-accent);
}

.status-row {
  display: flex; align-items: center; gap: 8px;
}
.status-icon { flex-shrink: 0; }
.status-text {
  flex: 1; min-width: 0;
  white-space: nowrap; overflow: hidden; text-overflow: ellipsis;
}
.status-step-no {
  font-variant-numeric: tabular-nums;
  color: var(--yeli-text-accent);
}
.status-track {
  margin-top: 8px;
  width: 100%; height: 3px;
  background: var(--border-subtle);
  border-radius: var(--radius-full);
  overflow: hidden;
}
.status-fill {
  height: 100%;
  background: var(--yeli-gradient-brand);
  border-radius: var(--radius-full);
  transition: width 0.4s ease;
}
.status-tool {
  margin-top: 6px;
  display: flex;
}
.tool-chip {
  max-width: 100%;
  padding: 2px 8px;
  font-size: 11px;
  color: var(--yeli-text-accent);
  background: var(--yeli-accent-soft);
  border-radius: var(--radius-full);
  white-space: nowrap; overflow: hidden; text-overflow: ellipsis;
}

.status-fade-enter-active, .status-fade-leave-active { transition: opacity 0.2s; }
.status-fade-enter-from, .status-fade-leave-to { opacity: 0; }
</style>
