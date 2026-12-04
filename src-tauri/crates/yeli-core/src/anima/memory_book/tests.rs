use super::*;
use crate::anima::embedder::{EmbedderKind, HashEmbedder};
use crate::anima::model::MemoryType;

fn test_conn() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
    crate::anima::db::init_tables(&conn).unwrap();
    conn
}

fn emb() -> ResolvedEmbedder {
    ResolvedEmbedder {
        kind: EmbedderKind::Hash,
        inner: Arc::new(HashEmbedder),
        degraded: false,
        reason: None,
    }
}

fn ann() -> Arc<RwLock<AnnIndex>> {
    Arc::new(RwLock::new(AnnIndex::new("hash", 256)))
}

fn mem(id: &str, content: &str, ty: MemoryType, tags: &[&str], created_at: i64) -> Memory {
    Memory {
        id: id.into(),
        content: content.into(),
        memory_type: ty,
        embedding: HashEmbedder.embed(content),
        embedding_dim: 256,
        embedding_model: "hash".into(),
        valence: 0.1,
        arousal: 0.3,
        stability: 1.0,
        importance: 0.5,
        access_count: 0,
        created_at,
        last_accessed: created_at,
        source: "extracted".into(),
        tags: tags.iter().map(|t| t.to_string()).collect(),
        is_archived: false,
        base_stability: Some(1.0),
        fatigue_at_write: 0.0,
        fact_kind: "experienced".into(),
        confidence: 0.8,
        provenance: "[]".into(),
        supersedes_id: None,
        revision: 1,
        is_revoked: false,
        subject: "owner".into(),
        relation_id: None,
        expires_at: None,
    }
}

fn put(conn: &Connection, id: &str, content: &str, ty: MemoryType, created_at: i64) {
    crate::anima::repository::insert(conn, &mem(id, content, ty, &[], created_at)).unwrap();
}

fn q() -> MemoryListQuery {
    MemoryListQuery::default()
}

fn ids(page: &MemoryListPage) -> Vec<&str> {
    page.items.iter().map(|e| e.id.as_str()).collect()
}

const NOW: i64 = 1_800_000_000;

fn flag(conn: &Connection, col: &str, id: &str) -> i64 {
    // 列名只来自本测试内的字面量
    let sql = ["SELECT ", col, " FROM anima_memories WHERE id = ?1"].concat();
    conn.query_row(&sql, params![id], |r| r.get(0)).unwrap()
}

#[test]
fn list_only_shows_effective_memories_with_flags() {
    let conn = test_conn();
    put(
        &conn,
        "a",
        "喜欢喝美式咖啡",
        MemoryType::Semantic,
        NOW - 300,
    );
    put(&conn, "b", "上周去了杭州", MemoryType::Episodic, NOW - 200);
    put(
        &conn,
        "revoked",
        "已撤销的",
        MemoryType::Semantic,
        NOW - 100,
    );
    put(
        &conn,
        "expired",
        "过期的近况",
        MemoryType::Episodic,
        NOW - 100,
    );
    put(&conn, "other", "别人的事", MemoryType::Semantic, NOW - 100);
    put(&conn, "old_v", "旧版本", MemoryType::Semantic, NOW - 500);
    put(&conn, "new_v", "新版本", MemoryType::Semantic, NOW - 50);
    conn.execute_batch(
        "UPDATE anima_memories SET is_revoked = 1 WHERE id = 'revoked';
         UPDATE anima_memories SET expires_at = 10 WHERE id = 'expired';
         UPDATE anima_memories SET subject = 'qq:B' WHERE id = 'other';
         UPDATE anima_memories SET supersedes_id = 'old_v', revision = 2 WHERE id = 'new_v';",
    )
    .unwrap();
    let page = list(&conn, &q(), NOW).unwrap();
    // 最新在前；旧版（被有效新版取代）不单独出现
    assert_eq!(ids(&page), vec!["new_v", "b", "a"]);
    assert_eq!(page.total, 3);
    let new_v = &page.items[0];
    assert!(new_v.has_history && !new_v.is_corrected);
    assert_eq!(new_v.revision, 2);
    assert_eq!(new_v.source, "extracted");
    assert_eq!(page.profile_max_chars, 1200);
    assert_eq!(page.item_max_chars, 200);
}

