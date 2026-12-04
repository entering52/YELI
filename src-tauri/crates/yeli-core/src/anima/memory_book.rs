//! 记忆册（管理面）+ 对话内「忘掉 / 更正」的共用内核（PRD_个人助理_v1 §7.2）。
//!
//! 前端「记忆册」视图（列表 / 置顶 / 更正 / 删除）与聊天里的 `memory_write` 工具（`action=forget|correct`）
//! 走**同一套**函数，所以「在对话里说忘掉」与「在记忆册里点删除」语义逐位一致：
//! - **忘掉 = 软撤销**（`is_revoked = 1`，立刻移出召回与向量索引；记 `anima_audit_log`；可在「已撤销」里恢复）。
//!   整条修订链上仍有效的版本一并撤销，否则旧版（被 `superseded_decay` 降权的那一行）会在新版被忘掉后重新成为最新版而回到召回里。
//! - **更正 = 走 `supersedes_id` 版本链新增一行**，旧版**不物理删除**，但同事务内软撤销（用户明确说它是错的，
//!   不能再与新版同时被召回）。新版：`tags += user_correction`、`fact_kind = reported`、`confidence = 1.0`、
//!   `importance ≥ 0.9`（最高权重）；旧版若置顶则置顶转移给新版（内容 ≤ 单条上限时）。
//! - **置顶**受核心画像上限约束（见 `core_profile`）：单条 > 200 字拒绝；块满（1200 字符）时置顶成功但标注「未进入画像」。
//!
//! 用户可见的校验失败（过长/为空/找不到）一律走**成功返回的 `status` 字段**，不走 `Err`：
//! `ErrorPayload` 在 IPC 边界被脱敏成通用文案（R2.2.3），前端读不到具体原因。
//!
//! 不动的东西：永久授权、工具审批、配置、运行准则都**不在** `anima_memories` 里，本模块在结构上就够不到它们。

use std::collections::HashSet;
use std::sync::Arc;

use parking_lot::RwLock;
use rusqlite::{params, params_from_iter, types::ToSql, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};
use ts_rs::TS;

use crate::anima::ann::AnnIndex;
use crate::anima::commands::{anima_state, to_payload};
use crate::anima::core_profile::{self, PINNED_ITEM_MAX_CHARS};
use crate::anima::embedder::{Embedder, ResolvedEmbedder};
use crate::anima::model::Memory;
use crate::chat_index::escape_like;
use crate::error::{AppError, ErrorPayload};
use crate::events::{
    MemoryRevisedPayload, MemoryRevokedPayload, EVENT_ANIMA_MEMORY_REVISED,
    EVENT_ANIMA_MEMORY_REVOKED,
};

/// 用户更正产生的新版本标签（记忆册据此显示「已更正」）。
pub const CORRECTION_TAG: &str = "user_correction";
/// 更正后新版的重要度下限（最高权重档）。
pub const CORRECTION_IMPORTANCE_FLOOR: f32 = 0.9;
/// 更正内容字符上限。
pub const MAX_CONTENT_CHARS: usize = 2000;
const DEFAULT_PAGE: i64 = 50;
const MAX_PAGE: i64 = 200;
/// 按关键词查找候选时的上限（超过 1 条就不自动执行，交还给用户消歧）。
const MATCH_LIMIT: i64 = 6;

/// 「当前有效」谓词：未撤销、机主、未过期、没有被更新版本取代。参数 `?1` = now（秒）。
const EFFECTIVE: &str = "is_revoked = 0 AND subject = 'owner' \
     AND (expires_at IS NULL OR expires_at > ?1) \
     AND NOT EXISTS (SELECT 1 FROM anima_memories n \
                     WHERE n.supersedes_id = anima_memories.id AND n.is_revoked = 0)";

