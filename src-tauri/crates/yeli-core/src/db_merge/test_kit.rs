//! 双库合并单测的共用件：全部跑在 tempfile 目录的真实 SQLite 上，不需要 mock app。

use super::*;
use rusqlite::types::Value;

/// 固定「现在」：13 位毫秒时间戳（备份后缀 `\d{10,}` 的判据要它够长）。
pub(super) const NOW: i64 = 1_764_000_000_000;

pub(super) fn tmp() -> tempfile::TempDir {
    tempfile::TempDir::new().expect("tempdir")
}

pub(super) fn legacy_path(dir: &Path) -> PathBuf {
    dir.join(crate::LEGACY_MEMORY_DB_FILE)
}

/// 目标库连接（与生产同一条打开路径：`db_open` 收口 + WAL + busy_timeout）。
pub(super) fn target_conn(dir: &Path) -> Connection {
    open_target(&dir.join("yeli.db")).expect("目标库应当打得开")
}

pub(super) fn exec(conn: &Connection, sql: &str) {
    conn.execute_batch(sql)
        .unwrap_or_else(|e| panic!("exec 失败 `{sql}`: {e}"));
}

/// 创建「真实旧库」：用目标 DDL 建表（与旧版 initDB 产出的 schema 兼容）+ 可选 seed SQL。
pub(super) fn build_legacy(path: &Path, seed: &[&str]) {
    let conn = Connection::open(path).expect("创建旧库");
    assert_eq!(create_target_tables(&conn), 0, "旧库夹具的 DDL 不应失败");
    for s in seed {
        exec(&conn, s);
    }
}

/// 最小而完整的旧库内容：chat_history ×2 / schema_version ×1 / task ×1。
pub(super) const SEED_BASIC: [&str; 4] = [
    "INSERT INTO chat_history (role, content, session_id, source) VALUES ('user', 'hello shanghai weather', 'default', 'local')",
    "INSERT INTO chat_history (role, content, session_id, source) VALUES ('assistant', 'beijing rain today', 'default', 'local')",
    "INSERT INTO schema_version (version) VALUES (2)",
    "INSERT INTO task (id, session_id, status, summary, created_at, last_event_at) VALUES ('t1', 's1', 'open', 'task summary', 1000, 1000)",
];

fn select_sql_of(table: &str) -> &'static str {
    COPY_TABLES
        .iter()
        .find(|(n, _)| *n == table)
        .map(|(_, s)| *s)
        .unwrap_or_else(|| panic!("{table} 不在 COPY_TABLES"))
}

/// 整表读出（与生产复制用同一条 SELECT）。
pub(super) fn rows_of(conn: &Connection, table: &str) -> Vec<Vec<Value>> {
    read_all(conn, select_sql_of(table))
        .unwrap_or_else(|e| panic!("读 {table} 失败: {e}"))
        .1
}

pub(super) fn count(conn: &Connection, table: &str) -> usize {
    rows_of(conn, table).len()
}

/// 所有待迁移表的逐行内容（旧库「没被写过」的判据：前后两次快照逐值相等）。
pub(super) fn snapshot(conn: &Connection) -> Vec<(&'static str, Vec<Vec<Value>>)> {
    COPY_TABLES
        .iter()
        .map(|(t, _)| (*t, rows_of(conn, t)))
        .collect()
}

pub(super) fn object_exists(conn: &Connection, name: &str) -> bool {
    conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE name = ?1",
        [name],
        |r| r.get::<_, i64>(0),
    )
    .expect("sqlite_master 探针")
        > 0
}

/// 标记是否已写（标记表都没建 = 没写）。
pub(super) fn merged(conn: &Connection) -> bool {
    is_merged(conn).unwrap_or(false)
}

pub(super) fn columns(conn: &Connection, table: &str) -> Vec<String> {
    target_columns(conn, table)
        .expect("列信息")
        .into_iter()
        .map(|c| c.name)
        .collect()
}

/// 目录里所有 `<LEGACY_BACKUP_PREFIX>…` 备份文件的文件名。
pub(super) fn backup_files(dir: &Path) -> Vec<String> {
    let mut out: Vec<String> = std::fs::read_dir(dir)
        .expect("read_dir")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(crate::LEGACY_BACKUP_PREFIX))
        .collect();
    out.sort();
    out
}

/// 逐表复制（不含 DDL / 标记 / 改名）——供「按步交错」的并发 / 故障注入用例。
pub(super) fn copy_all(legacy: &Connection, target: &Connection) -> bool {
    COPY_TABLES
        .iter()
        .map(|(t, s)| copy_table(legacy, target, *t, *s).ok)
        .fold(true, |acc, ok| acc && ok)
}

pub(super) fn timing_of<'a>(r: &'a MergeReport, table: &str) -> &'a TableTiming {
    r.tables
        .iter()
        .find(|t| t.name == table)
        .unwrap_or_else(|| panic!("报告里没有 {table} 的复制记录"))
}

pub(super) fn text(s: &str) -> Value {
    Value::Text(s.to_string())
}

/// 裸连接（不走 `open_target` 的 PRAGMA）——旧库夹具 / 故障注入用。
pub(super) fn raw_conn(path: &Path) -> Connection {
    Connection::open(path).expect("打开")
}
