//! `apply_revision` 的并发/脏数据边界用例（2026-12-03）。
//!
//! 单独成文件：`immune.rs` 顶在行数棘轮上限，新增用例只能换地方放。

use rusqlite::Connection;

use crate::anima::immune::apply_revision;
use crate::anima::model::Memory;

fn setup_conflict_db() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    crate::anima::db::init_tables(&conn).unwrap();
    conn
}

fn conflict_mem(id: &str, content: &str, valence: f32, last_accessed: i64) -> Memory {
    use crate::anima::embedder::{Embedder, HashEmbedder};
    Memory {
        id: id.into(),
        content: content.into(),
        memory_type: crate::anima::model::MemoryType::Episodic,
        embedding: HashEmbedder.embed(content),
        embedding_dim: 256,
        embedding_model: "hash".into(),
        valence,
        arousal: 0.3,
        stability: 1.0,
        importance: 0.5,
        access_count: 0,
        created_at: last_accessed,
        last_accessed,
        source: "test".into(),
        tags: vec![],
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

/// 2026-12-03：old_revision 进入乐观并发条件——旧版本不存在，或 revision 已被并发修订改过，
/// 都必须报错并回滚（不写审计、不改版本链），而不是「假成功」。
#[test]
fn test_apply_revision_rejects_missing_or_changed_old_version() {
    let conn = setup_conflict_db();
    for (id, rev) in [("old-1", 3i64), ("new-1", 1i64)] {
        let mut m = conflict_mem(id, &format!("用户养了一只猫（{id}）"), 0.9, 100);
        m.revision = rev;
        crate::anima::repository::insert(&conn, &m).unwrap();
    }
    // 目标不存在
    assert!(apply_revision(&conn, "new-1", "ghost", 1, 999, None).is_err());
    // old_revision 已过期（库里 old-1 已是 3，调用方手里还是 2）
    assert!(apply_revision(&conn, "new-1", "old-1", 2, 999, None).is_err());
    let (sup, rev): (Option<String>, i64) = conn
        .query_row(
            "SELECT supersedes_id, revision FROM anima_memories WHERE id='new-1'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((sup, rev), (None, 1), "失败修订不得改动版本链");
    let audit: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM anima_audit_log WHERE op='revise'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(audit, 0, "失败修订不得留下审计行");
    // 对照：revision 匹配时成功
    apply_revision(&conn, "new-1", "old-1", 3, 999, None).unwrap();
}

#[test]
fn failed_revocation_rolls_back_the_chain_and_preserves_ann() {
    use parking_lot::RwLock;
    use std::sync::Arc;
    let conn = setup_conflict_db();
    let mut index = crate::anima::ann::AnnIndex::new("hash", 256);
    for i in 1..=5 {
        let mut memory = conflict_mem(&format!("v{i}"), "版本链回滚测试", 0.5, i);
        if i < 5 {
            memory.revision = i;
            memory.supersedes_id = (i > 1).then(|| format!("v{}", i - 1));
        }
        crate::anima::repository::insert(&conn, &memory).unwrap();
        index.add(
            &memory.id,
            &memory.embedding,
            memory.importance,
            memory.created_at,
            memory.last_accessed,
        );
    }
    let ann = Arc::new(RwLock::new(index));
    conn.execute_batch(
        "CREATE TRIGGER reject_oldest_revoke BEFORE UPDATE OF is_revoked ON anima_memories
         WHEN OLD.id='v1' BEGIN SELECT RAISE(ABORT, 'revoke denied'); END;",
    )
    .unwrap();
    assert!(apply_revision(&conn, "v5", "v4", 4, 999, Some(&ann)).is_err());
    let revoked: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM anima_memories WHERE is_revoked=1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(revoked, 0);
    let audit: i64 = conn
        .query_row("SELECT COUNT(*) FROM anima_audit_log", [], |r| r.get(0))
        .unwrap();
    assert_eq!(audit, 0);
    let new = crate::anima::repository::load_memory_by_id(&conn, "v5")
        .unwrap()
        .unwrap();
    assert_eq!(new.revision, 1);
    assert!(new.supersedes_id.is_none());
    assert_eq!(ann.read().len(), 5);
    assert_eq!(ann.read().candidate_ids(&new.embedding, 5).len(), 5);
    conn.execute_batch("DROP TRIGGER reject_oldest_revoke;")
        .unwrap();
    apply_revision(&conn, "v5", "v4", 4, 999, Some(&ann)).unwrap();
    assert_eq!(ann.read().len(), 3);
    let candidates = ann.read().candidate_ids(&new.embedding, 5);
    assert!(!candidates.contains(&"v1".to_string()));
    assert!(!candidates.contains(&"v2".to_string()));
    assert!(candidates.contains(&"v5".to_string()));
}

/// 2026-12-03：版本链出现环（脏数据）时递归查询必须终止（UNION 去重），不得死循环。
#[test]
fn test_apply_revision_terminates_on_cyclic_chain() {
    let conn = setup_conflict_db();
    for (id, _sup, rev) in [("c1", "c3", 1i64), ("c2", "c1", 2), ("c3", "c2", 3)] {
        let mut m = conflict_mem(id, &format!("循环链成员 {id}"), 0.9, 100);
        m.revision = rev;
        crate::anima::repository::insert(&conn, &m).unwrap();
    }
    // 环只能绕过外键造出（脏数据）：c3 → c2 → c1 → c3
    conn.execute_batch(
        "PRAGMA foreign_keys=OFF;
         UPDATE anima_memories SET supersedes_id='c3' WHERE id='c1';
         UPDATE anima_memories SET supersedes_id='c1' WHERE id='c2';
         UPDATE anima_memories SET supersedes_id='c2' WHERE id='c3';
         PRAGMA foreign_keys=ON;",
    )
    .unwrap();
    // c3 → c2 → c1 → c3 环；修订一条新记忆指向 c3
    let mut n = conflict_mem("c4", "循环链新版本", 0.9, 101);
    n.revision = 1;
    crate::anima::repository::insert(&conn, &n).unwrap();
    apply_revision(&conn, "c4", "c3", 3, 999, None).expect("有环的链也必须终止而不是死循环");
}
