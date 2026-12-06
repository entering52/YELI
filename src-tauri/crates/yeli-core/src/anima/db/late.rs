//! v17+ 迁移（存活期 TTL / 回填 / 候选表清理 / 归档复位）。
//!
//! 为什么单独成文件：`db.rs` 顶在行数棘轮（`scripts/file-size.test.mjs`）的个人上限上，新迁移只能换地方放。
//! 已发布的迁移（v1–v16）保持在 `db.rs` 中**不可变**；以后的迁移一律往这里加。

use rusqlite::Connection;

use super::{has_column, migration_applied, with_immediate_tx};

/// 依次执行尚未应用的 v17+ 迁移（由 `init_tables` 调用）。
pub(super) fn run(conn: &Connection) -> Result<(), rusqlite::Error> {
    if !migration_applied(conn, 17)? {
        migrate_v17(conn)?;
    }
    if !migration_applied(conn, 18)? {
        migrate_v18(conn)?;
    }
    if !migration_applied(conn, 19)? {
        migrate_v19(conn)?;
    }
    if !migration_applied(conn, 20)? {
        migrate_v20(conn)?;
    }
    if !migration_applied(conn, 21)? {
        migrate_v21(conn)?;
    }
    if !migration_applied(conn, 22)? {
        migrate_v22(conn)?;
    }
    if !migration_applied(conn, 23)? {
        migrate_v23(conn)?;
    }
    Ok(())
}

/// v22 要 DROP 的废表（梦境 / 人格 / 节律 / 多主体白名单 / 情绪缓存）——功能代码已在阶段二删除，
/// 阶段三这里清库。**白名单式逐表列出**，不用通配、不拼接 SQL：新增 anima_* 表默认不会被误删。
/// v14 建的 `anima_memory_candidates` 已由 v19 DROP，这里仍列入（`IF EXISTS`，幂等且对称）。
const V22_DROP_SQL: &str = "
    DROP TABLE IF EXISTS anima_memory_candidates;
    DROP TABLE IF EXISTS anima_dream_clusters;
    DROP TABLE IF EXISTS anima_dream_log;
    DROP TABLE IF EXISTS anima_dream_budget;
    DROP TABLE IF EXISTS anima_persona;
    DROP TABLE IF EXISTS anima_persona_traits;
    DROP TABLE IF EXISTS anima_persona_audit;
    DROP TABLE IF EXISTS anima_fatigue;
    DROP TABLE IF EXISTS anima_activity_hours;
    DROP TABLE IF EXISTS anima_sleep_windows;
    DROP TABLE IF EXISTS anima_memory_subjects;
    DROP TABLE IF EXISTS anima_emotion_cache;
";

/// 与 `V22_DROP_SQL` 逐表对账的名单（仅测试用）。
#[cfg(test)]
const V22_DEAD_TABLES: &[&str] = &[
    "anima_memory_candidates",
    "anima_dream_clusters",
    "anima_dream_log",
    "anima_dream_budget",
    "anima_persona",
    "anima_persona_traits",
    "anima_persona_audit",
    "anima_fatigue",
    "anima_activity_hours",
    "anima_sleep_windows",
    "anima_memory_subjects",
    "anima_emotion_cache",
];

/// **严禁 DROP** 的表（感知关怀系统仍在用）。仅用于测试自检 `V22_DEAD_TABLES` 不含它们。
#[cfg(test)]
const V22_PROTECTED_TABLES: &[&str] = &[
    "anima_deferred_care",
    "anima_care_decisions",
    "anima_perception_stats",
    "anima_care_queue",
    "anima_llm_budget",
];

