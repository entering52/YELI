// L5 前端服务层 — 线程管理 API（列表 / 状态快照 / 会话分叉）
// codex app-server thread/list、thread_state、thread/fork 的 yeli 前端桥。
// 2026-08-28 仅桥 + API 层——UI 消费方待建（ACL 已按规划宿主放行: chat-room /
// console-room 可观测，fork 写类仅 chat-room）。
// fork 边界语义对齐 codex thread/fork lastTurnId: latest 整段 / through_turn 含该
// 回合 / before_turn 不含该回合（reference-backed，不复制历史条目）。
import { invokeRpc } from '@/api/rpc'
import type { StoredThread } from '@bindings/StoredThread'
import type { ThreadStatusSnapshot } from '@bindings/ThreadStatusSnapshot'

/**
 * 分叉边界（手写镜像 thread_store.rs ForkBoundarySpec——内部 tag 枚举不走 ts-rs，
 * wire 由 rpc.rs test_frontend_cmd_wire_thread_mgmt 契约测试守护）。
 * wire: { kind: 'latest' } | { kind: 'through_turn' | 'before_turn', turnId }
 */
export type ForkBoundary =
  | { kind: 'latest' }
  | { kind: 'through_turn'; turnId: string }
  | { kind: 'before_turn'; turnId: string }

/** 线程列表（codex thread/list 的 yeli 简化: 无分页/过滤，仅归档开关） */
export function listThreads(includeArchived = false): Promise<StoredThread[]> {
  return invokeRpc<StoredThread[]>({ type: 'listThreads', includeArchived })
}

/** 活跃线程状态快照（无活跃线程 → null; mid-turn 恢复线索见 endsMidTurn 字段） */
export function threadStatusSnapshot(sessionId: string): Promise<ThreadStatusSnapshot | null> {
  return invokeRpc<ThreadStatusSnapshot | null>({ type: 'threadStatusSnapshot', sessionId }, null)
}

/**
 * 分叉会话线程（返回新 thread_id; boundary 省略 = Latest 整段复制）。
 * 写类调用不设降级值（失败 rethrow，绝不虚报成功）。
 * 进行中回合不可作为 ThroughTurn 边界（后端拒绝，须收束后重试或改 BeforeTurn）。
 */
export function forkSessionThread(
  sourceSessionId: string,
  newSessionId: string,
  boundary?: ForkBoundary
): Promise<string> {
  return invokeRpc<string>({
    type: 'forkSessionThread',
    sourceSessionId,
    newSessionId,
    boundary: boundary ?? null,
  })
}
