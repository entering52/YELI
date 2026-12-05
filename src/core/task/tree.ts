// src/core/task/tree.ts
// 任务树 CRUD — 事件溯源 + 物化视图双轨
//
// 阶段三 Commit 2：本模块不再直连 SQLite（`@tauri-apps/plugin-sql`），4 个导出函数的**签名与行为契约不变**，
// 实现落在 Rust `yeli-core/src/orchestrator/task_store.rs`，经 `src/api/taskStore.ts` 的强类型 rpc 命令调用：
//   · 选号规则 / 状态机（TERMINAL_STATES / EVENT_TO_STATUS / VALID_TRANSITIONS / isValidTransition）已逐条
//     对齐到 Rust 并有单测；`./types` 里的同名常量仍是前端展示 / 事件重放（`event.ts`）的唯一前端副本；
//   · create / transition / delete 在 Rust 侧各自是**单个 SQLite 事务**；
//   · 建表（原 `initTaskTables`）已搬进 Rust：`task_store` 每个入口幂等 ensure，前端无需初始化。
//     建表 DDL 是 Rust `task_store::TASK_SCHEMA_SQL` 的唯一一份（阶段三 Commit 3 起前端不再有任何 DDL 副本）。

import { taskList, taskCreate, taskTransition, taskDelete } from '@/api/taskStore'
import type { TaskRow, TaskEventKind } from './types'

// ─── 查询 ───────────────────────────────────────────────────────

/** 获取某 session 所有任务（`ORDER BY id`，文本序） */
export async function listTasks(sessionId: string): Promise<TaskRow[]> {
  return taskList(sessionId)
}

// ─── 创建 ───────────────────────────────────────────────────────

/**
 * 创建新任务
 * ID 生成规则：同级最大编号 +1（Rust 侧取数值最大值，同级满 10 个后不再撞主键）
 * 同时 INSERT task_event(kind='created')；选号 + 两次写入在 Rust 同一个事务里
 */
export async function createTask(
  sessionId: string,
  parentTaskId: string | null,
  summary: string,
  owner?: string
): Promise<TaskRow> {
  return taskCreate(sessionId, parentTaskId, summary, owner ?? null)
}

// ─── 状态转换 ───────────────────────────────────────────────────

/**
 * 转换任务状态（事件溯源 + 物化视图双轨，Rust 单事务）
 * 1. 终态保护：done/abandoned 只接受 renamed，其余 no-op（返回未改动的行；告警在 Rust 日志层）
 * 2. 合法性检查：按 VALID_TRANSITIONS 表验证，非法转换同样 no-op
 * 3. INSERT task_event
 * 4. UPDATE task 表当前状态
 * 5. 终态时设置 ended_at
 * 任务不存在 ⇒ 抛错。
 */
export async function transitionTask(
  sessionId: string,
  taskId: string,
  kind: TaskEventKind,
  summary?: string
): Promise<TaskRow> {
  return taskTransition(sessionId, taskId, kind, summary)
}

// ─── 删除 ───────────────────────────────────────────────────────

/**
 * 删除任务（级联删除全部后代 + 事件历史，Rust 单事务）
 * 用户显式操作（Agent 空间任务树 ✕ 按钮）：直接 DELETE task / task_event 行——
 * 事件溯源语义下这是"遗忘"而非状态转换，不追加事件（追加 deleted 事件会复活行）。
 * 返回删除的节点总数（含后代）。
 */
export async function deleteTask(
  sessionId: string,
  taskId: string
): Promise<number> {
  return taskDelete(sessionId, taskId)
}
