//! L2 基础服务层 — chat_history 落库（2026-08-15 架构修正）
//! 职责: 回合结束由 Rust 侧写入 chat_history（R3.1.3「回合结束：写入消息表」）——
//!       落库不再依赖前端 claimed 认领结果（认领失败曾导致回合内容永久丢失）。
//!       **本表是全量对话记录的唯一原文库**（user 行由前端 `insertMessage` 写、
//!       assistant 行由本模块写）；其检索索引与 `history` 工具见
//!       [`crate::chat_index`]（2026-09-23 起，本模块不再提供检索）。
//! 规则: R2.5.1（SQLite 单一文件）, R2.5.2（版本化迁移——前端 schema_version 由前端
//!       负责，本模块只做幂等 ensure：表存在即跳过，列缺失即 ALTER 补齐）, R2.5.4
//!       （DB 操作在 spawn_blocking，不阻塞主线程）, R2.2.1（无 unwrap/expect）
//!
//! 数据来源: turn_executor 完成时传 reply_text + TurnPartsRegistry 收集的 parts 素材
//!          （text 段切分点 / 工具调用 / reasoning）——与前端 claimed 渲染同构，
//!          落库 JSON 格式与前端 deserializeParts 兼容。

use rusqlite::Connection;
use tauri::{AppHandle, Emitter, Manager};

use crate::events::EVENT_HISTORY_UPDATED;
use crate::session_loop::types::TurnParts;
use crate::shell_env::truncate::floor_char_boundary;

/// chat_history 幂等 ensure：表缺失建表（全列，含 tool_entries/parts/turn_id/meta
/// ——与前端 v7 最终 schema 一致）；列缺失 ALTER 补齐（前端迁移未跑时本模块不依赖其时序）。
pub(crate) fn ensure_chat_history_schema(conn: &Connection) -> Result<(), rusqlite::Error> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS chat_history (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            role TEXT,
            content TEXT,
            created_at DATETIME DEFAULT (datetime('now')),
            session_id TEXT DEFAULT 'default',
            source TEXT DEFAULT 'local',
            tool_entries TEXT,
            parts TEXT,
            turn_id TEXT,
            meta TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_session_id ON chat_history(session_id);",
    )?;
    // 列补齐（旧库可能缺列——前端迁移未跑时的防御）
    for col in ["tool_entries", "parts", "turn_id", "meta"] {
        let has: bool = conn
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('chat_history') WHERE name = ?1",
                [col],
                |r| r.get(0),
            )
            .unwrap_or(false);
        if !has {
            conn.execute_batch(&format!("ALTER TABLE chat_history ADD COLUMN {col} TEXT"))?;
        }
    }
    Ok(())
}

/// 工具入参在 parts 里保留的**全文字符上限**（2026-09-23 裁决 D6-(b)）。
///
/// 此前只存 `argsBrief`（硬截 120 字符）⇒ 长参数（如写文件的完整内容）在归档里
/// **只剩开头一句**，与"全量、逐字"的口径不符。现在两者都存：`argsBrief` 保留给
/// 前端渲染（既有契约不动），`args` 供全量检索与复盘。
const MAX_TOOL_ARGS_CHARS: usize = 8192;

/// 推进正文游标：字节位置先 clamp 再取 UTF-8 边界；不回退、不丢空白。
fn push_text_part(
    reply_text: &str,
    offset: usize,
    cursor: &mut usize,
    out: &mut Vec<serde_json::Value>,
) {
    let off = floor_char_boundary(reply_text, offset.min(reply_text.len()));
    if off > *cursor {
        out.push(serde_json::json!({ "kind": "text", "text": &reply_text[*cursor..off] }));
        *cursor = off;
    }
}

