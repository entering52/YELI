//! L5 前端服务层 — 双库合并配置的唯一真相来源
//! 职责: 定义 ensureMerged（旧 yeli_memory.db → data/yeli.db）所需的全部
//!       配置常量与纯函数，供 Database.ts 与 scripts/*.test.mjs 共同引用，
//!       防止「升级路径测试」与「实现」漂移。
//! 对应规则: R2.5（单一数据库文件）; R2.5.4（不阻塞主线程）;
//!           R8.1.2（不新增依赖，node 测试用内置 node:sqlite/node:test）; R8.6（AI 编码守则）
//!
//! ⚠️ 本模块保持纯 TS（不 import 任何 Tauri API），使 node --test 可直接 import。
//! ⚠️ 旧库文件名/备份前缀的唯一真相来源仍是 `./legacyDb`（与 Rust 侧 lib.rs 一致），
//!    此处只读引用，禁止单侧改动。

import { LEGACY_BACKUP_PREFIX } from './legacyDb.ts'

/** 幂等守卫标记表名 */
export const MERGE_STATE_TABLE = '_yeli_merge_state'

/** 幂等守卫标记表 DDL（单行守卫: id 恒为 1） */
export const MERGE_STATE_DDL = `
  CREATE TABLE IF NOT EXISTS ${MERGE_STATE_TABLE} (
    id        INTEGER PRIMARY KEY CHECK (id = 1),
    merged_at INTEGER NOT NULL,
    source_db TEXT NOT NULL
  )
`

/**
 * 需要从旧库复制到目标库的业务表。
 *
 * 2026-09-23 死条目清理（裁决 D3）：原 `history_fts` / `evolution_candidate` /
 * `memory_meta` 三条已移除——三者连同其 DDL 段都**在活库里不存在**（`history_fts`
 * 建表语句在本库首条数据之前 17 天被移除；`evolution_candidate` 的
 * `src/core/evolution/` 模块已于 2026-08-19 整体删除；`memory_meta` 已随文件记忆
 * 索引整链退役）。留着它们只会让「升级路径测试」测一批永不存在的东西。
 *
 * 不复制旧版 `memories` 表（2026-08-15 显式声明）: 早期版本的 memories 是
 * 已废弃的临时表格式，其数据从未被 Anima 记忆系统消费（记忆线使用
 * anima_memories）；列入 copy 反而会把废弃数据带进目标库。
 * 若未来确有迁移价值，需先确认列兼容再单独加迁移逻辑，勿直接并入本列表。
 */
export const MERGE_COPY_TABLES = [
  'chat_history',
  'schema_version',
  'task',
  'task_event',
  'delegation_verification',
]

// ─── 表级建表 DDL（单一真相来源）────────────────────────────────
// P2-⑩ 收敛: 以下常量是各 init*Tables 模块与 MERGE_TARGET_DDL 共用的
// 唯一真相来源。各 init*Tables 模块不得再本地硬编码建表 DDL/索引，
// 只能 import 本处常量；MERGE_TARGET_DDL 数组内对应项引用同一常量。
// 未来任何表结构改动只允许改这里，由 scripts/db-merge-upgrade.test.mjs
// 的「配置自洽」断言守护（任一侧漂移都会被测试拦下）。

/** task 建表 DDL —— 单一真相来源：src/core/task/tree.ts initTaskTables 与 MERGE_TARGET_DDL 共用 */
export const TASK_DDL = `
  CREATE TABLE IF NOT EXISTS task (
    id             TEXT    NOT NULL,
    session_id     TEXT    NOT NULL,
    parent_task_id TEXT,
    status         TEXT    NOT NULL DEFAULT 'open',
    summary        TEXT    NOT NULL DEFAULT '',
    owner          TEXT,
    created_at     INTEGER NOT NULL,
    last_event_at  INTEGER NOT NULL,
    ended_at       INTEGER,
    PRIMARY KEY (session_id, id)
  )
`

/** task_event 建表 DDL —— 单一真相来源：src/core/task/tree.ts initTaskTables 与 MERGE_TARGET_DDL 共用 */
export const TASK_EVENT_DDL = `
  CREATE TABLE IF NOT EXISTS task_event (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT    NOT NULL,
    task_id    TEXT    NOT NULL,
    at         INTEGER NOT NULL,
    kind       TEXT    NOT NULL,
    summary    TEXT
  )
`

/** task / task_event 索引 —— 单一真相来源：src/core/task/tree.ts initTaskTables 与 MERGE_TARGET_DDL 共用 */
export const TASK_INDEXES: string[] = [
  `CREATE INDEX IF NOT EXISTS idx_task_session ON task(session_id)`,
  `CREATE INDEX IF NOT EXISTS idx_task_parent ON task(session_id, parent_task_id)`,
  `CREATE INDEX IF NOT EXISTS idx_task_event_task ON task_event(session_id, task_id)`,
]

/** evolution_candidate 建表 DDL。
 *  ⚠️ 2026-09-23 起**不再进入 MERGE_TARGET_DDL**（裁决 D3）：`src/core/evolution/`
 *  模块已于 2026-08-19 整体删除，活库里没有该表 ⇒ 它是死条目。常量暂留备将来
 *  若重新立项时复用，但任何建表都必须显式声明，勿直接塞回 MERGE_TARGET_DDL。 */
export const EVOLUTION_CANDIDATE_DDL = `
  CREATE TABLE IF NOT EXISTS evolution_candidate (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL,
    source TEXT NOT NULL CHECK(source IN ('delegation','dialogue','auto_detect')),
    content TEXT NOT NULL,
    confidence REAL NOT NULL DEFAULT 0.5,
    created_at INTEGER NOT NULL DEFAULT (unixepoch()),
    verified_at INTEGER,
    promoted INTEGER NOT NULL DEFAULT 0,
    promoted_at INTEGER
  )
`

