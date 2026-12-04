// src/composables/useAgentState.ts
// L3 Agent 状态感知 — 消费 agent://state（thinking / tool_calling / speaking / idle / recovering）
// 多窗口约定：每窗口独立模块态 + 各自 listen（与 useChatStream 同模式）。
// Rust 广播源：stream.rs（thinking/idle）、tool_loop.rs（tool_calling/speaking）；静默回合
// （HiddenReport/GoalStep）不广播——主窗口状态只反映用户回合，与前端 isSending 守卫配套。
// 用途：HubView 状态栏指示 + useChat 聊天气泡（让用户感知 agent 正在工作）。

import { ref } from 'vue'
import { onAgentState } from '@/api/events'
import { createUnlistenRegistry } from '@/composables/useTauriEvents'

export type AgentUiState =
  | 'thinking'
  | 'tool_calling'
  | 'speaking'
  | 'recovering'
  | 'idle'
  | ''

/** Rust 侧 AgentStatePayload.state 取值（events.rs AgentStatePayload；未知值按 idle 处理） */
const KNOWN_STATES: AgentUiState[] = ['thinking', 'tool_calling', 'speaking', 'recovering', 'idle']

export function useAgentState() {
  const agentState = ref<AgentUiState>('')
  const agentToolName = ref('')

  let listeners = createUnlistenRegistry()

  const STATE_LABELS: Record<AgentUiState, string> = {
    thinking: '思考中…',
    tool_calling: '调用工具',
    speaking: '说话中',
    recovering: '重试中…',
    idle: '',
    '': '',
  }

  async function init() {
    // 重入安全：释放上一轮登记（含尚未 resolve 的），再建新登记器
    listeners.dispose()
    listeners = createUnlistenRegistry()
    listeners.track(await onAgentState((payload) => {
      const s = payload.state
      agentState.value = (KNOWN_STATES.includes(s as AgentUiState)
        ? (s as AgentUiState)
        : 'idle') as AgentUiState
      agentToolName.value = payload.tool_name ?? ''
    }))
  }

  function destroy() {
    listeners.dispose()
  }

  return { agentState, agentToolName, STATE_LABELS, init, destroy }
}
