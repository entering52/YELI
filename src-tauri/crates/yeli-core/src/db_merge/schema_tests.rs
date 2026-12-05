//! 前端 schema 迁移（`db_merge::migrate_schema`）单测——原 `scripts/chat-history-index.test.mjs` 的 C1 / C2（迁移侧）/ C4
//! 1 对 1 移植：那几条原先是「用正则静态抽取 Database.ts 里的迁移清单 + 用 node:sqlite 复刻 `migrateDropTable`」，
//! 即**测的是复刻品**；现在直接对真实迁移器跑真实 SQLite。

use super::schema::{CHAT_HISTORY_MIGRATIONS, TABLE_MIGRATIONS};
use super::test_kit::*;
use super::*;

fn mem() -> Connection {
    Connection::open_in_memory().expect("内存库")
}

fn versions(conn: &Connection) -> Vec<i64> {
    let mut stmt = conn
        .prepare("SELECT version FROM schema_version ORDER BY version")
        .expect("prepare");
    stmt.query_map([], |r| r.get::<_, i64>(0))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows")
}

/// 旧版 initDB 产出的 4 列 chat_history（没有 session_id/source/tool_entries/parts/turn_id/meta）+ 一行数据。
const OLD_CHAT_HISTORY_WITH_ROW: &str = "CREATE TABLE chat_history (id INTEGER PRIMARY KEY AUTOINCREMENT, role TEXT, content TEXT, created_at DATETIME DEFAULT (datetime('now')));
 INSERT INTO chat_history (role, content) VALUES ('user', 'old row');";

/// 同上的 4 列旧表 + 一张「版本号写不进去」的 schema_version（触发器注入，真实 SQLite 故障）。
const OLD_CHAT_HISTORY_WITH_FAILING_BUMP: &str = "CREATE TABLE chat_history (id INTEGER PRIMARY KEY AUTOINCREMENT, role TEXT, content TEXT, created_at DATETIME DEFAULT (datetime('now')));
 CREATE TABLE schema_version (version INTEGER PRIMARY KEY);
 CREATE TRIGGER boom BEFORE INSERT ON schema_version BEGIN SELECT RAISE(ABORT, 'boom'); END;";

// ───────────────────────────── C1 迁移清单 ─────────────────────────────

#[test]
fn c1_migration_list_has_v7_meta_v8_v9_drops_and_globally_unique_versions() {
    let v7 = CHAT_HISTORY_MIGRATIONS
        .iter()
        .find(|m| m.version == 7)
        .expect("CHAT_HISTORY_MIGRATIONS 缺 v7");
    assert_eq!(v7.column, "meta", "v7 必须是 chat_history 的 meta 列");
    assert_eq!(
        v7.alter_sql,
        "ALTER TABLE chat_history ADD COLUMN meta TEXT"
    );

    let v8 = TABLE_MIGRATIONS
        .iter()
        .find(|m| m.version == 8)
        .expect("缺 v8");
    assert_eq!(v8.table, "memory_meta", "v8 必须 DROP memory_meta");
    assert_eq!(
        v8.drop_sql,
        [
            "DROP INDEX IF EXISTS idx_memory_meta_scope",
            "DROP TABLE IF EXISTS memory_meta"
        ],
        "v8 必须先 DROP idx_memory_meta_scope 再 DROP 表"
    );

    let v9 = TABLE_MIGRATIONS
        .iter()
        .find(|m| m.version == 9)
        .expect("缺 v9");
    assert_eq!(v9.table, "memory_fts", "v9 必须 DROP memory_fts");
    assert_eq!(
        v9.drop_sql,
        ["DROP TABLE IF EXISTS memory_fts"],
        "v9 无附属索引"
    );

    // 两清单共用 schema_version 序号空间 ⇒ 全局唯一无重复，且 v1..v9 无缺口
    let mut all: Vec<i64> = CHAT_HISTORY_MIGRATIONS
        .iter()
        .map(|m| m.version)
        .chain(TABLE_MIGRATIONS.iter().map(|m| m.version))
        .collect();
    all.sort_unstable();
    assert_eq!(
        all,
        (1..=9).collect::<Vec<i64>>(),
        "迁移版本号必须全局唯一且 v1..v9 无缺口"
    );

    // v1–v5 是五条 chat_history 加列；v6 DROP character_memories
    let cols: Vec<&str> = CHAT_HISTORY_MIGRATIONS
        .iter()
        .take(5)
        .map(|m| m.column)
        .collect();
    assert_eq!(
        cols,
        ["session_id", "source", "tool_entries", "parts", "turn_id"]
    );
    let v6 = TABLE_MIGRATIONS
        .iter()
        .find(|m| m.version == 6)
        .expect("缺 v6");
    assert_eq!(v6.table, "character_memories");
    assert_eq!(v6.drop_sql.len(), 4, "3 个索引 + 表");
}

// ───────────────────────────── 迁移本体 ─────────────────────────────

#[test]
fn fresh_database_ends_at_v9_with_every_column_and_the_session_index() {
    let conn = mem();
    migrate_schema(&conn).expect("迁移应成功");
    assert_eq!(versions(&conn), (1..=9).collect::<Vec<i64>>());
    assert_eq!(
        columns(&conn, "chat_history"),
        [
            "id",
            "role",
            "content",
            "created_at",
            "session_id",
            "source",
            "tool_entries",
            "parts",
            "turn_id",
            "meta"
        ]
    );
    assert!(object_exists(&conn, "idx_session_id"));
}

