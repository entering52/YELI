// src/core/task/tree.ts
// 任务树 CRUD — 事件溯源 + 物化视图双轨

import { getDB } from '@/core/Database'
import { TASK_DDL, TASK_EVENT_DDL, TASK_INDEXES } from '@/core/dbMerge'
import type { TaskRow, TaskEventKind } from './types'
import { TERMINAL_STATES, EVENT_TO_STATUS, isValidTransition } from './types'

// ─── 建表 SQL ────────────────────────────────────────────────────
// P2-⑩ 收敛: task / task_event 建表 DDL 与索引的唯一真相来源在
// @/core/dbMerge（TASK_DDL / TASK_EVENT_DDL / TASK_INDEXES），
// 本模块不得本地硬编码，统一 import 引用。

/** 初始化任务表（在 HubView onMounted 中调用） */
export async function initTaskTables(): Promise<void> {
  const db = await getDB()
  await db.execute(TASK_DDL)
  await db.execute(TASK_EVENT_DDL)
  for (const idx of TASK_INDEXES) {
    await db.execute(idx)
  }
}

// ─── 查询 ───────────────────────────────────────────────────────

/** 获取某 session 所有任务 */
export async function listTasks(sessionId: string): Promise<TaskRow[]> {
  const db = await getDB()
  return db.select<TaskRow[]>(
    `SELECT id, session_id AS sessionId, parent_task_id AS parentTaskId,
            status, summary, owner, created_at AS createdAt,
            last_event_at AS lastEventAt, ended_at AS endedAt
     FROM task WHERE session_id = $1 ORDER BY id`,
    [sessionId]
  )
}

// ─── 创建 ───────────────────────────────────────────────────────

/**
 * 创建新任务
 * ID 生成规则：同级最大编号 +1
 * 同时 INSERT task_event(kind='created')
 */
export async function createTask(
  sessionId: string,
  parentTaskId: string | null,
  summary: string,
  owner?: string
): Promise<TaskRow> {
  const db = await getDB()
  const now = Date.now()
  const id = await nextTaskId(sessionId, parentTaskId)

  await db.execute(
    `INSERT INTO task (id, session_id, parent_task_id, status, summary, owner, created_at, last_event_at)
     VALUES ($1, $2, $3, 'open', $4, $5, $6, $7)`,
    [id, sessionId, parentTaskId, summary, owner ?? null, now, now]
  )

  await db.execute(
    `INSERT INTO task_event (session_id, task_id, at, kind, summary)
     VALUES ($1, $2, $3, 'created', $4)`,
    [sessionId, id, now, summary]
  )

  return {
    id, sessionId, parentTaskId,
    status: 'open', summary, owner: owner ?? null,
    createdAt: now, lastEventAt: now, endedAt: null,
  }
}

/**
 * 生成下一个 task ID
 * 查询同级已有 ID，取 max 编号 +1
 */
async function nextTaskId(
  sessionId: string,
  parentTaskId: string | null
): Promise<string> {
  const db = await getDB()

  let rows: { id: string }[]
  if (parentTaskId === null) {
    rows = await db.select(
      `SELECT id FROM task WHERE session_id = $1 AND parent_task_id IS NULL ORDER BY id DESC LIMIT 1`,
      [sessionId]
    )
  } else {
    rows = await db.select(
      `SELECT id FROM task WHERE session_id = $1 AND parent_task_id = $2 ORDER BY id DESC LIMIT 1`,
      [sessionId, parentTaskId]
    )
  }

  if (rows.length === 0) {
    // 第一个任务
    return parentTaskId ? `${parentTaskId}.1` : 'T1'
  }

  const lastId = rows[0].id
  // 提取最后一段数字
  const parts = lastId.split('.')
  const lastNum = parseInt(parts[parts.length - 1].replace('T', ''), 10)
  const nextNum = lastNum + 1

  if (parentTaskId) {
    return `${parentTaskId}.${nextNum}`
  }
  return `T${nextNum}`
}