/// parts 素材 → ChatPart[] JSON（与前端 chatFlow 的 parts 结构一致）：
/// 按工具下标插入此前的 reasoning，正文按各段 offset 切分。
/// running 工具不落库，但仍占顺序位置，不能丢掉其前后的 reasoning。
fn rebuild_parts_json(reply_text: &str, parts: &TurnParts) -> Option<String> {
    let mut out: Vec<serde_json::Value> = Vec::new();
    let mut cursor = 0usize;
    let mut reasoning = parts
        .reasoning
        .iter()
        .filter(|r| !r.text.is_empty())
        .peekable();
    // 最后一个位置处理所有工具之后的 reasoning（也覆盖纯思考回合）。
    for index in 0..=parts.marks.len() {
        while let Some(r) = reasoning.next_if(|r| r.tools_before == index) {
            push_text_part(reply_text, r.offset, &mut cursor, &mut out);
            out.push(serde_json::json!({ "kind": "reasoning", "text": r.text }));
        }
        let Some(m) = parts.marks.get(index) else {
            break;
        };
        if m.status == "running" {
            continue; // 未完成无结论（与前端 serializeParts 同语义）
        }
        push_text_part(reply_text, m.offset, &mut cursor, &mut out);
        out.push(serde_json::json!({
            "kind": "tool",
            "tool": {
                "id": m.id,
                "name": m.name,
                "argsBrief": m.args.chars().take(120).collect::<String>(),
                "args": m.args.chars().take(MAX_TOOL_ARGS_CHARS).collect::<String>(),
                "status": m.status,
                "detail": m.detail,
            }
        }));
    }
    push_text_part(reply_text, reply_text.len(), &mut cursor, &mut out);
    if out.is_empty() {
        return None;
    }
    Some(serde_json::to_string(&out).unwrap_or_default())
}

/// 回合完成落库 chat_history（架构修正：Rust 侧统一写入，前端只渲染不再负责持久化）。
/// 取消/部分完成的回合同样落库（reply_text 为已生成部分——与历史行为一致）。
/// **失败/超时回合的 partial reply 也走本函数**（2026-09-23 裁决 D6-(a)：用户已在
/// 屏幕上看到的半句话必须与库里一致），由调用方以 `meta.status="failed"` 区分。
/// 失败仅日志（不阻断回合）；HISTORY_UPDATED 只在 INSERT 成功后 emit（前端 refetch）。
/// M7 修复：返回插入行 rowid（spontaneous 反馈观察的精确游标）；空内容/失败 → None。
///
/// `turn_id`（2026-09-23 裁决 D6-(d2)）：此前 assistant 行的 `turn_id` 恒 NULL，
/// 导致归档无法按回合归组、且 `copySessionHistory` 的 `through_turn`/`before_turn`
/// 边界条件对 assistant 行**恒真**（分叉会把 T 之后的助手回复也复制进去）。
/// `meta`：JSON 归因（model/provider/turn_kind/status）——**绝不写 api_key**。
pub(crate) async fn persist_turn_history<R: tauri::Runtime>(
    app: &AppHandle<R>,
    session_id: &str,
    source: &str,
    reply_text: &str,
    parts: Option<TurnParts>,
    turn_id: Option<String>,
    meta: Option<String>,
) -> Option<i64> {
    if reply_text.is_empty()
        && parts
            .as_ref()
            .map(|p| p.marks.is_empty() && p.reasoning.iter().all(|r| r.text.is_empty()))
            .unwrap_or(true)
    {
        return None; // 无内容不落库（空回合）；纯思考也属于内容
    }
    let app2 = app.clone();
    let session_id = session_id.to_string();
    let source = source.to_string();
    let reply_text = reply_text.to_string();
    let inserted = tokio::task::spawn_blocking(move || -> Result<Option<i64>, String> {
        let data_dir = app2
            .path()
            .app_data_dir()
            .map_err(|e| format!("app_data_dir: {e}"))?;
        let db_path = data_dir.join("data").join("yeli.db");
        let conn = Connection::open(&db_path).map_err(|e| format!("open: {e}"))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA busy_timeout=5000; PRAGMA synchronous=NORMAL;",
        )
        .map_err(|e| format!("pragma: {e}"))?;
        ensure_chat_history_schema(&conn).map_err(|e| format!("schema: {e}"))?;
        // 全量记录索引的触发器必须**先于本行存在**（否则该行永不被索引）。
        // 启动路径已 ensure 过一次；此处是进程级缓存的低成本兜底（非热路径开销）。
        if let Err(e) = crate::chat_index::ensure_chat_index_cached(&conn) { tracing::warn!("聊天索引 ensure 失败 ⇒ 这一行可能永远进不了 FTS：{e}"); }
        let parts_json = parts.as_ref().and_then(|p| rebuild_parts_json(&reply_text, p));
        let changed = conn
            .execute(
                "INSERT INTO chat_history
                   (role, content, session_id, source, tool_entries, parts, turn_id, meta, created_at)
                 VALUES ('assistant', ?1, ?2, ?3, NULL, ?4, ?5, ?6, datetime('now'))",
                rusqlite::params![reply_text, session_id, source, parts_json, turn_id, meta],
            )
            .map_err(|e| format!("insert: {e}"))?;
        if changed > 0 {
            // 同一连接内 last_insert_rowid 即本行——不受并发写入方（IM user 行等）影响
            Ok(Some(conn.last_insert_rowid()))
        } else {
            Ok(None)
        }
    })
    .await
    .unwrap_or_else(|e| {
        // JoinError（panic/取消）
        crate::emit_log(app, "warn", "ChatHistory", &format!("落库任务失败: {e}"));
        Ok(None)
    })
    .unwrap_or_else(|e| {
        crate::emit_log(app, "warn", "ChatHistory", &format!("回合落库失败: {e}"));
        None
    });
    if inserted.is_some() {
        // sourceWindow 用固定占位（≠任何窗口 label）——前端 listener 据此不跳过，全部 refetch
        let _ = app.emit(
            EVENT_HISTORY_UPDATED,
            serde_json::json!({ "sourceWindow": "rust" }),
        );
    }
    inserted
}

