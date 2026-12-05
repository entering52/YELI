//! 前端 schema 迁移（原 `Database.ts::initDB`）：`schema_version` 驱动的列迁移与废弃表 DROP。
//!
//! 版本号全局唯一、共用同一 `schema_version` 序号空间：
//!  - v1–v5：`chat_history` 加列 `session_id` / `source` / `tool_entries` / `parts` / `turn_id`；
//!  - v6：DROP `character_memories`（+3 个索引）——记忆职责已由 Rust anima 接管，该表实测恒 0 行；
//!  - v7：`chat_history.meta`（回合归因 JSON，形状与 `chat_history.rs` 一致；⚠️ 严禁写入 provider.api_key）；
//!  - v8：DROP `memory_meta`（+索引）——存 .md 全文原文却清不掉 = 隐私残留，实测恒 0 行；
//!  - v9：DROP `memory_fts`——contentless FTS5，形态结构性坏，实测 0 行。
//!
//! 每个迁移**单事务**：`BEGIN IMMEDIATE`（与 anima 的 `with_immediate_tx` 并发时，deferred BEGIN + SELECT 读快照后
//! 升级写会撞 `SQLITE_BUSY_SNAPSHOT`；IMMEDIATE 从一开始就拿写锁）→ 执行 → **复核**（列确实存在 / 表确实消失）
//! → bump `schema_version` → COMMIT。任一步失败 ⇒ 回滚且**不写版本号**（下次启动重试）；失败即中止后续迁移。
//! SQL 全部是静态常量；唯一绑定的可变量（版本号 / 表名 / 列名）走绑定参数。

use rusqlite::{params, Connection, Transaction, TransactionBehavior};

use crate::chat_history::{CHAT_HISTORY_INDEX_DDL, CHAT_HISTORY_TABLE_DDL};

/// `schema_version` 建表 DDL（单行主键版本号表）。
pub(super) const SCHEMA_VERSION_DDL: &str = "CREATE TABLE IF NOT EXISTS schema_version (
    version INTEGER PRIMARY KEY
)";

const CURRENT_VERSION_SQL: &str = "SELECT COALESCE(MAX(version), 0) FROM schema_version";
const COLUMN_EXISTS_SQL: &str =
    "SELECT COUNT(*) FROM pragma_table_info('chat_history') WHERE name = ?1";
const TABLE_EXISTS_SQL: &str =
    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1";
const BUMP_VERSION_SQL: &str = "INSERT OR REPLACE INTO schema_version (version) VALUES (?1)";

pub(crate) struct ColumnMigration {
    pub version: i64,
    pub column: &'static str,
    pub alter_sql: &'static str,
}

pub(crate) struct DropMigration {
    pub version: i64,
    pub table: &'static str,
    /// 先 DROP 索引再 DROP 表（`IF EXISTS`，幂等）。
    pub drop_sql: &'static [&'static str],
}

/// chat_history 列迁移清单（v6/v8/v9 在 [`TABLE_MIGRATIONS`]，版本号空间共用）。
pub(crate) const CHAT_HISTORY_MIGRATIONS: [ColumnMigration; 6] = [
    // v1: 会话隔离（合并目标 DDL 可能已直接建成含 session_id 的形态，幂等跳过）
    ColumnMigration {
        version: 1,
        column: "session_id",
        alter_sql: "ALTER TABLE chat_history ADD COLUMN session_id TEXT DEFAULT 'default'",
    },
    // v2: 消息来源（local/im）
    ColumnMigration {
        version: 2,
        column: "source",
        alter_sql: "ALTER TABLE chat_history ADD COLUMN source TEXT DEFAULT 'local'",
    },
    // v3: 回合工具条目 JSON（ToolEntry[] 序列化）——旧「文本+offset 切片」模型
    ColumnMigration {
        version: 3,
        column: "tool_entries",
        alter_sql: "ALTER TABLE chat_history ADD COLUMN tool_entries TEXT",
    },
    // v4: parts 消息模型（text/tool/reasoning 按序）——取代 tool_entries 事后切片
    ColumnMigration {
        version: 4,
        column: "parts",
        alter_sql: "ALTER TABLE chat_history ADD COLUMN parts TEXT",
    },
    // v5: 回合标识——消息级分叉边界、与 rollout turn_id 对齐
    ColumnMigration {
        version: 5,
        column: "turn_id",
        alter_sql: "ALTER TABLE chat_history ADD COLUMN turn_id TEXT",
    },
    // v7: 回合归因 JSON {"model","provider","turn_kind","status"}
    ColumnMigration {
        version: 7,
        column: "meta",
        alter_sql: "ALTER TABLE chat_history ADD COLUMN meta TEXT",
    },
];

