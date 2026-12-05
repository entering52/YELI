//! L2 基础服务层 — 旧库合并 + 前端 schema 迁移（阶段三 Commit 3）
//! 职责: 把原先前端 `src/core/Database.ts` 里的两段启动期逻辑下沉到 Rust，并随
//!       `@tauri-apps/plugin-sql` 整条链一起退役：
//!       1. **旧库合并**（原 `ensureMerged`）：`yeli_memory.db` → `data/yeli.db` 的一次性数据搬迁，
//!          `_yeli_merge_state` 标记表守卫幂等，成功后旧库改名 `<文件名>.bak-<ts>`（只改名、不删除）；
//!       2. **前端 schema 迁移**（原 `initDB`，见 [`schema`]）：`schema_version` 驱动的列迁移与废弃表 DROP。
//! 时机: app `setup` 里、窗口创建之前**同步幂等**执行一次（`run_startup`）。不再有「每个窗口各跑一遍」，
//!       原先靠 `INSERT OR IGNORE` + 多窗口并发幂等才站得住的那套假设，现在只剩「重复启动 / 断点续传」。
//! 规则: R2.5.1（SQLite 单一文件）、R2.5.2（版本化迁移）、R2.2.1（生产代码无 unwrap/expect/panic）；
//!       打开库一律走 [`crate::db_open`]（打不开 = 带原因的故障，不折叠成「没有数据」）。
//!
//! 契约（与被迁走的 TS 实现逐条一致，由 `db_merge/tests.rs` 的真实 SQLite 单测钉住）：
//!  - **失败兜底**：任一表复制失败 / 标记写失败 ⇒ **不写标记、不改名旧库**，下次启动自动重试
//!    （已复制行被 `OR IGNORE` 跳过），绝无数据丢失，也绝不让启动失败；
//!  - **旧库只读**：旧库连接上只发 `SELECT`，所有写都落在目标库；
//!  - **缺表 vs 损坏**：旧库表读失败先查 `sqlite_master`——确实缺表 ⇒ 跳过（算成功），
//!    表在却读不动 / 连探针都失败 ⇒ fail-fast（不写标记）；
//!  - **目标表缺失且旧库有行** ⇒ fail-fast，绝不静默跳过；
//!  - **列交集 + 补默认**：只插「旧库列 ∩ 目标库列」；目标「NOT NULL 且无 DEFAULT」列的 NULL 按类型补默认
//!    （TEXT→`''`，INTEGER/REAL/NUMERIC→`0`），防止 `OR IGNORE` 静默吞整行。
//! 与 TS 的有意差异（都在 `tests.rs` 里有对应断言）：
//!  - 每张表的复制包进**一个 IMMEDIATE 事务**（原先是逐批自动提交）：单表要么整表进来要么整表不进来，
//!    且 Rust 无 IPC 往返，不再需要「100 行一批多值 INSERT」；表与表之间仍互相独立（前面成功的表保留）；
//!  - 旧库用 `READ_WRITE`（不带 CREATE）打开：不存在就是打不开，**不会新建空库**；读写模式是为了让关闭时
//!    WAL 能被检查点、不留 `-wal/-shm` 孤儿文件，代码里旧库只发 SELECT。

use rusqlite::{params, types::Value, Connection, OpenFlags, Transaction, TransactionBehavior};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::chat_history::{CHAT_HISTORY_INDEX_DDL, CHAT_HISTORY_TABLE_DDL};
use crate::orchestrator::task_store::task_schema_statements;

mod schema;
pub use schema::migrate_schema;

/// 幂等守卫标记表名（单行守卫：id 恒为 1）。
pub const MERGE_STATE_TABLE: &str = "_yeli_merge_state";

const MERGE_STATE_DDL: &str = "CREATE TABLE IF NOT EXISTS _yeli_merge_state (
    id        INTEGER PRIMARY KEY CHECK (id = 1),
    merged_at INTEGER NOT NULL,
    source_db TEXT NOT NULL
)";

const MARKER_COUNT_SQL: &str = "SELECT COUNT(*) FROM _yeli_merge_state WHERE id = 1";
const MARKER_WRITE_SQL: &str =
    "INSERT OR REPLACE INTO _yeli_merge_state (id, merged_at, source_db) VALUES (1, ?1, ?2)";

