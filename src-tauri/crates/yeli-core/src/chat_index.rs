//! L2 基础服务层 — 全量对话记录检索索引（`chat_history_fts`）
//!
//! 职责: 把 `chat_history`（无条件全量原文库）建成一张可检索的 FTS5 **外部内容
//!       索引**，供 `history` 工具做跨会话**逐字**检索 —— 即用户口径的「全量记忆」。
//!       索引维护由 SQLite 触发器随 `chat_history` 的行变化自动完成：前端
//!       （plugin-sql 写 user 行）与 Rust（rusqlite 写 assistant 行）**都不需要改
//!       写入路径**，因而不存在 dual-write gap（"业务行写入"与"索引更新"分离是
//!       业界公认的经典失败模式）。
//!
//! 与 anima 记忆的分工（**不可混淆**）:
//!   - 本模块 = 全量记录：逐字原文、不去重、不合并、不蒸馏、不遗忘；
//!   - `anima_memories`（`memory` 工具）= 语义蒸馏后的长期记忆：会去重、合并
//!     相似语义、按遗忘曲线归档 ⇒ 本质是**语义召回专用**，不是全量。
//!
//! 规则: R2.5.1（SQLite 单一文件）, R2.5.2（幂等 ensure）, R2.5.4（DB 操作在
//!       spawn_blocking，不阻塞主线程）, R2.2.1（无 unwrap/expect）
//!
//! 裁决依据: `docs/记忆全量记录_裁决_20260923.md`（D2/D4/D8/D9 节）
//!
//! ## 三个「不可改」的设计约束
//!
//! **1. 分词器必须是 `trigram`** —— 旧 `memory_fts` 用的 `unicode61` 不做中文
//! 分词：一段中文到标点/换行为止被压成**一个 token**，于是「命中 ⟺ 查询串恰好
//! 是一个被标点界定的独立 token」。实测（13/13 成立、零反例）：正文里明明有
//! 「当前情绪」，搜「情绪」却是 0 命中。假阳性为零、假阴性大量 —— 最难发现的
//! 一类缺陷。`trigram` 是 3 字滑窗，≥3 字的查询全部可命中。
//!
//! **2. ≤2 字查询必须走 LIKE 兜底** —— 这是 trigram 的**结构性**限制（滑窗
//! 长度决定），不是 bug。而「记忆」「情绪」「美式」这类**双字词恰是中文最常见
//! 的检索意图** ⇒ `archive_search()` 内的 LIKE 兜底路径**不可删**（`tests`
//! 里有守门锚 `test_two_char_query_hits_via_like_fallback`）。
//!
//! **3. 不得用 `SELECT count(*) FROM chat_history_fts` 判断"是否已回填"** ——
//! 外部内容表的全表扫描读的是**内容表**（`chat_history`），索引为空时它照样返回
//! `chat_history` 的行数（实测：索引 0 条时返回 2）；`max(rowid)` 同理。自愈
//! 判据只能用 `_yeli_chat_fts_state.backfilled_max_id`。
//!
//! ## 索引形态（external content，不是 contentless）
//!
//! `content='chat_history', content_rowid='id'` 换来：
//!   - `snippet()` 可用（contentless 表上 `snippet()` **恒返回 NULL**）；
//!   - 零文本冗余（正文只存一份，仍在 `chat_history`）；
//!   - 前端 `DELETE`/`UPDATE` 经触发器自动同步；
//!   - 万一有陈旧条目（索引落后），查询侧 `JOIN chat_history` 天然过滤无主行。

use rusqlite::Connection;
use tauri::Manager;

/// 索引形态版本。任何对下方 DDL/触发器语义的改动都必须 +1。
/// （它参与 `shape_fingerprint` 的取值 ⇒ 改版自动触发一次全量 rebuild。）
/// v1 — 2026-09-23 首次落地（external content + trigram + 三触发器）。
pub const CHAT_INDEX_SCHEMA_VERSION: i64 = 1;

/// 索引自愈状态表名（key/value 两行：`shape_fingerprint` + `backfilled_max_id`）。
const CHAT_FTS_STATE_TABLE: &str = "_yeli_chat_fts_state";

/// 工具侧 `limit` 默认与上限。
pub const ARCHIVE_LIMIT_DEFAULT: usize = 10;
pub const ARCHIVE_LIMIT_MAX: usize = 50;
/// `around > 0` 时 `limit` 的有效上限（上下文会让返回体积膨胀）。
pub const ARCHIVE_LIMIT_MAX_WITH_AROUND: usize = 5;
/// `around` 上限。
pub const ARCHIVE_AROUND_MAX: usize = 3;
/// 检索词长度上限（字符）。
pub const ARCHIVE_QUERY_MAX_CHARS: usize = 200;
/// 返回给 LLM 的每条原文上下文截断长度（字符）。
pub const ARCHIVE_CONTEXT_EXCERPT_CHARS: usize = 200;

/// FTS5 外部内容索引 —— 只声明**被索引的列**（必须存在于 `chat_history`）。
///
/// `content` = 用户可见对话原文（主检索面）；`parts` = reasoning + 文本分段 +
/// 工具段的 JSON（「她当时怎么想的」也属于全量记录）。bm25 权重在 `archive_search()`
/// 里给 content 远高于 parts，避免工具 JSON 的字面噪声压过正文。
const CHAT_FTS_DDL: &str = "
CREATE VIRTUAL TABLE IF NOT EXISTS chat_history_fts USING fts5(
  content,
  parts,
  content='chat_history',
  content_rowid='id',
  tokenize='trigram'
);
";

/// 三个同步触发器 —— **两个写入方（前端 plugin-sql / Rust rusqlite）都靠它**，
/// 所以不许改成「由某个写入方显式维护索引」（那会立刻产生 dual-write gap）。
///
/// ⚠️ 触发器名 `chat_history_fts_ai/_ad/_au` 是 FTS5 外部内容表的惯例命名，
/// 与表名同源；门禁测试 T2 与真机冒烟都按这三个名字核对。
///
/// ⚠️ `COALESCE(...,'')`：`chat_history.content` 可空，且外部内容表插入 NULL 的
/// 行为在各 SQLite 版本上不统一 —— 显式兜空串（实测 NULL 不炸，但兜住更稳）。
const CHAT_FTS_TRIGGERS: &str = "
CREATE TRIGGER IF NOT EXISTS chat_history_fts_ai AFTER INSERT ON chat_history BEGIN
  INSERT INTO chat_history_fts(rowid, content, parts)
  VALUES (new.id, COALESCE(new.content,''), COALESCE(new.parts,''));
END;
CREATE TRIGGER IF NOT EXISTS chat_history_fts_ad AFTER DELETE ON chat_history BEGIN
  INSERT INTO chat_history_fts(chat_history_fts, rowid, content, parts)
  VALUES ('delete', old.id, COALESCE(old.content,''), COALESCE(old.parts,''));
END;
CREATE TRIGGER IF NOT EXISTS chat_history_fts_au AFTER UPDATE ON chat_history BEGIN
  INSERT INTO chat_history_fts(chat_history_fts, rowid, content, parts)
  VALUES ('delete', old.id, COALESCE(old.content,''), COALESCE(old.parts,''));
  INSERT INTO chat_history_fts(rowid, content, parts)
  VALUES (new.id, COALESCE(new.content,''), COALESCE(new.parts,''));
END;
";

/// 触发器名（巡检用）。
const CHAT_FTS_TRIGGER_NAMES: [&str; 3] = [
    "chat_history_fts_ai",
    "chat_history_fts_ad",
    "chat_history_fts_au",
];

/// 索引自愈状态表 DDL。
const CHAT_FTS_STATE_DDL: &str = "
CREATE TABLE IF NOT EXISTS _yeli_chat_fts_state (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL
);
";

/// 「索引已就绪」的进程级缓存 —— **按数据库路径键控**。
///
/// ⚠️ 不能只用一个全局 bool：mock 测试里同一个进程会开出多个 app_data_dir（多个
/// 库文件），生产也有"库被整体重建"的可能。缓存记错库 ⇒ 新库的触发器永不建立
/// ⇒ 该库所有写入静默不进索引（本模块最该防的那类缺陷）。实测：全局 bool 版本
/// 会让 `test_failed_turn_partial_is_persisted_and_searchable` 变红。
///
/// 只记**成功**的路径：失败不置位 ⇒ 下次调用重试（DB 忙/只读等瞬时故障自愈）。
static INDEX_READY_PATH: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// 测试专用：清空就绪缓存（跨用例共享进程时需要显式复位）。
#[cfg(test)]
pub(crate) fn reset_index_ready_cache() {
    if let Ok(mut g) = INDEX_READY_PATH.lock() {
        *g = None;
    }
}

