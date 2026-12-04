// src/core/task/event.ts
// 任务事件重放、任务树渲染

import { listTasks } from './tree'
import type { TaskRow, TaskEventRow, TaskStatus, TaskEventKind } from './types'
import { EVENT_TO_STATUS } from './types'

// ─── 状态标记符号 ───────────────────────────────────────────────

const STATUS_ICONS: Record<TaskStatus, string> = {
  open:        '○',
  in_progress: '●',
  blocked:     '◆',
  done:        '✓',
  abandoned:   '✗',
  retrying:    '↻',
}

// ─── 事件重放 ───────────────────────────────────────────────────

/**
 * 从事件历史重放任务状态
 * 用于验证物化视图与事件源的一致性
 */
export function replayEvents(events: TaskEventRow[]): {
  status: TaskStatus
  summary: string
} {
  let status: TaskStatus = 'open'
  let summary = ''

  for (const event of events) {
    if (event.kind === 'created') {
      status = 'open'
      if (event.summary) summary = event.summary
      continue
    }

    if (event.kind === 'renamed') {
      if (event.summary) summary = event.summary
      continue
    }

    const newStatus = EVENT_TO_STATUS[event.kind as TaskEventKind]
    if (newStatus) {
      status = newStatus
    }
  }

  return { status, summary }
}

// ─── 任务树渲染 ─────────────────────────────────────────────────

/**
 * 渲染任务树为缩进文本（用于 checkpoint §4 注入）
 * 格式：
 *   ○ T1 实现用户认证
 *     ● T1.1 设计数据库 schema
 *     ○ T1.2 编写登录表单
 *   ◆ T2 修复内存泄漏
 */
export async function renderTaskTree(sessionId: string): Promise<string> {
  const tasks = await listTasks(sessionId)
  if (tasks.length === 0) return '*暂无任务*'

  // 构建层级结构
  const rootTasks = tasks.filter(t => !t.parentTaskId)
  const childMap = new Map<string, TaskRow[]>()

  for (const task of tasks) {
    if (task.parentTaskId) {
      const children = childMap.get(task.parentTaskId) ?? []
      children.push(task)
      childMap.set(task.parentTaskId, children)
    }
  }

  // 递归渲染
  const lines: string[] = []

  function renderTask(task: TaskRow, depth: number) {
    const indent = '  '.repeat(depth)
    const icon = STATUS_ICONS[task.status] ?? '?'
    lines.push(`${indent}${icon} ${task.id} ${task.summary}`)

    const children = childMap.get(task.id) ?? []
    for (const child of children) {
      renderTask(child, depth + 1)
    }
  }

  for (const task of rootTasks) {
    renderTask(task, 0)
  }

  return lines.join('\n')
}
