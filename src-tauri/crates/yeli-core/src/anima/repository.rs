//! L2 基础服务层 — Anima 记忆仓库
//! 职责: memories/associations 表 CRUD + 全量加载
//! 规则: R2.5.1, R3.4.1, R8.6.4

use std::collections::HashSet;

use rusqlite::{params, Connection};

use crate::anima::model::Memory;

pub fn insert(conn: &Connection, m: &Memory) -> Result<(), rusqlite::Error> {
    conn.execute(
        "INSERT INTO anima_memories (id, content, memory_type, embedding, valence, arousal,
            stability, importance, access_count, created_at, last_accessed, source,
            embedding_dim, embedding_model, tags, is_archived,
            base_stability, fatigue_at_write, fact_kind, confidence, provenance,
            supersedes_id, revision, is_revoked, subject, relation_id, expires_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
                 ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27)",
        params![
            m.id,
            m.content,
            m.memory_type.as_str(),
            crate::anima::embedder::to_blob(&m.embedding),
            m.valence,
            m.arousal,
            m.stability,
            m.importance,
            m.access_count,
            m.created_at,
            m.last_accessed,
            m.source,
            m.embedding_dim as i64,
            m.embedding_model,
            serde_json::to_string(&m.tags).unwrap_or_default(),
            m.is_archived as i64,
            // v1.5 接线：base_stability 列恒写未折扣的 raw base（docs/记忆系统.md 归档契约：
            // 衰减基准用永不折扣的 base_stability，杜绝NULL），m.base_stability 缺省时回退
            // m.stability（无疲劳路径构造的内存两者相等）；stability 列仍写折扣后值（decay 展示）
            m.base_stability.unwrap_or(m.stability),
            m.fatigue_at_write,
            m.fact_kind,
            m.confidence,
            m.provenance,
            m.supersedes_id,
            m.revision,
            m.is_revoked as i64,
            m.subject,
            m.relation_id,
            crate::anima::model::effective_expires_at(&m.tags, m.created_at, m.expires_at)
        ],
    )?;
    Ok(())
}

pub fn update_after_recall(conn: &Connection, m: &Memory) -> Result<(), rusqlite::Error> {
    conn.execute(
        "UPDATE anima_memories SET stability = ?1, base_stability = COALESCE(?5, stability),
         access_count = ?2, last_accessed = ?3 WHERE id = ?4",
        params![
            m.stability,
            m.access_count,
            m.last_accessed,
            m.id,
            m.base_stability
        ],
    )?;
    Ok(())
}

pub fn set_archived(conn: &Connection, id: &str, archived: bool) -> Result<(), rusqlite::Error> {
    conn.execute(
        "UPDATE anima_memories SET is_archived = ?1 WHERE id = ?2",
        params![archived as i64, id],
    )?;
    Ok(())
}

/// SELECT 列序：0 id, 1 content, 2 memory_type, 3 embedding, 4-15 旧标量,
/// 16 base_stability, 17 fatigue_at_write, 18 fact_kind, 19 confidence,
/// 20 provenance, 21 supersedes_id, 22 revision, 23 is_revoked, 24 subject, 25 relation_id,
/// 26 expires_at
const ACTIVE_COLS: &str = "id, content, memory_type, embedding, valence, arousal,
                stability, importance, access_count, created_at, last_accessed,
                source, embedding_dim, embedding_model, tags, is_archived,
                base_stability, fatigue_at_write, fact_kind, confidence, provenance,
                supersedes_id, revision, is_revoked, subject, relation_id, expires_at";

fn row_to_memory(row: &rusqlite::Row) -> rusqlite::Result<Memory> {
    let tags_str: String = row.get(14)?;
    let embedding_dim: usize = row.get(12)?;
    Ok(Memory {
        id: row.get(0)?,
        content: row.get(1)?,
        memory_type: crate::anima::model::MemoryType::parse_kind(&row.get::<_, String>(2)?),
        embedding: crate::anima::embedder::from_blob_len(&row.get::<_, Vec<u8>>(3)?, embedding_dim),
        valence: row.get(4)?,
        arousal: row.get(5)?,
        stability: row.get(6)?,
        importance: row.get(7)?,
        access_count: row.get(8)?,
        created_at: row.get(9)?,
        last_accessed: row.get(10)?,
        source: row.get(11)?,
        embedding_dim,
        embedding_model: row.get(13)?,
        tags: serde_json::from_str(&tags_str).unwrap_or_default(),
        is_archived: row.get::<_, i64>(15)? != 0,
        base_stability: row.get(16)?,
        fatigue_at_write: row.get(17)?,
        fact_kind: row.get(18)?,
        confidence: row.get(19)?,
        provenance: row.get(20)?,
        supersedes_id: row.get(21)?,
        revision: row.get(22)?,
        is_revoked: row.get::<_, i64>(23)? != 0,
        subject: row.get(24)?,
        relation_id: row.get(25)?,
        expires_at: row.get(26)?,
    })
}

pub fn load_all_active(conn: &Connection) -> Result<Vec<Memory>, rusqlite::Error> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {ACTIVE_COLS} FROM anima_memories WHERE is_archived = 0 AND is_revoked = 0"
    ))?;
    let rows = stmt.query_map([], row_to_memory)?;
    rows.collect()
}

