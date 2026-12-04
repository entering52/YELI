//! 核心画像常驻块（Core Profile）：用户极稳定的信息（姓名、称呼、职业、长期沟通偏好）。
//!
//! 设计要点（docs/重点anima.md 阶段三）：
//! - **只靠 `anima_memories.is_pinned` 一列**（迁移 v21），不新建表；清除全部时随行一起消失。
//! - **注入在稳定前缀**（`runtime/turn.rs`：人设/运行准则之后、历史之前），所以块内容必须**逐字节稳定**：
//!   选取与排序只看 `importance DESC, created_at DESC, id ASC`——这三列写入后不变；**不**看
//!   `last_accessed` / `access_count` / `stability`（每次召回都会被强化改写，用它们排序会让缓存前缀每轮失效）。
//!   块里也不带日期、不带「感觉」等随时间变化的文本。
//! - **硬字数上限** [`CORE_PROFILE_MAX_CHARS`]（含标题）：按上述顺序贪心装入，装不下就停（低优先级不会越过高优先级）。
//! - **置顶入口受限**：只有用户显式（`RememberInput.pinned = Some(true)`）或 `memory_write` 工具传 `pinned: true`
//!   才会置顶；`turn_persist` 自动抽取直接走 `repository::insert`（该 INSERT 不含 `is_pinned` 列，恒为默认 0），
//!   永远不置顶——自动抽取频繁改动会破坏 KV 缓存。
//! - **召回去重**：已进入常驻块的条目，不再经普通自动召回（`## 相关长期记忆`）重复注入同一轮。

use rusqlite::{params, Connection};

use crate::anima::model::RecalledMemory;

/// 核心画像块总字符数上限（含标题行）。
pub const CORE_PROFILE_MAX_CHARS: usize = 1200;
/// 单条置顶内容的字符数上限：置顶只用于「极稳定的短信息」，长内容走普通记忆。
pub const PINNED_ITEM_MAX_CHARS: usize = 200;
/// 块标题。
pub const CORE_PROFILE_TITLE: &str = "## 关于用户（核心画像）";

/// 一次选取的结果：渲染后的块文本 + 实际装入块的记忆 id（供召回去重）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Selection {
    /// 空串 = 没有可注入的置顶条目（调用方不应注入任何消息）。
    pub block: String,
    pub ids: Vec<String>,
}

/// 置顶 / 取消置顶。已撤销的行不可置顶。返回是否真的改了一行。
pub fn set_pinned(conn: &Connection, id: &str, pinned: bool) -> rusqlite::Result<bool> {
    let n = conn.execute(
        "UPDATE anima_memories SET is_pinned = ?2 WHERE id = ?1 AND is_revoked = 0",
        params![id, i64::from(pinned)],
    )?;
    Ok(n > 0)
}

/// `anima_remember` 的置顶落点：去重合并后，置顶应落在**幸存**的行上（新记忆被合并撤销时是旧行）。
pub fn survivors(all_ids: &[String], deleted: &[String]) -> Vec<String> {
    all_ids
        .iter()
        .filter(|i| !deleted.contains(i))
        .cloned()
        .collect()
}

/// 仅当调用方显式要求 `pinned = Some(true)` 时置顶 `targets`；失败只记 warn，不影响记忆写入本身。
pub fn apply_pin(conn: &Connection, requested: Option<bool>, targets: &[String]) {
    if requested != Some(true) {
        return;
    }
    for id in targets {
        if let Err(e) = set_pinned(conn, id, true) {
            tracing::warn!("[anima] 置顶失败 {id}: {e}");
        }
    }
}

/// 一行：折叠内部空白/换行成单行；过长截断。
/// `当前时间` 是 Anthropic 路径判定「动态 system 块」的标记（`is_dynamic_system_block`）——
/// 用户画像里若恰好出现这四个字，整块会被误判成动态块、被挪出稳定前缀，所以这里把它拆开。
fn render_line(content: &str, max_chars: usize) -> String {
    let flat = content.split_whitespace().collect::<Vec<_>>().join(" ");
    let flat = flat.replace("当前时间", "当前 时间");
    let body: String = if flat.chars().count() > max_chars {
        let mut s: String = flat.chars().take(max_chars.saturating_sub(1)).collect();
        s.push('…');
        s
    } else {
        flat
    };
    format!("- {body}")
}

