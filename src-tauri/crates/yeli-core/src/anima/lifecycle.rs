//! 记忆生命周期辅助：①「清除全部」代际（防旧快照写回）②近况（situation）TTL 的去重/续期规则。
//!
//! 为什么单独成文件：`repository.rs` / `turn_persist.rs` 都顶在行数棘轮（`scripts/file-size.test.mjs`）
//! 的个人上限上，这一批要加的行只能换地方放；这两组逻辑本身也自成一体，放一起便于整体测试。

use rusqlite::{params, Connection};

use crate::anima::model::{Memory, SITUATION_TTL_SECS};

// ── 清除代际 ─────────────────────────────────────────────────────────────

/// 清除代际（每个数据库独立，存在 SQLite `PRAGMA user_version`）。
///
/// 长耗时异步任务（梦境、自发想念）开工时记下当前代际，落库前在**持 conn 锁**的情况下比对；
/// 不一致 = 期间发生过「清除全部」，结果必须丢弃——否则清除后旧状态/基于旧记忆生成的梦境会被写回。
/// 代际存在数据库自身（而非进程全局变量）：每个库独立计数，并行测试的内存库互不串扰，
/// 且与 `clear_all` 同事务提交（回滚则代际不动）。读取失败按 0 处理（与「从未清除过」同值）。
pub fn clear_epoch(conn: &Connection) -> i64 {
    conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
        .unwrap_or(0)
}

/// 推进清除代际。只应在 `repository::clear_all` 的事务内调用。
pub(crate) fn bump_clear_epoch(conn: &Connection) -> rusqlite::Result<()> {
    conn.pragma_update(None, "user_version", clear_epoch(conn).wrapping_add(1))
}

// ── 保留期清扫（情绪心跳每 30 分钟调用）──────────────────────────────────

/// 审计日志（`anima_audit_log`）保留天数：docs/记忆系统.md「审计保留 90 天」。
pub const AUDIT_KEEP_DAYS: i64 = 90;

/// 保留期清扫：`mood_log`（30 天 / 超量行）+ 审计日志（90 天）。返回合计删除行数。
///
/// 为什么在这里：`immune::audit_cleanup` 的文档写着「dreamer 每轮调用」，但梦境循环里其实**从未真正调用过**
/// （`4c5eb18` 之前就只有定义、零调用点），审计表一直只增不减。梦境模块下线后，保留期清理统一挂在情绪心跳上。
/// 两项互不影响：一项失败不阻止另一项执行，错误以第一个为准向上抛，由调用方记 warn。
pub fn retention_sweep(conn: &Connection) -> rusqlite::Result<usize> {
    let now = crate::runtime::history::now_secs();
    let mood = crate::anima::repository::prune_mood_log(conn);
    let audit = crate::anima::immune::audit_cleanup(conn, AUDIT_KEEP_DAYS, now);
    Ok(mood? + audit?)
}

// ── 近况 TTL：去重与续期 ─────────────────────────────────────────────────

/// 只延长、不缩短，且只作用于本来就带 TTL 的行。返回是否真的改了一行。
pub fn extend_expiry(
    conn: &Connection,
    id: &str,
    new_expires_at: i64,
) -> Result<bool, rusqlite::Error> {
    let n = conn.execute(
        "UPDATE anima_memories SET expires_at = ?2
          WHERE id = ?1 AND expires_at IS NOT NULL AND expires_at < ?2",
        params![id, new_expires_at],
    )?;
    Ok(n > 0)
}

/// R63 余弦去重的命中判定。去重池**排除已过期的行**——过期的旧近况不再挡住用户再次表达同一件事
/// （原实现会「既不续期也不新增」）；`expires_at = None`（永不过期）的行照常参与去重。
pub(crate) fn find_dedup_hit<'a>(
    all: &'a [Memory],
    emb: &[f32],
    threshold: f32,
    now: i64,
) -> Option<&'a Memory> {
    all.iter().find(|m| {
        m.expires_at.map_or(true, |exp| exp > now)
            && crate::anima::embedder::cosine(emb, &m.embedding) > threshold
    })
}

/// 去重 + 重复表达续期：命中仍在有效期内的 situation 行时，按「重新说起 = 仍在进行」续满 48h。
/// 返回 true = 该事实已被既有记忆覆盖（调用方应跳过写入）。
pub(crate) fn dedup_or_renew(
    conn: &Connection,
    all: &[Memory],
    emb: &[f32],
    threshold: f32,
    fact_kind: &str,
    now: i64,
) -> bool {
    let Some(hit) = find_dedup_hit(all, emb, threshold, now) else {
        return false;
    };
    if fact_kind == "situation" && hit.expires_at.is_some() {
        if let Err(e) = extend_expiry(conn, &hit.id, now + SITUATION_TTL_SECS) {
            tracing::warn!("[anima] 近况续期失败: {e}");
        }
    }
    true
}