/// 只加载指定 embedding_model 的活跃记忆（跨模型比较在 SQL 层拦截，R8.6.4）
pub fn load_all_active_model(
    conn: &Connection,
    model: &str,
) -> Result<Vec<Memory>, rusqlite::Error> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {ACTIVE_COLS} FROM anima_memories WHERE is_archived = 0 AND is_revoked = 0 AND embedding_model = ?1"
    ))?;
    let rows = stmt.query_map(params![model], row_to_memory)?;
    rows.collect()
}

/// 只加载指定 embedding_model 的**全部未撤销**记忆（**含归档**）—— 供 `AnnIndex::rebuild` 使用。
///
/// 2026-09-23（批 2）：ann 索引范围从"仅活跃"扩到"含归档"，使归档（潜意识）记忆能参与
/// 语义候选。与 `load_all_active_model` 的唯一差异就是去掉了 `is_archived = 0` 谓词。
/// ⚠️ 不要拿它替代召回装载：归档行是否放行由 `retrieval.rs` 的 `include_archived`
/// hard filter 决定，直接用它会让归档混进活跃集合。
pub fn load_all_model_unrevoked(
    conn: &Connection,
    model: &str,
) -> Result<Vec<Memory>, rusqlite::Error> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {ACTIVE_COLS} FROM anima_memories WHERE is_revoked = 0 AND embedding_model = ?1"
    ))?;
    let rows = stmt.query_map(params![model], row_to_memory)?;
    rows.collect()
}

/// 只加载指定 embedding_model 的**近期活跃**记忆（谓词 = 活跃 + 未撤销 + 模型 + 近因排序）。
///
/// 用途：v1.6 矛盾检测（L1）的候选池 —— `扩展规格` perf_budget 第 4 条要求
/// 「矛盾检测不能全扫：候选上限 200（复用同一谓词 + 模型过滤）」。
/// `embedding_model = ?` 是必需的：跨模型余弦无意义，R8.6.4 在 SQL 层拦掉。
/// ⚠️ 刻意**不改** `load_all_active_model` / `find_similar_memories` /
/// `merge_duplicate_memories`：它们服务既有去重/召回热路径，改谓词会牵动已上线行为。
///
/// （2026-09-23 D13/A-8：同族的 `load_recent_active` / `load_recent_archived` 已删除——
/// 它们是批 2「候选来源统一到 ann 四路并集」替换掉的**旧窗口式候选策略**遗迹，
/// 全工作区零生产调用方，留着会让人误以为"窗口式候选"仍在候选链上。）
pub fn load_recent_active_model(
    conn: &Connection,
    model: &str,
    limit: usize,
) -> Result<Vec<Memory>, rusqlite::Error> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {ACTIVE_COLS} FROM anima_memories
         WHERE is_archived = 0 AND is_revoked = 0 AND embedding_model = ?1
         ORDER BY last_accessed DESC
         LIMIT ?2"
    ))?;
    let rows = stmt.query_map(params![model, limit as i64], row_to_memory)?;
    rows.collect()
}

/// 加载指定 embedding_model 的活跃记忆 id 集合（仅 id 列，不含 embedding/content）。
/// 用于跨模型联想边过滤与起点归属校验（R8.6.4）——wander 等场景无需把每行 256 维向量
/// 捞进内存，只有 ≤ 漫步步数的路径节点才回查全量 Memory。
pub fn load_active_model_ids(
    conn: &Connection,
    model: &str,
) -> Result<HashSet<String>, rusqlite::Error> {
    let mut stmt = conn.prepare(
        "SELECT id FROM anima_memories WHERE is_archived = 0 AND is_revoked = 0 AND embedding_model = ?1",
    )?;
    let rows = stmt.query_map(params![model], |row| row.get::<_, String>(0))?;
    rows.collect()
}

/// 按 id 批量回查全量 Memory（wander 路径节点，数量 ≤ 漫步步数，可忽略不计）
pub fn load_memories_by_ids(
    conn: &Connection,
    ids: &[String],
) -> Result<Vec<Memory>, rusqlite::Error> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let placeholders: Vec<String> = (1..=ids.len()).map(|i| format!("?{i}")).collect();
    let sql = format!(
        "SELECT {ACTIVE_COLS} FROM anima_memories WHERE id IN ({})",
        placeholders.join(", ")
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(rusqlite::params_from_iter(ids.iter()), row_to_memory)?;
    rows.collect()
}

/// 按 id 回查单条全量 Memory（不过滤 active/revoked，供恢复/回写索引用）。
pub fn load_memory_by_id(conn: &Connection, id: &str) -> Result<Option<Memory>, rusqlite::Error> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {ACTIVE_COLS} FROM anima_memories WHERE id = ?1"
    ))?;
    let mut rows = stmt.query_map(params![id], row_to_memory)?;
    rows.next().transpose()
}

pub fn load_archived(conn: &Connection) -> Result<Vec<Memory>, rusqlite::Error> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {ACTIVE_COLS} FROM anima_memories WHERE is_archived = 1"
    ))?;
    let rows = stmt.query_map([], row_to_memory)?;
    rows.collect()
}