/// 从库里选出应常驻的置顶条目并渲染（纯读，确定性）。
///
/// 只收：置顶、未撤销、未归档、owner 主体、未过期。读取失败视为「没有」（降级为不注入，绝不阻塞对话）。
pub fn select(conn: &Connection, now: i64) -> Selection {
    let rows: Vec<(String, String)> = (|| -> rusqlite::Result<Vec<(String, String)>> {
        let mut stmt = conn.prepare(
            "SELECT id, content FROM anima_memories
              WHERE is_pinned = 1 AND is_revoked = 0 AND is_archived = 0
                AND subject = 'owner' AND (expires_at IS NULL OR expires_at > ?1)
              ORDER BY importance DESC, created_at DESC, id ASC",
        )?;
        let rows = stmt
            .query_map(params![now], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })()
    .unwrap_or_else(|e| {
        tracing::warn!("[anima] 核心画像读取失败，本轮不注入: {e}");
        Vec::new()
    });
    render(&rows)
}

/// 贪心装入并截断；与数据库无关，便于单测。
fn render(rows: &[(String, String)]) -> Selection {
    let mut block = String::from(CORE_PROFILE_TITLE);
    let mut used = block.chars().count();
    let mut ids = Vec::new();
    for (id, content) in rows {
        if content.trim().is_empty() {
            continue;
        }
        let line = render_line(content, PINNED_ITEM_MAX_CHARS);
        let need = 1 + line.chars().count(); // 换行 + 行
        if used + need <= CORE_PROFILE_MAX_CHARS {
            block.push('\n');
            block.push_str(&line);
            used += need;
            ids.push(id.clone());
            continue;
        }
        // 装不下：只有「一条都没装进去」时才截断首条填满剩余空间；否则到此为止，保持优先级顺序。
        let room = CORE_PROFILE_MAX_CHARS.saturating_sub(used + 1);
        if ids.is_empty() && room > 8 {
            block.push('\n');
            block.push_str(&render_line(content, room.saturating_sub(2)));
            ids.push(id.clone());
        }
        break;
    }
    if ids.is_empty() {
        return Selection::default();
    }
    Selection { block, ids }
}

/// 取当前回合的核心画像选取（`AnimaState` 未就绪 / 无置顶 = 空选取）。
pub fn load_selection<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> Selection {
    use tauri::Manager;
    let Some(state) = app.try_state::<crate::anima::commands::AnimaState>() else {
        return Selection::default();
    };
    let now = crate::runtime::history::now_secs();
    let guard = state.conn.lock();
    select(&guard, now)
}

/// 自动召回的注入前筛选：先走原有的注入闸（痕量 / 低置信推断），再剔除已在核心画像块里的条目。
pub fn injectable<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    recalled: Vec<RecalledMemory>,
    cfg: &crate::anima::immune::ConfidenceConfig,
) -> Vec<RecalledMemory> {
    let kept = crate::ai_chat::stream::filter_injectable_memories(recalled, cfg);
    exclude_ids(kept, &load_selection(app).ids)
}

