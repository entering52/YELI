// L5 前端服务层 — 聊天记录读写（阶段三 Commit 1–3：已全部收口到 Rust）
//
// 历史：本文件原先持有前端 SQLite 连接（`@tauri-apps/plugin-sql` + vendor fork `tauri-plugin-sql`）、旧库合并
// （`ensureMerged`）、schema 迁移（`initDB`）与逐表 SQL。阶段三三步收口后，这些全部在 Rust：
//   · Commit 1：聊天记录读写 / 统计 / 一键清除 → `yeli-core/src/chat_history.rs`（`src/api/chatHistory.ts` 为 wire 层）；
//   · Commit 2：任务树 / 委托校验记录 → `yeli-core/src/orchestrator/task_store.rs`（`src/api/taskStore.ts`）；
//   · Commit 3：旧库合并 + schema 迁移 → `yeli-core/src/db_merge.rs`，app `setup` 里窗口创建前同步幂等执行一次；
//     前端不再有任何 SQL、不再持有数据库连接，`@tauri-apps/plugin-sql` 与 vendor fork 整条链已移除
//     （由 `scripts/no-sql-plugin.test.mjs` 守住不回流）。
//
// 下面 6 个导出函数的**签名与行为契约保持原样**（调用方零改动），实现改走 `rpc_handler` 的强类型命令。
//
// 行为契约（与迁移前逐条一致）：
//   fetchHistory        查询失败 ⇒ [] + console.error，不抛
//   insertMessage       写成功正常返回（row id 可缺省 ⇒ null）；DB 不可用/SQL 失败一律 reject
//   copySessionHistory  失败 ⇒ null（调用方据此提示「历史未复制」，不当成功）
//   clearHistoryDB      失败 reject
//   getDatabaseStats    失败 ⇒ { total: 0 }
//   clearAllFrontendTables 永不抛出，返回未清空的表名（见其文档）

import { getErrorMessage } from '@/core/errors';
import {
  chatHistoryFetch,
  chatHistoryInsert,
  chatHistoryCopySession,
  chatHistoryClear,
  chatHistoryStats,
  clearFrontendTables,
  type ChatHistoryRow,
} from '@/api/chatHistory';

export async function fetchHistory(limit: number = 50, sessionId: string = 'default'): Promise<ChatHistoryRow[]> {
  try {
    return await chatHistoryFetch(sessionId, limit);
  } catch (e) {
    console.error('[DB] fetchHistory failed:', getErrorMessage(e));
    return [];
  }
}

/** 写成功正常返回（row id 可缺省）；DB 不可用/SQL 失败一律 reject，调用方不得继续启动回合。 */
export async function insertMessage(role: string, content: string, sessionId: string = 'default', source: string = 'local', toolEntriesJson: string | null = null, partsJson: string | null = null, turnId: string | null = null): Promise<number | null> {
  try {
    return await chatHistoryInsert({
      role, content, sessionId, source,
      toolEntries: toolEntriesJson, parts: partsJson, turnId,
    });
  } catch (e) {
    console.error('[DB] insertMessage failed:', e);
    throw e;
  }
}

/**
 * 复制整段会话历史到新会话（会话分叉的显示历史落地）。
 * reference-backed fork 只让子线程 SessionMeta.history_base 指向源 rollout 前缀，
 * 不复制条目——LLM 上下文继承了，但 chat_history 没有对应行，新会话首屏会空白。
 * 此处按 id 升序整段复制（P0 边界 = latest），新行取新的自增 id。
 * 代价：显示历史与 LLM 上下文自此是两份存储，源会话后续变化不回溯到子会话
 * （「分叉即快照」语义）。
 * 边界 SQL 在 Rust 侧（`chat_history::copy_session_history`）：through_turn `<=` / before_turn `<`，
 * 且 `turn_id IS NULL` 的行恒复制（旧 user 行没有 turn_id）。
 * @param boundary P1：消息级边界（through_turn 含该回合 / before_turn 不含）；省略 = latest 全复制
 * @returns 复制行数；DB 不可用或失败返回 null（调用方据此提示「历史未复制」而非当作成功）
 */
export async function copySessionHistory(
  sourceSessionId: string,
  targetSessionId: string,
  boundary?: { kind: 'through_turn' | 'before_turn'; turnId: string }
): Promise<number | null> {
  try {
    return await chatHistoryCopySession(sourceSessionId, targetSessionId, boundary);
  } catch (e) {
    console.error('[DB] copySessionHistory failed:', getErrorMessage(e));
    return null;
  }
}

