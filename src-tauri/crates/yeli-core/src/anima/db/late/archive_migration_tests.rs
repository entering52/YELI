use super::*;
use crate::anima::db::{
    init_tables, migrate_v1, migrate_v10, migrate_v11, migrate_v12, migrate_v13, migrate_v14,
    migrate_v15, migrate_v16, migrate_v2, migrate_v3, migrate_v4, migrate_v5, migrate_v6,
    migrate_v7, migrate_v8, migrate_v9,
};

fn schema_at(conn: &Connection, version: usize) {
    conn.execute_batch(
        "PRAGMA foreign_keys=ON;
         CREATE TABLE anima_schema_migrations (version INTEGER PRIMARY KEY, applied_at INTEGER NOT NULL);",
    ).unwrap();
    let migrations: [fn(&Connection) -> Result<(), rusqlite::Error>; 22] = [
        migrate_v1,
        migrate_v2,
        migrate_v3,
        migrate_v4,
        migrate_v5,
        migrate_v6,
        migrate_v7,
        migrate_v8,
        migrate_v9,
        migrate_v10,
        migrate_v11,
        migrate_v12,
        migrate_v13,
        migrate_v14,
        migrate_v15,
        migrate_v16,
        migrate_v17,
        migrate_v18,
        migrate_v19,
        migrate_v20,
        migrate_v21,
        migrate_v22,
    ];
    for migrate in migrations.iter().take(version) {
        migrate(conn).unwrap();
    }
}

fn assert_current_schema(conn: &Connection) {
    assert!(!has_column(conn, "anima_memories", "is_archived").unwrap());
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM anima_schema_migrations WHERE version BETWEEN 1 AND 23",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 23);
    let obsolete: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name='idx_anima_archived'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(obsolete, 0);
    for name in ["idx_anima_importance", "idx_anima_graph_scope"] {
        let sql: String = conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type='index' AND name=?1",
                [name],
                |r| r.get(0),
            )
            .unwrap();
        assert!(!sql.contains("is_archived"), "{name}: {sql}");
        assert!(sql.contains("importance DESC"));
    }
    let integrity: String = conn
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .unwrap();
    assert_eq!(integrity, "ok");
    let broken: i64 = conn
        .query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(broken, 0);
}

fn assert_preserved_rows(conn: &Connection, revoked: i64) {
    let mut stmt = conn.prepare(
        "SELECT id, content, hex(embedding), created_at, last_accessed, is_revoked FROM anima_memories ORDER BY id",
    ).unwrap();
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, i64>(5)?,
            ))
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(
        rows,
        vec![
            (
                "a".into(),
                "有效记忆".into(),
                "01020304".into(),
                123,
                234,
                0
            ),
            (
                "b".into(),
                "历史记忆".into(),
                "05060708".into(),
                456,
                567,
                revoked
            ),
        ]
    );
    let edge: (String, String, f64) = conn
        .query_row(
            "SELECT from_id, to_id, strength FROM anima_associations",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(edge, ("a".into(), "b".into(), 0.75));
}

#[test]
fn every_released_schema_upgrades_and_reopens_without_data_loss() {
    for version in 1..=22 {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("upgrade.db");
        let conn = Connection::open(&path).unwrap();
        schema_at(&conn, version);
        conn.execute_batch(
            "INSERT INTO anima_memories(id,content,embedding,created_at,last_accessed,is_archived)
             VALUES ('a','有效记忆',x'01020304',123,234,1),('b','历史记忆',x'05060708',456,567,0);
             INSERT INTO anima_associations(from_id,to_id,strength) VALUES ('a','b',0.75);",
        )
        .unwrap();
        let revoked = i64::from(has_column(&conn, "anima_memories", "is_revoked").unwrap());
        if revoked == 1 {
            conn.execute("UPDATE anima_memories SET is_revoked=1 WHERE id='b'", [])
                .unwrap();
        }
        init_tables(&conn).unwrap_or_else(|e| panic!("v{version} -> v23: {e}"));
        init_tables(&conn).unwrap();
        assert_current_schema(&conn);
        assert_preserved_rows(&conn, revoked);
        drop(conn);
        let reopened = Connection::open(&path).unwrap();
        reopened.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        init_tables(&reopened).unwrap();
        assert_current_schema(&reopened);
        assert_preserved_rows(&reopened, revoked);
    }
}

#[test]
fn fresh_schema_has_no_archive_column_and_repeated_migration_is_safe() {
    let conn = Connection::open_in_memory().unwrap();
    init_tables(&conn).unwrap();
    migrate_v23(&conn).unwrap();
    migrate_v23(&conn).unwrap();
    conn.execute("DELETE FROM anima_schema_migrations WHERE version=23", [])
        .unwrap();
    init_tables(&conn).unwrap();
    assert_current_schema(&conn);
}

#[test]
fn failed_column_drop_rolls_back_indexes_and_version_then_can_retry() {
    let conn = Connection::open_in_memory().unwrap();
    schema_at(&conn, 22);
    conn.execute_batch("CREATE INDEX test_archive_dependency ON anima_memories(is_archived);")
        .unwrap();
    assert!(migrate_v23(&conn).is_err());
    assert!(has_column(&conn, "anima_memories", "is_archived").unwrap());
    assert!(!migration_applied(&conn, 23).unwrap());
    for name in ["idx_anima_importance", "idx_anima_graph_scope"] {
        let sql: String = conn
            .query_row("SELECT sql FROM sqlite_master WHERE name=?1", [name], |r| {
                r.get(0)
            })
            .unwrap();
        assert!(sql.contains("is_archived"));
    }
    conn.execute_batch("DROP INDEX test_archive_dependency;")
        .unwrap();
    init_tables(&conn).unwrap();
    assert_current_schema(&conn);
}

#[test]
fn dropping_archive_column_preserves_every_other_table_schema() {
    let conn = Connection::open_in_memory().unwrap();
    schema_at(&conn, 22);
    let schema = || {
        let mut stmt = conn
            .prepare(
                "SELECT type, name, sql FROM sqlite_master
             WHERE tbl_name NOT IN ('anima_memories','anima_schema_migrations') ORDER BY type,name",
            )
            .unwrap();
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        rows
    };
    let before = schema();
    migrate_v23(&conn).unwrap();
    assert_eq!(schema(), before);
    assert_current_schema(&conn);
}