/// v22：清理废表。
///
/// 为什么放最后一道：v1–v16 已发布不可变，它们仍会建这些表（及种子行）；这里在同一事务里把它们 DROP 掉。
/// 对应索引（`idx_dream_log_ts` / `idx_persona_audit_ts` / `idx_ms_subject`）随表一起消失。
/// 数据去向：这些表的功能都已下线、无任何读取方（`clear_all` 也不再有对应 DELETE）；
/// `anima_memories` 及其 `subject` 列不受影响（跨主体隔离见 `recall::scope_to_subject`）。
/// 事务内任一 DROP 失败整体回滚，版本行不写 ⇒ 下次启动自动重试。
fn migrate_v22(conn: &Connection) -> Result<(), rusqlite::Error> {
    let now = crate::runtime::history::now_secs();

    with_immediate_tx(conn, |tx| {
        tx.execute_batch(V22_DROP_SQL)?;
        if !migration_applied(tx, 22)? {
            tx.execute(
                "INSERT INTO anima_schema_migrations (version, applied_at) VALUES (22, ?1)",
                rusqlite::params![now],
            )?;
        }
        Ok(())
    })
}

/// v1.7 时间语义 —— situation（近况）记忆带 TTL，到期后退出 world_state 旁路
/// 与 retrieval 主召回，不再被当成"现在"注入；fact/preference 不受影响（expires_at = NULL）。
fn migrate_v17(conn: &Connection) -> Result<(), rusqlite::Error> {
    let now = crate::runtime::history::now_secs();

    with_immediate_tx(conn, |tx| {
        if !has_column(tx, "anima_memories", "expires_at")? {
            tx.execute_batch("ALTER TABLE anima_memories ADD COLUMN expires_at INTEGER;")?;
        }
        tx.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_anima_mem_expires ON anima_memories(expires_at);",
        )?;
        if !migration_applied(tx, 17)? {
            tx.execute(
                "INSERT INTO anima_schema_migrations (version, applied_at) VALUES (17, ?1)",
                rusqlite::params![now],
            )?;
        }
        Ok(())
    })
}

/// v18：存量 situation（近况）记忆回填 TTL。
///
/// v17 只加了可空列，而模型/world_state/retrieval 都把 NULL 当「永不过期」——升级前已有的旧近况
/// （「十天前累了」）仍会永久进入 world 块与主召回。这里给 tags 含 `"situation"` 且 `expires_at IS NULL`
/// 的行回填 `created_at + 48h`：超过 48h 的旧近况立刻过期，近 48h 内的按剩余时间自然到期。
/// 幂等：只动 `expires_at IS NULL` 的行，重跑不会改已有 TTL。
fn migrate_v18(conn: &Connection) -> Result<(), rusqlite::Error> {
    let now = crate::runtime::history::now_secs();

    with_immediate_tx(conn, |tx| {
        tx.execute(
            "UPDATE anima_memories
                SET expires_at = created_at + ?1
              WHERE expires_at IS NULL
                AND tags LIKE '%\"situation\"%'",
            rusqlite::params![crate::anima::model::SITUATION_TTL_SECS],
        )?;
        if !migration_applied(tx, 18)? {
            tx.execute(
                "INSERT INTO anima_schema_migrations (version, applied_at) VALUES (18, ?1)",
                rusqlite::params![now],
            )?;
        }
        Ok(())
    })
}

/// v19：清理已删除的「记忆候选」机制的建表遗留（该表恒为空）。
/// v14 已发布不可改，所以用后继迁移 DROP，而不是原地改 v14。
fn migrate_v19(conn: &Connection) -> Result<(), rusqlite::Error> {
    let now = crate::runtime::history::now_secs();

    with_immediate_tx(conn, |tx| {
        tx.execute_batch(
            "DROP INDEX IF EXISTS idx_memory_candidates_pending;
             DROP TABLE IF EXISTS anima_memory_candidates;",
        )?;
        if !migration_applied(tx, 19)? {
            tx.execute(
                "INSERT INTO anima_schema_migrations (version, applied_at) VALUES (19, ?1)",
                rusqlite::params![now],
            )?;
        }
        Ok(())
    })
}