/// 需要从旧库复制到目标库的业务表（顺序即执行顺序）：`(表名, 整表 SELECT)`。
///
/// 不复制旧版 `memories` 表（2026-08-15 显式声明）：早期版本的 memories 是已废弃的临时表格式，
/// 其数据从未被 Anima 记忆系统消费（记忆线使用 anima_memories）；列入 copy 反而会把废弃数据带进目标库。
/// 死条目（`history_fts` / `evolution_candidate` / `memory_meta`，活库里不存在，2026-09-23 裁决 D3）
/// 已排除——`tests.rs::config_is_self_consistent` 钉住。
pub const COPY_TABLES: [(&str, &str); 5] = [
    ("chat_history", "SELECT * FROM chat_history"),
    ("schema_version", "SELECT * FROM schema_version"),
    ("task", "SELECT * FROM task"),
    ("task_event", "SELECT * FROM task_event"),
    (
        "delegation_verification",
        "SELECT * FROM delegation_verification",
    ),
];

/// 旧库「是否含任何待迁移表」探针：占位符个数 = [`COPY_TABLES`] 个数（下面的 const 断言钉死）。
const LEGACY_PROBE_SQL: &str = "SELECT COUNT(*) FROM sqlite_master \
     WHERE type = 'table' AND name IN (?1, ?2, ?3, ?4, ?5)";
const _: () = assert!(COPY_TABLES.len() == 5);

/// 旧库某表是否「真的存在」（table 或 view）——区分「表缺失」与「表损坏」。
const LEGACY_HAS_OBJECT_SQL: &str =
    "SELECT COUNT(*) FROM sqlite_master WHERE type IN ('table','view') AND name = ?1";
const TARGET_COLUMNS_SQL: &str =
    "SELECT name, type, \"notnull\", dflt_value FROM pragma_table_info(?1)";

/// 与 `chat_history::open_frontend_conn` 同一组 PRAGMA：WAL 是文件级持久属性，busy_timeout 是连接级设置。
const TARGET_PRAGMAS: &str =
    "PRAGMA journal_mode=WAL; PRAGMA busy_timeout=5000; PRAGMA synchronous=NORMAL;";

// ─────────────────────────────── 结果与计时 ───────────────────────────────

/// 一次合并的结局（与原 TS `MergeTimingReport.outcome` 同名同义，另加「目标库打不开」）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeOutcome {
    /// 数据已搬迁、标记已写、旧库已（尽力）改名备份。
    Merged,
    /// 旧库文件不存在——全新安装 / 早已搬完并改名。
    NoLegacy,
    /// 标记已在：不再复制；旧文件若还在（上次改名失败）则补一次改名。
    AlreadyMerged,
    /// 旧库没有任何待迁移表：无数据可迁，旧文件原样保留，不写标记。
    EmptyLegacy,
    /// 复制 / 标记 / 打开旧库失败：不写标记、不改名，下次启动重试。
    CopyFailed,
    /// 目标库 `data/yeli.db` 打不开（只出现在 [`run_startup_in`]）：本次什么都没做。
    TargetUnavailable,
}

impl MergeOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Merged => "merged",
            Self::NoLegacy => "no-legacy",
            Self::AlreadyMerged => "already-merged",
            Self::EmptyLegacy => "empty-legacy",
            Self::CopyFailed => "copy-failed",
            Self::TargetUnavailable => "target-unavailable",
        }
    }
}

/// 单表复制的结果 + 耗时。
#[derive(Debug, Clone)]
pub struct TableTiming {
    pub name: &'static str,
    pub rows: usize,
    pub ms: f64,
    pub ok: bool,
}

/// 一次合并的完整报告（outcome + 各阶段耗时）。纯观测：不影响任何控制流。
#[derive(Debug, Clone)]
pub struct MergeReport {
    pub outcome: MergeOutcome,
    pub total_ms: f64,
    pub probe_ms: f64,
    pub state_ms: f64,
    pub ddl_ms: f64,
    pub open_legacy_ms: f64,
    pub copy_ms: f64,
    pub marker_ms: f64,
    pub backup_ms: f64,
    pub tables: Vec<TableTiming>,
    pub copied_rows: usize,
    /// 目标表建表 DDL 里失败的条数（只告警、不阻断）。
    pub ddl_failures: usize,
    /// 旧库被改名后的路径（没改名 / 改名失败 = `None`）。
    pub backup_path: Option<PathBuf>,
}