/// send_sticker 的 chat 通道：表情作为独立 assistant 消息落库（parts=[sticker part]）。
/// content 列写 `[表情:label]`——LLM 上下文与全文检索可见"已发过这张表情"，
/// 避免模型无历史信号而重复发送。
/// 即时显示由 sticker://chat 事件承担；此处**不** emit HISTORY_UPDATED——
/// 调用时回合往往仍在流式，整会话 refetch 有竞态；回合结束的统一 refetch 会带回本行。
pub(crate) async fn persist_sticker_message<R: tauri::Runtime>(
    app: &AppHandle<R>,
    session_id: &str,
    sticker: &crate::ai_chat::tools::sticker::Sticker,
    display_ref: &str,
    placement: Option<(&str, &str)>,
) -> Option<i64> {
    let app2 = app.clone();
    let session_id = session_id.to_string();
    let content = format!("[表情:{}]", sticker.label);
    let placement_json = placement.map(|(turn_id, after_tool_id)| {
        serde_json::json!({
            "turnId": turn_id,
            "afterToolId": after_tool_id,
        })
    });
    let parts_json = serde_json::to_string(&vec![serde_json::json!({
        "kind": "sticker",
        "sticker": {
            "label": sticker.label, "url": display_ref, "userAdded": sticker.user_added,
            "placement": placement_json,
        }
    })])
    .ok()?;
    let turn_id = placement.map(|(id, _)| id.to_string());
    let meta = placement_json.map(|p| serde_json::json!({ "placement": p }).to_string());
    tokio::task::spawn_blocking(move || -> Result<Option<i64>, String> {
        let data_dir = app2
            .path()
            .app_data_dir()
            .map_err(|e| format!("app_data_dir: {e}"))?;
        let db_path = data_dir.join("data").join("yeli.db");
        let conn = Connection::open(&db_path).map_err(|e| format!("open: {e}"))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA busy_timeout=5000; PRAGMA synchronous=NORMAL;",
        )
        .map_err(|e| format!("pragma: {e}"))?;
        ensure_chat_history_schema(&conn).map_err(|e| format!("schema: {e}"))?;
        if let Err(e) = crate::chat_index::ensure_chat_index_cached(&conn) {
            tracing::warn!("聊天索引 ensure 失败: {e}");
        }
        let changed = conn
            .execute(
                "INSERT INTO chat_history
                   (role, content, session_id, source, tool_entries, parts, turn_id, meta, created_at)
                 VALUES ('assistant', ?1, ?2, 'text', NULL, ?3, ?4, ?5, datetime('now'))",
                rusqlite::params![content, session_id, parts_json, turn_id, meta],
            )
            .map_err(|e| format!("insert: {e}"))?;
        Ok((changed > 0).then(|| conn.last_insert_rowid()))
    })
    .await
    .unwrap_or_else(|e| {
        crate::emit_log(app, "warn", "ChatHistory", &format!("表情落库任务失败: {e}"));
        Ok(None)
    })
    .unwrap_or_else(|e| {
        crate::emit_log(app, "warn", "ChatHistory", &format!("表情落库失败: {e}"));
        None
    })
}

/// 采样口径：**探针**，不是策略。30 天只是拿来问「按这个窗口会删掉多少行」，
/// 真正的保留期仍要等时间序列攒够再定（评审 R8）。
const GROWTH_PROBE_DAYS: i64 = 30;