// ── 类型 ─────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default, Deserialize, TS)]
#[serde(rename_all = "camelCase", default)]
#[ts(export, rename_all = "camelCase")]
pub struct MemoryListQuery {
    /// episodic / semantic / procedural / dream；空 = 不限。
    pub memory_type: Option<String>,
    /// `Some(true)` 只看置顶；`Some(false)` 只看未置顶。
    pub pinned: Option<bool>,
    /// 内容关键词（子串匹配）。
    pub keyword: Option<String>,
    /// `newest`（缺省）/ `oldest` / `importance`；置顶条目总是排在最前。
    pub sort: Option<String>,
    #[ts(type = "number | null")]
    pub limit: Option<i64>,
    #[ts(type = "number | null")]
    pub offset: Option<i64>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct MemoryEntry {
    pub id: String,
    pub content: String,
    pub memory_type: String,
    pub is_pinned: bool,
    /// 已置顶**且**实际进入了核心画像块（块满时后面的置顶条目为 false）。
    pub in_profile: bool,
    /// 带 `user_correction` 标签：用户更正过。
    pub is_corrected: bool,
    /// 有前序版本（可在版本链里回看）。
    pub has_history: bool,
    #[ts(type = "number")]
    pub revision: i64,
    #[ts(type = "number")]
    pub created_at: i64,
    pub source: String,
    pub importance: f32,
    pub fact_kind: String,
    pub tags: Vec<String>,
    #[ts(type = "number | null")]
    pub expires_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct MemoryListPage {
    pub items: Vec<MemoryEntry>,
    #[ts(type = "number")]
    pub total: i64,
    /// 当前有效的置顶条目总数（不受筛选影响）。
    #[ts(type = "number")]
    pub pinned_count: i64,
    /// 核心画像块当前字符数 / 上限 / 单条上限（前端显示「已用 x/1200」）。
    pub profile_chars: u32,
    pub profile_max_chars: u32,
    pub item_max_chars: u32,
}

/// 置顶切换结果。`status`：`ok` / `not_found` / `too_long`。
#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct PinResult {
    pub status: String,
    pub pinned: bool,
    pub in_profile: bool,
    pub profile_chars: u32,
    pub profile_max_chars: u32,
    pub item_max_chars: u32,
    /// 给用户看的提示（空串 = 无）。
    pub hint: String,
}

/// 更正结果。`status`：`ok` / `not_found` / `not_latest` / `empty` / `too_long` / `unchanged`。
#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct CorrectResult {
    pub status: String,
    pub old_id: String,
    /// 新版本 id（`status != ok` 时为空串）。
    pub new_id: String,
    #[ts(type = "number")]
    pub revision: i64,
    pub old_content: String,
    pub new_content: String,
    pub hint: String,
}

/// 忘掉（软撤销）结果。`status`：`ok` / `not_found`。
#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct ForgetResult {
    pub status: String,
    pub id: String,
    pub content: String,
}

/// 按关键词找到的候选。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Match {
    pub id: String,
    pub content: String,
}

// ── 内核（同步，只依赖 &Connection，便于单测）─────────────────────────────────

fn audit(conn: &Connection, op: &str, id: &str, detail: &str, now: i64) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO anima_audit_log (op, memory_id, detail, ts) VALUES (?1, ?2, ?3, ?4)",
        params![op, id, detail, now],
    )?;
    Ok(())
}

pub(super) fn snippet(s: &str, max: usize) -> String {
    let flat = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        return flat;
    }
    let mut out: String = flat.chars().take(max).collect();
    out.push('…');
    out
}

fn profile_numbers(conn: &Connection, now: i64) -> (core_profile::Selection, u32) {
    let sel = core_profile::select(conn, now);
    let chars = sel.block.chars().count() as u32;
    (sel, chars)
}