/// FNV-1a 64 —— 给 DDL+触发器文本取一个**跨编译稳定**的指纹。
/// （不用 `DefaultHasher`：它在 Rust 版本间不保证稳定，会让升级白白触发一次
/// rebuild —— 虽然 rebuild 幂等无害，但会让"何时重建"变得不可预测。）
fn fnv1a64(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// 期望的索引形态指纹（版本号 + DDL + 触发器文本）。
fn expected_shape_fingerprint() -> String {
    format!(
        "{:016x}",
        fnv1a64(&format!(
            "{CHAT_INDEX_SCHEMA_VERSION}\n{CHAT_FTS_DDL}\n{CHAT_FTS_TRIGGERS}"
        ))
    )
}

fn state_get(conn: &Connection, key: &str) -> Option<String> {
    conn.query_row(
        &format!("SELECT value FROM {CHAT_FTS_STATE_TABLE} WHERE key = ?1"),
        [key],
        |r| r.get::<_, String>(0),
    )
    .ok()
}

fn state_set(conn: &Connection, key: &str, value: &str) -> Result<(), rusqlite::Error> {
    conn.execute(
        &format!(
            "INSERT INTO {CHAT_FTS_STATE_TABLE} (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value"
        ),
        rusqlite::params![key, value],
    )?;
    Ok(())
}

/// 三个触发器是否齐备（巡检判据）。
fn triggers_present(conn: &Connection) -> bool {
    CHAT_FTS_TRIGGER_NAMES.iter().all(|name| {
        conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='trigger' AND name=?1",
            [name],
            |r| r.get::<_, i64>(0),
        )
        .map(|n| n > 0)
        .unwrap_or(false)
    })
}

/// FTS5 能力自检 —— **在 SAVEPOINT 内**插一行幽灵 rowid 再删掉，全程回滚。
///
/// 为什么必须做：触发器由 **SQLite 引擎**执行，若目标库的 SQLite 缺 FTS5 模块，
/// 触发器会让**每一次 `chat_history` INSERT 失败** —— 前端 `insertMessage` 全挂。
/// 宁可索引缺失（检索降级为 LIKE），也绝不让写入路径全挂。
fn fts_capability_probe(conn: &Connection) -> bool {
    let sql = format!(
        "SAVEPOINT yeli_fts_probe;
         INSERT INTO chat_history_fts(rowid, content, parts) VALUES (-1, 'probe', '');
         INSERT INTO chat_history_fts(chat_history_fts, rowid, content, parts)
           VALUES ('delete', -1, 'probe', '');
         ROLLBACK TO yeli_fts_probe;
         RELEASE yeli_fts_probe;"
    );
    conn.execute_batch(&sql).is_ok()
}

/// external-content 的标准全量重建命令（幂等：按内容表逐行重扫）。
fn rebuild_index(conn: &Connection) -> Result<(), String> {
    conn.execute_batch("INSERT INTO chat_history_fts(chat_history_fts) VALUES('rebuild');")
        .map_err(|e| format!("rebuild: {e}"))
}

/// 增量补齐：把 `id > after_id` 的行写进索引（触发器已覆盖时实际为 0 行）。
fn index_rows_after(conn: &Connection, after_id: i64) -> Result<usize, String> {
    conn.execute(
        "INSERT INTO chat_history_fts(rowid, content, parts)
         SELECT id, COALESCE(content,''), COALESCE(parts,'') FROM chat_history WHERE id > ?1",
        [after_id],
    )
    .map_err(|e| format!("index rows after {after_id}: {e}"))
}

fn max_row_id(conn: &Connection) -> Result<i64, String> {
    conn.query_row("SELECT COALESCE(MAX(id), 0) FROM chat_history", [], |r| {
        r.get::<_, i64>(0)
    })
    .map_err(|e| format!("max id: {e}"))
}

/// 建索引（幂等、自愈）。**可在任意 `chat_history` 连接上调用**。
///
/// 步骤（裁决 D8-2）：
///   1. 状态表 ensure；
///   2. 形态指纹变化（含首次 / DDL 改版 / 加 `force_rebuild`）⇒ DROP 触发器与
///      FTS 表后重建；
///   3. FTS5 能力自检（SAVEPOINT 幽灵行）—— 失败则**不建触发器**并大声留痕；
///   4. **触发器巡检**：三个触发器缺哪个补哪个（"触发器被删"的兜底）；
///   5. **回填**：按 `backfilled_max_id` 三态（无 marker→全量 rebuild；marker 落后于
///      现实→rebuild；否则只补 `id > marker`），随后刷新 marker。
///
/// 返回 `Ok(true)` = 本次真的建/重建/补写过；`Ok(false)` = 已就绪，什么都没做。
/// 失败只应由调用方记日志（索引是增强不是依赖）。
pub fn ensure_chat_index(conn: &Connection, force_rebuild: bool) -> Result<bool, String> {
    // ⚠️ 先确保内容表存在：触发器 `ON chat_history` 在表缺失时会直接建表失败
    // （`no such table: main.chat_history`）。启动路径可能早于前端 `initDB`
    // 跑到这里（全新安装时库文件都还不存在）——自足比依赖调用时序更稳。
    crate::chat_history::ensure_chat_history_schema(conn)
        .map_err(|e| format!("chat_history: {e}"))?;
    conn.execute_batch(CHAT_FTS_STATE_DDL)
        .map_err(|e| format!("state ddl: {e}"))?;

    let expected = expected_shape_fingerprint();
    let shape_changed = state_get(conn, "shape_fingerprint").as_deref() != Some(expected.as_str());

    if shape_changed || force_rebuild {
        // DROP 级联带走 shadow 表；触发器随之消失，下方重建。
        conn.execute_batch(
            "DROP TRIGGER IF EXISTS chat_history_fts_ai;
             DROP TRIGGER IF EXISTS chat_history_fts_ad;
             DROP TRIGGER IF EXISTS chat_history_fts_au;
             DROP TABLE IF EXISTS chat_history_fts;",
        )
        .map_err(|e| format!("drop stale index: {e}"))?;
    }

    conn.execute_batch(CHAT_FTS_DDL)
        .map_err(|e| format!("fts ddl: {e}"))?;

    // ── 能力自检 → 决定要不要建触发器 ──
    let capable = fts_capability_probe(conn);
    if capable {
        conn.execute_batch(CHAT_FTS_TRIGGERS)
            .map_err(|e| format!("fts triggers: {e}"))?;
    }

    // ── 回填（marker 三态；⚠️ 不得用 count(*) FROM chat_history_fts 代替）──
    let max_id = max_row_id(conn)?;
    let marker: Option<i64> = state_get(conn, "backfilled_max_id").and_then(|v| v.parse().ok());
    let mut wrote = shape_changed || force_rebuild;
    match marker {
        // 无 marker（首次）：全量重建
        None => {
            rebuild_index(conn)?;
            wrote = true;
        }
        // marker 落后于现实（行被删过）：全量重建
        Some(m) if max_id < m => {
            rebuild_index(conn)?;
            wrote = true;
        }
        // 正常：只补触发器未覆盖的尾巴
        Some(m) if max_id > m => {
            index_rows_after(conn, m)?;
            wrote = true;
        }
        Some(_) => {}
    }
    state_set(conn, "backfilled_max_id", &max_id.to_string())
        .map_err(|e| format!("state marker: {e}"))?;
    state_set(conn, "shape_fingerprint", &expected).map_err(|e| format!("state shape: {e}"))?;

    if wrote && !capable {
        return Err(
            "FTS5 能力自检失败：索引已建立但未挂触发器（检索降级为 LIKE；写入路径未受影响）".into(),
        );
    }
    // 巡检一次（刚建过触发器时必然齐备；此处覆盖"被外部删掉"的情况）
    if !triggers_present(conn) && !capable {
        return Err("触发器缺失且 FTS5 不可用".into());
    }

    Ok(wrote)
}

/// 带缓存版 ensure：本路径已就绪就直接返回；否则真跑一次。
///
/// 缓存键 = `Connection::path()`（生产恒为一个库；测试里各 mock 库互不干扰）。
/// 缓存命中时不做触发器巡检（热路径）；触发器若被外部删掉，由 `archive_search`
/// 的降级路径（LIKE）兜底，不做每次巡检。
pub fn ensure_chat_index_cached(conn: &Connection) -> Result<bool, String> {
    let key = conn.path().map(|p| p.to_string());
    if let Some(k) = key.as_deref() {
        if let Ok(g) = INDEX_READY_PATH.lock() {
            if g.as_deref() == Some(k) {
                return Ok(false);
            }
        }
    }
    let result = ensure_chat_index(conn, false);
    if result.is_ok() {
        if let Some(k) = key {
            if let Ok(mut g) = INDEX_READY_PATH.lock() {
                *g = Some(k);
            }
        }
    }
    result
}