/// 一次增长采样的结果（全是数量/体积/年龄，**没有任何行内容**）。
///
/// `pub` 不是宽松起见：它是 `log_growth_sample`（app 壳要调）的返回类型，收成
/// `pub(crate)` 会让壳 crate 报 "private type in public interface"。
pub struct GrowthSample {
    pub db_kb: i64,
    pub rows: i64,
    pub span_days: i64,
    pub rows_over_probe: i64,
}

impl GrowthSample {
    /// 单行文本（`tracing` 文件层用）。刻意压在 `emit_log` 那条 200 字符展示截断之下。
    fn line(&self) -> String {
        format!(
            "增长采样：db={}KB rows={} span={}d rows_over_{}d={}",
            self.db_kb, self.rows, self.span_days, GROWTH_PROBE_DAYS, self.rows_over_probe
        )
    }
}

/// 增长采样（纯查询，可测）。表还不存在（全新安装、尚未落过回合）返回 `None`——
/// 宁可不打，也不打一条"0 行"假装量过了。
///
/// 为什么要有这条：评审 R8 说 `chat_history` 永不回收，但**定阈值要真实增长速度**，
/// 而此前全仓没有任何地方统计过它——那个问题因此永远答不了。本机实测只有 82 行、
/// 首尾相距 13 天，正说明拿开发机数字当依据也是空的，只能靠跨启动攒时间序列。
/// 落点是 [`log_growth_sample`]，写进 `logging.rs` 的 rolling JSON 文件层。
///
/// 天数一律走 `datetime('now', …)`，**不用整数 epoch**：本表 `created_at` 是
/// DATETIME（文本），SQLite 按类型族排序（INTEGER 恒小于 TEXT），
/// `created_at < 1787000000` 恒为假 ⇒ 照 `perception/store.rs` 的形状抄过来会得到
/// 一条"写了等于没写"的清理。这条由 `test_growth_sample_counts_by_datetime_not_epoch` 钉着。
pub(crate) fn growth_sample(conn: &Connection) -> Option<GrowthSample> {
    let page_size: i64 = conn.query_row("PRAGMA page_size", [], |r| r.get(0)).ok()?;
    let page_count: i64 = conn.query_row("PRAGMA page_count", [], |r| r.get(0)).ok()?;
    let (rows, span_days) = conn
        .query_row(
            "SELECT COUNT(*), \
                    CAST(COALESCE(julianday(MAX(created_at)) - julianday(MIN(created_at)), 0) \
                         AS INTEGER) \
               FROM chat_history",
            [],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        )
        .ok()?;
    let over = conn
        .query_row(
            "SELECT COUNT(*) FROM chat_history WHERE created_at < datetime('now', ?1)",
            [format!("-{GROWTH_PROBE_DAYS} day")],
            |r| r.get::<_, i64>(0),
        )
        .ok()?;
    Some(GrowthSample {
        db_kb: page_size * page_count / 1024,
        rows,
        span_days,
        rows_over_probe: over,
    })
}

/// 启动期增长采样：开一个短命连接（与 `todo::persist` 同一形状），查完即落日志。
/// 失败全部静默——这是观测，不是功能；它不许能把启动带偏。
///
/// 返回采到的样本，只为了让"它到底读的是哪个文件"这件事**可测**（见
/// `test_log_growth_sample_reads_the_app_db`）：路径写错时它会安静地什么都不打，
/// 而"没打通"和"通了但库里真没逾期行"在日志里长得一模一样。
pub fn log_growth_sample<R: tauri::Runtime>(app: &AppHandle<R>) -> Option<GrowthSample> {
    let Some(data_dir) = crate::db_open::app_data_dir_logged(app, "DB 增长采样") else {
        return None;
    };
    let db_path = data_dir.join("data").join("yeli.db");
    match Connection::open(&db_path) {
        Ok(conn) => {
            if let Err(e) = conn.execute_batch("PRAGMA busy_timeout=3000;") {
                tracing::warn!("busy_timeout=3000 没设上 ⇒ 并发写会随机报 database is locked：{e}");
            }
            let s = growth_sample(&conn)?;
            tracing::info!(target: "DbGrowth", "{}", s.line());
            Some(s)
        }
        Err(e) => {
            tracing::debug!(target: "DbGrowth", "增长采样跳过（库还没建或打不开）: {e}");
            None
        }
    }
}

#[cfg(test)]
mod tests;
