//! 前端读写收口（阶段三 Commit 1）的单测：全部跑在 tempfile 库上，不需要 mock app。
//!
//! 与 `tests.rs`（落库管线 / 全量记录索引）互不依赖：这里只钉 6 个前端入口的**行为契约**
//! —— 它们是从 `src/core/Database.ts` 原样迁来的，契约以原 TS 的语义为准。

use super::*;

/// 一个干净的临时库（经 `open_frontend_conn`，与生产同一条打开路径；`data/` 缺失由它兜底建出）。
fn fresh() -> (tempfile::TempDir, Connection) {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let conn =
        open_frontend_conn(&dir.path().join("data").join("yeli.db")).expect("临时库应当打得开");
    (dir, conn)
}

fn user<'a>(content: &'a str, sid: &'a str) -> NewChatMessage<'a> {
    NewChatMessage {
        role: "user",
        content,
        session_id: sid,
        source: "local",
        tool_entries: None,
        parts: None,
        turn_id: None,
    }
}

fn assistant<'a>(content: &'a str, sid: &'a str, turn: &'a str) -> NewChatMessage<'a> {
    NewChatMessage {
        role: "assistant",
        content,
        session_id: sid,
        source: "local",
        tool_entries: None,
        parts: None,
        turn_id: Some(turn),
    }
}

fn count(conn: &Connection, sid: &str) -> i64 {
    conn.query_row(
        "SELECT COUNT(*) FROM chat_history WHERE session_id = ?1",
        [sid],
        |r| r.get(0),
    )
    .expect("count")
}

// ───────────────────────────── insert / fetch ─────────────────────────────

#[test]
fn insert_returns_the_new_rowid_and_persists_every_optional_column() {
    let (_dir, conn) = fresh();
    let id = insert_message(
        &conn,
        &NewChatMessage {
            role: "user",
            content: "你好",
            session_id: "s1",
            source: "im",
            tool_entries: Some("[{\"a\":1}]"),
            parts: Some("[{\"kind\":\"text\"}]"),
            turn_id: Some("turn-1"),
        },
    )
    .expect("写入应成功")
    .expect("成功写入必须带回 rowid");
    let rows = fetch_history(&conn, "s1", 10).expect("fetch");
    assert_eq!(rows.len(), 1);
    let r = &rows[0];
    assert_eq!(r.id, id);
    assert_eq!(r.role.as_deref(), Some("user"));
    assert_eq!(r.content.as_deref(), Some("你好"));
    assert_eq!(r.source.as_deref(), Some("im"));
    assert_eq!(r.tool_entries.as_deref(), Some("[{\"a\":1}]"));
    assert_eq!(r.parts.as_deref(), Some("[{\"kind\":\"text\"}]"));
    assert_eq!(r.turn_id.as_deref(), Some("turn-1"));
    assert!(
        r.created_at.as_deref().is_some_and(|t| !t.is_empty()),
        "created_at 由 datetime('now') 填：{:?}",
        r.created_at
    );
}

#[test]
fn insert_keeps_null_optionals_as_null_not_empty_strings() {
    let (_dir, conn) = fresh();
    insert_message(&conn, &user("hi", "s1")).expect("insert");
    let rows = fetch_history(&conn, "s1", 10).expect("fetch");
    assert_eq!(rows[0].tool_entries, None);
    assert_eq!(rows[0].parts, None);
    assert_eq!(rows[0].turn_id, None);
}

#[test]
fn fetch_returns_the_latest_n_in_ascending_order_scoped_to_the_session() {
    let (_dir, conn) = fresh();
    for i in 0..5 {
        insert_message(&conn, &user(&format!("a{i}"), "A")).expect("insert");
        insert_message(&conn, &user(&format!("b{i}"), "B")).expect("insert");
    }
    let rows = fetch_history(&conn, "A", 3).expect("fetch");
    let texts: Vec<_> = rows.iter().filter_map(|r| r.content.as_deref()).collect();
    // 先按 id DESC 取最近 3 条（a4,a3,a2），再升序返回 ⇒ a2,a3,a4；B 会话一条都不许混进来
    assert_eq!(texts, ["a2", "a3", "a4"]);
    assert!(rows.windows(2).all(|w| w[0].id < w[1].id), "必须按 id 升序");
}