/// 启动时确保索引就绪（app 壳 `lib.rs` setup 调用）。
///
/// ⚠️ 时序意义：这是**触发器先于任何写入存在**的保证。Rust setup 在窗口加载
/// 之前跑完，此后前端才可能写 user 行 —— 于是不存在「行写进去了但索引没跟上」
/// 的窗口。首次上线时靠 `rebuild` 把存量行补齐。
pub async fn ensure_chat_index_on_startup<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    let app2 = app.clone();
    let result = tokio::task::spawn_blocking(move || -> Result<bool, String> {
        let data_dir = app2
            .path()
            .app_data_dir()
            .map_err(|e| format!("app_data_dir: {e}"))?;
        let db_path = data_dir.join("data").join("yeli.db");
        let conn = Connection::open(&db_path).map_err(|e| format!("open: {e}"))?;
        conn.execute_batch("PRAGMA busy_timeout=5000;")
            .map_err(|e| format!("pragma: {e}"))?;
        ensure_chat_index(&conn, false)
    })
    .await
    .unwrap_or_else(|e| Err(format!("join: {e}")));

    match result {
        Ok(true) => crate::emit_log(
            app,
            "info",
            "ChatArchive",
            "全量对话记录索引已建立/重建（chat_history_fts，trigram + 触发器）",
        ),
        Ok(false) => {}
        Err(e) => crate::emit_log(
            app,
            "error",
            "ChatArchive",
            &format!("全量对话记录索引不可用（history 工具降级为纯 LIKE 检索）: {e}"),
        ),
    }
}

/// 一条命中（`history` 工具的数据源）。
#[derive(Debug, Clone)]
pub struct ChatHit {
    pub id: i64,
    pub role: String,
    pub session_id: String,
    pub source: String,
    /// SQLite `datetime('now')` 文本（UTC，"YYYY-MM-DD HH:MM:SS"）
    pub created_at: String,
    /// 命中片段（含 `「」` 高亮）
    pub snippet: String,
    /// 片段取自哪一面：`content`（对话原文）| `reasoning`（思考过程）
    pub snippet_from: &'static str,
    /// 是否由 FTS5（BM25）命中；false = LIKE 兜底命中
    pub by_fts: bool,
}

/// 检索范围（对应工具参数 `session`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionScope {
    /// `"all"`（默认）= 跨全部会话
    All,
    /// `"current"` = 仅当前会话
    Current,
    /// 其它值 = 按 session_id **前缀**匹配
    Prefix(String),
}

impl SessionScope {
    /// 解析工具参数 `session`。
    pub fn parse(raw: Option<&str>) -> Self {
        match raw.map(|s| s.trim()) {
            None | Some("") | Some("all") => SessionScope::All,
            Some("current") => SessionScope::Current,
            Some(other) => SessionScope::Prefix(other.to_string()),
        }
    }

    /// 返回文案里的范围描述。
    pub fn describe(&self) -> String {
        match self {
            SessionScope::All => "全部会话".to_string(),
            SessionScope::Current => "当前会话".to_string(),
            SessionScope::Prefix(p) => format!("会话 {p} 前缀"),
        }
    }

    /// 解析成查询侧的两个过滤字段（`None` = 不加条件）。
    pub fn resolve(&self, current_session_id: &str) -> (Option<String>, Option<String>) {
        match self {
            SessionScope::All => (None, None),
            SessionScope::Current => (Some(current_session_id.to_string()), None),
            SessionScope::Prefix(p) => (None, Some(p.clone())),
        }
    }
}

/// 检索请求。
#[derive(Debug, Clone)]
pub struct ChatQuery {
    /// 检索词（自然语言，内部切词）；已截到 `ARCHIVE_QUERY_MAX_CHARS`
    pub text: String,
    /// 原始范围（供返回文案描述用；`session_id`/`session_prefix` 是它的展开）
    pub scope: SessionScope,
    /// 精确 session 过滤（`"current"`）
    pub session_id: Option<String>,
    /// session 前缀过滤
    pub session_prefix: Option<String>,
    /// `Some("user"|"assistant")` 收窄角色
    pub role: Option<String>,
    /// 结果条数上限（调用方已 clamp）
    pub limit: usize,
    /// 命中前后各取多少条原话作为上下文（0 = 不取）
    pub around: usize,
    /// `YYYY-MM-DD`，按 `date(created_at) >=` 过滤
    pub after: Option<String>,
    /// `YYYY-MM-DD`，按 `date(created_at) <=` 过滤
    pub before: Option<String>,
}

impl ChatQuery {
    /// 只填检索词的默认请求（跨会话、limit 10、无上下文）。
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            scope: SessionScope::All,
            session_id: None,
            session_prefix: None,
            role: None,
            limit: ARCHIVE_LIMIT_DEFAULT,
            around: 0,
            after: None,
            before: None,
        }
    }

    /// 从工具的 JSON 入参构造（`current_session_id` = 本回话的 session_id）。
    ///
    /// 参数契约（Rust 与两份 TS 镜像逐字一致，见裁决 §5.1）：
    /// `query`(必填) / `session`(默认 all) / `role` / `limit`(默认 10,上限 50) /
    /// `around`(默认 0,上限 3)。
    pub fn from_tool_args(args: &str, current_session_id: &str) -> Self {
        let input: serde_json::Value =
            serde_json::from_str(args).unwrap_or_else(|_| serde_json::json!({ "query": args }));
        let raw_query = input["query"].as_str().unwrap_or("").trim().to_string();
        let text: String = raw_query.chars().take(ARCHIVE_QUERY_MAX_CHARS).collect();

        let scope = SessionScope::parse(input["session"].as_str());
        let (session_id, session_prefix) = scope.resolve(current_session_id);

        let role = input["role"]
            .as_str()
            .map(|s| s.trim().to_lowercase())
            .filter(|s| s == "user" || s == "assistant");

        let around = (input["around"].as_u64().unwrap_or(0) as usize).min(ARCHIVE_AROUND_MAX);
        let limit_cap = if around > 0 {
            ARCHIVE_LIMIT_MAX_WITH_AROUND
        } else {
            ARCHIVE_LIMIT_MAX
        };
        let limit = (input["limit"]
            .as_u64()
            .unwrap_or(ARCHIVE_LIMIT_DEFAULT as u64) as usize)
            .clamp(1, limit_cap);

        Self {
            text,
            scope,
            session_id,
            session_prefix,
            role,
            limit,
            around,
            after: input["after"].as_str().map(|s| s.to_string()),
            before: input["before"].as_str().map(|s| s.to_string()),
        }
    }
}

/// 命中片段两侧保留的字符数。
const SNIPPET_RADIUS: usize = 60;

/// 把检索串切成 token：连续的字母/数字/汉字/下划线算一个 token。
/// 这里切的是**用户输入**（决定哪些 token 能进 MATCH —— ≥3 字），与 FTS5
/// `trigram` 的分词边界无关。
fn split_tokens(q: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in q.chars() {
        let is_word = ch.is_alphanumeric() || ch == '_' || is_cjk(ch);
        if is_word {
            cur.push(ch);
        } else if !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// CJK 判定（汉字/假名/谚文/全角）。
fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x3000..=0x303F
        | 0xFF00..=0xFFEF | 0xAC00..=0xD7AF | 0x3040..=0x30FF)
}

fn char_len(s: &str) -> usize {
    s.chars().count()
}

/// FTS5 字符串字面量（短语）转义：内部 `"` 必须**双写**。
///
/// ⚠️ 不转义会直接抛 `unterminated string` —— 实测：查询串含一个 `"` 即炸。
/// 括号 / `*` / `NEAR` 包进短语字面量后都安全，只有 `"` 需要处理。
fn fts_phrase(tok: &str) -> String {
    format!("\"{}\"", tok.replace('"', "\"\""))
}

