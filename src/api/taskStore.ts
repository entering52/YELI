// L5 前端服务层 — 任务树 / 委托校验记录（阶段三 Commit 2：自 `@tauri-apps/plugin-sql` 收口到 Rust）
//
// 原先 `src/core/task/tree.ts` 与 `src/core/delegation/verification.ts`（以及 `orchestrator/delegation.ts` 里的
// `countChainRetries`）经 plugin-sql（sqlx）直连 `data/yeli.db` 读写 task / task_event / delegation_verification；
// 现在 9 个入口全部走 `rpc_handler` 的强类型命令，落点是 yeli-core `orchestrator/task_store.rs`（rusqlite）。
// 那两个模块里同名导出函数的**签名与行为契约保持不变**，调用方零改动——本文件只是 wire 层：
// 不吞错、不改形状，错误（ErrorPayload）原样抛给调用方按各自契约处理。
//
// 建表不再由前端负责：Rust 每个入口都先做幂等 ensure（`initTaskTables` / `initVerificationTables` 已删）。
//
// ACL（见 src-tauri/src/acl.rs）：
//   · 读任务树 = hub + agent-space；删任务 = agent-space；
//   · 建/转任务 + 全部校验记录读写 = hub（`delegateTask` / `collectAndReconcile` 经 HubView 驱动）。
import { invokeRpc } from '@/api/rpc'
import type { TaskRow, TaskEventKind } from '@/core/task/types'
import type {
  DelegationVerificationRow,
  VerificationResult,
  VerificationDetails,
  FinalAction,
  RiskTier,
} from '@/core/delegation/types'

// ─── 任务树 ─────────────────────────────────────────────────────

/** 某 session 的全部任务（Rust 侧 `ORDER BY id`）。读类 ⇒ 带降级值。 */
export function taskList(sessionId: string): Promise<TaskRow[]> {
  return invokeRpc<TaskRow[]>({ type: 'taskList', sessionId }, [])
}

/** 创建任务（选号 + 写 task + 写 created 事件，Rust 单事务）：返回新行。写类 ⇒ 失败 rethrow。 */
export function taskCreate(
  sessionId: string,
  parentTaskId: string | null,
  summary: string,
  owner: string | null,
): Promise<TaskRow> {
  return invokeRpc<TaskRow>({ type: 'taskCreate', sessionId, parentTaskId, summary, owner })
}

/**
 * 转换任务状态（Rust 单事务）：返回转换后的行。终态 / 非法转换是 no-op（返回未改动的行，
 * 告警在 Rust 日志层）；任务不存在 ⇒ 抛错。`summary` 省略 = 保留原摘要。
 */
export function taskTransition(
  sessionId: string,
  taskId: string,
  kind: TaskEventKind,
  summary?: string,
): Promise<TaskRow> {
  return invokeRpc<TaskRow>({ type: 'taskTransition', sessionId, taskId, kind, summary })
}

/** 删除任务及全部后代 + 事件历史（Rust 单事务）：返回删除的节点总数。 */
export function taskDelete(sessionId: string, taskId: string): Promise<number> {
  return invokeRpc<number>({ type: 'taskDelete', sessionId, taskId })
}

// ─── 委托校验记录 ───────────────────────────────────────────────

/** 创建校验记录（初始 pending）：返回新行 id。 */
export function verificationCreate(
  sessionId: string,
  taskId: string,
  targetAgent: string,
  riskTier: RiskTier,
  declaredScope: string[],
  snapshotRef: string | null,
): Promise<number> {
  return invokeRpc<number>({
    type: 'delegationVerificationCreate',
    sessionId,
    taskId,
    targetAgent,
    riskTier,
    declaredScope,
    snapshotRef,
  })
}

/** 写回校验结果 + 最终动作（Rust 同时写 completed_at）。 */
export function verificationUpdate(
  id: number,
  verificationResult: VerificationResult,
  details: VerificationDetails,
  finalAction: FinalAction,
): Promise<void> {
  return invokeRpc<void>({
    type: 'delegationVerificationUpdate',
    id,
    verificationResult,
    details,
    finalAction,
  })
}

/** 某 session 的全部校验记录（started_at 倒序，列名 snake_case）。读类 ⇒ 带降级值。 */
export function verificationList(sessionId: string): Promise<DelegationVerificationRow[]> {
  return invokeRpc<DelegationVerificationRow[]>({ type: 'delegationVerificationList', sessionId }, [])
}

/** 递增重试计数。 */
export function verificationIncrementRetry(id: number): Promise<void> {
  return invokeRpc<void>({ type: 'delegationVerificationIncrementRetry', id })
}

/**
 * 整条任务链（当前任务 + 全部祖先）的重试总数：Rust 一条递归 CTE 走完祖先链，
 * 替代原先前端「逐级 select 父任务」的多次 IPC。
 * ⚠️ 故意**不带降级值**：它是「还能不能再重试」的闸，读失败必须响亮地抛，不能读成 0 放行。
 */
export function verificationCountChainRetries(sessionId: string, taskId: string): Promise<number> {
  return invokeRpc<number>({ type: 'delegationVerificationCountChainRetries', sessionId, taskId })
}