#[test]
fn old_four_column_chat_history_is_upgraded_in_place_keeping_rows() {
    let conn = mem();
    exec(&conn, OLD_CHAT_HISTORY_WITH_ROW);
    // 关键回归：旧库没有 session_id 时，若先建 `idx_session_id` 会整条失败——迁移必须「先加列、后建索引」
    migrate_schema(&conn).expect("旧形状升级应成功");
    assert!(columns(&conn, "chat_history").contains(&"session_id".to_string()));
    assert!(columns(&conn, "chat_history").contains(&"meta".to_string()));
    let row = &rows_of(&conn, "chat_history")[0];
    assert_eq!(row[1], text("user"));
    assert_eq!(row[4], text("default"), "加列的默认值回填到旧行");
    assert_eq!(row[5], text("local"));
    assert!(object_exists(&conn, "idx_session_id"));
    assert_eq!(versions(&conn), (1..=9).collect::<Vec<i64>>());
}

#[test]
fn migration_is_idempotent_and_does_not_rerun_bumped_versions() {
    let conn = mem();
    migrate_schema(&conn).expect("第一次");
    let first = versions(&conn);
    migrate_schema(&conn).expect("第二次不报错");
    migrate_schema(&conn).expect("第三次不报错");
    assert_eq!(versions(&conn), first);
    assert_eq!(count(&conn, "chat_history"), 0);
}

#[test]
fn drop_migrations_remove_dead_tables_and_their_indexes() {
    let conn = mem();
    exec(
        &conn,
        "CREATE TABLE character_memories (id INTEGER PRIMARY KEY, type TEXT, strength REAL, created_at TEXT);
         CREATE INDEX idx_cm_type ON character_memories(type);
         CREATE INDEX idx_cm_strength ON character_memories(strength);
         CREATE INDEX idx_cm_created ON character_memories(created_at);
         CREATE TABLE memory_meta (id INTEGER PRIMARY KEY, scope TEXT, body TEXT);
         CREATE INDEX idx_memory_meta_scope ON memory_meta(scope);
         INSERT INTO memory_meta (scope, body) VALUES ('persona', '私密人设原文');
         CREATE VIRTUAL TABLE memory_fts USING fts5(body, content='');",
    );
    migrate_schema(&conn).expect("迁移应成功");
    for gone in [
        "character_memories",
        "idx_cm_type",
        "idx_cm_strength",
        "idx_cm_created",
        "memory_meta",
        "idx_memory_meta_scope",
        "memory_fts",
    ] {
        assert!(!object_exists(&conn, gone), "{gone} 应已被 DROP");
    }
}

#[test]
fn c4_drop_migrations_on_a_zero_row_database_succeed_and_are_idempotent() {
    // 0 行库：v8/v9 先建出来再 DROP——执行成功，跑两次不报错
    let conn = mem();
    exec(
        &conn,
        "CREATE TABLE memory_meta (id INTEGER PRIMARY KEY, scope TEXT);
         CREATE INDEX idx_memory_meta_scope ON memory_meta(scope);
         CREATE VIRTUAL TABLE memory_fts USING fts5(body, content='');",
    );
    migrate_schema(&conn).expect("第一次");
    assert!(!object_exists(&conn, "memory_meta") && !object_exists(&conn, "memory_fts"));
    // 清掉版本号让 v8/v9 再跑一遍：DROP … IF EXISTS 对已不存在的对象仍然成功
    exec(&conn, "DELETE FROM schema_version WHERE version >= 6");
    migrate_schema(&conn).expect("第二次（对象已不存在）仍应成功");
    assert_eq!(versions(&conn), (1..=9).collect::<Vec<i64>>());
}

#[test]
fn a_failing_bump_rolls_back_the_alter_and_aborts_without_advancing_the_version() {
    let conn = mem();
    exec(&conn, OLD_CHAT_HISTORY_WITH_FAILING_BUMP);
    let e = migrate_schema(&conn).expect_err("版本号写不进去 ⇒ 迁移必须失败");
    assert!(
        e.contains("v1") && e.contains("boom"),
        "错误要带版本号与原因：{e}"
    );
    assert!(
        !columns(&conn, "chat_history").contains(&"session_id".to_string()),
        "ALTER 与版本号同一个事务 ⇒ 一起回滚（不留『列加了、版本没记』的半吊子）"
    );
    assert!(versions(&conn).is_empty(), "失败时不写版本号");

    // 恢复后下次启动重试成功
    exec(&conn, "DROP TRIGGER boom");
    migrate_schema(&conn).expect("重试应成功");
    assert_eq!(versions(&conn), (1..=9).collect::<Vec<i64>>());
    assert!(columns(&conn, "chat_history").contains(&"session_id".to_string()));
}

#[test]
fn only_versions_above_the_current_one_run() {
    // 已记到 v5：v1–v5 不再跑（即使 tool_entries 列其实还没加——与原 TS 的 currentVersion 语义一致，信任版本号），v6+ 继续
    let conn = mem();
    exec(
        &conn,
        "CREATE TABLE chat_history (id INTEGER PRIMARY KEY AUTOINCREMENT, role TEXT, content TEXT, created_at DATETIME DEFAULT (datetime('now')), session_id TEXT DEFAULT 'default');
         CREATE TABLE schema_version (version INTEGER PRIMARY KEY);
         INSERT INTO schema_version VALUES (5);",
    );
    migrate_schema(&conn).expect("迁移应成功");
    assert!(
        !columns(&conn, "chat_history").contains(&"tool_entries".to_string()),
        "v3 不会被重跑"
    );
    assert!(
        columns(&conn, "chat_history").contains(&"meta".to_string()),
        "v7 照跑"
    );
    assert_eq!(versions(&conn), vec![5, 6, 7, 8, 9]);
}