/// LIKE 元字符转义（`\` 先转义，再转 `%`/`_`；配合 SQL `ESCAPE '\'`）。
pub(crate) fn escape_like(q: &str) -> String {
    q.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

/// 取 `text` 里第一个命中词附近的窗口，命中词用 `「」` 括起。
/// 字符级（不是字节级）裁剪 —— 中文多字节下按字节切会 panic 或切出半个字。
fn window_snippet(text: &str, needles: &[String]) -> String {
    let chars: Vec<char> = text.chars().collect();
    let lowered: Vec<char> = text.to_lowercase().chars().collect();
    // to_lowercase 可能改变字符数（极少数字符），此时退回原串做大小写敏感匹配
    let hay: &[char] = if lowered.len() == chars.len() {
        &lowered
    } else {
        &chars
    };

    let mut hit: Option<(usize, usize)> = None;
    for n in needles {
        if n.is_empty() {
            continue;
        }
        let n_chars: Vec<char> = n.to_lowercase().chars().collect();
        if n_chars.is_empty() || n_chars.len() > hay.len() {
            continue;
        }
        for i in 0..=(hay.len() - n_chars.len()) {
            if hay[i..i + n_chars.len()] == n_chars[..] {
                match hit {
                    Some((h, _)) if h <= i => {}
                    _ => hit = Some((i, n_chars.len())),
                }
                break;
            }
        }
    }

    match hit {
        None => {
            let head: String = chars.iter().take(SNIPPET_RADIUS * 2).collect();
            if chars.len() > SNIPPET_RADIUS * 2 {
                format!("{head}…")
            } else {
                head
            }
        }
        Some((i, len)) => {
            let start = i.saturating_sub(SNIPPET_RADIUS);
            let end = (i + len + SNIPPET_RADIUS).min(chars.len());
            let mut s = String::new();
            if start > 0 {
                s.push('…');
            }
            s.extend(&chars[start..i]);
            s.push('「');
            s.extend(&chars[i..i + len]);
            s.push('」');
            s.extend(&chars[i + len..end]);
            if end < chars.len() {
                s.push('…');
            }
            s
        }
    }
}

/// 从 `parts` JSON 里取可读文本（reasoning 优先，其次各 text 段）。
/// 直接把 JSON 原文当摘要给 LLM 会带一堆 `\"kind\":\"text\"` 噪声 —— 不值当。
fn parts_readable(parts_json: &str) -> String {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(parts_json) else {
        return String::new();
    };
    let Some(arr) = v.as_array() else {
        return String::new();
    };
    let mut buf = String::new();
    for seg in arr {
        if !matches!(
            seg.get("kind").and_then(|k| k.as_str()),
            Some("reasoning") | Some("text")
        ) {
            continue;
        }
        if let Some(t) = seg.get("text").and_then(|t| t.as_str()) {
            buf.push_str(t);
            buf.push('\n');
        }
    }
    buf
}

fn contains_any(text: &str, needles: &[String]) -> bool {
    let lowered = text.to_lowercase();
    needles
        .iter()
        .any(|n| !n.is_empty() && lowered.contains(&n.to_lowercase()))
}

/// 追加一条过滤条件：`val` 进参数表，`frag` 里的 `?` 占位用它的 1-based 序号替换。
///
/// ⚠️ 序号必须**先 push 再取 len**，否则与参数表错位（会静默绑错值）。
fn add_filter(
    sql: &mut String,
    params: &mut Vec<Box<dyn rusqlite::ToSql>>,
    frag: &str,
    val: String,
) {
    params.push(Box::new(val));
    sql.push_str(&frag.replace('?', &format!("?{}", params.len())));
}

/// 构造过滤子句 + 参数（session_id / session_prefix / role / after / before）。
fn push_filters(
    sql: &mut String,
    params: &mut Vec<Box<dyn rusqlite::ToSql>>,
    alias: &str,
    q: &ChatQuery,
) {
    if let Some(sid) = q.session_id.as_deref().filter(|s| !s.is_empty()) {
        add_filter(
            sql,
            params,
            &format!(" AND {alias}.session_id = ?"),
            sid.to_string(),
        );
    }
    if let Some(p) = q.session_prefix.as_deref().filter(|s| !s.is_empty()) {
        add_filter(
            sql,
            params,
            &format!(" AND {alias}.session_id LIKE ? || '%'"),
            escape_like(p),
        );
    }
    if let Some(role) = q.role.as_deref().filter(|s| !s.is_empty()) {
        add_filter(
            sql,
            params,
            &format!(" AND {alias}.role = ?"),
            role.to_string(),
        );
    }
    if let Some(after) = q.after.as_deref().filter(|s| !s.is_empty()) {
        add_filter(
            sql,
            params,
            &format!(" AND date({alias}.created_at) >= date(?)"),
            after.to_string(),
        );
    }
    if let Some(before) = q.before.as_deref().filter(|s| !s.is_empty()) {
        add_filter(
            sql,
            params,
            &format!(" AND date({alias}.created_at) <= date(?)"),
            before.to_string(),
        );
    }
}

/// 一行原始命中（七列，与两条 SQL 的 SELECT 顺序一致）。
type RawRow = (i64, String, String, String, String, String, String);

fn map_raw(r: &rusqlite::Row<'_>) -> Result<RawRow, rusqlite::Error> {
    Ok((
        r.get::<_, i64>(0)?,
        r.get::<_, String>(1)?,
        r.get::<_, String>(2)?,
        r.get::<_, String>(3)?,
        r.get::<_, String>(4)?,
        r.get::<_, String>(5)?,
        r.get::<_, String>(6)?,
    ))
}

/// 由一行原始数据造一条命中：片段优先取自正文，正文无命中时取自 reasoning 的
/// 可读文本（而非 JSON 原文）。
fn make_hit(row: RawRow, tokens: &[String], by_fts: bool) -> ChatHit {
    let (id, role, session_id, source, created_at, content, parts_json) = row;
    let (snippet, snippet_from) = if contains_any(&content, tokens) {
        (window_snippet(&content, tokens), "content")
    } else {
        let readable = parts_readable(&parts_json);
        if contains_any(&readable, tokens) {
            (window_snippet(&readable, tokens), "reasoning")
        } else {
            // FTS 命中但字面量不在这两条里（例如只命中工具段 JSON）：
            // 退回正文开头，至少给出可读上下文
            (window_snippet(&content, tokens), "content")
        }
    };
    ChatHit {
        id,
        role,
        session_id,
        source,
        created_at,
        snippet,
        snippet_from,
        by_fts,
    }
}

/// 执行检索（同步；调用方负责 `spawn_blocking`）。
///
/// 两段式：
///   1. **FTS5**：≥3 字的 token 组 `"a" OR "b"` 走 `MATCH`，`bm25()` 排序
///      （content 权重 10、parts 权重 1，避免工具 JSON 压过正文）；
///   2. **LIKE 兜底**：≤2 字 token（trigram 结构性失效）以及「FTS 命中不足
///      limit」时补齐 —— 按 id 倒序追加，跳过已在 1 中的 id。
///
/// 任何 FTS 侧失败（表缺失 / 触发器被删 / FTS5 不可用）都**不让检索失败**：
/// 整段跳过落到 LIKE 分支 —— 检索是增强不是依赖，工具永不失能。
pub fn archive_search(conn: &Connection, q: &ChatQuery) -> Result<Vec<ChatHit>, String> {
    let tokens = split_tokens(&q.text);
    let (long_tokens, short_tokens): (Vec<String>, Vec<String>) =
        tokens.iter().cloned().partition(|t| char_len(t) >= 3);

    let mut hits: Vec<ChatHit> = Vec::new();
    let mut seen: std::collections::HashSet<i64> = std::collections::HashSet::new();

    // ── 第一段：FTS5 MATCH ──────────────────────────────────────────────
    if !long_tokens.is_empty() {
        let match_expr = long_tokens
            .iter()
            .map(|t| fts_phrase(t))
            .collect::<Vec<_>>()
            .join(" OR ");
        let mut sql = String::from(
            "SELECT c.id, c.role, COALESCE(c.session_id,''), COALESCE(c.source,''),
                    COALESCE(c.created_at,''), COALESCE(c.content,''), COALESCE(c.parts,'')
             FROM chat_history_fts f JOIN chat_history c ON c.id = f.rowid
             WHERE chat_history_fts MATCH ?1",
        );
        let mut params: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(match_expr)];
        push_filters(&mut sql, &mut params, "c", q);
        params.push(Box::new(q.limit as i64));
        sql.push_str(&format!(
            " ORDER BY bm25(chat_history_fts, 10.0, 1.0) ASC, c.id DESC LIMIT ?{}",
            params.len()
        ));

        if let Ok(mut stmt) = conn.prepare(&sql) {
            let refs: Vec<&dyn rusqlite::ToSql> = params.iter().map(|p| p.as_ref()).collect();
            if let Ok(rows) = stmt.query_map(refs.as_slice(), map_raw) {
                for row in rows.flatten() {
                    let id = row.0;
                    if seen.insert(id) {
                        hits.push(make_hit(row, &tokens, true));
                    }
                }
            }
        }
    }

    // ── 第二段：LIKE 兜底 ──────────────────────────────────────────────
    // 触发条件：有 ≤2 字 token（trigram 结构性漏），或 FTS 没喂满 limit。
    let need_like = !short_tokens.is_empty() || hits.len() < q.limit;
    if need_like && hits.len() < q.limit {
        // 空 token（整串都是标点等）时退化为"整串 LIKE"
        let like_tokens: Vec<String> = if !short_tokens.is_empty() {
            short_tokens.clone()
        } else if !tokens.is_empty() {
            tokens.clone()
        } else if !q.text.trim().is_empty() {
            vec![q.text.trim().to_string()]
        } else {
            Vec::new()
        };
        if !like_tokens.is_empty() {
            let mut sql = String::from(
                "SELECT c.id, c.role, COALESCE(c.session_id,''), COALESCE(c.source,''),
                        COALESCE(c.created_at,''), COALESCE(c.content,''), COALESCE(c.parts,'')
                 FROM chat_history c WHERE (",
            );
            let mut params: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
            for (i, t) in like_tokens.iter().enumerate() {
                if i > 0 {
                    sql.push_str(" OR ");
                }
                params.push(Box::new(format!("%{}%", escape_like(t))));
                let idx = params.len();
                sql.push_str(&format!(
                    "(c.content LIKE ?{idx} ESCAPE '\\' OR c.parts LIKE ?{idx} ESCAPE '\\')"
                ));
            }
            sql.push(')');
            push_filters(&mut sql, &mut params, "c", q);
            params.push(Box::new((q.limit * 2) as i64));
            sql.push_str(&format!(" ORDER BY c.id DESC LIMIT ?{}", params.len()));

            if let Ok(mut stmt) = conn.prepare(&sql) {
                let refs: Vec<&dyn rusqlite::ToSql> = params.iter().map(|p| p.as_ref()).collect();
                if let Ok(rows) = stmt.query_map(refs.as_slice(), map_raw) {
                    for row in rows.flatten() {
                        if hits.len() >= q.limit {
                            break;
                        }
                        let id = row.0;
                        if seen.insert(id) {
                            hits.push(make_hit(row, &tokens, false));
                        }
                    }
                }
            }
        }
    }

    Ok(hits)
}

/// 全量范围内的命中条数（只用于"当前会话 0 命中但全量有 N 条"的兜底提示）。
/// 取上限 `ARCHIVE_LIMIT_MAX`，即提示语里最多报 50。
pub fn archive_count_all(conn: &Connection, q: &ChatQuery) -> usize {
    let mut probe = q.clone();
    probe.session_id = None;
    probe.session_prefix = None;
    probe.limit = ARCHIVE_LIMIT_MAX;
    probe.around = 0;
    archive_search(conn, &probe).map(|v| v.len()).unwrap_or(0)
}

/// 取命中前后的原话上下文（同会话、按 id 相邻），返回 `(id, role, content)`。
/// 用于回答「这前后发生了什么」—— 单条命中脱离上下文经常看不懂。
pub fn context_around(
    conn: &Connection,
    hit_id: i64,
    session_id: &str,
    radius: usize,
) -> Vec<(i64, String, String)> {
    if radius == 0 {
        return Vec::new();
    }
    let lo = hit_id - radius as i64;
    let hi = hit_id + radius as i64;
    let mut out = Vec::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT id, role, COALESCE(content,'') FROM chat_history
         WHERE session_id = ?1 AND id BETWEEN ?2 AND ?3 AND id <> ?4 ORDER BY id ASC",
    ) {
        if let Ok(rows) = stmt.query_map(rusqlite::params![session_id, lo, hi, hit_id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        }) {
            out.extend(rows.flatten());
        }
    }
    out
}