impl MergeReport {
    fn new(outcome: MergeOutcome) -> Self {
        Self {
            outcome,
            total_ms: 0.0,
            probe_ms: 0.0,
            state_ms: 0.0,
            ddl_ms: 0.0,
            open_legacy_ms: 0.0,
            copy_ms: 0.0,
            marker_ms: 0.0,
            backup_ms: 0.0,
            tables: Vec::new(),
            copied_rows: 0,
            ddl_failures: 0,
            backup_path: None,
        }
    }
}

fn ms(since: Instant) -> f64 {
    since.elapsed().as_secs_f64() * 1000.0
}

fn finish(mut r: MergeReport, outcome: MergeOutcome, t_total: Instant) -> MergeReport {
    r.outcome = outcome;
    r.total_ms = ms(t_total);
    log_timing(&r);
    r
}

/// 结构化计时日志（原 TS `[DB][timing] ensureMerged …` 的同形输出，进日志层 / console-room）。
fn log_timing(r: &MergeReport) {
    let tables = r
        .tables
        .iter()
        .map(|t| format!("{}={}{}", t.name, t.rows, if t.ok { "" } else { "(fail)" }))
        .collect::<Vec<_>>()
        .join(",");
    tracing::info!(
        target: "DbMerge",
        "[DB][timing] db_merge outcome={} total={:.1}ms probe={:.1}ms state={:.1}ms ddl={:.1}ms \
         openLegacy={:.1}ms copy={:.1}ms tables={}/{}rows [{}] marker={:.1}ms backup={:.1}ms",
        r.outcome.as_str(),
        r.total_ms,
        r.probe_ms,
        r.state_ms,
        r.ddl_ms,
        r.open_legacy_ms,
        r.copy_ms,
        r.tables.len(),
        r.copied_rows,
        tables,
        r.marker_ms,
        r.backup_ms,
    );
}

// ─────────────────────────────── 路径与连接 ───────────────────────────────

/// 目标库：`<app_data>/data/yeli.db`（与 anima / chat_history 同一文件）。
pub fn target_db_path(app_data: &Path) -> PathBuf {
    app_data.join("data").join("yeli.db")
}

/// 旧独立记忆库：`<app_data>/yeli_memory.db`。
pub fn legacy_db_path(app_data: &Path) -> PathBuf {
    app_data.join(crate::LEGACY_MEMORY_DB_FILE)
}

/// 打开目标库：`db_open` 收口（打不开 ⇒ 带原因的 `Err`，已落日志层）+ 连接级 PRAGMA。
pub fn open_target(path: &Path) -> Result<Connection, String> {
    let conn = crate::db_open::open_db_logged(path, "数据库合并")?;
    conn.execute_batch(TARGET_PRAGMAS).map_err(|e| {
        let reason = format!("数据库合并库 PRAGMA 设置失败 {}：{e}", path.display());
        tracing::warn!(target: "DbOpen", "{reason}");
        reason
    })?;
    Ok(conn)
}

/// 旧库：`READ_WRITE` 不带 `CREATE`——文件不存在就是打不开，**绝不新建空库**。
/// 只发 SELECT；读写模式仅为了关闭时 WAL 能被检查点（只读连接留 `-wal/-shm` 孤儿，改名后会成残骸）。
fn open_legacy(path: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(Duration::from_millis(5000))?;
    Ok(conn)
}

fn close_conn(conn: Connection, what: &str) {
    if let Err((_, e)) = conn.close() {
        tracing::warn!(target: "DbMerge", "关闭{what}连接失败，文件句柄/锁可能残留: {e}");
    }
}

// ─────────────────────────────── 步骤（pub(crate)：测试按步交错驱动）───────────────────────────────

/// 建标记表（幂等）。
pub(crate) fn ensure_marker_table(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(MERGE_STATE_DDL)
}

/// 标记是否已写。
pub(crate) fn is_merged(conn: &Connection) -> rusqlite::Result<bool> {
    conn.query_row(MARKER_COUNT_SQL, [], |r| r.get::<_, i64>(0))
        .map(|n| n > 0)
}

/// 写标记（`INSERT OR REPLACE`，单行守卫 id=1；`source_db` 是路径字符串，走绑定参数，不内插）。
pub(crate) fn write_marker(conn: &Connection, now_ms: i64, source: &str) -> rusqlite::Result<()> {
    conn.execute(MARKER_WRITE_SQL, params![now_ms, source])
        .map(|_| ())
}