/// v20：存量「已归档」记忆全部复位（`is_archived = 0`）。
///
/// docs/重点anima.md 阶段一把 `anima.archive.enabled` / `anima.dream.enabled` 缺省改成了关，
/// 召回默认又不含归档行 ⇒ 旧库里已经被归档的记忆会被永久藏起来（并且再也没有“打捞”把它们找回）。
/// 复位后它们重新参与召回，满足“存量有效记忆 0 丢失”。只动 `is_archived`：已撤销（`is_revoked`）的行仍然不会被召回。
/// 幂等：重跑不改任何已复位的行。旧列保留，不做表重建。
fn migrate_v20(conn: &Connection) -> Result<(), rusqlite::Error> {
    let now = crate::runtime::history::now_secs();

    with_immediate_tx(conn, |tx| {
        tx.execute(
            "UPDATE anima_memories SET is_archived = 0 WHERE is_archived = 1",
            [],
        )?;
        if !migration_applied(tx, 20)? {
            tx.execute(
                "INSERT INTO anima_schema_migrations (version, applied_at) VALUES (20, ?1)",
                rusqlite::params![now],
            )?;
        }
        Ok(())
    })
}

/// v21：`anima_memories.is_pinned`（核心画像常驻块）。
///
/// 复用主表加一列，不新建表：置顶与记忆同生同灭（`clear_all` 删行即清除，无需额外 DELETE）。
/// 存量行全部为 0（未置顶）；幂等（列已存在就跳过 ALTER）。不建索引：置顶行极少，读取走一次小表扫描。
fn migrate_v21(conn: &Connection) -> Result<(), rusqlite::Error> {
    let now = crate::runtime::history::now_secs();

    with_immediate_tx(conn, |tx| {
        if !has_column(tx, "anima_memories", "is_pinned")? {
            tx.execute_batch(
                "ALTER TABLE anima_memories ADD COLUMN is_pinned INTEGER NOT NULL DEFAULT 0;",
            )?;
        }
        if !migration_applied(tx, 21)? {
            tx.execute(
                "INSERT INTO anima_schema_migrations (version, applied_at) VALUES (21, ?1)",
                rusqlite::params![now],
            )?;
        }
        Ok(())
    })
}

fn migrate_v23(conn: &Connection) -> Result<(), rusqlite::Error> {
    with_immediate_tx(conn, |tx| {
        tx.execute_batch(
            "DROP INDEX IF EXISTS idx_anima_archived;
             DROP INDEX IF EXISTS idx_anima_importance;
             DROP INDEX IF EXISTS idx_anima_graph_scope;
             CREATE INDEX idx_anima_importance ON anima_memories(importance DESC, id);
             CREATE INDEX idx_anima_graph_scope ON anima_memories(embedding_model, is_revoked, importance DESC, id);",
        )?;
        if has_column(tx, "anima_memories", "is_archived")? {
            tx.execute_batch("ALTER TABLE anima_memories DROP COLUMN is_archived;")?;
        }
        if !migration_applied(tx, 23)? {
            tx.execute(
                "INSERT INTO anima_schema_migrations (version, applied_at) VALUES (23, ?1)",
                rusqlite::params![crate::runtime::history::now_secs()],
            )?;
        }
        Ok(())
    })
}