// ─── 状态转换 ───────────────────────────────────────────────────

/**
 * 转换任务状态（事件溯源 + 物化视图双轨）
 * 1. 终态保护：done/abandoned 不可再转换（no-op + console.warn）
 * 2. 合法性检查：按 VALID_TRANSITIONS 表验证
 * 3. INSERT task_event
 * 4. UPDATE task 表当前状态
 * 5. 终态时设置 ended_at
 */
export async function transitionTask(
  sessionId: string,
  taskId: string,
  kind: TaskEventKind,
  summary?: string
): Promise<TaskRow> {
  const db = await getDB()
  const now = Date.now()

  // 查询当前任务
  const rows = await db.select<TaskRow[]>(
    `SELECT id, session_id AS sessionId, parent_task_id AS parentTaskId,
            status, summary, owner, created_at AS createdAt,
            last_event_at AS lastEventAt, ended_at AS endedAt
     FROM task WHERE session_id = $1 AND id = $2`,
    [sessionId, taskId]
  )

  if (rows.length === 0) {
    throw new Error(`任务不存在: ${sessionId}/${taskId}`)
  }

  const task = rows[0]

  // 终态保护
  if (TERMINAL_STATES.includes(task.status) && kind !== 'renamed') {
    console.warn(`[task] 终态任务不可转换: ${taskId} (${task.status}), 忽略 kind=${kind}`)
    return task
  }

  // 合法性检查
  if (!isValidTransition(task.status, kind)) {
    console.warn(`[task] 非法状态转换: ${taskId} (${task.status} → ${kind})`)
    return task
  }

  // 计算新状态
  const newStatus = EVENT_TO_STATUS[kind] ?? task.status
  const endedAt = TERMINAL_STATES.includes(newStatus) ? now : null

  // INSERT 事件
  await db.execute(
    `INSERT INTO task_event (session_id, task_id, at, kind, summary)
     VALUES ($1, $2, $3, $4, $5)`,
    [sessionId, taskId, now, kind, summary ?? null]
  )

  // UPDATE 物化视图
  const updateSummary = summary !== undefined ? summary : task.summary
  await db.execute(
    `UPDATE task SET status = $1, last_event_at = $2, ended_at = $3, summary = $4
     WHERE session_id = $5 AND id = $6`,
    [newStatus, now, endedAt, updateSummary, sessionId, taskId]
  )

  return {
    ...task,
    status: newStatus,
    summary: updateSummary,
    lastEventAt: now,
    endedAt,
  }
}

// ─── 删除 ───────────────────────────────────────────────────────

/**
 * 删除任务（级联删除全部后代 + 事件历史）
 * 用户显式操作（Agent 空间任务树 ✕ 按钮）：直接 DELETE task / task_event 行——
 * 事件溯源语义下这是"遗忘"而非状态转换，不追加事件（追加 deleted 事件会复活行）。
 * 返回删除的节点总数（含后代）。
 */
export async function deleteTask(
  sessionId: string,
  taskId: string
): Promise<number> {
  const db = await getDB()

  // 收集 taskId + 全部后代（BFS 按 parentTaskId 层级遍历）
  const ids: string[] = [taskId]
  for (let i = 0; i < ids.length; i++) {
    const children = await db.select<{ id: string }[]>(
      `SELECT id FROM task WHERE session_id = $1 AND parent_task_id = $2`,
      [sessionId, ids[i]]
    )
    for (const c of children) {
      if (!ids.includes(c.id)) ids.push(c.id)
    }
  }

  // 逐条删除（SQL 变量上限安全；任务树规模小，无需批量 IN 拼接）
  for (const id of ids) {
    await db.execute(
      `DELETE FROM task_event WHERE session_id = $1 AND task_id = $2`,
      [sessionId, id]
    )
    await db.execute(
      `DELETE FROM task WHERE session_id = $1 AND id = $2`,
      [sessionId, id]
    )
  }
  return ids.length
}