/// 记忆列表（记忆册）。只含**当前有效**的条目：已撤销 / 已过期 / 已被新版取代的不在其中。
pub fn list(conn: &Connection, q: &MemoryListQuery, now: i64) -> rusqlite::Result<MemoryListPage> {
    let mut wh = String::from(EFFECTIVE);
    let mut args: Vec<Box<dyn ToSql>> = vec![Box::new(now)];
    if let Some(t) = q
        .memory_type
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        wh.push_str(" AND memory_type = ?");
        args.push(Box::new(t.to_lowercase()));
    }
    if let Some(p) = q.pinned {
        wh.push_str(" AND is_pinned = ?");
        args.push(Box::new(i64::from(p)));
    }
    if let Some(k) = q
        .keyword
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        wh.push_str(" AND content LIKE ? ESCAPE '\\'");
        args.push(Box::new(format!("%{}%", escape_like(k))));
    }
    let order = match q.sort.as_deref() {
        Some("oldest") => "created_at ASC, id ASC",
        Some("importance") => "importance DESC, created_at DESC, id ASC",
        _ => "created_at DESC, id ASC",
    };
    let limit = q.limit.unwrap_or(DEFAULT_PAGE).clamp(1, MAX_PAGE);
    let offset = q.offset.unwrap_or(0).max(0);

    let total: i64 = conn.query_row(
        &["SELECT COUNT(*) FROM anima_memories WHERE ", wh.as_str()].concat(),
        params_from_iter(args.iter().map(|a| a.as_ref())),
        |r| r.get(0),
    )?;
    let pinned_count: i64 = conn.query_row(
        &[
            "SELECT COUNT(*) FROM anima_memories WHERE is_pinned = 1 AND ",
            EFFECTIVE,
        ]
        .concat(),
        params![now],
        |r| r.get(0),
    )?;

    let (sel, profile_chars) = profile_numbers(conn, now);
    let in_profile: HashSet<&str> = sel.ids.iter().map(String::as_str).collect();

    args.push(Box::new(limit));
    args.push(Box::new(offset));
    let sql = [
        "SELECT id, content, memory_type, is_pinned, revision, supersedes_id, created_at, \
                source, importance, fact_kind, expires_at, tags \
           FROM anima_memories WHERE ",
        wh.as_str(),
        " ORDER BY is_pinned DESC, ",
        order,
        " LIMIT ? OFFSET ?",
    ]
    .concat();
    let mut stmt = conn.prepare(&sql)?;
    let items = stmt
        .query_map(params_from_iter(args.iter().map(|a| a.as_ref())), |r| {
            let id: String = r.get(0)?;
            let pinned = r.get::<_, i64>(3)? != 0;
            let tags: Vec<String> =
                serde_json::from_str(&r.get::<_, String>(11)?).unwrap_or_default();
            Ok(MemoryEntry {
                in_profile: pinned && in_profile.contains(id.as_str()),
                is_corrected: tags.iter().any(|t| t == CORRECTION_TAG),
                has_history: r.get::<_, Option<String>>(5)?.is_some(),
                content: r.get(1)?,
                memory_type: r.get(2)?,
                is_pinned: pinned,
                revision: r.get(4)?,
                created_at: r.get(6)?,
                source: r.get(7)?,
                importance: r.get(8)?,
                fact_kind: r.get(9)?,
                expires_at: r.get(10)?,
                tags,
                id,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    Ok(MemoryListPage {
        items,
        total,
        pinned_count,
        profile_chars,
        profile_max_chars: core_profile::CORE_PROFILE_MAX_CHARS as u32,
        item_max_chars: PINNED_ITEM_MAX_CHARS as u32,
    })
}

fn pin_result(conn: &Connection, now: i64, status: &str, pinned: bool, id: &str) -> PinResult {
    let (sel, chars) = profile_numbers(conn, now);
    PinResult {
        status: status.into(),
        pinned,
        in_profile: pinned && sel.ids.iter().any(|i| i == id),
        profile_chars: chars,
        profile_max_chars: core_profile::CORE_PROFILE_MAX_CHARS as u32,
        item_max_chars: PINNED_ITEM_MAX_CHARS as u32,
        hint: String::new(),
    }
}

/// 置顶 / 取消置顶（进出核心画像）。受画像上限约束：单条 > 200 字拒绝；块满时置顶成功但提示未进入画像。
pub fn pin(conn: &Connection, id: &str, pinned: bool, now: i64) -> rusqlite::Result<PinResult> {
    let content: Option<String> = conn
        .query_row(
            "SELECT content FROM anima_memories WHERE id = ?1 AND is_revoked = 0 AND subject = 'owner'",
            params![id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(content) = content else {
        return Ok(pin_result(conn, now, "not_found", false, id));
    };
    let len = content.chars().count();
    if pinned && len > PINNED_ITEM_MAX_CHARS {
        let mut res = pin_result(conn, now, "too_long", false, id);
        res.hint = format!(
            "核心画像单条上限 {PINNED_ITEM_MAX_CHARS} 字（这条 {len} 字）。请先「更正」为更精简的表述再置顶。"
        );
        return Ok(res);
    }
    core_profile::set_pinned(conn, id, pinned)?;
    audit(
        conn,
        if pinned { "pin" } else { "unpin" },
        id,
        "by user",
        now,
    )?;
    let mut res = pin_result(conn, now, "ok", pinned, id);
    if pinned && !res.in_profile {
        res.hint = format!(
            "已置顶，但核心画像已满（{}/{} 字），这条暂时没进入画像。可取消其它置顶，或把内容改得更短。",
            res.profile_chars, res.profile_max_chars
        );
    }
    Ok(res)
}

/// 整条修订链上（祖先 + 子孙）的全部 id，起点在前。
///
/// 用 Rust 侧 BFS 而不是递归 CTE：原 `immune::memory_history` 的 CTE 在递归项里用子查询引用 `chain`，
/// SQLite 直接报 `circular reference: chain`（该命令从没有测试，一直是坏的）。BFS 自带去重，也不怕脓数据里的环。
pub(crate) fn chain_ids(conn: &Connection, id: &str) -> rusqlite::Result<Vec<String>> {
    let mut seen: Vec<String> = vec![id.to_string()];
    let mut i = 0;
    while i < seen.len() {
        let cur = seen[i].clone();
        i += 1;
        let parent: Option<String> = conn
            .query_row(
                "SELECT supersedes_id FROM anima_memories WHERE id = ?1",
                params![cur],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        let mut stmt =
            conn.prepare_cached("SELECT id FROM anima_memories WHERE supersedes_id = ?1")?;
        let children = stmt
            .query_map(params![cur], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for next in parent.into_iter().chain(children) {
            if !seen.contains(&next) {
                seen.push(next);
            }
        }
    }
    Ok(seen)
}

/// 忘掉：软撤销该条及其修订链上仍有效的版本。返回（结果，被撤销的 (id, content) 列表——供事件推送）。
pub fn forget(
    conn: &Connection,
    ann: Option<&Arc<RwLock<AnnIndex>>>,
    id: &str,
    now: i64,
    by: &str,
) -> rusqlite::Result<(ForgetResult, Vec<(String, String)>)> {
    let content: Option<String> = conn
        .query_row(
            "SELECT content FROM anima_memories WHERE id = ?1 AND is_revoked = 0 AND subject = 'owner'",
            params![id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(content) = content else {
        let res = ForgetResult {
            status: "not_found".into(),
            id: id.into(),
            content: String::new(),
        };
        return Ok((res, Vec::new()));
    };
    let mut revoked: Vec<(String, String)> = Vec::new();
    crate::anima::db::with_immediate_tx(conn, |tx| {
        for cid in chain_ids(tx, id)? {
            let row: Option<String> = tx
                .query_row(
                    "SELECT content FROM anima_memories WHERE id = ?1 AND is_revoked = 0",
                    params![cid],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(c) = row {
                tx.execute(
                    "UPDATE anima_memories SET is_revoked = 1 WHERE id = ?1",
                    params![cid],
                )?;
                revoked.push((cid, c));
            }
        }
        audit(
            tx,
            "forget",
            id,
            &format!("by {by}; {} 条", revoked.len()),
            now,
        )
    })?;
    if let Some(a) = ann {
        let mut idx = a.write();
        for (rid, _) in &revoked {
            idx.remove(rid);
        }
    }
    let res = ForgetResult {
        status: "ok".into(),
        id: id.into(),
        content,
    };
    Ok((res, revoked))
}

fn correct_res(status: &str, old_id: &str, old: &str, new: &str, hint: &str) -> CorrectResult {
    CorrectResult {
        status: status.into(),
        old_id: old_id.into(),
        new_id: String::new(),
        revision: 0,
        old_content: old.into(),
        new_content: new.into(),
        hint: hint.into(),
    }
}

/// 更正：新增一行并走 `supersedes_id` 版本链，旧版不物理删除，但在同事务内软撤销。
pub fn correct(
    conn: &Connection,
    emb: &ResolvedEmbedder,
    ann: Option<&Arc<RwLock<AnnIndex>>>,
    id: &str,
    new_content: &str,
    now: i64,
) -> rusqlite::Result<CorrectResult> {
    let content = crate::redact_log_message(new_content.trim());
    if content.is_empty() {
        return Ok(correct_res("empty", id, "", "", "更正内容不能为空"));
    }
    if content.chars().count() > MAX_CONTENT_CHARS {
        let hint = format!("更正内容过长（上限 {MAX_CONTENT_CHARS} 字）");
        return Ok(correct_res("too_long", id, "", &content, &hint));
    }
    let old = match crate::anima::repository::load_memory_by_id(conn, id)? {
        Some(m)
            if !m.is_revoked && m.subject == "owner" && m.expires_at.map_or(true, |e| e > now) =>
        {
            m
        }
        _ => {
            return Ok(correct_res(
                "not_found",
                id,
                "",
                &content,
                "没有找到这条记忆",
            ))
        }
    };
    if !crate::anima::immune::is_latest(conn, id)? {
        return Ok(correct_res(
            "not_latest",
            id,
            &old.content,
            &content,
            "这条记忆已有更新的版本，请对最新版本操作",
        ));
    }
    if old.content.trim() == content {
        return Ok(correct_res(
            "unchanged",
            id,
            &old.content,
            &content,
            "内容没有变化",
        ));
    }
    let was_pinned: bool = conn.query_row(
        "SELECT is_pinned FROM anima_memories WHERE id = ?1",
        params![id],
        |r| r.get::<_, i64>(0).map(|v| v != 0),
    )?;

    let mut tags = old.tags.clone();
    if !tags.iter().any(|t| t == CORRECTION_TAG) {
        tags.push(CORRECTION_TAG.into());
    }
    let new_id = uuid::Uuid::new_v4().to_string();
    let new_mem = Memory {
        id: new_id.clone(),
        embedding: emb.embed(&content),
        embedding_dim: emb.dimension(),
        embedding_model: emb.kind().as_str().into(),
        content: content.clone(),
        importance: old.importance.max(CORRECTION_IMPORTANCE_FLOOR),
        access_count: 0,
        created_at: now,
        last_accessed: now,
        source: "user".into(),
        tags,
        is_archived: false,
        fact_kind: "reported".into(),
        confidence: 1.0,
        supersedes_id: None, // 由 apply_revision 统一写 supersedes_id / revision
        revision: 1,
        is_revoked: false,
        expires_at: None, // situation 标签的 48h TTL 由 repository::insert 统一补
        ..old.clone()
    };
    crate::anima::repository::insert(conn, &new_mem)?;
    if let Err(e) = crate::anima::immune::apply_revision(conn, &new_id, id, old.revision, now, ann)
    {
        // 版本链没接上：删掉刚插入的孤行，不留「同时存在新旧两条」的半成品；清理本身失败也要留痕（原错误仍上抛）
        if let Err(del) = conn.execute("DELETE FROM anima_memories WHERE id = ?1", params![new_id])
        {
            tracing::warn!("[anima] 更正回滚清理孤行失败 {new_id}: {del}");
        }
        return Err(e);
    }
    let transfer = was_pinned && content.chars().count() <= PINNED_ITEM_MAX_CHARS;
    crate::anima::db::with_immediate_tx(conn, |tx| {
        tx.execute(
            "UPDATE anima_memories SET is_revoked = 1, is_pinned = 0 WHERE id = ?1",
            params![id],
        )?;
        if transfer {
            core_profile::set_pinned(tx, &new_id, true)?;
        }
        audit(
            tx,
            "correct",
            &new_id,
            &format!("supersedes {id}; by user"),
            now,
        )
    })?;
    if let Some(a) = ann {
        let mut idx = a.write();
        idx.remove(id);
        idx.add(
            &new_id,
            &new_mem.embedding,
            new_mem.importance,
            new_mem.created_at,
            new_mem.last_accessed,
            false,
        );
    }
    let revision: i64 = conn
        .query_row(
            "SELECT revision FROM anima_memories WHERE id = ?1",
            params![new_id],
            |r| r.get(0),
        )
        .unwrap_or(old.revision + 1);
    let hint = if was_pinned && !transfer {
        format!("新内容超过 {PINNED_ITEM_MAX_CHARS} 字，已取消核心画像置顶")
    } else {
        String::new()
    };
    Ok(CorrectResult {
        status: "ok".into(),
        old_id: id.into(),
        new_id,
        revision,
        old_content: old.content,
        new_content: content,
        hint,
    })
}

/// 按关键词找候选（子串匹配，当前有效的机主记忆；重要度、新近度优先）。
pub fn find_matches(conn: &Connection, query: &str, now: i64) -> rusqlite::Result<Vec<Match>> {
    let q = query.trim();
    if q.is_empty() {
        return Ok(Vec::new());
    }
    let sql = [
        "SELECT id, content FROM anima_memories WHERE ",
        EFFECTIVE,
        " AND content LIKE ?2 ESCAPE '\\' ORDER BY importance DESC, created_at DESC, id ASC LIMIT ?3",
    ]
    .concat();
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(
            params![now, format!("%{}%", escape_like(q)), MATCH_LIMIT],
            |r| {
                Ok(Match {
                    id: r.get(0)?,
                    content: r.get(1)?,
                })
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

// ── 异步外壳（Tauri 命令与聊天工具共用）─────────────────────────────────────────

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> rusqlite::Result<T> + Send + 'static,
) -> Result<T, ErrorPayload> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| to_payload(AppError::Internal(format!("spawn_blocking: {e}"))))?
        .map_err(|e| to_payload(AppError::Db(e)))
}

fn now_secs() -> i64 {
    crate::runtime::history::now_secs()
}

pub async fn forget_by_id<R: tauri::Runtime>(
    app: &AppHandle<R>,
    id: String,
    by: &'static str,
) -> Result<ForgetResult, ErrorPayload> {
    let state = anima_state(app)?;
    let (conn, ann) = (state.conn.clone(), state.ann.clone());
    let now = now_secs();
    let (res, revoked) = blocking(move || forget(&conn.lock(), Some(&ann), &id, now, by)).await?;
    for (rid, content) in revoked {
        let _ = app.emit(
            EVENT_ANIMA_MEMORY_REVOKED,
            MemoryRevokedPayload {
                id: rid,
                content,
                revoked_at: now,
            },
        );
    }
    if res.status == "ok" {
        crate::anima::graph::emit_graph_changed(app);
    }
    Ok(res)
}

pub async fn correct_by_id<R: tauri::Runtime>(
    app: &AppHandle<R>,
    id: String,
    content: String,
) -> Result<CorrectResult, ErrorPayload> {
    let state = anima_state(app)?;
    let (conn, ann, embedder) = (
        state.conn.clone(),
        state.ann.clone(),
        state.embedder.clone(),
    );
    let now = now_secs();
    let res = blocking(move || {
        let emb = embedder.read();
        correct(&conn.lock(), &emb, Some(&ann), &id, &content, now)
    })
    .await?;
    if res.status == "ok" {
        let _ = app.emit(
            EVENT_ANIMA_MEMORY_REVISED,
            MemoryRevisedPayload {
                memory_id: res.new_id.clone(),
                superseded_id: res.old_id.clone(),
                revision: res.revision,
                confidence: 1.0,
            },
        );
        let _ = app.emit(
            EVENT_ANIMA_MEMORY_REVOKED,
            MemoryRevokedPayload {
                id: res.old_id.clone(),
                content: res.old_content.clone(),
                revoked_at: now,
            },
        );
        crate::anima::graph::emit_graph_changed(app);
    }
    Ok(res)
}

pub async fn matches_by_query<R: tauri::Runtime>(
    app: &AppHandle<R>,
    query: String,
) -> Result<Vec<Match>, ErrorPayload> {
    let conn = anima_state(app)?.conn.clone();
    let now = now_secs();
    blocking(move || find_matches(&conn.lock(), &query, now)).await
}

#[tauri::command]
pub async fn anima_memory_book_list<R: tauri::Runtime>(
    app: AppHandle<R>,
    query: MemoryListQuery,
) -> Result<MemoryListPage, ErrorPayload> {
    let conn = anima_state(&app)?.conn.clone();
    let now = now_secs();
    blocking(move || list(&conn.lock(), &query, now)).await
}

#[tauri::command]
pub async fn anima_memory_set_pinned<R: tauri::Runtime>(
    app: AppHandle<R>,
    id: String,
    pinned: bool,
) -> Result<PinResult, ErrorPayload> {
    let conn = anima_state(&app)?.conn.clone();
    let now = now_secs();
    blocking(move || pin(&conn.lock(), &id, pinned, now)).await
}

#[tauri::command]
pub async fn anima_memory_correct<R: tauri::Runtime>(
    app: AppHandle<R>,
    id: String,
    content: String,
) -> Result<CorrectResult, ErrorPayload> {
    correct_by_id(&app, id, content).await
}

#[tauri::command]
pub async fn anima_memory_forget<R: tauri::Runtime>(
    app: AppHandle<R>,
    id: String,
) -> Result<ForgetResult, ErrorPayload> {
    forget_by_id(&app, id, "user").await
}

mod tool;
pub(crate) use tool::tool_action;

#[cfg(test)]
mod tests;