/// 写入心境日志。
///
/// **`OR REPLACE` 是刻意的**（2026-09-21 修复）：`ts` 是毫秒墙钟主键，同毫秒内的
/// 第二次写入在语义上本就无独立时间分辨率，普通 `INSERT` 会以 UNIQUE 冲突失败并
/// 丢弃该次记录（详见 `docs/mood_log主键冲突排查_20260921.md`）。改为 REPLACE 后，
/// 该毫秒保留最后（最新）一次心境状态——即该毫秒的末态，正是聚合方想要的语义。
/// 注意不要退化成 `OR IGNORE`：那会保留旧值而非末态，同样静默丢信息。
pub fn insert_mood_log(
    conn: &Connection,
    entry: &crate::anima::model::MoodLogEntry,
) -> Result<(), rusqlite::Error> {
    conn.execute(
        "INSERT OR REPLACE INTO anima_mood_log (ts, valence, arousal, trigger)
         VALUES (?1, ?2, ?3, ?4)",
        rusqlite::params![entry.ts, entry.valence, entry.arousal, entry.trigger],
    )?;
    Ok(())
}

/// mood_log 保留天数（原 persona 聚合窗口 30 天；persona 模块下线后由本模块自有）
const MOOD_LOG_RETENTION_DAYS: i64 = 30;
const MS_PER_DAY: i64 = 24 * 60 * 60 * 1000;

/// mood_log 保留期清理（docs/anima-design/执行结果.md 🟡 待办，2026-08-08 兑现）：
///
/// 防止表无限膨胀 + 配合 persona 30 天聚合窗口（窗口外数据对聚合无用）。两道裁剪：
/// 1. **时间裁剪**：删除 `now - TRAIT_WINDOW_DAYS * MS_PER_DAY`（30 天，毫秒）之前
///    的全部行 —— 与 persona.rs estimate_optimism/estimate_sensitivity 的
///    `WHERE ts >= cutoff` 窗口语义严格一致（常量同源复用）。
/// 2. **数量裁剪**：即使都在 30 天窗口内，也最多保留最新 MAX_MOOD_LOG_ROWS 条
///    （按 ts 主键倒序取第 MAX_MOOD_LOG_ROWS 条的 ts 为界，删除更早）——防极端高频
///    写入（如密集消息流）导致窗口内行数失控；聚合单次只读最新 MOOD_WINDOW=1000 条，
///    2000 的保留额度留有 2× 余量，不改变聚合结果。
///
/// 幂等：纯时间/序号裁剪，无状态、无副作用，重复调用安全（第二次通常删 0 行）。
/// 调用频率：由 `src-tauri/src/lib.rs` 的心境心跳循环每 30 分钟触发（原在梦境循环里顺带做，梦境下线后搬到这里）；失败仅 log::warn（best-effort，
/// R2.2.3 不静默吞错误，但清理不得影响主流程）。
pub fn prune_mood_log(conn: &Connection) -> Result<usize, rusqlite::Error> {
    let now_ms = crate::runtime::history::now_ms();
    let cutoff = now_ms - MOOD_LOG_RETENTION_DAYS * MS_PER_DAY;
    // ts 是主键 → 范围 DELETE 走索引扫描，非常量时间量级不慢。
    let time_deleted = conn.execute(
        "DELETE FROM anima_mood_log WHERE ts < ?1",
        rusqlite::params![cutoff],
    )?;
    let cap_deleted = conn.execute(
        "DELETE FROM anima_mood_log WHERE ts < (
             SELECT MIN(ts) FROM (
                 SELECT ts FROM anima_mood_log ORDER BY ts DESC LIMIT ?1
             )
         )",
        rusqlite::params![MAX_MOOD_LOG_ROWS as i64],
    )?;
    Ok(time_deleted + cap_deleted)
}

/// 窗口内 mood_log 最全保留条数（见 prune_mood_log 数量裁剪说明）
const MAX_MOOD_LOG_ROWS: usize = 2000;

/// 取一批待重嵌入记忆 (id, content) — embedding_model 与目标模型不同的行，按时间升序。
/// 只取 id/content，避免读旧向量浪费 IO（重嵌入不关心旧向量）。
pub fn load_stale_batch(
    conn: &Connection,
    target_model: &str,
    limit: usize,
) -> Result<Vec<(String, String)>, rusqlite::Error> {
    let mut stmt = conn.prepare(
        "SELECT id, content FROM anima_memories
         WHERE is_archived = 0 AND is_revoked = 0 AND embedding_model != ?1
         ORDER BY created_at ASC
         LIMIT ?2",
    )?;
    let rows = stmt.query_map(params![target_model, limit as i64], |row| {
        Ok((row.get(0)?, row.get(1)?))
    })?;
    rows.collect()
}

/// 统计待重嵌入记忆总数（用于进度 total）
pub fn count_stale(conn: &Connection, target_model: &str) -> Result<usize, rusqlite::Error> {
    conn.query_row(
        "SELECT COUNT(*) FROM anima_memories WHERE is_archived = 0 AND is_revoked = 0 AND embedding_model != ?1",
        params![target_model],
        |row| row.get(0),
    )
}

