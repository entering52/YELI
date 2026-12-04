// src/core/task/types.ts
// 任务树核心类型定义

/** 任务状态 */
export type TaskStatus = 'open' | 'in_progress' | 'blocked' | 'done' | 'abandoned' | 'retrying'

/** 任务事件类型 */
export type TaskEventKind =
  | 'created' | 'started' | 'unstarted'
  | 'blocked' | 'unblocked'
  | 'done' | 'abandoned' | 'renamed'
  | 'retrying'

/** 任务行（task 表 — 物化视图） */
export interface TaskRow {
  id: string                  // "T1", "T1.1", "T1.1.3"
  sessionId: string
  parentTaskId: string | null
  status: TaskStatus
  summary: string
  owner: string | null        // null | "orchestrator" | "external:<adapter>:<ref>"
  createdAt: number
  lastEventAt: number
  endedAt: number | null
}

/** 任务事件行（task_event 表 — 事件溯源） */
export interface TaskEventRow {
  id: number
  sessionId: string
  taskId: string
  at: number
  kind: TaskEventKind
  summary?: string
}

// ─── 状态机 ─────────────────────────────────────────────────────

/** 合法状态转换表 */
export const VALID_TRANSITIONS: Record<TaskStatus, TaskStatus[]> = {
  open:        ['in_progress'],
  in_progress: ['open', 'blocked', 'done', 'abandoned', 'retrying'],
  blocked:     ['open', 'done', 'abandoned', 'retrying'],
  done:        [],    // 终态
  abandoned:   [],    // 终态
  retrying:    ['in_progress', 'done', 'abandoned'],
}

/** 终态列表 — 不可再转换 */
export const TERMINAL_STATES: TaskStatus[] = ['done', 'abandoned']

/** 事件类型 → 目标状态映射 */
export const EVENT_TO_STATUS: Partial<Record<TaskEventKind, TaskStatus>> = {
  started:   'in_progress',
  unstarted: 'open',
  blocked:   'blocked',
  unblocked: 'open',
  done:      'done',
  abandoned: 'abandoned',
  retrying:  'retrying',
}

/** 检查状态转换是否合法 */
export function isValidTransition(from: TaskStatus, kind: TaskEventKind): boolean {
  if (kind === 'created' || kind === 'renamed') return true
  const targetStatus = EVENT_TO_STATUS[kind]
  if (!targetStatus) return false
  return VALID_TRANSITIONS[from]?.includes(targetStatus) ?? false
}