/// 渲染给 LLM 的检索结果文案（裁决 §5.2 逐字模板）。
///
/// `total_elsewhere`：仅当**范围收窄**（`current`/前缀）且本次 0 命中时，调用方
/// 传入"全量范围内的命中数"，用于主动告诉模型可以放宽范围重试 —— 把三层查找
/// 顺序从"提示词里的建议"变成"工具层面的引导"。
pub fn format_hits(
    hits: &[(ChatHit, Vec<(i64, String, String)>)],
    scope: &SessionScope,
    query: &str,
    current_session_id: &str,
    total_elsewhere: Option<usize>,
) -> String {
    if hits.is_empty() {
        let short_hint = if split_tokens(query).iter().all(|t| char_len(t) < 3) {
            "（关键词较短，字面兜底召回较窄，可换更长的词再试。）"
        } else {
            ""
        };
        return match (scope, total_elsewhere) {
            (SessionScope::All, _) => {
                format!("全量对话记录中没有找到包含「{query}」的内容。{short_hint}")
            }
            (_, Some(n)) if n > 0 => format!(
                "当前会话中没有找到包含「{query}」的原文；全量对话记录里有 {n} 条命中，可用 session:\"all\" 跨会话检索。"
            ),
            _ => format!("{short_hint}在当前范围内没有找到包含「{query}」的原文。"),
        };
    }

    let mut lines: Vec<String> = Vec::new();
    lines.push(format!(
        "在全量对话记录中命中 {} 条（{}，按相关度排序；每条的 snippet 是命中处原文）：",
        hits.len(),
        scope.describe()
    ));
    for (i, (h, ctx)) in hits.iter().enumerate() {
        let who = if h.role == "user" { "用户" } else { "助手" };
        let mine = if h.session_id == current_session_id {
            "[本会话]"
        } else {
            ""
        };
        lines.push(format!(
            "[{}] {} · {} · {}{}\n    …{}…",
            i + 1,
            h.created_at,
            who,
            h.session_id,
            mine,
            h.snippet
        ));
        if !ctx.is_empty() {
            lines.push("↳ 上文/下文（同会话原文）：".to_string());
            for (_, role, content) in ctx {
                let who = if role == "user" { "用户" } else { "助手" };
                let brief: String = content
                    .chars()
                    .take(ARCHIVE_CONTEXT_EXCERPT_CHARS)
                    .collect();
                let ellipsis = if content.chars().count() > ARCHIVE_CONTEXT_EXCERPT_CHARS {
                    "…"
                } else {
                    ""
                };
                lines.push(format!("  · {who}：{brief}{ellipsis}"));
            }
        }
    }
    lines.join("\n")
}

/// 检索 + 上下文（自开连接的异步包装；失败返回空 Vec —— 检索是增强不是依赖）。
pub async fn search_chat_history<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    q: ChatQuery,
) -> Vec<(ChatHit, Vec<(i64, String, String)>)> {
    let app2 = app.clone();
    tokio::task::spawn_blocking(move || -> Vec<(ChatHit, Vec<(i64, String, String)>)> {
        let Some(data_dir) = crate::db_open::app_data_dir_logged(&app2, "聊天检索") else {
            return Vec::new();
        };
        let db_path = data_dir.join("data").join("yeli.db");
        let Some(conn) = crate::db_open::open_db_or_none(&db_path, "聊天检索") else {
            return Vec::new();
        };
        if let Err(e) = conn.execute_batch("PRAGMA busy_timeout=3000;") {
            tracing::warn!("busy_timeout=3000 没设上 ⇒ 并发写会随机报 database is locked：{e}");
        }
        // 索引缺失（旧库 / 触发器被删 / FTS5 不可用）时就地补建 —— 幂等且带
        // 进程级缓存。补建失败不影响本次检索（自动降级为纯 LIKE），但要留痕：
        // "索引静默失效"正是本设计要防的那类缺陷。
        if let Err(e) = ensure_chat_index_cached(&conn) {
            crate::emit_log(
                &app2,
                "warn",
                "ChatArchive",
                &format!("全量对话记录索引不可用，本次检索降级为纯 LIKE: {e}"),
            );
        }
        let Ok(hits) = archive_search(&conn, &q) else {
            return Vec::new();
        };
        hits.into_iter()
            .map(|h| {
                let ctx = if q.around > 0 {
                    context_around(&conn, h.id, &h.session_id, q.around)
                } else {
                    Vec::new()
                };
                (h, ctx)
            })
            .collect()
    })
    .await
    .unwrap_or_default()
}

/// 范围收窄时的"全量还有多少条"探测（供 `format_hits` 的兜底提示）。
pub async fn count_matches_across_all_sessions<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    q: ChatQuery,
) -> Option<usize> {
    let app2 = app.clone();
    tokio::task::spawn_blocking(move || -> Option<usize> {
        let data_dir = crate::db_open::app_data_dir_logged(&app2, "归档计数")?;
        let db_path = data_dir.join("data").join("yeli.db");
        let conn = crate::db_open::open_db_or_none(&db_path, "归档计数")?;
        if let Err(e) = conn.execute_batch("PRAGMA busy_timeout=3000;") {
            tracing::warn!("busy_timeout=3000 没设上 ⇒ 并发写会随机报 database is locked：{e}");
        }
        Some(archive_count_all(&conn, &q))
    })
    .await
    .ok()
    .flatten()
}