/// 表级迁移清单（与 [`CHAT_HISTORY_MIGRATIONS`] 共用同一 version 序号空间）。
pub(crate) const TABLE_MIGRATIONS: [DropMigration; 3] = [
    DropMigration {
        version: 6,
        table: "character_memories",
        drop_sql: &[
            "DROP INDEX IF EXISTS idx_cm_type",
            "DROP INDEX IF EXISTS idx_cm_strength",
            "DROP INDEX IF EXISTS idx_cm_created",
            "DROP TABLE IF EXISTS character_memories",
        ],
    },
    DropMigration {
        version: 8,
        table: "memory_meta",
        drop_sql: &[
            "DROP INDEX IF EXISTS idx_memory_meta_scope",
            "DROP TABLE IF EXISTS memory_meta",
        ],
    },
    DropMigration {
        version: 9,
        table: "memory_fts",
        drop_sql: &["DROP TABLE IF EXISTS memory_fts"],
    },
];

fn begin_immediate(conn: &Connection) -> Result<Transaction<'_>, String> {
    Transaction::new_unchecked(conn, TransactionBehavior::Immediate)
        .map_err(|e| format!("begin: {e}"))
}

fn column_exists(conn: &Connection, column: &str) -> Result<bool, String> {
    conn.query_row(COLUMN_EXISTS_SQL, [column], |r| r.get::<_, i64>(0))
        .map(|n| n > 0)
        .map_err(|e| format!("column probe: {e}"))
}

fn migrate_column(conn: &Connection, m: &ColumnMigration) -> Result<(), String> {
    let run = || -> Result<(), String> {
        let tx = begin_immediate(conn)?;
        if !column_exists(&tx, m.column)? {
            tx.execute_batch(m.alter_sql)
                .map_err(|e| format!("alter: {e}"))?;
        }
        // 写版本前复核列存在：防止 ALTER 静默失败却已 bump schema_version
        if !column_exists(&tx, m.column)? {
            return Err(format!("{} column missing after ALTER", m.column));
        }
        tx.execute(BUMP_VERSION_SQL, params![m.version])
            .map_err(|e| format!("bump version: {e}"))?;
        tx.commit().map_err(|e| format!("commit: {e}"))
    };
    run().map_err(|e| format!("migration v{}: {e}", m.version))
}

fn migrate_drop(conn: &Connection, m: &DropMigration) -> Result<(), String> {
    let run = || -> Result<(), String> {
        let tx = begin_immediate(conn)?;
        for sql in m.drop_sql {
            tx.execute_batch(sql).map_err(|e| format!("drop: {e}"))?;
        }
        let left: i64 = tx
            .query_row(TABLE_EXISTS_SQL, [m.table], |r| r.get(0))
            .map_err(|e| format!("table probe: {e}"))?;
        if left > 0 {
            return Err(format!("table {} still present after DROP", m.table));
        }
        tx.execute(BUMP_VERSION_SQL, params![m.version])
            .map_err(|e| format!("bump version: {e}"))?;
        tx.commit().map_err(|e| format!("commit: {e}"))
    };
    run().map_err(|e| format!("migration v{}: {e}", m.version))
}

/// 前端 schema 迁移（幂等）。失败 ⇒ `Err`（版本号未 bump，下次启动重试），已成功的迁移保留。
pub fn migrate_schema(conn: &Connection) -> Result<(), String> {
    // 目标建表一律取自本仓唯一真相（chat_history.rs 的 DDL 常量）。⚠️ 先建**表**、做完列迁移后才建 session 索引：
    // 旧库的 chat_history 可能还没有 session_id 列，`CREATE INDEX … (session_id)` 会因此整条失败。
    conn.execute_batch(CHAT_HISTORY_TABLE_DDL)
        .map_err(|e| format!("chat_history ddl: {e}"))?;
    conn.execute_batch(SCHEMA_VERSION_DDL)
        .map_err(|e| format!("schema_version ddl: {e}"))?;

    let current = match conn.query_row(CURRENT_VERSION_SQL, [], |r| r.get::<_, i64>(0)) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(target: "DbMerge", "读 schema_version 失败，按 0 处理（迁移幂等，不会重复破坏）: {e}");
            0
        }
    };

    for m in &CHAT_HISTORY_MIGRATIONS {
        if current < m.version {
            migrate_column(conn, m)?; // 失败即中止：版本号未 bump，下次启动重试
        }
    }
    for m in &TABLE_MIGRATIONS {
        if current < m.version {
            migrate_drop(conn, m)?;
        }
    }

    conn.execute_batch(CHAT_HISTORY_INDEX_DDL)
        .map_err(|e| format!("chat_history index: {e}"))
}