// ── 注入格式：日期前缀 ───────────────────────────────────────────────────

/// 秒级时间戳 → 本地日期 `YYYY-MM-DD`；时间戳非法时返回 `未知日期`。
pub fn local_date(secs: i64) -> String {
    use chrono::TimeZone;
    chrono::Local
        .timestamp_opt(secs, 0)
        .single()
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_else(|| "未知日期".to_string())
}

/// 注入 prompt 的单条记忆行：`- [2026-11-28] 内容（感觉）`。
/// 强制带日期，避免模型把「十天前的累」当成现在（docs/重点anima.md §3.2）。
pub fn dated_memory_line(content: &str, feeling: &str, created_at: i64) -> String {
    format!("- [{}] {}（{}）", local_date(created_at), content, feeling)
}

/// `dated_memory_line` 的 `RecalledMemory` 适配（让调用点保持单行，不碰文件行数棘轮）。
pub fn dated_recalled_line(r: &crate::anima::model::RecalledMemory) -> String {
    dated_memory_line(&r.memory.content, &r.feeling, r.memory.created_at)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retention_sweep_prunes_old_audit_rows_only() {
        let conn = test_conn();
        let now = crate::runtime::history::now_secs();
        for (op, ts) in [
            ("old", now - (AUDIT_KEEP_DAYS + 1) * 86_400),
            ("fresh", now - 86_400),
        ] {
            conn.execute(
                "INSERT INTO anima_audit_log (op, detail, ts) VALUES (?1, 'd', ?2)",
                params![op, ts],
            )
            .unwrap();
        }
        assert_eq!(retention_sweep(&conn).unwrap(), 1);
        let left: Vec<String> = conn
            .prepare("SELECT op FROM anima_audit_log")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(left, vec!["fresh".to_string()]);
        // 幂等：再扫一次无可删
        assert_eq!(retention_sweep(&conn).unwrap(), 0);
    }

    #[test]
    fn dated_memory_line_has_date_prefix() {
        let line = dated_memory_line("用 Rust 写后端", "清晰", 1_764_000_000);
        assert!(line.starts_with("- [20"), "{line}");
        assert!(line.contains("] 用 Rust 写后端（清晰）"), "{line}");
    }
    use crate::anima::embedder::{Embedder, HashEmbedder};
    use crate::anima::model::MemoryType;

    fn test_conn() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        crate::anima::db::init_tables(&conn).unwrap();
        conn
    }

    fn mem(id: &str, content: &str, tags: &[&str], created_at: i64) -> Memory {
        Memory {
            id: id.into(),
            content: content.into(),
            memory_type: MemoryType::Episodic,
            embedding: HashEmbedder.embed(content),
            embedding_dim: 256,
            embedding_model: "hash".into(),
            valence: 0.0,
            arousal: 0.3,
            stability: 1.0,
            importance: 0.5,
            access_count: 0,
            created_at,
            last_accessed: created_at,
            source: "test".into(),
            tags: tags.iter().map(|t| t.to_string()).collect(),
            is_archived: false,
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

    fn expires_of(conn: &Connection, id: &str) -> Option<i64> {
        conn.query_row(
            "SELECT expires_at FROM anima_memories WHERE id = ?1",
            params![id],
            |r| r.get(0),
        )
        .unwrap()
    }

    /// 成功的 clear_all 必须推进清除代际；代际存在库自身，并行测试互不干扰。
    #[test]
    fn clear_all_bumps_clear_epoch() {
        let conn = test_conn();
        let before = clear_epoch(&conn);
        crate::anima::repository::clear_all(&conn).unwrap();
        assert_eq!(clear_epoch(&conn), before + 1);
        crate::anima::repository::clear_all(&conn).unwrap();
        assert_eq!(clear_epoch(&conn), before + 2);
    }

    /// clear_all 必须同时清空 spontaneous 模块的持久化状态（非 anima_ 前缀，曾漏在清单外）。
    #[test]
    fn clear_all_also_clears_spontaneous_state() {
        let conn = test_conn();
        crate::anima::spontaneous::ensure_schema(&conn).unwrap();
        conn.execute(
            "INSERT INTO spontaneous_state (key, value) VALUES ('state', ?1)",
            params!["{\"alpha\":9.0}"],
        )
        .unwrap();
        crate::anima::repository::clear_all(&conn).unwrap();
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM spontaneous_state", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0, "clear_all 后 spontaneous_state 必须清空");
    }

    /// 通用写入规则：带 situation 标签且未显式给 TTL 的写入由 `insert` 统一补 48h；
    /// fact 不受影响；显式给定的 TTL 不被覆盖。
    #[test]
    fn insert_applies_situation_ttl_rule() {
        let conn = test_conn();
        let sit = mem("sit", "父亲住院", &["situation"], 1_000);
        let fact = mem("fact", "养了两只猫", &["fact"], 1_000);
        let mut explicit = mem("exp", "显式 TTL", &["situation"], 1_000);
        explicit.expires_at = Some(12345);
        for m in [&sit, &fact, &explicit] {
            crate::anima::repository::insert(&conn, m).unwrap();
        }
        assert_eq!(expires_of(&conn, "sit"), Some(1_000 + SITUATION_TTL_SECS));
        assert_eq!(expires_of(&conn, "fact"), None, "fact 永不过期");
        assert_eq!(expires_of(&conn, "exp"), Some(12345), "显式 TTL 不被覆盖");
    }

    /// 续期只延长、不缩短，且不碰永不过期的行。
    #[test]
    fn extend_expiry_only_extends_rows_with_ttl() {
        let conn = test_conn();
        let mut sit = mem("sit", "头疼", &["situation"], 1_000);
        sit.expires_at = Some(1_000);
        crate::anima::repository::insert(&conn, &sit).unwrap();
        crate::anima::repository::insert(&conn, &mem("fact", "永久事实", &["fact"], 1_000))
            .unwrap();

        assert!(extend_expiry(&conn, "sit", 2_000).unwrap(), "应延长");
        assert!(!extend_expiry(&conn, "sit", 1_500).unwrap(), "不得缩短");
        assert!(
            !extend_expiry(&conn, "fact", 9_999).unwrap(),
            "永不过期的行不动"
        );
        assert_eq!(expires_of(&conn, "sit"), Some(2_000));
    }

    const CONTENT: &str = "用户喜欢猫，家里养了两只英短，已经三年了，很粘人";

    /// 去重池不再包含已过期的行：过期的旧近况不再挡住用户再次表达同一件事。
    #[test]
    fn dedup_pool_ignores_expired_rows_but_keeps_permanent_and_live_ones() {
        let now = 1_000_000_i64;
        let emb = HashEmbedder.embed(CONTENT);
        let mut expired = mem("expired", CONTENT, &["situation"], now - 10 * 86_400);
        expired.expires_at = Some(now - 8 * 86_400);
        let mut live = mem("live", CONTENT, &["situation"], now - 3600);
        live.expires_at = Some(now + 3600);
        let permanent = mem("permanent", CONTENT, &["fact"], now - 86_400);

        assert!(find_dedup_hit(std::slice::from_ref(&expired), &emb, 0.95, now).is_none());
        let pool = [expired.clone(), live];
        assert_eq!(find_dedup_hit(&pool, &emb, 0.95, now).unwrap().id, "live");
        let pool = [expired, permanent];
        assert_eq!(
            find_dedup_hit(&pool, &emb, 0.95, now).unwrap().id,
            "permanent"
        );
    }

    /// 重复表达续期：命中有效期内的 situation → 过期时刻被推到 now+48h；
    /// 命中永不过期的 fact → 去重但不碰过期时刻；过期行不命中 → 不去重（新近况可写入）。
    #[test]
    fn repeated_situation_is_renewed_and_expired_one_does_not_block() {
        let conn = test_conn();
        let now = 2_000_000_i64;
        let emb = HashEmbedder.embed(CONTENT);

        let mut live = mem("live", CONTENT, &["situation"], now - 40 * 3600);
        live.expires_at = Some(now + 8 * 3600); // 还剩 8 小时
        crate::anima::repository::insert(&conn, &live).unwrap();
        assert!(dedup_or_renew(&conn, &[live], &emb, 0.95, "situation", now));
        assert_eq!(expires_of(&conn, "live"), Some(now + SITUATION_TTL_SECS));

        let fact = mem("fact", CONTENT, &["fact"], now - 86_400);
        crate::anima::repository::insert(&conn, &fact).unwrap();
        assert!(dedup_or_renew(&conn, &[fact], &emb, 0.95, "fact", now));
        assert_eq!(expires_of(&conn, "fact"), None);

        let mut old = mem("old", CONTENT, &["situation"], now - 10 * 86_400);
        old.expires_at = Some(now - 8 * 86_400);
        assert!(
            !dedup_or_renew(&conn, &[old], &emb, 0.95, "situation", now),
            "过期行不得挡住重复表达（应允许新增）"
        );
    }
}
