import { invokeRpc } from '@/api/rpc'
import type { ChatMessage } from '@/types/chat'
import type { TaskViewRequest } from '@/types/events'

export interface CheckpointRequest {
  sessionId: string
  messages: ChatMessage[]
  projectId?: string
}

export function orchestratorSpawn(adapterName: string, briefing: Record<string, unknown>): Promise<unknown> {
  return invokeRpc<unknown>({ type: 'orchestratorSpawn', adapterName, briefing })
}

export function orchestratorCancel(taskId: string): Promise<void> {
  return invokeRpc<void>({ type: 'orchestratorCancel', taskId })
}

export function orchestratorCollectResult(taskId: string, waitTimeoutSecs: number): Promise<unknown> {
  return invokeRpc<unknown>({ type: 'orchestratorCollectResult', taskId, waitTimeoutSecs })
}

export function orchestratorListActive(): Promise<unknown[]> {
  return invokeRpc<unknown[]>({ type: 'orchestratorListActive' })
}

export function orchestratorListAgents(): Promise<unknown> {
  return invokeRpc<unknown>({ type: 'orchestratorListAgents' })
}

export function orchestratorGetRecord(taskId: string): Promise<unknown> {
  return invokeRpc<unknown>({ type: 'orchestratorGetRecord', taskId })
}

export function orchestratorListRecords(limit?: number): Promise<unknown[]> {
  return invokeRpc<unknown[]>({ type: 'orchestratorListRecords', limit: limit ?? null })
}

export function orchestratorReadTranscript(taskId: string, maxBytes?: number): Promise<string> {
  return invokeRpc<string>({ type: 'orchestratorReadTranscript', taskId, maxBytes: maxBytes ?? null })
}

export function orchestratorOpenNative(taskId: string): Promise<unknown> {
  return invokeRpc<unknown>({ type: 'orchestratorOpenNative', taskId })
}

/** 主窗口：拉起并聚焦 Agent 空间，定位到该任务（等窗口回执，返回说明文案） */
export function openTaskView(taskId: string, view: 'live' | 'native' = 'live'): Promise<string> {
  return invokeRpc<string>({ type: 'openTaskView', taskId, view })
}

/** Agent 空间挂载握手：取走冷启动期间暂存的查看请求（必须在已订阅 task-view 之后调用） */
export function getPendingTaskView(): Promise<TaskViewRequest | null> {
  return invokeRpc<TaskViewRequest | null>({ type: 'getPendingTaskView' })
}

/** 运行中的工作量（设置页「退出夜璃」前的只读查询，ACL 仅 settings） */
export interface RunningWorkSummary {
  runningDelegations: number
  activeGoals: number
}

export async function getRunningWorkSummary(): Promise<RunningWorkSummary> {
  const s = await invokeRpc<RunningWorkSummary>({ type: 'runningWorkSummary' })
  // 不完整响应不能当成「没有任务在跑」
  if (!s || !Number.isInteger(s.runningDelegations) || !Number.isInteger(s.activeGoals)) {
    throw new Error('运行状态响应不完整')
  }
  return s
}

export function tryAcquireWriter(sessionId: string): Promise<string> {
  return invokeRpc<string>({ type: 'tryAcquireWriter', sessionId })
}

export function setPending(sessionId: string, payload: CheckpointRequest): Promise<void> {
  return invokeRpc<void>({ type: 'setPending', sessionId, payload })
}

export function releaseWriter(sessionId: string): Promise<unknown> {
  return invokeRpc<unknown>({ type: 'releaseWriter', sessionId })
}
