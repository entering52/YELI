// L5 前端服务层 — SDK agent 展示元数据（单处维护）D.6/D.7
import type { AgentDescriptor } from '@/core/delegation/types'
import { getIpcBridge } from '@/core/ipc'

const AGENT_META: Record<string, { label: string; icon: string }> = {
  opencode: { label: 'OpenCode', icon: 'terminal' },
  claude: { label: 'Claude Code', icon: 'psychology' },
  codex: { label: 'Codex', icon: 'bolt' },
  deepseek: { label: 'DeepSeek Harness', icon: 'smart_toy' },
  qoder: { label: 'Qoder', icon: 'psychology' },
  trae: { label: 'Trae', icon: 'bolt' },
  workbuddy: { label: 'WorkBuddy (CodeBuddy)', icon: 'smart_toy' },
  pi: { label: 'Pi', icon: 'terminal' },
}

export function agentMeta(name: string): { label: string; icon: string } {
  return AGENT_META[name] ?? { label: name, icon: 'smart_toy' }
}

/** 委托状态短码 → 中文标签（Agent 空间委托卡/历史、Hub 委托面板、实时观察面板共用）。
 *  未知状态原样回显；缺省（尚未选中任务）显示「未知」。原先三个组件各有一份同款 switch（2026-11-24 收口）。 */
export function delegationStatusLabel(s: string | null | undefined): string {
  switch (s) {
    case 'running': return '运行中'
    case 'completed': return '已完成'
    case 'failed': return '失败'
    case 'timeout': return '超时'
    case 'cancelled': return '已取消'
    default: return s ?? '未知'
  }
}

/** 只读拉取可用 agent 列表（白名单派生，label 只做展示映射，不参与可用性判定） */
export async function loadAvailableAgents(): Promise<Array<AgentDescriptor & { label: string }>> {
  const descriptors = await getIpcBridge().orchestratorListAgents()
  return descriptors.map((d) => ({ ...d, label: AGENT_META[d.name]?.label ?? d.name }))
}