#[test]
fn list_filters_sort_and_paging() {
    let conn = test_conn();
    put(
        &conn,
        "a",
        "喜欢喝美式咖啡",
        MemoryType::Semantic,
        NOW - 300,
    );
    put(&conn, "b", "上周去了杭州", MemoryType::Episodic, NOW - 200);
    put(
        &conn,
        "c",
        "进度 100% 完成",
        MemoryType::Episodic,
        NOW - 100,
    );
    conn.execute("UPDATE anima_memories SET is_pinned = 1 WHERE id = 'a'", [])
        .unwrap();
    conn.execute(
        "UPDATE anima_memories SET importance = 0.9 WHERE id = 'b'",
        [],
    )
    .unwrap();

    // 置顶总在最前（即使它最旧）
    assert_eq!(ids(&list(&conn, &q(), NOW).unwrap()), vec!["a", "c", "b"]);
    let by = |f: &dyn Fn(&mut MemoryListQuery)| {
        let mut query = q();
        f(&mut query);
        list(&conn, &query, NOW).unwrap()
    };
    assert_eq!(
        ids(&by(&|x| x.memory_type = Some("Episodic".into()))),
        vec!["c", "b"]
    );
    let pinned = by(&|x| x.pinned = Some(true));
    assert_eq!((ids(&pinned), pinned.total), (vec!["a"], 1));
    assert_eq!(ids(&by(&|x| x.pinned = Some(false))), vec!["c", "b"]);
    assert_eq!(
        by(&|x| x.pinned = Some(false)).pinned_count,
        1,
        "pinnedCount 不受筛选影响"
    );
    assert_eq!(ids(&by(&|x| x.keyword = Some("咖啡".into()))), vec!["a"]);
    // LIKE 元字符按字面匹配：搜 "%" 只命中含 % 的那条，不是全部
    assert_eq!(ids(&by(&|x| x.keyword = Some("%".into()))), vec!["c"]);
    assert!(by(&|x| x.keyword = Some("不存在的词".into()))
        .items
        .is_empty());
    assert_eq!(
        ids(&by(&|x| x.sort = Some("oldest".into()))),
        vec!["a", "b", "c"]
    );
    assert_eq!(
        ids(&by(&|x| x.sort = Some("importance".into()))),
        vec!["a", "b", "c"]
    );
    let p1 = by(&|x| {
        x.limit = Some(1);
        x.pinned = Some(false);
    });
    assert_eq!((ids(&p1), p1.total), (vec!["c"], 2));
    let p2 = by(&|x| {
        x.limit = Some(1);
        x.offset = Some(1);
        x.pinned = Some(false);
    });
    assert_eq!(ids(&p2), vec!["b"]);
}

#[test]
fn pin_enforces_profile_limits_and_reports_in_profile() {
    let conn = test_conn();
    put(&conn, "short", "名字：小李", MemoryType::Semantic, NOW - 10);
    let long = "长".repeat(PINNED_ITEM_MAX_CHARS + 1);
    put(&conn, "long", &long, MemoryType::Semantic, NOW - 10);

    let ok = pin(&conn, "short", true, NOW).unwrap();
    assert_eq!(
        (ok.status.as_str(), ok.pinned, ok.in_profile),
        ("ok", true, true)
    );
    assert!(ok.profile_chars > 0 && ok.hint.is_empty());
    assert_eq!(core_profile::select(&conn, NOW).ids, vec!["short"]);
    assert_eq!(list(&conn, &q(), NOW).unwrap().items[0].in_profile, true);

    let too_long = pin(&conn, "long", true, NOW).unwrap();
    assert_eq!(too_long.status, "too_long");
    assert!(too_long.hint.contains("200"));
    assert_eq!(flag(&conn, "is_pinned", "long"), 0, "超长不得置顶");

    assert_eq!(pin(&conn, "nope", true, NOW).unwrap().status, "not_found");
    let off = pin(&conn, "short", false, NOW).unwrap();
    assert_eq!(
        (off.status.as_str(), off.pinned, off.in_profile),
        ("ok", false, false)
    );
    assert!(core_profile::select(&conn, NOW).ids.is_empty());
    let ops: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM anima_audit_log WHERE op IN ('pin','unpin')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(ops, 2, "置顶/取消置顶都要留审计");
}

