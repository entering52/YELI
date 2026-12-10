// L5 前端服务层 — 本机编码智能体展示元数据（单处维护，与 Rust agent_registry 的 4 项白名单对齐）D.6/D.7
import type { AgentDescriptor, DelegationSessionRecord } from '@/core/delegation/types'
import { getIpcBridge } from '@/core/ipc'

const AGENT_META: Record<string, { label: string; icon: string }> = {
  opencode: { label: 'OpenCode', icon: 'terminal' },
  claude: { label: 'Claude Code', icon: 'psychology' },
  deepseek: { label: 'DeepSeek Harness', icon: 'smart_toy' },
  command_code: { label: 'Command Code', icon: 'terminal' },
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

/** 终止阶段 → 诊断卡标题（Rust `DelegationSessionRecord.failure_stage`）。未知阶段原样回显。 */
export function failureStageLabel(stage: string | null | undefined): string {
  switch (stage) {
    case 'dispatch': return '派发前失败 · 未启动子进程'
    case 'launch': return '启动失败 · 进程或握手未完成'
    case 'runtime': return '执行中失败'
    case 'timeout': return '执行超时'
    case 'cancelled': return '已取消'
    default: return stage ? `失败（${stage}）` : '失败'
  }
}

/** 「原生界面」按钮是否有意义 —— 镜像 Rust `orchestrator/open_native.rs::build_hint` 的支持矩阵：
 *  claude：有后台会话可附着（运行中/已结束均可），或已结束且有原生会话可 `--resume`；
 *  opencode：已结束且有原生会话可 `--session` 续接（运行中只有实时页，当前不上报地址）；
 *  deepseek / command_code：无已验证的续接入口，恒不显示。
 *  会话 id 的安全校验在 Rust 落盘前已做（set_native），这里只看有无。 */
export function canOpenNative(
  record: Pick<DelegationSessionRecord, 'adapter_name' | 'status' | 'native_session_id' | 'native_background_id'> | null | undefined,
): boolean {
  if (!record) return false
  const finished = record.status !== 'running'
  switch (record.adapter_name) {
    case 'claude': return !!record.native_background_id || (finished && !!record.native_session_id)
    case 'opencode': return finished && !!record.native_session_id
    default: return false
  }
}

/** 只读拉取可用 agent 列表（白名单派生，label 只做展示映射，不参与可用性判定） */
export async function loadAvailableAgents(): Promise<Array<AgentDescriptor & { label: string }>> {
  const descriptors = await getIpcBridge().orchestratorListAgents()
  return descriptors.map((d) => ({ ...d, label: AGENT_META[d.name]?.label ?? d.name }))
}