#[test]
fn fetch_on_an_empty_or_unknown_session_is_ok_and_empty_not_an_error() {
    let (_dir, conn) = fresh();
    assert_eq!(fetch_history(&conn, "nobody", 50).expect("fetch"), vec![]);
    // limit = 0 ⇒ 空集，不是错误
    insert_message(&conn, &user("x", "s")).expect("insert");
    assert_eq!(fetch_history(&conn, "s", 0).expect("fetch"), vec![]);
}

#[test]
fn fetch_survives_a_numeric_created_at_instead_of_failing_the_whole_page() {
    let (_dir, conn) = fresh();
    insert_message(&conn, &user("old", "s")).expect("insert");
    conn.execute("UPDATE chat_history SET created_at = 1700000000", [])
        .expect("update");
    let rows = fetch_history(&conn, "s", 10).expect("一行脏数据不许拖垮整页历史");
    assert_eq!(rows[0].created_at.as_deref(), Some("1700000000"));
}

/// 旧库（前端迁移 v1–v4 之前的形状）缺 tool_entries/parts/turn_id/meta 四列：
/// 读写入口必须先补列再查，否则 `SELECT … turn_id` 直接报错 ⇒ 前端历史整页读不出来。
#[test]
fn legacy_schema_without_the_late_columns_is_upgraded_before_use() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let conn = open_frontend_conn(&dir.path().join("data").join("yeli.db")).expect("open");
    conn.execute_batch(
        "CREATE TABLE chat_history (
            id INTEGER PRIMARY KEY AUTOINCREMENT, role TEXT, content TEXT,
            created_at DATETIME DEFAULT (datetime('now')),
            session_id TEXT DEFAULT 'default', source TEXT DEFAULT 'local');
         INSERT INTO chat_history (role, content, session_id) VALUES ('user', '旧消息', 's');",
    )
    .expect("legacy seed");
    let rows = fetch_history(&conn, "s", 10).expect("旧表应被补列后读出");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].content.as_deref(), Some("旧消息"));
    assert_eq!(rows[0].turn_id, None);
    // 写入也走同一条补列路径
    insert_message(&conn, &assistant("新", "s", "t1")).expect("旧表写入应成功");
}

// ───────────────────────────── copy ─────────────────────────────