#[test]
fn pin_when_profile_is_full_succeeds_but_warns() {
    let conn = test_conn();
    // 每条 190 字，1200 上限装得下 6 条；第 7 条置顶成功但不进画像
    for i in 0..7 {
        let content = format!("{i}{}", "字".repeat(189));
        put(
            &conn,
            &format!("m{i}"),
            &content,
            MemoryType::Semantic,
            NOW - 10,
        );
        conn.execute(
            "UPDATE anima_memories SET importance = ?1 WHERE id = ?2",
            params![0.9 - f64::from(i) * 0.1, format!("m{i}")],
        )
        .unwrap();
    }
    for i in 0..6 {
        assert!(pin(&conn, &format!("m{i}"), true, NOW).unwrap().in_profile);
    }
    let last = pin(&conn, "m6", true, NOW).unwrap();
    assert_eq!(
        (last.status.as_str(), last.pinned, last.in_profile),
        ("ok", true, false)
    );
    assert!(last.hint.contains("核心画像已满"), "{}", last.hint);
    let page = list(&conn, &q(), NOW).unwrap();
    assert_eq!(page.pinned_count, 7);
    let m6 = page.items.iter().find(|e| e.id == "m6").unwrap();
    assert!(m6.is_pinned && !m6.in_profile);
}

#[test]
fn forget_revokes_whole_chain_removes_from_ann_and_audits() {
    let conn = test_conn();
    let ann = ann();
    put(&conn, "v1", "住在上海", MemoryType::Semantic, NOW - 300);
    put(&conn, "v2", "住在杭州", MemoryType::Semantic, NOW - 100);
    conn.execute(
        "UPDATE anima_memories SET supersedes_id = 'v1', revision = 2 WHERE id = 'v2'",
        [],
    )
    .unwrap();
    for (id, m) in [("v1", "住在上海"), ("v2", "住在杭州")] {
        ann.write()
            .add(id, &HashEmbedder.embed(m), 0.5, NOW, NOW, false);
    }
    assert_eq!(ann.read().len(), 2);

    let (res, revoked) = forget(&conn, Some(&ann), "v2", NOW, "user").unwrap();
    assert_eq!(
        (res.status.as_str(), res.content.as_str()),
        ("ok", "住在杭州")
    );
    let mut got: Vec<_> = revoked.iter().map(|(i, _)| i.as_str()).collect();
    got.sort();
    assert_eq!(
        got,
        vec!["v1", "v2"],
        "旧版不得在新版被忘掉后重新成为最新版"
    );
    assert_eq!(
        (
            flag(&conn, "is_revoked", "v1"),
            flag(&conn, "is_revoked", "v2")
        ),
        (1, 1)
    );
    assert_eq!(ann.read().len(), 0);
    assert!(crate::anima::repository::load_all_active(&conn)
        .unwrap()
        .is_empty());
    assert!(list(&conn, &q(), NOW).unwrap().items.is_empty());
    let detail: String = conn
        .query_row(
            "SELECT detail FROM anima_audit_log WHERE op = 'forget'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        detail.contains("by user") && detail.contains("2"),
        "{detail}"
    );

    // 已撤销 / 不存在 / 非机主：not_found，且不写审计
    for id in ["v2", "ghost"] {
        let (r, rv) = forget(&conn, None, id, NOW, "user").unwrap();
        assert_eq!(r.status, "not_found");
        assert!(rv.is_empty());
    }
    put(&conn, "other", "别人的事", MemoryType::Semantic, NOW);
    conn.execute(
        "UPDATE anima_memories SET subject = 'qq:B' WHERE id = 'other'",
        [],
    )
    .unwrap();
    assert_eq!(
        forget(&conn, None, "other", NOW, "user").unwrap().0.status,
        "not_found"
    );
    let n: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM anima_audit_log WHERE op = 'forget'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 1);
}

#[test]
fn forgotten_memory_can_be_restored() {
    let conn = test_conn();
    put(&conn, "a", "喜欢咖啡", MemoryType::Semantic, NOW - 10);
    forget(&conn, None, "a", NOW, "user").unwrap();
    assert!(list(&conn, &q(), NOW).unwrap().items.is_empty());
    crate::anima::immune::restore_memory(&conn, "a", NOW).unwrap();
    assert_eq!(ids(&list(&conn, &q(), NOW).unwrap()), vec!["a"]);
}