/// 剔除指定 id（保序）。
pub fn exclude_ids(recalled: Vec<RecalledMemory>, ids: &[String]) -> Vec<RecalledMemory> {
    if ids.is_empty() {
        return recalled;
    }
    recalled
        .into_iter()
        .filter(|r| !ids.contains(&r.memory.id))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anima::embedder::{Embedder, HashEmbedder};
    use crate::anima::model::{Memory, MemoryType};

    fn test_conn() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
        crate::anima::db::init_tables(&conn).unwrap();
        conn
    }

    fn mem(id: &str, content: &str, importance: f32, created_at: i64) -> Memory {
        Memory {
            id: id.into(),
            content: content.into(),
            memory_type: MemoryType::Semantic,
            embedding: HashEmbedder.embed(content),
            embedding_dim: 256,
            embedding_model: "hash".into(),
            valence: 0.0,
            arousal: 0.3,
            stability: 1.0,
            importance,
            access_count: 0,
            created_at,
            last_accessed: created_at,
            source: "test".into(),
            tags: vec![],
            is_archived: false,
            base_stability: Some(1.0),
            fatigue_at_write: 0.0,
            fact_kind: "experienced".into(),
            confidence: 0.9,
            provenance: "[]".into(),
            supersedes_id: None,
            revision: 1,
            is_revoked: false,
            subject: "owner".into(),
            relation_id: None,
            expires_at: None,
        }
    }

    fn put(conn: &Connection, id: &str, content: &str, importance: f32, created: i64, pin: bool) {
        crate::anima::repository::insert(conn, &mem(id, content, importance, created)).unwrap();
        if pin {
            assert!(set_pinned(conn, id, true).unwrap());
        }
    }

    #[test]
    fn empty_when_nothing_pinned() {
        let conn = test_conn();
        put(&conn, "a", "用户叫小李", 0.9, 100, false);
        assert_eq!(select(&conn, 1_000), Selection::default());
    }

    #[test]
    fn block_has_title_and_orders_by_importance_then_recency() {
        let conn = test_conn();
        put(&conn, "low", "喜欢简洁的回答", 0.4, 300, true);
        put(&conn, "hi", "名字：小李", 0.9, 100, true);
        put(&conn, "mid_new", "职业：程序员", 0.6, 200, true);
        put(&conn, "mid_old", "称呼：李哥", 0.6, 150, true);
        let sel = select(&conn, 1_000);
        assert!(sel.block.starts_with(CORE_PROFILE_TITLE));
        assert_eq!(sel.ids, vec!["hi", "mid_new", "mid_old", "low"]);
        let lines: Vec<&str> = sel.block.lines().collect();
        assert_eq!(lines[1], "- 名字：小李");
        assert_eq!(lines[4], "- 喜欢简洁的回答");
    }

    #[test]
    fn excludes_revoked_archived_expired_and_other_subjects() {
        let conn = test_conn();
        put(&conn, "ok", "名字：小李", 0.9, 100, true);
        put(&conn, "revoked", "已撤销", 0.9, 100, true);
        put(&conn, "archived", "已归档", 0.9, 100, true);
        put(&conn, "expired", "已过期", 0.9, 100, true);
        put(&conn, "other", "别人的事", 0.9, 100, true);
        conn.execute(
            "UPDATE anima_memories SET is_revoked=1 WHERE id='revoked'",
            [],
        )
        .unwrap();
        conn.execute(
            "UPDATE anima_memories SET is_archived=1 WHERE id='archived'",
            [],
        )
        .unwrap();
        conn.execute(
            "UPDATE anima_memories SET expires_at=500 WHERE id='expired'",
            [],
        )
        .unwrap();
        conn.execute(
            "UPDATE anima_memories SET subject='qq:B' WHERE id='other'",
            [],
        )
        .unwrap();
        assert_eq!(select(&conn, 1_000).ids, vec!["ok"]);
    }

    /// 硬字数上限：含标题 ≤ 1200 字符；高优先级在、低优先级被截掉，且不越过高优先级去塞低优先级。
    #[test]
    fn block_is_hard_capped_and_keeps_priority_order() {
        let conn = test_conn();
        // 每条 100 字内容 → 行长 102 + 换行 = 103；标题 12 字。30 条远超上限。
        for i in 0..30 {
            let content = format!("{i:02}{}", "字".repeat(98));
            put(
                &conn,
                &format!("m{i:02}"),
                &content,
                0.99 - i as f32 * 0.01,
                100,
                true,
            );
        }
        let sel = select(&conn, 1_000);
        let n = sel.block.chars().count();
        assert!(n <= CORE_PROFILE_MAX_CHARS, "块长 {n} 超过硬上限");
        assert!(n > CORE_PROFILE_MAX_CHARS - 110, "应尽量用满预算，实际 {n}");
        assert_eq!(sel.ids.first().map(String::as_str), Some("m00"));
        assert!(
            !sel.ids.contains(&"m29".to_string()),
            "最低优先级必须被截断"
        );
        // 装入的是前缀：id 序列严格是 m00.. 的连续前缀（不跳跃）
        for (i, id) in sel.ids.iter().enumerate() {
            assert_eq!(id, &format!("m{i:02}"));
        }
    }

    /// 单条内容超过单条上限 → 以省略号截断；多行折叠成单行。
    #[test]
    fn long_and_multiline_items_are_flattened_and_truncated() {
        let conn = test_conn();
        let long = format!("第一行\n第二行 {}", "长".repeat(400));
        put(&conn, "long", &long, 0.9, 100, true);
        let sel = select(&conn, 1_000);
        assert_eq!(sel.block.lines().count(), 2, "多行内容必须折叠成一行");
        let line = sel.block.lines().nth(1).unwrap();
        assert!(line.starts_with("- 第一行 第二行 "));
        assert!(line.ends_with('…'));
        assert!(line.chars().count() <= PINNED_ITEM_MAX_CHARS + 2);
    }

    #[test]
    fn dynamic_marker_in_content_is_defused() {
        let conn = test_conn();
        put(&conn, "x", "他常问当前时间", 0.9, 100, true);
        let sel = select(&conn, 1_000);
        assert!(!sel.block.contains("当前时间"));
        assert!(!crate::ai_chat::anthropic_body::is_dynamic_system_block(
            &sel.block
        ));
    }

    /// 缓存稳定性：召回强化（last_accessed / access_count / stability 被改写）不得改变块字节。
    #[test]
    fn block_bytes_do_not_change_when_memories_are_recalled() {
        let conn = test_conn();
        put(&conn, "a", "名字：小李", 0.9, 100, true);
        put(&conn, "b", "称呼：李哥", 0.8, 200, true);
        let before = select(&conn, 1_000);
        conn.execute(
            "UPDATE anima_memories SET last_accessed = 999, access_count = 7, stability = 9.5",
            [],
        )
        .unwrap();
        let after = select(&conn, 2_000);
        assert_eq!(before.block, after.block);
        assert_eq!(select(&conn, 1_000), before, "确定性：同输入同输出");
    }

    #[test]
    fn set_pinned_toggles_and_rejects_revoked() {
        let conn = test_conn();
        put(&conn, "a", "名字：小李", 0.9, 100, false);
        assert!(set_pinned(&conn, "a", true).unwrap());
        assert_eq!(select(&conn, 1_000).ids, vec!["a"]);
        assert!(set_pinned(&conn, "a", false).unwrap());
        assert!(select(&conn, 1_000).ids.is_empty());
        conn.execute("UPDATE anima_memories SET is_revoked=1 WHERE id='a'", [])
            .unwrap();
        assert!(!set_pinned(&conn, "a", true).unwrap(), "已撤销的行不可置顶");
        assert!(!set_pinned(&conn, "nope", true).unwrap());
    }

    /// 只有显式 `Some(true)` 才置顶；None / Some(false) 一律不动（自动抽取走 None）。
    #[test]
    fn apply_pin_only_on_explicit_true() {
        let conn = test_conn();
        put(&conn, "a", "名字：小李", 0.9, 100, false);
        let t = vec!["a".to_string()];
        apply_pin(&conn, None, &t);
        apply_pin(&conn, Some(false), &t);
        assert!(select(&conn, 1_000).ids.is_empty());
        apply_pin(&conn, Some(true), &t);
        assert_eq!(select(&conn, 1_000).ids, vec!["a"]);
    }

    #[test]
    fn survivors_excludes_merged_away_rows() {
        let all = vec!["new".to_string(), "old".to_string()];
        assert_eq!(survivors(&all, &["new".to_string()]), vec!["old"]);
        assert_eq!(survivors(&all, &[]), vec!["new", "old"]);
    }

    fn recalled(id: &str, content: &str) -> RecalledMemory {
        RecalledMemory {
            memory: mem(id, content, 0.5, 100),
            retention: 1.0,
            relevance: 1.0,
            final_score: 1.0,
            feeling: "平静".into(),
        }
    }

    /// 召回去重：已在常驻块里的条目从自动召回中剔除，其余保序保留。
    #[test]
    fn exclude_ids_dedups_pinned_from_recall() {
        let items = vec![
            recalled("a", "名字：小李"),
            recalled("b", "喜欢咖啡"),
            recalled("c", "在写 Rust"),
        ];
        let kept = exclude_ids(items, &["a".to_string()]);
        let ids: Vec<&str> = kept.iter().map(|r| r.memory.id.as_str()).collect();
        assert_eq!(ids, vec!["b", "c"]);
        assert_eq!(exclude_ids(vec![recalled("z", "x")], &[]).len(), 1);
    }

    /// 端到端：置顶条目被选入常驻块后，同一条从召回结果里被剔除；被截断出块的置顶条目**不**被剔除
    /// （否则它既不在块里、也不在召回里，等于凭空消失）。
    #[test]
    fn truncated_out_pinned_items_stay_recallable() {
        let conn = test_conn();
        for i in 0..30 {
            let content = format!("{i:02}{}", "字".repeat(98));
            put(
                &conn,
                &format!("m{i:02}"),
                &content,
                0.99 - i as f32 * 0.01,
                100,
                true,
            );
        }
        let sel = select(&conn, 1_000);
        let items = vec![recalled("m00", "x"), recalled("m29", "y")];
        let kept = exclude_ids(items, &sel.ids);
        let ids: Vec<&str> = kept.iter().map(|r| r.memory.id.as_str()).collect();
        assert_eq!(ids, vec!["m29"]);
    }
}