export async function clearHistoryDB(sessionId: string = 'default'): Promise<void> {
  try {
    // history_fts 已裁撤（2026-08-24）：清会话只删 chat_history 行
    await chatHistoryClear(sessionId);
  } catch (e) {
    console.error('[DB] clearHistoryDB failed:', e);
    throw e;
  }
}

/** 「一键清除数据」需要清空的前端业务表（顺序即执行顺序）。
 *  ⚠️ 只在 **IPC 整体失败**时用来兜底报「全部没清掉」；真正的清理清单在 Rust
 *  （`yeli_core::chat_history::FRONTEND_TABLES`），两侧逐项一致由
 *  `tests/unit/core/clearFrontendTablesReports.test.ts` 钉住。 */
const CLEAR_FRONTEND_TABLES: readonly string[] = [
  'chat_history',
  'task',
  'task_event',
  'evolution_candidate',
  'delegation_verification',
]

/**
 * 清空前端业务表（供 ClearAllData 一键清除使用）。
 * 合并后前端数据存于 data/yeli.db，Rust 侧 ClearAllData 只删旧库文件 +
 * anima 表，无法再删聊天/任务等表 —— 由本函数补齐，保证清除行为不变。
 * 阶段三 Commit 1 起清理本体在 Rust（`chat_history::clear_frontend_tables`），本函数是它的 wire 外壳。
 *
 * ⚠️ 逐表隔离（2026-09-23 修复，裁决 D6-f）：**任一张表失败都不许中断其后所有表的清理**。
 * 历史缺陷：原实现是「一串裸 await execute + 一个大 try/catch」，`evolution_candidate`
 * 抛 `no such table` 后 `delegation_verification` 及之后所有清理全部被跳过，而函数
 * 整体静默降级——「一键清除数据」实际上没清干净（属隐私承诺）。现在逐表隔离的语义由 Rust 实现
 * 并有单测钉住；`no such table` = 无内容可清（等价已清空），不算失败。
 * memory_meta / memory_fts 的清理已随文件记忆索引整链退役删除
 *（2026-09-23，见 `db_merge/schema.rs` 的 v8/v9 迁移 —— 两表已 DROP，无可清理）。
 * character_memories 已移除（2026-09-22，v6）——不再清维护。
 *
 * ⚠️ 返回值是**契约**（第二百五十一批）：返回「未能清空的表名」，空数组 = 全清干净，**绝不抛出**。
 * 旧实现返回 void + 只 warn ⇒ 唯一调用方「清除全部数据」拿不到任何信息就 reload，
 * 屏幕上是一次成功刷新，库里却留着 chat_history 的行（隐私承诺静默半清）。
 * 抛出也不行：调用方会把异常读成「这一半没跑到」而丢掉到底是哪几张表。
 * 数据库打不开 = 一张都没清 ⇒ 返回全部表名；**IPC 本身失败（被拒/没送达）同理**。
 */
export async function clearAllFrontendTables(): Promise<string[]> {
  let failed: unknown;
  try {
    failed = await clearFrontendTables();
  } catch (e) {
    console.error(`[DB] clearAllFrontendTables: 清理命令没有送达 Rust，${CLEAR_FRONTEND_TABLES.length} 张前端表一张都没清掉:`, getErrorMessage(e));
    return [...CLEAR_FRONTEND_TABLES];
  }
  if (!Array.isArray(failed)) {
    // 响应形状不对 = 不知道清没清 ⇒ 按「全部没清」报，绝不读成「清干净了」
    console.error(`[DB] clearAllFrontendTables: 响应不是表名数组（${typeof failed}），${CLEAR_FRONTEND_TABLES.length} 张前端表按未清空处理`);
    return [...CLEAR_FRONTEND_TABLES];
  }
  const names = failed.map(String);
  if (names.length > 0) {
    console.warn(
      `[DB] clearAllFrontendTables: 部分表未能清空（${names.join(', ')}）—— 数据可能仍有残留，请重试「一键清除数据」`
    );
  }
  return names;
}

/** 聊天总条数（useAppInit 在 Anima 未就绪时的回退数据源）。
 *  2026-08-24 清理：移除 chat_history_archive 计数——该表已不在任何建表 DDL 中
 *  （归档功能随双库合并移除），原查询每次必然抛错并被 catch 吞为 0，纯死查询。 */
export async function getDatabaseStats() {
  try {
    const stats = await chatHistoryStats();
    return { total: stats.total || 0 };
  } catch (error) {
    console.error('[DB] getDatabaseStats failed:', getErrorMessage(error));
    return { total: 0 };
  }
}