/** delegation_verification 建表 DDL —— 单一真相来源：src/core/delegation/verification.ts 与 MERGE_TARGET_DDL 共用 */
export const DELEGATION_VERIFICATION_DDL = `
  CREATE TABLE IF NOT EXISTS delegation_verification (
    id                    INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id            TEXT    NOT NULL,
    task_id               TEXT    NOT NULL,
    target_agent          TEXT    NOT NULL,
    risk_tier             INTEGER NOT NULL,
    declared_scope        TEXT,
    snapshot_ref          TEXT,
    started_at            INTEGER NOT NULL,
    completed_at          INTEGER,
    verification_result   TEXT,
    verification_details  TEXT,
    final_action          TEXT,
    retry_count           INTEGER DEFAULT 0
  )
`

/** delegation_verification 索引 —— 单一真相来源：src/core/delegation/verification.ts 与 MERGE_TARGET_DDL 共用 */
export const DELEGATION_VERIFICATION_INDEXES: string[] = [
  `CREATE INDEX IF NOT EXISTS idx_dv_session ON delegation_verification(session_id)`,
  `CREATE INDEX IF NOT EXISTS idx_dv_task ON delegation_verification(session_id, task_id)`,
]

/** chat_history 建表 DDL —— 单一真相来源：`initDB()` 与 MERGE_TARGET_DDL 共用。
 *  ⚠️ 列集必须与 Rust 侧 `chat_history.rs::ensure_chat_history_schema` 的 CREATE 一致：
 *  两栈打的是同一个 yeli.db，`IF NOT EXISTS` 下**谁先跑谁定形状**。今天 Rust 在
 *  setup 的 block_on 里先建（11 列），前端这份是空操作；但它曾是只有 5 列的旧副本，
 *  一旦哪天 Rust 的 ensure 后跑或跳过，`CREATE INDEX idx_session_id` 就会因为
 *  session_id 不存在而整条 ensure 失败（全量记录检索静默不可用）。
 *  本文件顶部的「禁止在 Database.ts 复制粘贴」规则此前**唯独漏了这两张表**，现补齐；
 *  跨语言那一半的一致性由 scripts/schema-inventory.test.mjs 断言。 */
export const CHAT_HISTORY_DDL = `
  CREATE TABLE IF NOT EXISTS chat_history (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    role TEXT,
    content TEXT,
    created_at DATETIME DEFAULT (datetime('now')),
    session_id TEXT DEFAULT 'default',
    source TEXT DEFAULT 'local',
    tool_entries TEXT,
    parts TEXT,
    turn_id TEXT,
    meta TEXT
  )
`

/** chat_history 的索引 DDL —— 同 CHAT_HISTORY_DDL，两处共用一份 */
export const CHAT_HISTORY_INDEXES: string[] = [
  `CREATE INDEX IF NOT EXISTS idx_session_id ON chat_history(session_id)`,
]

/** schema_version 建表 DDL —— 单一真相来源：`initDB()` 与 MERGE_TARGET_DDL 共用 */
export const SCHEMA_VERSION_DDL = `
  CREATE TABLE IF NOT EXISTS schema_version (
    version INTEGER PRIMARY KEY
  )
`

/** 目标库中前端表的建表 DDL —— 与各 init*Tables 的最终 schema 一致。
 *  注意 chat_history 直接建成含 session_id/source 的最终形态，
 *  后续 initDB() 的 ALTER 因列已存在而被跳过（duplicate column 已忽略）。
 *  `meta` 列（2026-09-23，裁决 D6-d）：JSON 归因串
 *  {"model","provider","turn_kind","status"}，形状与 Rust 侧
 *  chat_history.rs / CHAT_HISTORY_MIGRATIONS v7 一致（禁止写入 api_key）。 */
export const MERGE_TARGET_DDL: string[] = [
  CHAT_HISTORY_DDL,
  SCHEMA_VERSION_DDL,
  ...CHAT_HISTORY_INDEXES,
  TASK_DDL,
  TASK_EVENT_DDL,
  ...TASK_INDEXES,
  DELEGATION_VERIFICATION_DDL,
  ...DELEGATION_VERIFICATION_INDEXES,
]

/** copyTable 单批行数（多值 INSERT，约 600 个绑定变量，低于 SQLITE_MAX_VARIABLE_NUMBER） */
export const COPY_CHUNK_SIZE = 100

/**
 * 目标表「NOT NULL 且无 DEFAULT」列的缺省填充值（copyTable 用，P0-③）。
 * 背景: 旧库行在目标表 NOT NULL 且无 DEFAULT 的列上为 NULL 时，INSERT 违反
 * NOT NULL → INSERT OR IGNORE 静默吞掉整行（该行其他列数据也一起丢）。copyTable
 * 按列类型补默认: TEXT 系 → ''，INTEGER/REAL/NUMERIC 系 → 0。
 * 保留 OR IGNORE 幂等（主键冲突仍忽略），只消除 NOT NULL 导致的静默吞行。
 * 唯一真相来源: Database.ts copyTable 与 scripts/db-merge-upgrade.test.mjs 共用，
 * 禁止单侧改动（否则补默认策略漂移）。
 */
export function inferFillValueByType(type: string): string | number {
  const t = (type || '').toUpperCase()
  if (t.includes('INT') || t.includes('REAL') || t.includes('NUM') || t.includes('DEC')) return 0
  return ''
}

/** 旧库备份文件名: `${LEGACY_MEMORY_DB_FILE}.bak-<ts>`（与 Rust 侧 backup 命名一致） */
export function buildBackupName(now: number): string {
  return `${LEGACY_BACKUP_PREFIX}${now}`
}