/// 种一段会话：u1(NULL) a1(t1) u2(NULL) a2(t2) a3(t3)；a2 带 meta 以验证复制不丢列。
fn seed_fork_source(conn: &Connection) {
    insert_message(conn, &user("u1", "src")).expect("u1");
    insert_message(conn, &assistant("a1", "src", "t1")).expect("a1");
    insert_message(conn, &user("u2", "src")).expect("u2");
    insert_message(conn, &assistant("a2", "src", "t2")).expect("a2");
    insert_message(conn, &assistant("a3", "src", "t3")).expect("a3");
    conn.execute(
        "UPDATE chat_history SET meta = ?1 WHERE content = ?2",
        rusqlite::params![r#"{"model":"m"}"#, "a2"],
    )
    .expect("meta");
}

fn contents(conn: &Connection, sid: &str) -> Vec<String> {
    fetch_history(conn, sid, 100)
        .expect("fetch")
        .into_iter()
        .filter_map(|r| r.content)
        .collect()
}

#[test]
fn copy_without_boundary_copies_everything_in_order_and_leaves_the_source_alone() {
    let (_dir, conn) = fresh();
    seed_fork_source(&conn);
    let n = copy_session_history(&conn, "src", "dst", None).expect("copy");
    assert_eq!(n, 5, "latest = 整段复制");
    assert_eq!(contents(&conn, "dst"), ["u1", "a1", "u2", "a2", "a3"]);
    assert_eq!(count(&conn, "src"), 5, "分叉即快照：源会话不动");
    // 新行取新的自增 id；turn_id / meta 列原样带过去
    let meta: Option<String> = conn
        .query_row(
            "SELECT meta FROM chat_history WHERE session_id = 'dst' AND content = 'a2'",
            [],
            |r| r.get(0),
        )
        .expect("meta");
    assert_eq!(meta.as_deref(), Some("{\"model\":\"m\"}"));
}

#[test]
fn copy_through_turn_is_inclusive_and_always_keeps_null_turn_rows() {
    let (_dir, conn) = fresh();
    seed_fork_source(&conn);
    let n = copy_session_history(
        &conn,
        "src",
        "dst",
        Some(HistoryBoundary::ThroughTurn("t2")),
    )
    .expect("copy");
    // `turn_id <= 't2'`：t1、t2 入选，t3 被排除；turn_id 为 NULL 的 user 行恒复制
    assert_eq!(n, 4);
    assert_eq!(contents(&conn, "dst"), ["u1", "a1", "u2", "a2"]);
}

#[test]
fn copy_before_turn_is_exclusive() {
    let (_dir, conn) = fresh();
    seed_fork_source(&conn);
    let n = copy_session_history(&conn, "src", "dst", Some(HistoryBoundary::BeforeTurn("t2")))
        .expect("copy");
    // `turn_id < 't2'`：只有 t1；t2 本身不含
    assert_eq!(n, 3);
    assert_eq!(contents(&conn, "dst"), ["u1", "a1", "u2"]);
}

#[test]
fn copy_from_an_empty_session_returns_zero_not_an_error() {
    let (_dir, conn) = fresh();
    assert_eq!(copy_session_history(&conn, "ghost", "dst", None), Ok(0));
}

// ───────────────────────────── clear / stats ─────────────────────────────

#[test]
fn clear_history_removes_only_the_given_session_and_reports_the_count() {
    let (_dir, conn) = fresh();
    insert_message(&conn, &user("a", "A")).expect("a");
    insert_message(&conn, &user("a2", "A")).expect("a2");
    insert_message(&conn, &user("b", "B")).expect("b");
    assert_eq!(clear_history(&conn, "A"), Ok(2));
    assert_eq!(count(&conn, "A"), 0);
    assert_eq!(count(&conn, "B"), 1, "别的会话不许被连带清掉");
    assert_eq!(clear_history(&conn, "empty"), Ok(0), "空会话清除不是错误");
}

#[test]
fn stats_counts_every_session() {
    let (_dir, conn) = fresh();
    assert_eq!(get_stats(&conn), Ok(0), "全新库：表被兜底建出，总数 0");
    insert_message(&conn, &user("a", "A")).expect("a");
    insert_message(&conn, &user("b", "B")).expect("b");
    assert_eq!(get_stats(&conn), Ok(2));
}

// ───────────────────────────── clear_frontend_tables（契约） ─────────────────────────────

fn rows_in(conn: &Connection, table: &str) -> i64 {
    conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
        .expect("count")
}

#[test]
fn frontend_table_list_and_order_are_the_contract() {
    // 顺序即执行顺序；TS 侧 CLEAR_FRONTEND_TABLES 与此逐项一致（vitest 那边钉）
    assert_eq!(
        FRONTEND_TABLES,
        [
            "chat_history",
            "task",
            "task_event",
            "evolution_candidate",
            "delegation_verification"
        ]
    );
    assert_eq!(all_frontend_tables(), FRONTEND_TABLES.to_vec());
}

#[test]
fn clear_frontend_tables_ignores_missing_tables_and_reports_nothing() {
    let (_dir, conn) = fresh();
    insert_message(&conn, &user("x", "s")).expect("seed");
    // 只建其中一张 task；task_event / evolution_candidate / delegation_verification 都不存在
    conn.execute_batch("CREATE TABLE task (id TEXT); INSERT INTO task VALUES ('t1');")
        .expect("task");
    let failed = clear_frontend_tables(&conn);
    assert!(
        failed.is_empty(),
        "no such table = 无内容可清，不算失败：{failed:?}"
    );
    assert_eq!(rows_in(&conn, "chat_history"), 0);
    assert_eq!(
        rows_in(&conn, "task"),
        0,
        "缺表不许中断其后的表（批 208 D6-f）"
    );
}

#[test]
fn clear_frontend_tables_isolates_failures_and_keeps_execution_order() {
    let (_dir, conn) = fresh();
    insert_message(&conn, &user("x", "s")).expect("seed");
    // 对视图 DELETE 会报 "cannot modify … because it is a view" —— 一个真实的、非 no-such-table 的失败
    conn.execute_batch(
        "CREATE VIEW task AS SELECT 1 AS x;
         CREATE TABLE task_event (id TEXT); INSERT INTO task_event VALUES ('e1');
         CREATE TABLE evolution_candidate (id TEXT); INSERT INTO evolution_candidate VALUES ('c1');
         CREATE VIEW delegation_verification AS SELECT 1 AS x;",
    )
    .expect("fixture");
    let failed = clear_frontend_tables(&conn);
    assert_eq!(
        failed,
        ["task", "delegation_verification"],
        "清单齐全且保持执行顺序"
    );
    // 真失败的表不短路：其前其后的表照清
    assert_eq!(rows_in(&conn, "chat_history"), 0);
    assert_eq!(
        rows_in(&conn, "task_event"),
        0,
        "task 失败后 task_event 仍要清"
    );
    assert_eq!(rows_in(&conn, "evolution_candidate"), 0);
}

#[test]
fn clear_frontend_tables_failure_is_logged_with_the_table_name() {
    let (_dir, conn) = fresh();
    conn.execute_batch("CREATE VIEW task AS SELECT 1 AS x;")
        .expect("fixture");
    let mut failed = Vec::new();
    let out = crate::test_support::captured_tracing(|| failed = clear_frontend_tables(&conn));
    assert_eq!(failed, ["task"]);
    assert!(
        out.contains("DELETE task") && out.contains("部分表未能清空"),
        "失败必须落日志层（不许只在返回值里）：\n{out}"
    );
}

#[test]
fn unopenable_database_means_nothing_was_cleared_so_every_table_is_reported() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    // 一个当父目录用的普通文件 ⇒ Connection::open 必失败
    let blocker = dir.path().join("blocker");
    std::fs::write(&blocker, b"not-a-dir").expect("blocker");
    let bad = blocker.join("yeli.db");
    let mut failed = Vec::new();
    let out = crate::test_support::captured_tracing(|| failed = clear_frontend_tables_at(&bad));
    assert_eq!(failed, all_frontend_tables(), "库打不开 ≠ 清干净了");
    assert!(out.contains("一张都没清掉"), "必须留痕：\n{out}");
}

#[test]
fn open_failure_surfaces_as_err_with_context_never_as_empty_data() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let blocker = dir.path().join("blocker");
    std::fs::write(&blocker, b"not-a-dir").expect("blocker");
    let reason = open_frontend_conn(&blocker.join("yeli.db")).expect_err("应打不开");
    assert!(
        reason.contains("聊天记录库打不开") && reason.contains("yeli.db"),
        "原因要带上下文与路径：{reason}"
    );
}

#[test]
fn clear_frontend_tables_at_on_a_good_path_clears_and_returns_empty() {
    let (dir, conn) = fresh();
    insert_message(&conn, &user("x", "s")).expect("seed");
    drop(conn);
    let path = dir.path().join("data").join("yeli.db");
    assert!(clear_frontend_tables_at(&path).is_empty());
    let conn = open_frontend_conn(&path).expect("reopen");
    assert_eq!(rows_in(&conn, "chat_history"), 0);
}