#[cfg(test)]
mod archive_migration_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anima::db::{init_tables, migrate_v14};

    fn mem_for_migration(id: &str, tags: &[&str], created_at: i64) -> crate::anima::model::Memory {
        use crate::anima::model::{Memory, MemoryType};
        Memory {
            id: id.into(),
            content: format!("content-{id}"),
            memory_type: MemoryType::Episodic,
            embedding: vec![0.0; 4],
            embedding_dim: 4,
            embedding_model: "hash".into(),
            valence: 0.0,
            arousal: 0.0,
            stability: 1.0,
            importance: 0.5,
            access_count: 0,
            created_at,
            last_accessed: created_at,
            source: "test".into(),
            tags: tags.iter().map(|t| t.to_string()).collect(),
            base_stability: Some(1.0),
            fatigue_at_write: 0.0,
            fact_kind: "inferred".into(),
            confidence: 0.5,
            provenance: "[]".into(),
            supersedes_id: None,
            revision: 1,
            is_revoked: false,
            subject: "owner".into(),
            relation_id: None,
            expires_at: None,
        }
    }

    /// v18：存量 situation 回填 TTL——「十天前累了」立即过期，fact/preference 不动，
    /// 已有 TTL 不被改，重跑幂等。
    #[test]
    fn test_migrate_v18_backfills_situation_ttl() {
        let conn = Connection::open_in_memory().unwrap();
        init_tables(&conn).unwrap();
        let now = crate::runtime::history::now_secs();
        let ten_days_ago = now - 10 * 86_400;
        // 模拟升级前的存量行：写库后把 expires_at 置 NULL（insert 的通用规则会自动补 TTL）
        for (id, tags, created) in [
            ("old_sit", vec!["situation"], ten_days_ago),
            ("new_sit", vec!["situation"], now - 3600),
            ("a_fact", vec!["fact"], ten_days_ago),
        ] {
            crate::anima::repository::insert(&conn, &mem_for_migration(id, &tags, created))
                .unwrap();
        }
        conn.execute("UPDATE anima_memories SET expires_at = NULL", [])
            .unwrap();
        // 另一条已有 TTL 的 situation：回填不得改它
        crate::anima::repository::insert(
            &conn,
            &mem_for_migration("keep_ttl", &["situation"], ten_days_ago),
        )
        .unwrap();
        conn.execute(
            "UPDATE anima_memories SET expires_at = 777 WHERE id = 'keep_ttl'",
            [],
        )
        .unwrap();

        migrate_v18(&conn).unwrap();
        migrate_v18(&conn).unwrap(); // 幂等

        let exp = |id: &str| -> Option<i64> {
            conn.query_row(
                "SELECT expires_at FROM anima_memories WHERE id = ?1",
                rusqlite::params![id],
                |r| r.get(0),
            )
            .unwrap()
        };
        let ttl = crate::anima::model::SITUATION_TTL_SECS;
        assert_eq!(exp("old_sit"), Some(ten_days_ago + ttl));
        assert!(
            exp("old_sit").unwrap() < now,
            "10 天前的近况回填后必须已过期"
        );
        assert_eq!(exp("new_sit"), Some(now - 3600 + ttl));
        assert!(exp("new_sit").unwrap() > now, "48h 内的近况仍在有效期");
        assert_eq!(exp("a_fact"), None, "fact 永不过期");
        assert_eq!(exp("keep_ttl"), Some(777), "已有 TTL 不被回填改写");
    }

    /// v20：已归档记忆复位，已撤销的仍不召回，重跑幂等。
    #[test]
    fn test_migrate_v20_unarchives_existing_memories_idempotently() {
        let conn = db_at_v21();
        let now = crate::runtime::history::now_secs();
        for id in ["arch", "live", "revoked_arch"] {
            crate::anima::repository::insert(&conn, &mem_for_migration(id, &["fact"], now))
                .unwrap();
        }
        conn.execute(
            "UPDATE anima_memories SET is_archived = 1 WHERE id IN ('arch','revoked_arch')",
            [],
        )
        .unwrap();
        conn.execute(
            "UPDATE anima_memories SET is_revoked = 1 WHERE id = 'revoked_arch'",
            [],
        )
        .unwrap();

        migrate_v20(&conn).unwrap();
        migrate_v20(&conn).unwrap(); // 幂等

        let flags = |id: &str| -> (i64, i64) {
            conn.query_row(
                "SELECT is_archived, is_revoked FROM anima_memories WHERE id = ?1",
                rusqlite::params![id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
        };
        assert_eq!(flags("arch"), (0, 0), "已归档记忆必须复位");
        assert_eq!(flags("live"), (0, 0));
        assert_eq!(
            flags("revoked_arch"),
            (0, 1),
            "复位只动 is_archived，已撤销的仍保持撤销"
        );
    }

    /// v19：候选表由后继迁移清理（v14 不可变，仍会建它；到最新版必须没有）。
    #[test]
    fn test_migrate_v19_drops_memory_candidates_left_by_immutable_v14() {
        let conn = Connection::open_in_memory().unwrap();
        init_tables(&conn).unwrap();
        let n: i32 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name IN ('anima_memory_candidates','idx_memory_candidates_pending')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 0, "最新版不应有候选表及其索引");
        // 单独跑 v14 会把它建出来（证明 v14 已恢复为原样、未被原地改写）
        let fresh = Connection::open_in_memory().unwrap();
        fresh
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS anima_schema_migrations (
                    version INTEGER PRIMARY KEY, applied_at INTEGER NOT NULL);",
            )
            .unwrap();
        migrate_v14(&fresh).unwrap();
        let has: i32 = fresh
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name='anima_memory_candidates'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(has, 1, "v14 必须保持原样（建候选表），由 v19 清理");
        migrate_v19(&fresh).unwrap();
        let has: i32 = fresh
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name='anima_memory_candidates'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(has, 0, "v19 后候选表必须被删除");
    }

    /// v21：新增 `is_pinned INTEGER NOT NULL DEFAULT 0`；存量行为 0；幂等；清除全部连同置顶一起消失。
    #[test]
    fn test_migrate_v21_adds_is_pinned_default_zero() {
        let conn = Connection::open_in_memory().unwrap();
        init_tables(&conn).unwrap();
        assert!(has_column(&conn, "anima_memories", "is_pinned").unwrap());
        let now = crate::runtime::history::now_secs();
        crate::anima::repository::insert(&conn, &mem_for_migration("m1", &["fact"], now)).unwrap();
        let pinned = |c: &Connection| -> i64 {
            c.query_row(
                "SELECT is_pinned FROM anima_memories WHERE id='m1'",
                [],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert_eq!(pinned(&conn), 0, "新写入默认不置顶");
        conn.execute("UPDATE anima_memories SET is_pinned = 1", [])
            .unwrap();
        migrate_v21(&conn).unwrap(); // 幂等：不得重置已有置顶
        assert_eq!(pinned(&conn), 1);
        crate::anima::repository::clear_all(&conn).unwrap();
        let left: i64 = conn
            .query_row("SELECT COUNT(*) FROM anima_memories", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 0, "清除全部必须连同置顶行一起删除");
    }

    // ── v22：废表清理 ──

    fn table_exists(conn: &Connection, name: &str) -> bool {
        conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1",
            rusqlite::params![name],
            |r| r.get::<_, i64>(0),
        )
        .unwrap()
            > 0
    }

    /// 表名 → 字面量计数 SQL（不拼接 SQL：`sql-text` 门禁不允许测试里也插值表名）。
    const COUNT_SQL: &[(&str, &str)] = &[
        ("anima_memories", "SELECT COUNT(*) FROM anima_memories"),
        (
            "anima_deferred_care",
            "SELECT COUNT(*) FROM anima_deferred_care",
        ),
        ("anima_llm_budget", "SELECT COUNT(*) FROM anima_llm_budget"),
        (
            "anima_care_decisions",
            "SELECT COUNT(*) FROM anima_care_decisions",
        ),
        (
            "anima_perception_stats",
            "SELECT COUNT(*) FROM anima_perception_stats",
        ),
        ("anima_care_queue", "SELECT COUNT(*) FROM anima_care_queue"),
        ("anima_relations", "SELECT COUNT(*) FROM anima_relations"),
        (
            "anima_persona_traits",
            "SELECT COUNT(*) FROM anima_persona_traits",
        ),
        ("anima_fatigue", "SELECT COUNT(*) FROM anima_fatigue"),
        (
            "anima_activity_hours",
            "SELECT COUNT(*) FROM anima_activity_hours",
        ),
        (
            "anima_sleep_windows",
            "SELECT COUNT(*) FROM anima_sleep_windows",
        ),
    ];

    fn count_rows(conn: &Connection, table: &str) -> i64 {
        let sql = COUNT_SQL
            .iter()
            .find(|(name, _)| *name == table)
            .unwrap_or_else(|| panic!("COUNT_SQL 未登记 {table}"))
            .1;
        conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    /// 造一个「升级前」的 v21 库：按真实迁移链 v1→v21 依次执行，不包含 v22。
    fn db_at_v21() -> Connection {
        use crate::anima::db::{
            migrate_v1, migrate_v10, migrate_v11, migrate_v12, migrate_v13, migrate_v15,
            migrate_v16, migrate_v2, migrate_v3, migrate_v4, migrate_v5, migrate_v6, migrate_v7,
            migrate_v8, migrate_v9,
        };
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS anima_schema_migrations (
                version INTEGER PRIMARY KEY, applied_at INTEGER NOT NULL);",
        )
        .unwrap();
        migrate_v1(&conn).unwrap();
        migrate_v2(&conn).unwrap();
        migrate_v3(&conn).unwrap();
        migrate_v4(&conn).unwrap();
        migrate_v5(&conn).unwrap();
        migrate_v6(&conn).unwrap();
        migrate_v7(&conn).unwrap();
        migrate_v8(&conn).unwrap();
        migrate_v9(&conn).unwrap();
        migrate_v10(&conn).unwrap();
        migrate_v11(&conn).unwrap();
        migrate_v12(&conn).unwrap();
        migrate_v13(&conn).unwrap();
        migrate_v14(&conn).unwrap();
        migrate_v15(&conn).unwrap();
        migrate_v16(&conn).unwrap();
        migrate_v17(&conn).unwrap();
        migrate_v18(&conn).unwrap();
        migrate_v19(&conn).unwrap();
        migrate_v20(&conn).unwrap();
        migrate_v21(&conn).unwrap();
        conn
    }

    /// 删除清单与 DROP 语句逐表对账；严禁触碰的 5 张表绝不出现在 DROP 里。
    #[test]
    fn test_v22_drop_list_matches_sql_and_excludes_protected_tables() {
        assert_eq!(V22_DEAD_TABLES.len(), 12);
        assert_eq!(
            V22_DROP_SQL.matches("DROP TABLE IF EXISTS").count(),
            V22_DEAD_TABLES.len(),
            "DROP 语句条数必须与名单一致"
        );
        assert_eq!(
            V22_DROP_SQL.matches("DROP").count(),
            12,
            "除了表之外不得 DROP 任何东西"
        );
        for t in V22_DEAD_TABLES {
            assert!(
                V22_DROP_SQL.contains(&["DROP TABLE IF EXISTS ", *t, ";"].concat()),
                "{t} 在名单里但 DROP SQL 里没有"
            );
        }
        assert_eq!(V22_PROTECTED_TABLES.len(), 5);
        for p in V22_PROTECTED_TABLES {
            assert!(
                !V22_DEAD_TABLES.contains(p),
                "{p} 是受保护表，不得在 DROP 名单里"
            );
            assert!(
                !V22_DROP_SQL.contains(&[*p, ";"].concat()),
                "{p} 是受保护表，DROP SQL 不得提及"
            );
        }
    }

    /// 新库跑到最新版：废表及其索引都不存在；受保护表与核心表都在。
    #[test]
    fn test_v22_fresh_db_has_no_dead_tables_but_keeps_core_and_protected() {
        let conn = Connection::open_in_memory().unwrap();
        init_tables(&conn).unwrap();
        for t in V22_DEAD_TABLES {
            assert!(!table_exists(&conn, t), "废表 {t} 最新版不应存在");
        }
        let idx: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='index' AND name IN \
                 ('idx_dream_log_ts','idx_persona_audit_ts','idx_ms_subject')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(idx, 0, "废表索引随表一起消失");
        for t in V22_PROTECTED_TABLES {
            assert!(table_exists(&conn, t), "受保护表 {t} 必须还在");
        }
        for t in [
            "anima_memories",
            "anima_associations",
            "anima_mood_log",
            "anima_audit_log",
            "anima_relations",
            "anima_schema_migrations",
        ] {
            assert!(table_exists(&conn, t), "核心表 {t} 必须还在");
        }
    }

    /// 真实升级路径：v21 库（废表里有种子行）→ v22：废表消失，记忆/关系/关怀五表的数据逐行不动，重跑幂等。
    #[test]
    fn test_v22_upgrade_from_v21_drops_dead_tables_and_preserves_all_other_data() {
        let conn = db_at_v21();
        let now = crate::runtime::history::now_secs();

        // 升级前：废表确实存在且有数据（种子行）——证明这是真实的「有东西可删」的库
        for t in [
            "anima_persona_traits",
            "anima_fatigue",
            "anima_activity_hours",
            "anima_sleep_windows",
        ] {
            assert!(count_rows(&conn, t) > 0, "升级前 {t} 应有种子行");
        }
        for t in V22_DEAD_TABLES
            .iter()
            .filter(|t| **t != "anima_memory_candidates")
        {
            assert!(table_exists(&conn, t), "升级前 {t} 应存在");
        }

        // 受保护的 5 张表 + 记忆 + 关系：各放数据
        crate::anima::repository::insert(&conn, &mem_for_migration("keep1", &["fact"], now))
            .unwrap();
        conn.execute_batch(
            "INSERT INTO anima_deferred_care (id, kind, payload, created_at, expires_at)
                VALUES ('d1','long_work_session','{}',1,2);
             INSERT INTO anima_llm_budget (scope, day, calls)
                VALUES ('perception_care','2026-09-14',3);
             INSERT INTO anima_care_decisions
                (id, reason, care_level, memory, interaction, timing, confidence, scores, created_at)
                VALUES ('x1','深夜仍在工作',0.8,'long_term','later','next_conversation',0.9,'{}',1);
             INSERT INTO anima_perception_stats (day, ts, kind, route)
                VALUES ('2026-09-14',1,'Programming','ignore');
             INSERT INTO anima_care_queue (id, created_at, payload)
                VALUES ('q1',1,'{\"rule\":\"late_night\"}');
             INSERT INTO anima_relations (id, subject, channel, nickname, address_style, intimacy,
                trust, mood_weight, interaction_count, last_interaction_at, created_at)
                VALUES ('r1','local:owner','local','','你',0.5,0.5,1.0,0,1,1);",
        )
        .unwrap();
        let keep = [
            "anima_memories",
            "anima_deferred_care",
            "anima_llm_budget",
            "anima_care_decisions",
            "anima_perception_stats",
            "anima_care_queue",
            "anima_relations",
        ];
        let before: Vec<i64> = keep.iter().map(|t| count_rows(&conn, t)).collect();
        assert!(
            before.iter().all(|n| *n >= 1),
            "保留表都应有数据: {before:?}"
        );

        migrate_v22(&conn).unwrap();
        migrate_v22(&conn).unwrap(); // 幂等

        for t in V22_DEAD_TABLES {
            assert!(!table_exists(&conn, t), "废表 {t} 必须被 DROP");
        }
        let after: Vec<i64> = keep.iter().map(|t| count_rows(&conn, t)).collect();
        assert_eq!(before, after, "记忆/关系/关怀五表的数据一行不能动");
        let v22: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM anima_schema_migrations WHERE version = 22",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(v22, 1, "重跑不得重复插版本行");

        // 迁移后整库仍可正常用：再走一遍 init_tables 不报错，清除全部不再依赖已删的表
        init_tables(&conn).unwrap();
        crate::anima::repository::clear_all(&conn).unwrap();
        for t in keep {
            assert_eq!(count_rows(&conn, t), 0, "clear_all 后 {t} 应为空");
        }
    }
}
