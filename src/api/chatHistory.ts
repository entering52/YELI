// L5 前端服务层 — 聊天记录（阶段三 Commit 1：自 `@tauri-apps/plugin-sql` 收口到 Rust）
//
// 原先 `src/core/Database.ts` 经 plugin-sql（sqlx）直连 `data/yeli.db` 读写聊天表；现在 6 个入口
// 全部走 `rpc_handler` 的强类型命令，落点是 yeli-core `chat_history.rs`（rusqlite）。
// `Database.ts` 里同名导出函数的**签名与行为契约保持不变**，调用方零改动——本文件只是那 6 个函数
// 的 wire 层：不吞错、不改形状，错误形态（ErrorPayload）原样抛给 `Database.ts` 按各自契约处理。
//
// ACL：读/写/清除 = hub + chat-room + deskpet；分叉复制 = chat-room；总条数 = hub；
//      前端业务表清除 = settings（见 src-tauri/src/acl.rs）。
import { invokeRpc } from '@/api/rpc'

/** 一行聊天记录（wire 字段名沿用 SQL 列名 snake_case）。 */
export interface ChatHistoryRow {
  id: number
  role: string
  content: string
  tool_entries: string | null
  parts: string | null
  turn_id: string | null
  created_at: string
  source?: string
}

/**
 * 会话分叉的消息级边界（与 `api/threads.ts` 的 `ForkBoundary` 同一 wire：Rust 侧同一个
 * `ForkBoundarySpec`）。省略 = latest 整段复制。
 */
export type ChatHistoryBoundary = { kind: 'through_turn' | 'before_turn'; turnId: string }

/** 读会话历史：最近 `limit` 条，升序。读类 ⇒ 带降级值，不触碰 configWriteFailed。 */
export function chatHistoryFetch(sessionId: string, limit: number): Promise<ChatHistoryRow[]> {
  return invokeRpc<ChatHistoryRow[]>({ type: 'chatHistoryFetch', sessionId, limit }, [])
}

export interface ChatHistoryInsertInput {
  role: string
  content: string
  sessionId: string
  source: string
  toolEntries: string | null
  parts: string | null
  turnId: string | null
}

/** 写一条消息：返回新行 rowid（成功但拿不到时为 null）。写类 ⇒ 失败 rethrow，绝不虚报成功。 */
export function chatHistoryInsert(input: ChatHistoryInsertInput): Promise<number | null> {
  return invokeRpc<number | null>({
    type: 'chatHistoryInsert',
    role: input.role,
    content: input.content,
    sessionId: input.sessionId,
    source: input.source,
    toolEntries: input.toolEntries,
    parts: input.parts,
    turnId: input.turnId,
  })
}

/** 复制整段会话历史到新会话：返回复制行数。 */
export function chatHistoryCopySession(
  sourceSessionId: string,
  targetSessionId: string,
  boundary?: ChatHistoryBoundary
): Promise<number> {
  return invokeRpc<number>({
    type: 'chatHistoryCopySession',
    sourceSessionId,
    targetSessionId,
    boundary: boundary ?? null,
  })
}

/** 清空某会话的聊天行。 */
export function chatHistoryClear(sessionId: string): Promise<void> {
  return invokeRpc<void>({ type: 'chatHistoryClear', sessionId })
}

/** 聊天总条数。读类 ⇒ 带降级值。 */
export function chatHistoryStats(): Promise<{ total: number }> {
  return invokeRpc<{ total: number }>({ type: 'chatHistoryStats' }, { total: 0 })
}

/**
 * 清空前端业务表（「一键清除数据」）：返回**未能清空**的表名（空 = 全清干净）。
 * Rust 侧永不因清理失败而报错——库打不开 = 全部表名；本函数只负责 wire，
 * "IPC 整体失败也要读成全部没清"由 `Database.ts::clearAllFrontendTables` 兜。
 */
export function clearFrontendTables(): Promise<string[]> {
  return invokeRpc<string[]>({ type: 'clearFrontendTables' })
}