/// 建目标库里前端表（幂等）。**逐条**执行：一条 DDL 失败只告警，其余照建，不阻断数据复制
/// （FTS5 之类不可用 / 同名对象占位）。返回失败条数。
pub(crate) fn create_target_tables(conn: &Connection) -> usize {
    let mut failed = 0;
    let head = [
        CHAT_HISTORY_TABLE_DDL,
        schema::SCHEMA_VERSION_DDL,
        CHAT_HISTORY_INDEX_DDL,
    ];
    for ddl in head.into_iter().chain(task_schema_statements()) {
        if let Err(e) = conn.execute_batch(ddl) {
            failed += 1;
            tracing::warn!(target: "DbMerge", "目标表 DDL 失败（只告警，不阻断复制）: {e}");
        }
    }
    failed
}

struct TargetCol {
    name: String,
    ty: String,
    notnull: bool,
    has_default: bool,
}

fn target_columns(conn: &Connection, table: &str) -> rusqlite::Result<Vec<TargetCol>> {
    let mut stmt = conn.prepare(TARGET_COLUMNS_SQL)?;
    let rows = stmt.query_map([table], |r| {
        Ok(TargetCol {
            name: r.get(0)?,
            ty: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
            notnull: r.get::<_, i64>(2)? != 0,
            has_default: r.get::<_, Option<String>>(3)?.is_some(),
        })
    })?;
    rows.collect()
}

/// 目标「NOT NULL 且无 DEFAULT」列的缺省填充值：INT/REAL/NUM/DEC 系 → `0`，其余 → `''`。
pub(crate) fn infer_fill_value(ty: &str) -> Value {
    let t = ty.to_uppercase();
    if t.contains("INT") || t.contains("REAL") || t.contains("NUM") || t.contains("DEC") {
        Value::Integer(0)
    } else {
        Value::Text(String::new())
    }
}

fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn read_all(conn: &Connection, sql: &str) -> rusqlite::Result<(Vec<String>, Vec<Vec<Value>>)> {
    let mut stmt = conn.prepare(sql)?;
    let cols: Vec<String> = stmt
        .column_names()
        .into_iter()
        .map(str::to_string)
        .collect();
    let n = cols.len();
    let rows = stmt
        .query_map([], |r| {
            (0..n)
                .map(|i| r.get::<_, Value>(i))
                .collect::<rusqlite::Result<Vec<Value>>>()
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok((cols, rows))
}

/// 旧库表读失败后的裁决：`true` = 表确实不存在（跳过，算成功）；`false` = 表在却读不动 / 连探针都失败（fail-fast）。
fn legacy_read_failure_is_missing(legacy: &Connection, table: &str, err: &rusqlite::Error) -> bool {
    match legacy.query_row(LEGACY_HAS_OBJECT_SQL, [table], |r| r.get::<_, i64>(0)) {
        Err(probe_err) => {
            tracing::error!(
                target: "DbMerge",
                "旧库表 {table} 读失败（{err}），sqlite_master 探针也失败，无法判定缺失/损坏 ⇒ fail-fast: {probe_err}"
            );
            false
        }
        Ok(n) if n > 0 => {
            tracing::error!(
                target: "DbMerge",
                "旧库表 {table} 存在但读取失败（损坏/IO）⇒ fail-fast 等下次重试: {err}"
            );
            false
        }
        Ok(_) => {
            tracing::info!(target: "DbMerge", "旧库表 {table} 不存在，跳过");
            true
        }
    }
}

/// 把旧库某表整体复制到目标库：显式列名 + `INSERT OR IGNORE`（保留主键，幂等），**单表单事务**。
/// 旧库无此表 ⇒ 跳过（ok）；复制失败 ⇒ `ok = false`（整表回滚）。
pub(crate) fn copy_table(
    legacy: &Connection,
    target: &Connection,
    table: &'static str,
    select_sql: &str,
) -> TableTiming {
    let t0 = Instant::now();
    let done = |ok: bool, rows: usize| TableTiming {
        name: table,
        rows,
        ms: ms(t0),
        ok,
    };

    let (legacy_cols, rows) = match read_all(legacy, select_sql) {
        Ok(v) => v,
        Err(e) => return done(legacy_read_failure_is_missing(legacy, table, &e), 0),
    };
    if rows.is_empty() {
        return done(true, 0);
    }

    let target_cols = match target_columns(target, table) {
        Ok(c) => c,
        Err(e) => {
            tracing::error!(target: "DbMerge", "目标表 {table} 列信息读取失败 ⇒ fail-fast: {e}");
            return done(false, 0);
        }
    };
    // 目标表缺失（DDL 失败 ⇒ pragma 返回空）且旧库有行：绝不静默跳过——否则整表丢失 + 标记照写 + 旧库改名 ⇒ 永不重试。
    if target_cols.is_empty() {
        tracing::error!(target: "DbMerge", "目标表 {table} 缺失（DDL 失败？）⇒ fail-fast 等下次重试");
        return done(false, rows.len());
    }

    // 只插「旧库列 ∩ 目标库列」：旧库多出的列（目标没有）若不过滤，INSERT 报 no such column 而
    // OR IGNORE 不吞 schema 错误 ⇒ 每次启动重试且永不成功；目标多出的列由列默认值兜底。
    let keep: Vec<usize> = legacy_cols
        .iter()
        .enumerate()
        .filter(|&(_, c)| target_cols.iter().any(|t| t.name == *c))
        .map(|(i, _)| i)
        .collect();
    if keep.is_empty() {
        tracing::info!(target: "DbMerge", "表 {table} 与旧库无共同列，跳过");
        return done(true, 0);
    }

    // 目标「NOT NULL 且无 DEFAULT」列：旧库值为 NULL ⇒ 按类型补默认，否则 INSERT 违反 NOT NULL，
    // OR IGNORE 会把整行（含其它列的数据）一起静默吞掉。
    let fills: Vec<Option<Value>> = keep
        .iter()
        .map(|&i| {
            target_cols
                .iter()
                .find(|t| t.name == legacy_cols[i])
                .filter(|t| t.notnull && !t.has_default)
                .map(|t| infer_fill_value(&t.ty))
        })
        .collect();

    let col_list = keep
        .iter()
        .map(|&i| quote_ident(&legacy_cols[i]))
        .collect::<Vec<_>>()
        .join(", ");
    let placeholders = (1..=keep.len())
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    // `table` 来自本模块常量 COPY_TABLES，列名只取「目标库里真有的列」（且加引号）⇒ 不是注入面；表名/列名不能绑定。
    let insert_sql = format!("INSERT OR IGNORE INTO {table} ({col_list}) VALUES ({placeholders})");

    let tx = match Transaction::new_unchecked(target, TransactionBehavior::Immediate) {
        Ok(tx) => tx,
        Err(e) => {
            tracing::error!(target: "DbMerge", "复制 {table}：开事务失败: {e}");
            return done(false, rows.len());
        }
    };
    let copied = (|| -> rusqlite::Result<usize> {
        let mut ins = tx.prepare(&insert_sql)?;
        let mut defaulted = 0usize;
        for row in &rows {
            let vals: Vec<Value> = keep
                .iter()
                .enumerate()
                .map(|(k, &i)| match (&row[i], &fills[k]) {
                    (Value::Null, Some(fill)) => {
                        defaulted += 1;
                        fill.clone()
                    }
                    (v, _) => v.clone(),
                })
                .collect();
            ins.execute(rusqlite::params_from_iter(vals))?;
        }
        Ok(defaulted)
    })();
    match copied {
        Ok(defaulted) => {
            if let Err(e) = tx.commit() {
                tracing::error!(target: "DbMerge", "复制 {table}：提交失败: {e}");
                return done(false, rows.len());
            }
            if defaulted > 0 {
                tracing::warn!(
                    target: "DbMerge",
                    "复制 {table}：{defaulted} 个 NULL 值按类型补了默认（目标列 NOT NULL 且无 DEFAULT）"
                );
            }
            done(true, rows.len())
        }
        Err(e) => {
            // tx 随 drop 回滚：本表整表不进来（前面已成功的表保留）
            tracing::error!(target: "DbMerge", "复制 {table} 失败（整表回滚）: {e}");
            done(false, rows.len())
        }
    }
}

/// 旧库改名为 `<LEGACY_BACKUP_PREFIX><ts>`（只改名、**绝不删除**；best-effort，失败只告警、文件原位保留）。
fn backup_legacy(legacy_path: &Path, now_ms: i64) -> Option<PathBuf> {
    let parent = legacy_path.parent()?;
    let dest = parent.join(format!("{}{now_ms}", crate::LEGACY_BACKUP_PREFIX));
    if dest.exists() {
        tracing::warn!(target: "DbMerge", "备份目标已存在，旧库原位保留: {}", dest.display());
        return None;
    }
    match std::fs::rename(legacy_path, &dest) {
        Ok(()) => {
            tracing::info!(target: "DbMerge", "旧库已改名备份: {}", dest.display());
            Some(dest)
        }
        Err(e) => {
            tracing::warn!(target: "DbMerge", "旧库改名失败（原位保留，下次启动补一次）: {e}");
            None
        }
    }
}

// ─────────────────────────────── 合并主流程 ───────────────────────────────

/// 一次性数据搬迁：旧 `yeli_memory.db` → 目标库。幂等 + 断点续传；**永不 panic、永不向上抛**（失败 = `CopyFailed`，下次重试）。
///
/// 顺序（与原 `ensureMerged` 一致）：存在性探针 → 标记守卫 → 建目标表 → 打开旧库 + 待迁移表探针 →
/// 逐表复制 → 写标记 → 改名备份。
pub fn merge_legacy(target: &Connection, legacy_path: &Path, now_ms: i64) -> MergeReport {
    let t_total = Instant::now();
    let mut report = MergeReport::new(MergeOutcome::Merged);

    // 存在性探针。metadata 出错（权限等）≠ 文件不存在：按「可能存在」继续，让打开旧库那步给出真实原因。
    let t = Instant::now();
    let legacy_exists = match legacy_path.try_exists() {
        Ok(b) => b,
        Err(e) => {
            tracing::warn!(target: "DbMerge", "旧库存在性探测出错，按存在继续探测: {e}");
            true
        }
    };
    report.probe_ms = ms(t);
    if !legacy_exists {
        return finish(report, MergeOutcome::NoLegacy, t_total);
    }

    // 幂等守卫：标记表建表/查询失败 ⇒ 记 CopyFailed 早退，下次启动重试。
    let t = Instant::now();
    let merged = ensure_marker_table(target).and_then(|()| is_merged(target));
    report.state_ms = ms(t);
    let merged = match merged {
        Ok(m) => m,
        Err(e) => {
            tracing::error!(target: "DbMerge", "合并标记表读写失败，下次启动重试: {e}");
            return finish(report, MergeOutcome::CopyFailed, t_total);
        }
    };
    if merged {
        // rename 失败后旧库仍以原名常驻：补一次 best-effort 改名（幂等；再失败只告警；绝不删除）。
        let t = Instant::now();
        if legacy_path.try_exists().unwrap_or(false) {
            report.backup_path = backup_legacy(legacy_path, now_ms);
        }
        report.backup_ms = ms(t);
        return finish(report, MergeOutcome::AlreadyMerged, t_total);
    }

    let t = Instant::now();
    report.ddl_failures = create_target_tables(target);
    report.ddl_ms = ms(t);

    let t = Instant::now();
    let legacy = match open_legacy(legacy_path) {
        Ok(c) => c,
        Err(e) => {
            tracing::error!(target: "DbMerge", "旧库打不开 {}（不写标记、不改名，下次重试）: {e}", legacy_path.display());
            return finish(report, MergeOutcome::CopyFailed, t_total);
        }
    };
    report.open_legacy_ms = ms(t);

    // 旧库是否含任何待迁移表（探针只问旧库：问目标库恒有 ⇒ empty-legacy 早退永不可达）
    let probe = legacy.query_row(
        LEGACY_PROBE_SQL,
        params![
            COPY_TABLES[0].0,
            COPY_TABLES[1].0,
            COPY_TABLES[2].0,
            COPY_TABLES[3].0,
            COPY_TABLES[4].0
        ],
        |r| r.get::<_, i64>(0),
    );
    match probe {
        Err(e) => {
            tracing::error!(target: "DbMerge", "旧库探针失败（文件损坏 / 非 SQLite？）⇒ 不写标记、不改名: {e}");
            close_conn(legacy, "旧库");
            return finish(report, MergeOutcome::CopyFailed, t_total);
        }
        Ok(0) => {
            tracing::info!(target: "DbMerge", "旧库没有任何前端表，无数据可迁，保留文件不动");
            close_conn(legacy, "旧库");
            return finish(report, MergeOutcome::EmptyLegacy, t_total);
        }
        Ok(_) => {}
    }

    let t = Instant::now();
    let mut all_copied = true;
    for (table, select_sql) in COPY_TABLES {
        let r = copy_table(&legacy, target, table, select_sql);
        if !r.ok {
            all_copied = false;
        }
        report.tables.push(r);
    }
    report.copy_ms = ms(t);
    report.copied_rows = report.tables.iter().filter(|t| t.ok).map(|t| t.rows).sum();
    // 改名前必须先关旧库句柄（Windows 上持有句柄的文件改不了名）
    close_conn(legacy, "旧库");

    if !all_copied {
        tracing::error!(target: "DbMerge", "部分表复制失败；不写标记、不改名，下次启动重试");
        return finish(report, MergeOutcome::CopyFailed, t_total);
    }

    let t = Instant::now();
    let marker = write_marker(target, now_ms, &legacy_path.to_string_lossy());
    report.marker_ms = ms(t);
    if let Err(e) = marker {
        tracing::error!(target: "DbMerge", "合并标记写入失败；不改名旧库，下次启动重试补标: {e}");
        return finish(report, MergeOutcome::CopyFailed, t_total);
    }

    let t = Instant::now();
    report.backup_path = backup_legacy(legacy_path, now_ms);
    report.backup_ms = ms(t);
    finish(report, MergeOutcome::Merged, t_total)
}

// ─────────────────────────────── 启动入口 ───────────────────────────────

/// 一次启动期执行的完整报告。
#[derive(Debug, Clone)]
pub struct StartupReport {
    pub merge: MergeReport,
    /// 前端 schema 迁移是否全部成功（失败 = 版本号未 bump，下次启动重试）。
    pub schema_ok: bool,
    pub load_ms: f64,
    pub schema_ms: f64,
    pub total_ms: f64,
}

/// 启动期入口（app `setup` 里、窗口创建前同步调用）：旧库合并 → 前端 schema 迁移。
/// 任何一步失败都只落日志、不阻断启动（聊天等能力各自对「库不可用」有明确降级）。
pub fn run_startup<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> Option<StartupReport> {
    let dir = crate::db_open::app_data_dir_logged(app, "数据库合并")?;
    Some(run_startup_in(&dir))
}

/// [`run_startup`] 的路径版（单测直接给目录）。
pub fn run_startup_in(app_data: &Path) -> StartupReport {
    let t_total = Instant::now();
    let t = Instant::now();
    let target = match open_target(&target_db_path(app_data)) {
        Ok(c) => c,
        Err(_) => {
            // 原因已由 db_open 落日志层
            let merge = finish(
                MergeReport::new(MergeOutcome::TargetUnavailable),
                MergeOutcome::TargetUnavailable,
                t_total,
            );
            return StartupReport {
                merge,
                schema_ok: false,
                load_ms: ms(t),
                schema_ms: 0.0,
                total_ms: ms(t_total),
            };
        }
    };
    let load_ms = ms(t);

    let now = crate::orchestrator::task_store::now_ms();
    let merge = merge_legacy(&target, &legacy_db_path(app_data), now);

    let t = Instant::now();
    let schema_ok = match migrate_schema(&target) {
        Ok(()) => true,
        Err(e) => {
            tracing::error!(target: "DbMerge", "前端 schema 迁移失败（版本号未 bump，下次启动重试）: {e}");
            false
        }
    };
    let schema_ms = ms(t);
    close_conn(target, "目标库");

    let total_ms = ms(t_total);
    tracing::info!(
        target: "DbMerge",
        "[DB][timing] db_merge startup total={total_ms:.1}ms load={load_ms:.1}ms merge={:.1}ms ({}) schema={schema_ms:.1}ms ok={schema_ok}",
        merge.total_ms,
        merge.outcome.as_str(),
    );
    StartupReport {
        merge,
        schema_ok,
        load_ms,
        schema_ms,
        total_ms,
    }
}

#[cfg(test)]
mod concurrency_tests;
#[cfg(test)]
mod copy_values_tests;
#[cfg(test)]
mod schema_tests;
#[cfg(test)]
mod startup_tests;
#[cfg(test)]
mod test_kit;
#[cfg(test)]
mod tests;
