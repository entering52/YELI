// src/composables/useAgentProgress.ts
// Agent 任务进度感知 — 消费 agent://progress（步骤/工具级）+ agent://state（回合结束清除）
// Rust 发射点：session_loop/mod.rs maybe_continue_goal（goal_step_start）、
// ai_chat/tool_loop.rs execute_tool_loop（tool_call）。
// 展示：聊天室统一状态卡（ChatStatusCard）+ agent-space 面板进度区。
// 多窗口约定：每窗口独立模块态 + 各自 listen（与 useChatStream 同模式）。

import { ref } from 'vue'
import { listen } from '@tauri-apps/api/event'
import { EVENT } from '@/types/events'
import { createUnlistenRegistry } from '@/composables/useTauriEvents'
import type { AgentProgressPayload } from '@bindings/AgentProgressPayload'

/** 目标步骤进度（最近一次 goal_step_start） */
export interface AgentStepProgress {
  stepIndex: number
  stepTotal: number
  stepTitle: string
  goalTitle: string
  sessionId: string
}

/** 当前工具调用（最近一次 tool_call） */
export interface AgentToolProgress {
  toolName: string
  toolArgs: string
  sessionId: string
}

export function useAgentProgress() {
  /** 目标步骤进度（goal_step_start；回合结束 idle 清除） */
  const step = ref<AgentStepProgress | null>(null)
  /** 当前工具调用（tool_call；回合结束 idle 清除） */
  const tool = ref<AgentToolProgress | null>(null)

  let listeners = createUnlistenRegistry()

  async function init() {
    // 重入安全：释放上一轮登记（含尚未 resolve 的），再建新登记器
    listeners.dispose()
    listeners = createUnlistenRegistry()
    listeners.track(await listen<AgentProgressPayload>(EVENT.AGENT_PROGRESS, (e) => {
      const p = e.payload
      if (p.kind === 'goal_step_start') {
        step.value = {
          stepIndex: p.stepIndex ?? 0,
          stepTotal: p.stepTotal ?? 0,
          stepTitle: p.stepTitle ?? '',
          goalTitle: p.goalTitle ?? '',
          sessionId: p.sessionId,
        }
      } else if (p.kind === 'tool_call') {
        tool.value = {
          toolName: p.toolName ?? '',
          toolArgs: p.toolArgs ?? '',
          sessionId: p.sessionId,
        }
      }
    }))
    // 回合结束（agent://state idle）→ 清除进度（步骤/工具态不跨回合残留）
    listeners.track(await listen<{ state: string }>(EVENT.AGENT_STATE, (e) => {
      if (e.payload.state === 'idle') {
        step.value = null
        tool.value = null
      }
    }))
  }

  function destroy() {
    listeners.dispose()
  }

  /** 步骤进度条百分比（0-100） */
  function stepPercent(s: AgentStepProgress): number {
    if (!s.stepTotal) return 0
    return Math.min(100, Math.round(((s.stepIndex + 1) / s.stepTotal) * 100))
  }

  return { step, tool, init, destroy, stepPercent }
}