/// 查找与给定记忆相似的记忆（用于去重）。
/// 相似标准：embedding 余弦相似度 > 阈值 且 时间接近（<1小时）。
/// 返回相似记忆的 ID 列表（不含自己）。
pub fn find_similar_memories(
    conn: &Connection,
    target_id: &str,
    target_embedding: &[f32],
    target_created_at: i64,
    similarity_threshold: f32,
    time_window_secs: i64,
) -> Result<Vec<String>, rusqlite::Error> {
    let time_min = target_created_at - time_window_secs;
    let time_max = target_created_at + time_window_secs;

    let mut stmt = conn.prepare(
        "SELECT id, embedding, embedding_dim FROM anima_memories
         WHERE is_archived = 0 AND is_revoked = 0
           AND id != ?1
           AND created_at >= ?2 AND created_at <= ?3",
    )?;

    let mut similar_ids = Vec::new();
    let rows = stmt.query_map(params![target_id, time_min, time_max], |row| {
        let id: String = row.get(0)?;
        let embedding_blob: Vec<u8> = row.get(1)?;
        let dim: usize = row.get(2)?;
        Ok((id, embedding_blob, dim))
    })?;

    for (id, embedding_blob, dim) in rows.flatten() {
        let embedding = crate::anima::embedder::from_blob_len(&embedding_blob, dim);
        let similarity = crate::anima::embedder::cosine(target_embedding, &embedding);
        if similarity > similarity_threshold {
            similar_ids.push(id);
        }
    }

    Ok(similar_ids)
}

/// 合并相似记忆：保留 importance 更高的，删除其他的。
/// 返回被删除的记忆 ID 列表。
pub fn merge_duplicate_memories(
    conn: &Connection,
    memory_ids: &[String],
) -> Result<Vec<String>, rusqlite::Error> {
    if memory_ids.len() <= 1 {
        return Ok(Vec::new());
    }

    // 查找 importance 最高的记忆
    let placeholders: Vec<String> = (1..=memory_ids.len()).map(|i| format!("?{i}")).collect();
    let sql = format!(
        "SELECT id, importance FROM anima_memories WHERE id IN ({}) ORDER BY importance DESC LIMIT 1",
        placeholders.join(", ")
    );
    let mut stmt = conn.prepare(&sql)?;
    let keeper_id: String = stmt
        .query_row(rusqlite::params_from_iter(memory_ids.iter()), |row| {
            row.get(0)
        })?;

    // 删除其他记忆
    let mut deleted_ids = Vec::new();
    for id in memory_ids {
        if id != &keeper_id {
            conn.execute(
                "UPDATE anima_memories SET is_revoked = 1 WHERE id = ?1",
                params![id],
            )?;
            deleted_ids.push(id.clone());
        }
    }

    Ok(deleted_ids)
}

/// 重嵌入单条记忆：同时更新向量、维度、模型名（断点续跑天然幂等）
pub fn update_embedding(
    conn: &Connection,
    id: &str,
    embedding: &[f32],
    dim: usize,
    model: &str,
) -> Result<(), rusqlite::Error> {
    conn.execute(
        "UPDATE anima_memories
         SET embedding = ?1, embedding_dim = ?2, embedding_model = ?3
         WHERE id = ?4",
        params![
            crate::anima::embedder::to_blob(embedding),
            dim as i64,
            model,
            id
        ],
    )?;
    Ok(())
}

pub fn upsert_association(
    conn: &Connection,
    from_id: &str,
    to_id: &str,
    delta: f32,
) -> Result<(), rusqlite::Error> {
    conn.execute(
        "INSERT INTO anima_associations (from_id, to_id, strength) VALUES (?1, ?2, ?3)
         ON CONFLICT(from_id, to_id) DO UPDATE SET strength = MIN(1.0, strength + ?3)",
        params![from_id, to_id, delta],
    )?;
    Ok(())
}

/// Create top-3 association edges for a newly inserted memory.
/// Follows docs/记忆系统.md §第9步: cosine > assoc_threshold → strength = sim × 0.5
/// v1.1: 只对同 embedding_model 的记忆建边（跨模型比较视为未定义行为），阈值查表。
/// 2026-09-22：阈值可被 `anima.embedding.threshold_association` 覆盖（`ov` 由调用点
/// `ThresholdOverrides::resolve(app)` 解析）；未配置时与 `thresholds_for(model)` 逐位相等。
pub fn create_associations(
    conn: &Connection,
    mem_id: &str,
    emb: &[f32],
    model: &str,
    active_memories: &[Memory],
    ov: &crate::anima::embedder::ThresholdOverrides,
) {
    let assoc_threshold = crate::anima::embedder::thresholds_with_cfg(model, ov).association;
    let mut sims: Vec<(f32, &Memory)> = active_memories
        .iter()
        .filter(|m| m.id != mem_id && m.embedding_model == model)
        .map(|m| (crate::anima::embedder::cosine(emb, &m.embedding), m))
        .collect();
    sims.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    for (sim, neighbor) in sims.into_iter().take(3) {
        if sim > assoc_threshold {
            let _ = upsert_association(conn, mem_id, &neighbor.id, sim * 0.5);
        }
    }
}

/// 清除所有 Anima 数据：记忆、联想、心境日志、人格画像
pub fn delete_memory(conn: &Connection, id: &str) -> Result<(), rusqlite::Error> {
    conn.execute("DELETE FROM anima_memories WHERE id = ?1", params![id])?;
    Ok(())
}