#[test]
fn correct_builds_version_chain_with_max_weight_and_keeps_old_row() {
    let conn = test_conn();
    let ann = ann();
    put(&conn, "old", "名字：小王", MemoryType::Semantic, NOW - 1000);
    pin(&conn, "old", true, NOW - 900).unwrap();
    ann.write().add(
        "old",
        &HashEmbedder.embed("名字：小王"),
        0.5,
        NOW,
        NOW,
        false,
    );

    let res = correct(&conn, &emb(), Some(&ann), "old", "  名字：小李  ", NOW).unwrap();
    assert_eq!(res.status, "ok", "{res:?}");
    assert_eq!(
        (res.old_content.as_str(), res.new_content.as_str()),
        ("名字：小王", "名字：小李")
    );
    assert_eq!(res.revision, 2);
    assert!(res.hint.is_empty());

    // 新版：版本链 / 最高权重 / 来源
    let new = crate::anima::repository::load_memory_by_id(&conn, &res.new_id)
        .unwrap()
        .unwrap();
    assert_eq!(new.supersedes_id.as_deref(), Some("old"));
    assert_eq!(new.revision, 2);
    assert!(new.tags.iter().any(|t| t == CORRECTION_TAG));
    assert_eq!(
        (new.fact_kind.as_str(), new.confidence, new.source.as_str()),
        ("reported", 1.0, "user")
    );
    assert!(new.importance >= CORRECTION_IMPORTANCE_FLOOR);
    assert_eq!(
        new.embedding,
        HashEmbedder.embed("名字：小李"),
        "新版必须按新内容重新嵌入"
    );
    assert!(!new.is_revoked);

    // 旧版：物理上还在，但已软撤销、不再置顶；置顶转移给新版
    assert_eq!(
        (
            flag(&conn, "is_revoked", "old"),
            flag(&conn, "is_pinned", "old")
        ),
        (1, 0)
    );
    assert_eq!(flag(&conn, "is_pinned", &res.new_id), 1);
    assert_eq!(
        core_profile::select(&conn, NOW).ids,
        vec![res.new_id.clone()]
    );
    assert!(core_profile::select(&conn, NOW)
        .block
        .contains("名字：小李"));

    // 召回 / 向量索引只剩新版
    let active = crate::anima::repository::load_all_active(&conn).unwrap();
    assert_eq!(
        active.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        vec![res.new_id.as_str()]
    );
    assert_eq!(ann.read().len(), 1);

    // 记忆册：只显示新版，带「已更正」与版本轨迹；历史链两版都在
    let page = list(&conn, &q(), NOW).unwrap();
    assert_eq!(ids(&page), vec![res.new_id.as_str()]);
    assert!(page.items[0].is_corrected && page.items[0].has_history && page.items[0].in_profile);
    let hist =
        crate::anima::immune::memory_history(&conn, &res.new_id, &Default::default()).unwrap();
    assert_eq!(
        hist.iter().map(|v| v.id.as_str()).collect::<Vec<_>>(),
        vec!["old", res.new_id.as_str()]
    );
    let audit: String = conn
        .query_row(
            "SELECT detail FROM anima_audit_log WHERE op = 'correct'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(audit.contains("supersedes old"), "{audit}");
}

#[test]
fn correct_rejects_bad_input_without_writing() {
    let conn = test_conn();
    put(&conn, "a", "名字：小王", MemoryType::Semantic, NOW - 10);
    put(&conn, "v1", "旧", MemoryType::Semantic, NOW - 20);
    put(&conn, "v2", "新", MemoryType::Semantic, NOW - 10);
    conn.execute(
        "UPDATE anima_memories SET supersedes_id = 'v1', revision = 2 WHERE id = 'v2'",
        [],
    )
    .unwrap();
    put(&conn, "gone", "已撤销", MemoryType::Semantic, NOW);
    conn.execute(
        "UPDATE anima_memories SET is_revoked = 1 WHERE id = 'gone'",
        [],
    )
    .unwrap();

    let status = |id: &str, text: &str| correct(&conn, &emb(), None, id, text, NOW).unwrap().status;
    assert_eq!(status("a", "   "), "empty");
    assert_eq!(status("a", &"长".repeat(MAX_CONTENT_CHARS + 1)), "too_long");
    assert_eq!(status("a", "名字：小王"), "unchanged");
    assert_eq!(status("ghost", "x"), "not_found");
    assert_eq!(status("gone", "x"), "not_found");
    assert_eq!(status("v1", "改旧版"), "not_latest");
    let n: i64 = conn
        .query_row("SELECT COUNT(*) FROM anima_memories", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 4, "校验失败不得新增任何行");
    let audits: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM anima_audit_log WHERE op = 'correct'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(audits, 0);
}

#[test]
fn correct_redacts_secrets_and_drops_pin_when_content_too_long_for_profile() {
    let conn = test_conn();
    put(&conn, "a", "名字：小王", MemoryType::Semantic, NOW - 10);
    pin(&conn, "a", true, NOW - 5).unwrap();
    let long = "长".repeat(PINNED_ITEM_MAX_CHARS + 1);
    let res = correct(&conn, &emb(), None, "a", &long, NOW).unwrap();
    assert_eq!(res.status, "ok");
    assert!(res.hint.contains("取消核心画像置顶"), "{}", res.hint);
    assert_eq!(flag(&conn, "is_pinned", &res.new_id), 0);
    assert!(core_profile::select(&conn, NOW).ids.is_empty());

    let secret = correct(
        &conn,
        &emb(),
        None,
        &res.new_id,
        "部署命令输出：api_key=sk-abcdef1234567890 部署成功",
        NOW,
    )
    .unwrap();
    assert_eq!(secret.status, "ok");
    assert!(
        !secret.new_content.contains("sk-abcdef1234567890"),
        "{}",
        secret.new_content
    );
    assert!(secret.new_content.contains("***REDACTED***"));
}

#[test]
fn correcting_a_situation_renews_its_ttl() {
    let conn = test_conn();
    crate::anima::repository::insert(
        &conn,
        &mem(
            "s",
            "今天很累",
            MemoryType::Episodic,
            &["situation"],
            NOW - 3600,
        ),
    )
    .unwrap();
    let old_exp: Option<i64> = conn
        .query_row(
            "SELECT expires_at FROM anima_memories WHERE id = 's'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(old_exp.is_some());
    let res = correct(&conn, &emb(), None, "s", "今天不累了", NOW).unwrap();
    let new_exp: Option<i64> = conn
        .query_row(
            "SELECT expires_at FROM anima_memories WHERE id = ?1",
            params![res.new_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        new_exp,
        Some(NOW + crate::anima::model::SITUATION_TTL_SECS),
        "更正后的近况按更正时刻重新计 TTL"
    );
}

#[test]
fn find_matches_is_substring_scoped_and_escaped() {
    let conn = test_conn();
    put(&conn, "a", "喜欢喝美式咖啡", MemoryType::Semantic, NOW - 30);
    put(&conn, "b", "咖啡豆要新鲜", MemoryType::Semantic, NOW - 20);
    put(&conn, "c", "进度 100% 完成", MemoryType::Episodic, NOW - 10);
    put(&conn, "x", "咖啡（已撤销）", MemoryType::Semantic, NOW - 5);
    conn.execute(
        "UPDATE anima_memories SET is_revoked = 1 WHERE id = 'x'",
        [],
    )
    .unwrap();

    let found = |s: &str| {
        find_matches(&conn, s, NOW)
            .unwrap()
            .into_iter()
            .map(|m| m.id)
            .collect::<Vec<_>>()
    };
    assert_eq!(found("咖啡").len(), 2, "撤销的不算");
    assert_eq!(found("美式"), vec!["a"]);
    assert_eq!(found("%"), vec!["c"], "元字符按字面匹配");
    assert!(found("   ").is_empty());
    assert!(found("不存在").is_empty());
}

/// 版本链接不上（这里用改名审计表逼 apply_revision 失败）：原错误上抛，刚插入的新行被清掉，旧版仍有效，
/// 不留「新旧两条同时存在」的半成品。
#[test]
fn correct_cleans_up_orphan_row_when_version_chain_cannot_be_linked() {
    let conn = test_conn();
    put(&conn, "a", "名字：小王", MemoryType::Semantic, NOW - 10);
    conn.execute_batch("ALTER TABLE anima_audit_log RENAME TO anima_audit_log_bak")
        .unwrap();
    let err = correct(&conn, &emb(), None, "a", "名字：小李", NOW).unwrap_err();
    assert!(err.to_string().contains("anima_audit_log"), "{err}");
    conn.execute_batch("ALTER TABLE anima_audit_log_bak RENAME TO anima_audit_log")
        .unwrap();
    let n: i64 = conn
        .query_row("SELECT COUNT(*) FROM anima_memories", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 1, "孤行必须被清掉");
    assert_eq!(flag(&conn, "is_revoked", "a"), 0, "旧版不得被撤销");
    assert_eq!(ids(&list(&conn, &q(), NOW).unwrap()), vec!["a"]);
}
