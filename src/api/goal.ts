// L5 前端服务层 — L2 GoalEngine 命令 API
// 规则: R5.1.1（invoke 仅在 api 层）
import { invoke } from '@tauri-apps/api/core'
import type { TodoItem } from '@bindings/TodoItem'

/**
 * goal_confirm：确认「是否要做」→ 后端触发非流式拆解，返回 goal_id。
 * 有 Active 目标时自动暂停压栈（Preempted），不返回冲突。
 */
export function goalConfirm(goal: string, sessionId: string): Promise<string> {
  return invoke<string>('goal_confirm', { goal, sessionId })
}

/**
 * goal_confirm_steps：写 TodoStore plan → Active/Running。
 * steps 为编辑后数组（可选，缺省用拆解结果）；autoStart 直启。
 */
export function goalConfirmSteps(
  goalId: string,
  steps?: TodoItem[] | null,
  autoStart?: boolean,
): Promise<void> {
  return invoke<void>('goal_confirm_steps', { goalId, steps, autoStart })
}

/** cua_emergency_status 的 json! 只读契约；登记计划不代表正在操作，不含窗口标题。 */
export interface DesktopSafetyStatus {
  available: boolean
  reason: string | null
  enabled: boolean
  targets: Array<{ goalId: string; app: string | null }>
}

export async function getDesktopSafetyStatus(): Promise<DesktopSafetyStatus> {
  const status = await invoke<DesktopSafetyStatus>('cua_emergency_status')
  // 旧后端/不完整响应不能被当作「已关闭」或「无登记任务」。
  if (!status || typeof status.available !== 'boolean' || typeof status.enabled !== 'boolean'
    || (status.reason !== null && typeof status.reason !== 'string')
    || !Array.isArray(status.targets) || !status.targets.every(t => t
      && typeof t.goalId === 'string' && t.goalId.trim()
      && (t.app === null || typeof t.app === 'string'))) {
    throw new Error('电脑操作安全状态响应不完整，请重试或检查后端版本')
  }
  return status
}

/** goal_cancel：取消目标（用户主动取消不汇报）。 */
export function goalCancel(goalId: string): Promise<void> {
  return invoke<void>('goal_cancel', { goalId })
}

/** goal_pause：手动暂停（UserPaused）。 */
export function goalPause(goalId: string): Promise<void> {
  return invoke<void>('goal_pause', { goalId })
}

/** goal_resume：手动恢复。 */
export function goalResume(goalId: string): Promise<void> {
  return invoke<void>('goal_resume', { goalId })
}