pub fn neighbors(conn: &Connection, id: &str) -> Result<Vec<(String, f32)>, rusqlite::Error> {
    let mut stmt = conn.prepare(
        "SELECT to_id, strength FROM anima_associations WHERE from_id = ?1
         UNION SELECT from_id, strength FROM anima_associations WHERE to_id = ?1",
    )?;
    let rows = stmt.query_map(params![id], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, f32>(1)?))
    })?;
    rows.collect()
}

/// 清除所有 Anima 数据：记忆、联想、情绪日志、关系、审计 + 感知关怀五表 + spontaneous 状态
/// （梦境/人格/节律/多主体白名单等废表已由迁移 v22 DROP，不再有对应的 DELETE）
/// D1 P2-⑥：多条 DELETE 包进 BEGIN IMMEDIATE 事务——任一表删除失败整体回滚，
/// 避免半清除状态（关联表残留孤儿行 / 主表清空而外键子表仍引用）。
/// 2026-12-02：补 spontaneous_state（自发想念模块状态，非 anima_ 前缀）——此前
/// 漏在清单外，「清除所有记忆」后该表的后验学习状态原样留存，与用户预期不符。
///
/// 2026-12-03：同事务内推进「清除代际」（`lifecycle::clear_epoch`），让梦境/spontaneous 的旧快照在落库前失效。
pub fn clear_all(conn: &Connection) -> Result<(), rusqlite::Error> {
    crate::anima::db::with_immediate_tx(conn, |tx| {
        tx.execute_batch(
            "DELETE FROM anima_associations;
             DELETE FROM anima_mood_log;
             DELETE FROM anima_memories;
             DELETE FROM anima_audit_log;
             DELETE FROM anima_relations;
             -- v14 感知关怀四表（2026-09-14）：必须在此清单里，否则
             -- 「一键清除所有数据」（R66）会**静默漏掉**关怀素材正文
             -- （anima_deferred_care.payload
             --   含自然语言内容），以及决策审计里的 reason。
             -- ⚠️ 本清单是硬编码表名——新增 anima_* 表时**必须**同步此处。
             DELETE FROM anima_deferred_care;
             DELETE FROM anima_llm_budget;
             DELETE FROM anima_care_decisions;
             DELETE FROM anima_perception_stats;
             -- v15 关怀事件队列：行里是事件摘要（自然语言），也必须被一键清除
             DELETE FROM anima_care_queue;",
        )?;
        // spontaneous 模块状态（非 anima_ 前缀，表由 spontaneous.rs 自己的调用点懒建，
        // 首次调度 tick 前可能还不存在）：先 ensure_schema 再删，避免早于首次 tick
        // 清除时因「no such table」整条事务回滚；DELETE 与上面的批量 DELETE 同一
        // 事务，全成功或全回滚。
        crate::anima::spontaneous::ensure_schema(tx)?;
        tx.execute("DELETE FROM spontaneous_state;", [])?;
        crate::anima::lifecycle::bump_clear_epoch(tx)?;
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anima::db;
    use crate::anima::embedder::{Embedder, EmbedderKind, HashEmbedder};
    use crate::anima::model::{Memory, MemoryType};

    fn test_conn() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        db::init_tables(&conn).unwrap();
        conn
    }

    fn make_mem(id: &str, content: &str, model: &str, dim: usize, archived: bool) -> Memory {
        let now = crate::runtime::history::now_secs();
        let emb = if dim == 256 {
            HashEmbedder.embed(content)
        } else {
            let mut v = vec![0.5f32; dim];
            v[0] = 1.0;
            v
        };
        Memory {
            id: id.into(),
            content: content.into(),
            memory_type: MemoryType::Episodic,
            embedding: emb,
            embedding_dim: dim,
            embedding_model: model.into(),
            valence: 0.1,
            arousal: 0.3,
            stability: 1.0,
            importance: 0.5,
            access_count: 0,
            created_at: now,
            last_accessed: now,
            source: "test".into(),
            tags: vec![],
            is_archived: archived,
            base_stability: Some(1.0),
            fatigue_at_write: 0.0,
            fact_kind: "experienced".into(),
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

    #[test]
    fn test_load_all_active_model_filters_by_model() {
        let conn = test_conn();
        insert(&conn, &make_mem("h1", "哈希记忆一", "hash", 256, false)).unwrap();
        insert(&conn, &make_mem("h2", "哈希记忆二", "hash", 256, false)).unwrap();
        insert(
            &conn,
            &make_mem("b1", "语义记忆一", "bge-small-zh", 512, false),
        )
        .unwrap();
        insert(&conn, &make_mem("ha", "归档哈希", "hash", 256, true)).unwrap();

        let hash_rows = load_all_active_model(&conn, "hash").unwrap();
        assert_eq!(hash_rows.len(), 2, "hash 模型只应命中 2 条活跃");
        assert!(hash_rows.iter().all(|m| m.embedding_model == "hash"));
        assert!(hash_rows.iter().all(|m| !m.is_archived));

        let bge_rows = load_all_active_model(&conn, "bge-small-zh").unwrap();
        assert_eq!(bge_rows.len(), 1);
        assert_eq!(bge_rows[0].id, "b1");

        let gte_rows = load_all_active_model(&conn, "gte-small-zh").unwrap();
        assert!(gte_rows.is_empty());
    }

    #[test]
    fn test_load_active_model_ids_filters_model_and_archived() {
        let conn = test_conn();
        insert(&conn, &make_mem("h1", "哈希记忆一", "hash", 256, false)).unwrap();
        insert(&conn, &make_mem("h2", "哈希记忆二", "hash", 256, false)).unwrap();
        insert(
            &conn,
            &make_mem("b1", "语义记忆一", "bge-small-zh", 512, false),
        )
        .unwrap();
        insert(&conn, &make_mem("ha", "归档哈希", "hash", 256, true)).unwrap();

        let hash_ids = load_active_model_ids(&conn, "hash").unwrap();
        assert_eq!(hash_ids.len(), 2, "hash 模型只应命中 2 条活跃");
        assert!(hash_ids.contains("h1"));
        assert!(hash_ids.contains("h2"));
        assert!(!hash_ids.contains("ha"), "归档行不得计入");

        let bge_ids = load_active_model_ids(&conn, "bge-small-zh").unwrap();
        assert_eq!(bge_ids.len(), 1);
        assert!(bge_ids.contains("b1"));

        let gte_ids = load_active_model_ids(&conn, "gte-small-zh").unwrap();
        assert!(gte_ids.is_empty());
    }

    #[test]
    fn test_load_memories_by_ids_returns_full_rows() {
        let conn = test_conn();
        insert(&conn, &make_mem("h1", "哈希记忆一", "hash", 256, false)).unwrap();
        insert(&conn, &make_mem("h2", "哈希记忆二", "hash", 256, false)).unwrap();
        insert(
            &conn,
            &make_mem("b1", "语义记忆一", "bge-small-zh", 512, false),
        )
        .unwrap();

        // 空 id 列表 → 空结果
        let empty = load_memories_by_ids(&conn, &[]).unwrap();
        assert!(empty.is_empty());

        let rows = load_memories_by_ids(&conn, &["h2".into(), "b1".into(), "nope".into()]).unwrap();
        assert_eq!(rows.len(), 2, "不存在的 id 被跳过");
        let h2 = rows.iter().find(|m| m.id == "h2").expect("h2 命中");
        assert_eq!(h2.embedding.len(), 256);
        assert_eq!(h2.content, "哈希记忆二");
        let b1 = rows.iter().find(|m| m.id == "b1").expect("b1 命中");
        assert_eq!(b1.embedding.len(), 512);
        assert_eq!(b1.embedding_model, "bge-small-zh");
    }

    #[test]
    fn test_load_memory_by_id_includes_archived_and_revoked() {
        let conn = test_conn();
        insert(&conn, &make_mem("h1", "活跃记忆", "hash", 256, false)).unwrap();
        insert(&conn, &make_mem("ha", "归档记忆", "hash", 256, true)).unwrap();
        insert(&conn, &make_mem("hr", "撤销记忆", "hash", 256, false)).unwrap();
        set_archived(&conn, "hr", true).unwrap(); // 先归档再撤销不影响本体读取

        // 普通活跃行可读
        let m = load_memory_by_id(&conn, "h1").unwrap().expect("h1 命中");
        assert_eq!(m.content, "活跃记忆");
        // 归档行不过滤 —— 恢复/回写索引需要读到 is_archived=1 的行
        let ma = load_memory_by_id(&conn, "ha").unwrap().expect("ha 命中");
        assert!(ma.is_archived);
        // 不存在的 id → None
        assert!(load_memory_by_id(&conn, "nope").unwrap().is_none());
    }

    #[test]
    fn test_row_to_memory_reads_per_row_dimension() {
        let conn = test_conn();
        insert(&conn, &make_mem("h1", "哈希记忆", "hash", 256, false)).unwrap();
        insert(
            &conn,
            &make_mem("b1", "语义记忆", "bge-small-zh", 512, false),
        )
        .unwrap();

        let hash_rows = load_all_active_model(&conn, "hash").unwrap();
        assert_eq!(hash_rows[0].embedding.len(), 256);
        assert_eq!(hash_rows[0].embedding_dim, 256);

        let bge_rows = load_all_active_model(&conn, "bge-small-zh").unwrap();
        assert_eq!(bge_rows[0].embedding.len(), 512);
        assert_eq!(bge_rows[0].embedding_dim, 512);
    }

    #[test]
    fn test_insert_roundtrip_model_columns() {
        let conn = test_conn();
        let mem = make_mem("r1", "往返测试", "bge-small-zh", 512, false);
        insert(&conn, &mem).unwrap();

        let rows = load_all_active_model(&conn, "bge-small-zh").unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].embedding_model, "bge-small-zh");
        assert_eq!(rows[0].embedding_dim, 512);
        assert_eq!(rows[0].content, "往返测试");
    }

    #[test]
    fn test_create_associations_skips_other_model() {
        let conn = test_conn();
        // 同模型完全相同的文本（余弦 1.0，必然过阈值）
        insert(&conn, &make_mem("h1", "我喜欢吃苹果", "hash", 256, false)).unwrap();
        // 异模型完全相同的文本
        insert(
            &conn,
            &make_mem("b1", "我喜欢吃苹果", "bge-small-zh", 512, false),
        )
        .unwrap();

        let new_mem = make_mem("new", "我喜欢吃苹果", "hash", 256, false);
        insert(&conn, &new_mem).unwrap();
        let all = load_all_active_model(&conn, "hash").unwrap();
        create_associations(
            &conn,
            &new_mem.id,
            &new_mem.embedding,
            "hash",
            &all,
            &crate::anima::embedder::ThresholdOverrides::default(),
        );

        let edges = neighbors(&conn, &new_mem.id).unwrap();
        assert_eq!(edges.len(), 1, "异模型记忆不得建立联想边");
        assert_eq!(edges[0].0, "h1");
    }

    #[test]
    fn test_create_associations_uses_threshold_from_table() {
        let conn = test_conn();
        // 语义模型阈值更高（0.55），弱相似应被拦下
        insert(
            &conn,
            &make_mem("b1", "我喜欢吃苹果", "bge-small-zh", 512, false),
        )
        .unwrap();

        // 构造与 b1 余弦为 -1.0 的新记忆（向量取反），必然低于 0.55
        let mut new_mem = make_mem("new", "今天天气不错", "bge-small-zh", 512, false);
        let b1_vec = load_all_active_model(&conn, "bge-small-zh").unwrap()[0]
            .embedding
            .clone();
        new_mem.embedding = b1_vec.iter().map(|x| -x).collect();
        insert(&conn, &new_mem).unwrap();
        let all = load_all_active_model(&conn, "bge-small-zh").unwrap();
        create_associations(
            &conn,
            &new_mem.id,
            &new_mem.embedding,
            "bge-small-zh",
            &all,
            &crate::anima::embedder::ThresholdOverrides::default(),
        );

        let edges = neighbors(&conn, &new_mem.id).unwrap();
        assert!(edges.is_empty(), "余弦低于 assoc 阈值不得建边");
    }

    #[test]
    fn test_embedder_kind_str_roundtrip() {
        assert_eq!(
            EmbedderKind::parse_kind("bge-small-zh"),
            EmbedderKind::BgeSmallZh
        );
        assert_eq!(EmbedderKind::BgeSmallZh.as_str(), "bge-small-zh");
    }

    fn insert_mood_at(conn: &Connection, ts: i64) {
        conn.execute(
            "INSERT INTO anima_mood_log (ts, valence, arousal, trigger) VALUES (?1, 0.5, 0.3, 'test')",
            rusqlite::params![ts],
        )
        .unwrap();
    }

    fn mood_count(conn: &Connection) -> i64 {
        conn.query_row("SELECT COUNT(*) FROM anima_mood_log", [], |r| r.get(0))
            .unwrap()
    }

    /// 保留期清理：40 天前行（窗口外）被删，5 天前/今天的行保留（窗口内）。
    #[test]
    fn test_prune_mood_log_removes_local_window_keeps_window() {
        let conn = test_conn();
        let now_ms = crate::runtime::history::now_ms();
        let day_ms = MS_PER_DAY;
        insert_mood_at(&conn, now_ms - 40 * day_ms); // 浏览器外
        insert_mood_at(&conn, now_ms - 5 * day_ms); // 窗口中
        insert_mood_at(&conn, now_ms); // 今天
        assert_eq!(mood_count(&conn), 3);

        let deleted = prune_mood_log(&conn).unwrap();
        assert_eq!(deleted, 1, "只应删 40 天前那 1 条");
        assert_eq!(mood_count(&conn), 2, "窗口内行必须保留");
        // 剩余 ts 都在 cutoff 内
        let min_ts: i64 = conn
            .query_row("SELECT MIN(ts) FROM anima_mood_log", [], |r| r.get(0))
            .unwrap();
        assert!(
            min_ts >= now_ms - MOOD_LOG_RETENTION_DAYS * day_ms,
            "MIN(ts) 不得早于 30 天窗口"
        );
    }

    /// 幂等：无符合条件行时第二次调用删 0 行、无副作用。
    #[test]
    fn test_prune_mood_log_idempotent() {
        let conn = test_conn();
        let now_ms = crate::runtime::history::now_ms();
        insert_mood_at(&conn, now_ms - 40 * MS_PER_DAY);
        insert_mood_at(&conn, now_ms);

        let first = prune_mood_log(&conn).unwrap();
        assert_eq!(first, 1);
        let second = prune_mood_log(&conn).unwrap();
        assert_eq!(second, 0, "重复调用必须幂等（无行可删）");
        assert_eq!(mood_count(&conn), 1);
    }

    /// 数量裁剪：30 天窗口内极高频写入（超 MAX_MOOD_LOG_ROWS=2000）时，
    /// prune 后最多保留 MAX_MOOD_LOG_ROWS 条（聚合单次只读 1000 条，2× 余量）。
    #[test]
    fn test_prune_mood_log_caps_total_within_window() {
        let conn = test_conn();
        let now_ms = crate::runtime::history::now_ms();
        // 2500 条紧邻 now（ts 唯一，主键自增错开）——都在 30 天窗口内
        let span = 2500i64;
        for i in 0..span {
            insert_mood_at(&conn, now_ms - span + i);
        }
        assert_eq!(mood_count(&conn), span);

        let deleted = prune_mood_log(&conn).unwrap();
        assert_eq!(
            deleted,
            (span - MAX_MOOD_LOG_ROWS as i64) as usize,
            "应裁剪掉超过上限的 {} 条",
            span - MAX_MOOD_LOG_ROWS as i64
        );
        assert!(
            mood_count(&conn) <= MAX_MOOD_LOG_ROWS as i64,
            "窗口内行数不得超过上限"
        );
    }

    #[test]
    fn test_find_similar_memories_by_cosine_similarity() {
        let conn = test_conn();
        let now = crate::runtime::history::now_secs();

        // 创建三条记忆，embedding 相似度不同
        let mut mem1 = make_mem("m1", "今天天气很好", "test", 4, false);
        mem1.embedding = vec![1.0, 0.0, 0.0, 0.0];
        mem1.created_at = now;
        insert(&conn, &mem1).unwrap();

        let mut mem2 = make_mem("m2", "今天天气不错", "test", 4, false);
        mem2.embedding = vec![0.98, 0.15, 0.0, 0.0]; // 与 m1 余弦相似度 ~0.988
        mem2.created_at = now + 10;
        insert(&conn, &mem2).unwrap();

        let mut mem3 = make_mem("m3", "明天去爬山", "test", 4, false);
        mem3.embedding = vec![0.0, 1.0, 0.0, 0.0]; // 与 m1 余弦相似度 0.0
        mem3.created_at = now + 20;
        insert(&conn, &mem3).unwrap();

        // 查找与 m1 相似的记忆（阈值 0.95）
        let similar =
            find_similar_memories(&conn, "m1", &mem1.embedding, mem1.created_at, 0.95, 3600)
                .unwrap();

        assert_eq!(similar.len(), 1, "应找到 1 条相似记忆");
        assert_eq!(similar[0], "m2", "m2 与 m1 相似度超过 0.95");

        // 提高阈值到 0.99，应找不到
        let similar_strict =
            find_similar_memories(&conn, "m1", &mem1.embedding, mem1.created_at, 0.99, 3600)
                .unwrap();
        assert!(similar_strict.is_empty(), "阈值 0.99 时不应找到相似记忆");
    }

    #[test]
    fn test_find_similar_memories_respects_time_window() {
        let conn = test_conn();
        let now = crate::runtime::history::now_secs();

        // 创建两条相似记忆，但时间差距较大
        let mut mem1 = make_mem("m1", "测试内容", "test", 4, false);
        mem1.embedding = vec![1.0, 0.0, 0.0, 0.0];
        mem1.created_at = now;
        insert(&conn, &mem1).unwrap();

        let mut mem2 = make_mem("m2", "测试内容", "test", 4, false);
        mem2.embedding = vec![0.99, 0.1, 0.0, 0.0]; // 高度相似
        mem2.created_at = now + 7200; // 2 小时后
        insert(&conn, &mem2).unwrap();

        // 时间窗口 1 小时：不应找到
        let similar =
            find_similar_memories(&conn, "m1", &mem1.embedding, mem1.created_at, 0.95, 3600)
                .unwrap();
        assert!(similar.is_empty(), "时间窗口外的记忆应被过滤");

        // 时间窗口 3 小时：应找到
        let similar_wide =
            find_similar_memories(&conn, "m1", &mem1.embedding, mem1.created_at, 0.95, 10800)
                .unwrap();
        assert_eq!(similar_wide.len(), 1, "扩大时间窗口后应找到");
        assert_eq!(similar_wide[0], "m2");
    }

    #[test]
    fn test_merge_duplicate_memories_keeps_first_deletes_rest() {
        let conn = test_conn();

        // 创建三条重复记忆
        insert(&conn, &make_mem("m1", "重复内容A", "test", 4, false)).unwrap();
        insert(&conn, &make_mem("m2", "重复内容B", "test", 4, false)).unwrap();
        insert(&conn, &make_mem("m3", "重复内容C", "test", 4, false)).unwrap();

        let ids = vec!["m1".to_string(), "m2".to_string(), "m3".to_string()];
        let deleted = merge_duplicate_memories(&conn, &ids).unwrap();

        assert_eq!(deleted.len(), 2, "应删除 2 条记忆（保留第一条）");
        assert!(deleted.contains(&"m2".to_string()));
        assert!(deleted.contains(&"m3".to_string()));

        // 验证 m1 保留，m2 和 m3 已删除
        let remaining: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM anima_memories WHERE id = 'm1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(remaining, 1, "m1 应保留");

        let deleted_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM anima_memories WHERE id IN ('m2', 'm3') AND is_revoked = 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(deleted_count, 2, "m2 和 m3 应被软删除（is_revoked=1）");
    }

    #[test]
    fn test_merge_duplicate_memories_empty_list() {
        let conn = test_conn();
        let deleted = merge_duplicate_memories(&conn, &[]).unwrap();
        assert!(deleted.is_empty(), "空列表应返回空删除列表");
    }

    #[test]
    fn test_merge_duplicate_memories_single_item() {
        let conn = test_conn();
        insert(&conn, &make_mem("m1", "单条记忆", "test", 4, false)).unwrap();

        let deleted = merge_duplicate_memories(&conn, &["m1".to_string()]).unwrap();
        assert!(deleted.is_empty(), "单条记忆不应删除");

        let remaining: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM anima_memories WHERE id = 'm1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(remaining, 1, "记忆应保留");
    }
}