/// 显式触发一次全量重建（索引与 `chat_history` 漂移时的自愈入口）。
pub async fn rebuild_chat_index<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
) -> Result<(), String> {
    let app2 = app.clone();
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        let data_dir = app2
            .path()
            .app_data_dir()
            .map_err(|e| format!("app_data_dir: {e}"))?;
        let db_path = data_dir.join("data").join("yeli.db");
        let conn = Connection::open(&db_path).map_err(|e| format!("open: {e}"))?;
        if let Err(e) = conn.execute_batch("PRAGMA busy_timeout=5000;") {
            tracing::warn!("busy_timeout=5000 没设上 ⇒ 并发写会随机报 database is locked：{e}");
        }
        ensure_chat_index(&conn, true).map(|_| ())
    })
    .await
    .map_err(|e| format!("join: {e}"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 生产同形的 `chat_history` 建表语句（含裁决 D6-(d)/(d2) 新增的 `turn_id`/`meta`）。
    const CHAT_HISTORY_DDL: &str = "
        CREATE TABLE IF NOT EXISTS chat_history (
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
        );";

    /// 裸库（**不建索引**）—— 供回填类测试造"存量数据早于索引"的场景。
    fn bare_db() -> (Connection, tempfile::TempDir) {
        let dir = tempfile::tempdir().expect("tempdir");
        let conn = Connection::open(dir.path().join("yeli.db")).expect("open");
        conn.execute_batch(&format!(
            "PRAGMA journal_mode=WAL; PRAGMA busy_timeout=5000;{CHAT_HISTORY_DDL}"
        ))
        .expect("schema");
        (conn, dir)
    }

    /// 建好索引的库。返回 `TempDir` 由调用方持有 —— 否则临时目录先于连接被删
    /// （Windows 上文件占用会删不掉）。
    fn build_db() -> (Connection, tempfile::TempDir) {
        let (conn, dir) = bare_db();
        ensure_chat_index(&conn, false).expect("ensure index");
        (conn, dir)
    }

    fn insert(conn: &Connection, role: &str, content: &str, sid: &str, parts: Option<&str>) {
        conn.execute(
            "INSERT INTO chat_history (role, content, session_id, source, parts)
             VALUES (?1, ?2, ?3, 'local', ?4)",
            rusqlite::params![role, content, sid, parts],
        )
        .expect("insert");
    }

    /// 真机冒烟（**只读生产库副本，绝不打开原库**）。
    ///
    /// ```bash
    /// cargo test -p yeli-core --lib real_db_copy_smoke -- --ignored --nocapture
    /// ```
    /// 默认取 `%APPDATA%/com.fg.yeli/data`；可用 `YELI_SMOKE_DATA_DIR` 覆盖。
    ///
    /// 为什么只读副本：原库带 `-wal`，与正在运行的 app 并发打开会污染 WAL。
    /// 覆盖点：库能被打开、索引能建、三个触发器在、存量行能按中文命中
    /// （≥3 字走 FTS、2 字走 LIKE 兜底）——即"真实数据 + 真实实现"相容性。
    #[test]
    #[ignore = "真机冒烟：需显式 --ignored，且依赖本机生产库副本"]
    fn test_real_db_copy_smoke() {
        let src_dir = std::env::var("YELI_SMOKE_DATA_DIR").unwrap_or_else(|_| {
            let home = std::env::var("APPDATA").unwrap_or_default();
            format!("{home}\\com.fg.yeli\\data")
        });
        let src = std::path::Path::new(&src_dir).join("yeli.db");
        assert!(src.exists(), "找不到生产库副本源: {}", src.display());

        let dir = tempfile::tempdir().expect("tempdir");
        for suffix in ["", "-wal", "-shm"] {
            let from = std::path::PathBuf::from(format!("{}{suffix}", src.display()));
            if from.exists() {
                std::fs::copy(&from, dir.path().join(format!("yeli.db{suffix}")))
                    .expect("复制库文件");
            }
        }
        let conn = Connection::open(dir.path().join("yeli.db")).expect("open copy");
        let rows: i64 = conn
            .query_row("SELECT COUNT(*) FROM chat_history", [], |r| r.get(0))
            .unwrap_or(0);
        println!("[smoke] chat_history 行数 = {rows}");
        assert!(rows > 0, "副本里没有对话数据，冒烟无意义");

        let built = ensure_chat_index(&conn, false).expect("ensure on real copy");
        println!("[smoke] ensure 建/重建 = {built}");
        assert!(triggers_present(&conn), "三个触发器必须就位");

        // 取一条真实长内容，**从里面切出真正的词**（不能直接取前 N 个字符：真实
        // 对话常以「呜……」「（笑）」这类标点开头，标点会把 token 切碎）。
        let sample: String = conn
            .query_row(
                "SELECT content FROM chat_history
                 WHERE content IS NOT NULL AND length(content) >= 40
                 ORDER BY id DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .expect("样本行");
        let tokens = split_tokens(&sample);
        let long_tok = tokens
            .iter()
            .find(|t| char_len(t) >= 4)
            .expect("真实语料里应有 ≥4 字的连续词");
        let long_q: String = long_tok.chars().take(4).collect();
        let short_tok = tokens
            .iter()
            .find(|t| char_len(t) >= 2)
            .expect("真实语料里应有 ≥2 字的连续词");
        let short_q: String = short_tok.chars().take(2).collect();

        let long_hits = archive_search(&conn, &ChatQuery::new(long_q.clone())).expect("search");
        println!(
            "[smoke] 4 字查询 {:?} → {} 条（by_fts={:?}）",
            long_q,
            long_hits.len(),
            long_hits.iter().map(|h| h.by_fts).collect::<Vec<_>>()
        );
        assert!(!long_hits.is_empty(), "真实语料的 4 字片段必须命中");
        assert!(long_hits[0].by_fts, "≥3 字必须走 FTS（否则索引没建起来）");

        let short_hits = archive_search(&conn, &ChatQuery::new(short_q.clone())).expect("search");
        println!("[smoke] 2 字查询 {:?} → {} 条", short_q, short_hits.len());
        assert!(
            !short_hits.is_empty(),
            "真实语料的 2 字片段必须经 LIKE 兜底命中"
        );

        let total: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='trigger' AND name LIKE 'chat_history_fts_%'",
                [],
                |r| r.get(0),
            )
            .expect("count triggers");
        assert_eq!(total, 3, "应恰有三个同步触发器");
    }

    /// T3｜触发器自动索引**外部写入方**（模拟前端 plugin-sql 直接 INSERT）。
    /// 拦：把同步改成"Rust 写时手动 INSERT 索引"（dual-write gap 回归）。
    #[test]
    fn test_external_writer_is_indexed_by_trigger() {
        let (conn, _dir) = build_db();
        // 不经过任何 Rust 写函数，直接 SQL 写入 —— 等价于前端 insertMessage
        conn.execute(
            "INSERT INTO chat_history (role, content, session_id, source, turn_id)
             VALUES ('user', '我喜欢喝美式咖啡，不加糖', 's1', 'local', 'turn-1')",
            [],
        )
        .expect("external insert");

        let hits = archive_search(&conn, &ChatQuery::new("美式咖啡")).expect("search");
        assert_eq!(hits.len(), 1, "外部写入行必须由触发器入索引: {hits:?}");
        assert_eq!(hits[0].role, "user");
        assert!(hits[0].by_fts, "≥3 字应由 FTS 命中");
    }

    /// ★ 回归锚：就绪缓存必须**按库路径键控** —— 同一进程内的第二个库也得建到触发器。
    ///
    /// 曾经的写法是一个全局 `AtomicBool`：第一个库 ensure 过之后，第二个库的
    /// `ensure_chat_index_cached` 直接早退 ⇒ **该库永不建触发器 ⇒ 所有写入静默
    /// 不进索引**。本测试就是钉死这个缺陷（实测它会红）。
    #[test]
    fn test_ready_cache_is_keyed_by_db_path() {
        let (c1, _d1) = build_db();
        insert(&c1, "user", "第一个库的独特内容甲乙丙", "s1", None);
        let h1 = archive_search(&c1, &ChatQuery::new("第一个库的独特内容")).expect("s");
        assert_eq!(h1.len(), 1);
        assert!(h1[0].by_fts);

        // 第二个全新库（不同路径）走"带缓存"的 ensure
        let (c2, _d2) = bare_db();
        ensure_chat_index_cached(&c2).expect("cached ensure");
        insert(&c2, "user", "第二个库的独特内容丁戊己", "s1", None);
        let hits = archive_search(&c2, &ChatQuery::new("第二个库的独特内容")).expect("s");
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert!(
            hits[0].by_fts,
            "第二个库也必须建到触发器（就绪缓存不能跨库生效）: {hits:?}"
        );
    }

    /// T1｜★ 守门锚（**不可删**）：中文**双字**查询必须命中。
    ///
    /// `trigram` 对 ≤2 字查询**结构性失效**（滑窗长度决定）。若有人「优化」掉
    /// `archive_search()` 里的 LIKE 兜底，本测试立刻红 —— 这就是"索引静默失效"
    /// 的守门测试。
    #[test]
    fn test_two_char_query_hits_via_like_fallback() {
        let (conn, _dir) = build_db();
        insert(&conn, "user", "我喜欢喝美式咖啡，不加糖", "s1", None);

        let hits = archive_search(&conn, &ChatQuery::new("美式")).expect("search");
        assert_eq!(hits.len(), 1, "双字中文查询必须经 LIKE 兜底命中: {hits:?}");
        assert!(!hits[0].by_fts, "双字走不了 trigram，必须由 LIKE 兜底");
        assert!(
            hits[0].snippet.contains('「'),
            "命中片段应有高亮: {}",
            hits[0].snippet
        );

        // 英文双字同样走兜底
        insert(&conn, "user", "参考 rk 关键字", "s1", None);
        let en = archive_search(&conn, &ChatQuery::new("rk")).expect("search");
        assert!(!en.is_empty(), "英文双字也应命中: {en:?}");
    }

    /// T2｜触发器被删后：`ensure_chat_index` 必须补回，且新行可检索。
    /// 拦：触发器被删/被重构掉而无人发现。
    #[test]
    fn test_missing_trigger_is_recreated_and_row_indexed() {
        let (conn, _dir) = build_db();
        conn.execute_batch("DROP TRIGGER IF EXISTS chat_history_fts_ai;")
            .expect("drop trigger");

        // 复位就绪缓存，模拟"下次进入检索路径时补建"
        reset_index_ready_cache();
        // 触发器缺失时写入仍成功（只是不进索引）
        insert(&conn, "user", "触发器缺失期写入的内容甲乙丙", "s1", None);
        let orphan = archive_search(&conn, &ChatQuery::new("触发器缺失期写入")).expect("s");
        assert!(
            orphan.iter().all(|h| !h.by_fts),
            "触发器不在时该行不应进 FTS 索引（LIKE 兜底仍可命中）: {orphan:?}"
        );

        // 自愈：巡检补建 + 回填
        ensure_chat_index(&conn, false).expect("re-ensure");
        assert!(triggers_present(&conn), "三个触发器必须被补回");
        let healed = archive_search(&conn, &ChatQuery::new("触发器缺失期写入")).expect("s");
        assert_eq!(healed.len(), 1, "回填后必须能命中");
        assert!(healed[0].by_fts, "回填后应走 FTS 命中: {healed:?}");

        // 补建之后新写入的行也必须自动入索引
        insert(&conn, "user", "自愈之后写入的内容丁戊己", "s1", None);
        let after = archive_search(&conn, &ChatQuery::new("自愈之后写入")).expect("s");
        assert_eq!(after.len(), 1);
        assert!(after[0].by_fts, "补建触发器后新行必须自动入索引: {after:?}");
    }

    /// T4｜DELETE 自愈：清会话/删行后不再命中。
    #[test]
    fn test_delete_removes_from_search() {
        let (conn, _dir) = build_db();
        insert(&conn, "user", "会话甲里的独特内容甲乙丙", "s1", None);
        insert(&conn, "user", "会话乙里的独特内容丁戊己", "s2", None);
        assert_eq!(
            archive_search(&conn, &ChatQuery::new("独特内容"))
                .expect("s")
                .len(),
            2
        );

        conn.execute("DELETE FROM chat_history WHERE session_id = 's2'", [])
            .expect("delete");
        let hits = archive_search(&conn, &ChatQuery::new("独特内容")).expect("s");
        assert_eq!(hits.len(), 1, "被删行不应再命中: {hits:?}");
        assert_eq!(hits[0].session_id, "s1");

        // 整会话清空（前端 clearHistoryDB 路径）
        conn.execute("DELETE FROM chat_history WHERE session_id = 's1'", [])
            .expect("clear");
        assert!(archive_search(&conn, &ChatQuery::new("独特内容"))
            .expect("s")
            .is_empty());
    }

    /// T5｜回填：存量数据（早于索引建立）必须在 `ensure_chat_index` 后全部可检索。
    /// 拦：回填路径写错（例如用 `count(*) FROM chat_history_fts` 当判据）。
    #[test]
    fn test_backfill_indexes_pre_existing_rows() {
        let (conn, _dir) = bare_db();
        for i in 0..5 {
            insert(
                &conn,
                "user",
                &format!("存量对话第{i}条独特内容"),
                "s1",
                None,
            );
        }
        // 建索引前：FTS 表不存在 ⇒ 检索只剩 LIKE 兜底（工具不失能，但没有索引命中）
        let indexed_before: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name = 'chat_history_fts'",
                [],
                |r| r.get(0),
            )
            .expect("sqlite_master");
        assert_eq!(indexed_before, 0, "建索引前不应有 FTS 表");
        assert!(
            archive_search(&conn, &ChatQuery::new("存量对话"))
                .expect("s")
                .iter()
                .all(|h| !h.by_fts),
            "无索引时只能走 LIKE 兜底"
        );

        assert!(
            ensure_chat_index(&conn, false).expect("ensure"),
            "首次必须回填"
        );
        let hits = archive_search(&conn, &ChatQuery::new("存量对话")).expect("s");
        assert_eq!(hits.len(), 5, "存量 5 行必须全部进索引");
        assert!(hits.iter().all(|h| h.by_fts), "回填后必须走 FTS: {hits:?}");

        // 幂等：第二次 ensure 不再回填，且内容仍在
        assert!(!ensure_chat_index(&conn, false).expect("second ensure"));
        assert_eq!(
            archive_search(&conn, &ChatQuery::new("存量对话"))
                .expect("s")
                .len(),
            5
        );
    }

    /// 外部内容表的全表扫描读的是**内容表** —— 把该事实钉死，防止后人写下
    /// `count(*) FROM chat_history_fts > 0` 这种永真的回填判据。
    #[test]
    fn test_count_on_external_content_reads_content_table() {
        let (conn, _dir) = build_db();
        insert(&conn, "user", "内容甲乙丙", "s1", None);
        conn.execute_batch("INSERT INTO chat_history_fts(chat_history_fts) VALUES('delete-all');")
            .expect("delete-all");
        let n: i64 = conn
            .query_row("SELECT count(*) FROM chat_history_fts", [], |r| r.get(0))
            .expect("count");
        assert_eq!(
            n, 1,
            "索引清空后 count(*) 仍返回内容表行数 ⇒ 不可作回填判据"
        );
    }

    /// T6｜session / role 过滤：all（默认跨会话）/ current / 前缀 / role。
    #[test]
    fn test_two_char_and_role_and_session_filters() {
        let (conn, _dir) = build_db();
        insert(&conn, "user", "跨会话检索目标内容甲", "s1", None);
        insert(&conn, "assistant", "跨会话检索目标内容乙", "s2", None);
        insert(&conn, "user", "跨会话检索目标内容丙", "im-qq-9", None);

        // 默认 = all（跨会话）
        let all = archive_search(&conn, &ChatQuery::new("目标内容")).expect("s");
        assert_eq!(all.len(), 3, "默认必须跨会话: {all:?}");

        // current
        let mut q = ChatQuery::new("目标内容");
        let (sid, pfx) = SessionScope::Current.resolve("s2");
        q.session_id = sid;
        q.session_prefix = pfx;
        let cur = archive_search(&conn, &q).expect("s");
        assert_eq!(cur.len(), 1, "current 只应命中 s2 那一条: {cur:?}");
        assert_eq!(cur[0].session_id, "s2");
        assert_eq!(cur[0].role, "assistant");

        // 前缀
        let mut q2 = ChatQuery::new("目标内容");
        let (sid2, pfx2) = SessionScope::Prefix("im-".into()).resolve("s2");
        q2.session_id = sid2;
        q2.session_prefix = pfx2;
        let pre = archive_search(&conn, &q2).expect("s");
        assert_eq!(pre.len(), 1);
        assert_eq!(pre[0].session_id, "im-qq-9");

        // role 过滤
        let mut q3 = ChatQuery::new("目标内容");
        q3.role = Some("user".into());
        let users = archive_search(&conn, &q3).expect("s");
        assert_eq!(users.len(), 2, "user 行应 2 条: {users:?}");
        assert!(users.iter().all(|h| h.role == "user"));
    }

    /// T7｜查询注入安全：FTS5 元字符 / `"` / `%` / `_` / `'` 不得炸、不得当通配符。
    #[test]
    fn test_query_injection_is_safe() {
        let (conn, _dir) = build_db();
        insert(&conn, "user", "普通内容甲乙丙", "s1", None);
        for q in [
            "\"",
            "a\"b",
            "x\" OR \"y",
            "\")(*NEAR",
            "(",
            ")",
            "*",
            "NEAR",
            "'",
            "a'b",
        ] {
            let r = archive_search(&conn, &ChatQuery::new(q));
            assert!(r.is_ok(), "查询 {q:?} 不应报错: {:?}", r.err());
        }
        // `%` / `_` 是字面量而非通配符
        assert!(archive_search(&conn, &ChatQuery::new("%"))
            .expect("s")
            .is_empty());
        assert!(archive_search(&conn, &ChatQuery::new("_"))
            .expect("s")
            .is_empty());
    }

    /// T8｜reasoning（parts）也可检索，且片段取可读文本而非 JSON 原文。
    #[test]
    fn test_reasoning_in_parts_is_searchable() {
        let (conn, _dir) = build_db();
        let parts = r#"[{"kind":"reasoning","text":"用户对花生过敏这件事必须记牢"},{"kind":"text","text":"好的"}]"#;
        insert(&conn, "assistant", "好的", "s1", Some(parts));

        let hits = archive_search(&conn, &ChatQuery::new("花生过敏")).expect("s");
        assert_eq!(hits.len(), 1, "reasoning 必须可检索: {hits:?}");
        assert_eq!(hits[0].snippet_from, "reasoning");
        assert!(hits[0].snippet.contains("花生过敏"), "{}", hits[0].snippet);
        assert!(
            !hits[0].snippet.contains("kind"),
            "片段不得是 JSON 原文: {}",
            hits[0].snippet
        );
    }

    /// content 命中优先于 parts 命中（bm25 权重 content=10 / parts=1）。
    #[test]
    fn test_content_hits_rank_before_parts_hits() {
        let (conn, _dir) = build_db();
        let parts = r#"[{"kind":"reasoning","text":"关于草莓蛋糕的推理"}]"#;
        insert(
            &conn,
            "assistant",
            "与关键词无关的短回复",
            "s1",
            Some(parts),
        );
        insert(&conn, "user", "我想吃草莓蛋糕", "s1", None);
        let hits = archive_search(&conn, &ChatQuery::new("草莓蛋糕")).expect("s");
        assert_eq!(hits.len(), 2, "{hits:?}");
        assert_eq!(
            hits[0].snippet_from, "content",
            "正文命中应排在思考命中之前: {hits:?}"
        );
    }

    /// 上下文窗口：命中前后各取 N 条同会话原话，时间正序。
    #[test]
    fn test_context_around_returns_neighbours_in_order() {
        let (conn, _dir) = build_db();
        insert(&conn, "user", "第一句", "s1", None);
        insert(&conn, "assistant", "第二句", "s1", None);
        insert(&conn, "user", "目标句", "s1", None);
        insert(&conn, "assistant", "第四句", "s1", None);
        let hits = archive_search(&conn, &ChatQuery::new("目标句")).expect("s");
        assert_eq!(hits.len(), 1);
        let ctx = context_around(&conn, hits[0].id, "s1", 1);
        let texts: Vec<String> = ctx.into_iter().map(|(_, _, c)| c).collect();
        assert_eq!(texts, vec!["第二句".to_string(), "第四句".to_string()]);
        // 不跨会话
        let other = context_around(&conn, hits[0].id, "s2", 1);
        assert!(other.is_empty());
    }

    /// 工具入参解析：默认值、上限钳制、scope 语义。
    #[test]
    fn test_from_tool_args_defaults_and_caps() {
        let q = ChatQuery::from_tool_args(r#"{"query":"美式咖啡"}"#, "s9");
        assert_eq!(q.text, "美式咖啡");
        assert_eq!(q.limit, ARCHIVE_LIMIT_DEFAULT);
        assert_eq!(q.around, 0);
        assert!(
            q.session_id.is_none() && q.session_prefix.is_none(),
            "默认 all"
        );

        let q2 = ChatQuery::from_tool_args(
            r#"{"query":"x","session":"current","role":"USER","limit":999,"around":9}"#,
            "s9",
        );
        assert_eq!(q2.session_id.as_deref(), Some("s9"));
        assert_eq!(q2.role.as_deref(), Some("user"), "role 应归一化为小写");
        assert_eq!(q2.around, ARCHIVE_AROUND_MAX);
        assert_eq!(
            q2.limit, ARCHIVE_LIMIT_MAX_WITH_AROUND,
            "around>0 时 limit 上限降为 5"
        );

        let q3 = ChatQuery::from_tool_args(r#"{"query":"x","session":"im-qq"}"#, "s9");
        assert_eq!(q3.session_prefix.as_deref(), Some("im-qq"));
        assert_eq!(q3.limit, ARCHIVE_LIMIT_DEFAULT, "不给 limit 时用默认值");

        // around=0 时 limit 上限 50（给大了要钳到 50）
        let q3b = ChatQuery::from_tool_args(r#"{"query":"x","limit":999}"#, "s9");
        assert_eq!(q3b.limit, ARCHIVE_LIMIT_MAX);

        // 超长 query 截断到 200 字符
        let long = "字".repeat(500);
        let q4 = ChatQuery::from_tool_args(&format!(r#"{{"query":"{long}"}}"#), "s9");
        assert_eq!(char_len(&q4.text), ARCHIVE_QUERY_MAX_CHARS);

        // 非法 JSON 退化为"整串当 query"（历史行为）
        let q5 = ChatQuery::from_tool_args("just a raw string", "s9");
        assert_eq!(q5.text, "just a raw string");
    }

    /// 返回文案：命中（含 around 上下文）/0 命中/范围收窄兜底三种形态。
    #[test]
    fn test_format_hits_templates() {
        let (conn, _dir) = build_db();
        insert(&conn, "user", "我叫夜璃", "s1", None);
        insert(&conn, "user", "我喜欢喝美式咖啡", "s1", None);
        insert(&conn, "assistant", "好的，记住了", "s1", None);
        let q = ChatQuery::new("美式");
        let hits = archive_search(&conn, &q).expect("s");
        let with_ctx: Vec<_> = hits
            .into_iter()
            .map(|h| {
                let ctx = context_around(&conn, h.id, &h.session_id, 1);
                (h, ctx)
            })
            .collect();
        let text = format_hits(&with_ctx, &SessionScope::All, "美式", "s1", None);
        assert!(text.contains("全量对话记录中命中 1 条"), "{text}");
        assert!(text.contains("全部会话"), "{text}");
        assert!(text.contains("[本会话]"), "同会话命中应标注: {text}");
        assert!(text.contains("用户"), "{text}");
        // around>0 ⇒ 命中前后原话必须渲染出来（否则 around 参数形同虚设）
        assert!(text.contains("上文/下文"), "应渲染上下文块: {text}");
        assert!(text.contains("我叫夜璃"), "上文应含同会话相邻原话: {text}");
        assert!(
            text.contains("好的，记住了"),
            "下文应含同会话相邻原话: {text}"
        );

        // 0 命中（all）→ 短词提示
        let empty = format_hits(&[], &SessionScope::All, "美式", "s1", None);
        assert!(empty.contains("没有找到"), "{empty}");
        assert!(empty.contains("关键词较短"), "双字词应给提示: {empty}");

        // 0 命中（current）但全量有 N 条 → 引导放宽范围
        let narrowed = format_hits(&[], &SessionScope::Current, "美式", "s1", Some(3));
        assert!(narrowed.contains("session:\"all\""), "{narrowed}");
        assert!(narrowed.contains('3'), "{narrowed}");
    }

    /// 形态指纹变化（模拟 DDL 改版）⇒ 自动 DROP 重建 + 回填，内容不丢。
    #[test]
    fn test_shape_change_triggers_rebuild_and_keeps_content() {
        let (conn, _dir) = build_db();
        insert(&conn, "user", "改版前写入的内容甲乙丙", "s1", None);
        state_set(&conn, "shape_fingerprint", "deadbeefdeadbeef").expect("poison fingerprint");
        assert!(
            ensure_chat_index(&conn, false).expect("re-ensure"),
            "指纹不符必须重建"
        );
        assert_eq!(
            archive_search(&conn, &ChatQuery::new("改版前写入"))
                .expect("s")
                .len(),
            1,
            "重建后存量内容必须仍在索引里"
        );
    }

    /// `force_rebuild` 无条件重建。
    #[test]
    fn test_force_rebuild_reindexes() {
        let (conn, _dir) = build_db();
        insert(&conn, "user", "强制重建检查内容甲乙丙", "s1", None);
        conn.execute_batch("INSERT INTO chat_history_fts(chat_history_fts) VALUES('delete-all');")
            .expect("wipe index");
        assert!(
            archive_search(&conn, &ChatQuery::new("强制重建"))
                .expect("s")
                .iter()
                .all(|h| !h.by_fts),
            "清空索引后应只剩 LIKE 兜底"
        );
        ensure_chat_index(&conn, true).expect("force rebuild");
        let hits = archive_search(&conn, &ChatQuery::new("强制重建")).expect("s");
        assert_eq!(hits.len(), 1);
        assert!(
            hits[0].by_fts,
            "force_rebuild 后必须恢复 FTS 命中: {hits:?}"
        );
    }

    /// limit 收敛；`archive_count_all` 忽略范围过滤。
    #[test]
    fn test_limit_and_count_all() {
        let (conn, _dir) = build_db();
        for i in 0..5 {
            insert(&conn, "user", &format!("重复关键词内容 {i}"), "s1", None);
        }
        insert(&conn, "user", "重复关键词内容 别处", "s2", None);
        let mut q = ChatQuery::new("重复关键词");
        q.limit = 2;
        assert_eq!(archive_search(&conn, &q).expect("s").len(), 2);

        let mut q2 = ChatQuery::new("重复关键词");
        q2.session_id = Some("s1".into());
        assert_eq!(
            archive_count_all(&conn, &q2),
            6,
            "count_all 必须忽略 session 过滤"
        );
    }

    /// `parts` 为 NULL / 非法 JSON 不得影响正文检索，也不得让片段函数 panic。
    #[test]
    fn test_null_and_broken_parts_are_tolerated() {
        let (conn, _dir) = build_db();
        insert(
            &conn,
            "user",
            "正文命中内容甲乙丙",
            "s1",
            Some("not json at all"),
        );
        insert(&conn, "assistant", "另一条正文内容丁戊己", "s1", None);
        let hits = archive_search(&conn, &ChatQuery::new("正文")).expect("s");
        assert_eq!(hits.len(), 2, "{hits:?}");
        assert!(hits.iter().all(|h| h.snippet_from == "content"));
    }

    /// 长文本片段裁剪按字符（不是字节）—— 中文多字节下按字节切会 panic。
    #[test]
    fn test_snippet_is_char_safe_on_long_cjk() {
        let (conn, _dir) = build_db();
        let long = format!("{}目标关键词{}", "前".repeat(500), "后".repeat(500));
        insert(&conn, "user", &long, "s1", None);
        let hits = archive_search(&conn, &ChatQuery::new("目标关键词")).expect("s");
        assert_eq!(hits.len(), 1);
        assert!(
            hits[0].snippet.contains("目标关键词"),
            "{}",
            hits[0].snippet
        );
        assert!(
            hits[0].snippet.starts_with('…'),
            "长文应带省略号: {}",
            hits[0].snippet
        );
    }
}
