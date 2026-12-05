//! 任务树 / 委托校验记录存储（阶段三 Commit 2）的单测：全部跑在内存库上，不需要 mock app。
//!
//! 契约以被迁走的 TS 实现为准（`src/core/task/{tree,types}.ts`、`delegation/verification.ts`、
//! `orchestrator/delegation.ts::countChainRetries`）。状态机的**期望值在本文件里独立列出**，
//! 不是从被测代码里导出来的——否则表抄错了测试也跟着绿。

use super::*;

pub(super) fn db() -> Connection {
    Connection::open_in_memory().expect("内存库")
}

pub(super) fn scalar(conn: &Connection, sql: &str) -> i64 {
    conn.query_row(sql, [], |r| r.get(0)).expect("scalar")
}

/// 某任务的全部事件（按写入序）：(kind, summary)
fn events(conn: &Connection, sid: &str, tid: &str) -> Vec<(String, Option<String>)> {
    let mut stmt = conn
        .prepare("SELECT kind, summary FROM task_event WHERE session_id = ?1 AND task_id = ?2 ORDER BY id")
        .expect("prepare");
    stmt.query_map(params![sid, tid], |r| Ok((r.get(0)?, r.get(1)?)))
        .expect("query")
        .collect::<Result<Vec<_>, _>>()
        .expect("rows")
}

pub(super) fn mk(
    conn: &Connection,
    sid: &str,
    parent: Option<&str>,
    summary: &str,
    now: i64,
) -> TaskRow {
    create_task(conn, sid, parent, summary, None, now).expect("create_task")
}

fn names<T: serde::Serialize>(v: &T) -> Vec<String> {
    let mut keys: Vec<String> = serde_json::to_value(v)
        .expect("to_value")
        .as_object()
        .expect("object")
        .keys()
        .cloned()
        .collect();
    keys.sort();
    keys
}

const ALL_KINDS: [TaskEventKind; 9] = [
    TaskEventKind::Created,
    TaskEventKind::Started,
    TaskEventKind::Unstarted,
    TaskEventKind::Blocked,
    TaskEventKind::Unblocked,
    TaskEventKind::Done,
    TaskEventKind::Abandoned,
    TaskEventKind::Renamed,
    TaskEventKind::Retrying,
];

// ───────────────────────────── 状态机 ─────────────────────────────

#[test]
fn state_machine_matches_the_ts_table_cell_by_cell() {
    use TaskEventKind::*;
    // 每个起点状态下「isValidTransition 为真」的 kind 全集（独立抄自 types.ts 的 VALID_TRANSITIONS + EVENT_TO_STATUS）：
    // 起点 → 目标 = EVENT_TO_STATUS[kind]，目标必须在 VALID_TRANSITIONS[起点] 里；created / renamed 恒真。
    let expected: [(&str, &[TaskEventKind]); 7] = [
        ("open", &[Created, Renamed, Started]),
        (
            "in_progress",
            &[
                Created, Renamed, Unstarted, Unblocked, Blocked, Done, Abandoned, Retrying,
            ],
        ),
        (
            "blocked",
            &[
                Created, Renamed, Unstarted, Unblocked, Done, Abandoned, Retrying,
            ],
        ),
        ("done", &[Created, Renamed]),
        ("abandoned", &[Created, Renamed]),
        ("retrying", &[Created, Renamed, Started, Done, Abandoned]),
        // 库里的未知状态：只有 created / renamed 过得了（TS 的 `VALID_TRANSITIONS[from]?.includes ?? false`）
        ("weird", &[Created, Renamed]),
    ];
    for (from, valid) in expected {
        for kind in ALL_KINDS {
            assert_eq!(
                is_valid_transition(from, kind),
                valid.contains(&kind),
                "{from} --{}--> 判定与 TS 表不一致",
                kind.as_str()
            );
        }
    }
}

#[test]
fn terminal_states_and_event_targets() {
    for (s, term) in [
        ("open", false),
        ("in_progress", false),
        ("blocked", false),
        ("done", true),
        ("abandoned", true),
        ("retrying", false),
        ("weird", false),
    ] {
        assert_eq!(is_terminal_status(s), term, "{s}");
    }
    let targets: Vec<(&str, Option<&str>)> = ALL_KINDS
        .iter()
        .map(|k| (k.as_str(), k.target_status().map(TaskStatus::as_str)))
        .collect();
    assert_eq!(
        targets,
        vec![
            ("created", None),
            ("started", Some("in_progress")),
            ("unstarted", Some("open")),
            ("blocked", Some("blocked")),
            ("unblocked", Some("open")),
            ("done", Some("done")),
            ("abandoned", Some("abandoned")),
            ("renamed", None),
            ("retrying", Some("retrying")),
        ]
    );
}

#[test]
fn kind_wire_names_roundtrip_and_unknown_is_rejected() {
    for kind in ALL_KINDS {
        let parsed: TaskEventKind =
            serde_json::from_value(serde_json::json!(kind.as_str())).expect("已知 kind 必须能解析");
        assert_eq!(parsed, kind);
    }
    assert!(serde_json::from_value::<TaskEventKind>(serde_json::json!("deleted")).is_err());
    assert!(serde_json::from_value::<TaskEventKind>(serde_json::json!("Started")).is_err());
}

// ───────────────────────────── 建表 / 形状 ─────────────────────────────

fn columns(conn: &Connection, table: &str) -> Vec<String> {
    let mut stmt = conn
        .prepare("SELECT name FROM pragma_table_info(?1) ORDER BY cid")
        .expect("prepare");
    stmt.query_map([table], |r| r.get::<_, String>(0))
        .expect("query")
        .collect::<Result<Vec<_>, _>>()
        .expect("rows")
}

#[test]
fn schema_columns_match_the_frontend_ddl_in_order() {
    // 与 `db_merge` 的目标表共用同一份建表 DDL（前端已无 DDL 副本，schema-inventory 守「恰好一个建表点」），这里钉列集、列序。
    let conn = db();
    ensure_task_schema(&conn).expect("ensure");
    ensure_task_schema(&conn).expect("幂等");
    assert_eq!(
        columns(&conn, "task"),
        [
            "id",
            "session_id",
            "parent_task_id",
            "status",
            "summary",
            "owner",
            "created_at",
            "last_event_at",
            "ended_at"
        ]
    );
    assert_eq!(
        columns(&conn, "task_event"),
        ["id", "session_id", "task_id", "at", "kind", "summary"]
    );
    assert_eq!(
        columns(&conn, "delegation_verification"),
        [
            "id",
            "session_id",
            "task_id",
            "target_agent",
            "risk_tier",
            "declared_scope",
            "snapshot_ref",
            "started_at",
            "completed_at",
            "verification_result",
            "verification_details",
            "final_action",
            "retry_count"
        ]
    );
}

#[test]
fn list_on_a_fresh_database_creates_the_tables_and_returns_empty() {
    let conn = db();
    assert_eq!(list_tasks(&conn, "s").expect("list"), vec![]);
    assert_eq!(list_verifications(&conn, "s").expect("list"), vec![]);
    assert_eq!(count_chain_retries(&conn, "s", "T1").expect("count"), 0);
}

#[test]
fn wire_shapes_are_camel_for_tasks_and_snake_for_verifications() {
    let conn = db();
    let t = mk(&conn, "s", None, "x", 1);
    assert_eq!(
        names(&t),
        [
            "createdAt",
            "endedAt",
            "id",
            "lastEventAt",
            "owner",
            "parentTaskId",
            "sessionId",
            "status",
            "summary"
        ]
    );
    let scope: Vec<String> = vec![];
    create_verification_record(
        &conn,
        &NewVerification {
            session_id: "s",
            task_id: "T1",
            target_agent: "claude",
            risk_tier: 0,
            declared_scope: &scope,
            snapshot_ref: None,
        },
        1,
    )
    .expect("create");
    let rows = list_verifications(&conn, "s").expect("list");
    assert_eq!(
        names(&rows[0]),
        [
            "completed_at",
            "declared_scope",
            "final_action",
            "id",
            "retry_count",
            "risk_tier",
            "session_id",
            "snapshot_ref",
            "started_at",
            "target_agent",
            "task_id",
            "verification_details",
            "verification_result"
        ]
    );
}

// ───────────────────────────── nextTaskId / create ─────────────────────────────

#[test]
fn ids_are_max_sibling_plus_one_for_roots_children_and_grandchildren() {
    let conn = db();
    assert_eq!(mk(&conn, "s", None, "a", 1).id, "T1");
    assert_eq!(mk(&conn, "s", None, "b", 2).id, "T2");
    assert_eq!(mk(&conn, "s", Some("T1"), "c", 3).id, "T1.1");
    assert_eq!(mk(&conn, "s", Some("T1"), "d", 4).id, "T1.2");
    assert_eq!(mk(&conn, "s", Some("T1.1"), "e", 5).id, "T1.1.1");
    assert_eq!(mk(&conn, "s", Some("T2"), "f", 6).id, "T2.1");
    // 别的 session 从头编号
    assert_eq!(mk(&conn, "other", None, "g", 7).id, "T1");
}

#[test]
fn eleventh_sibling_gets_t11_not_a_primary_key_collision() {
    // 原 TS 取 `ORDER BY id DESC LIMIT 1`（文本序：T9 > T10）⇒ 第 11 个会算出已存在的 T10。
    // 数值最大值：T1..T10 之后是 T11。这是与 TS 的唯一有意差异（兄弟数 ≤ 9 时结果相同）。
    let conn = db();
    let ids: Vec<String> = (0..11).map(|i| mk(&conn, "s", None, "x", i).id).collect();
    assert_eq!(ids[8], "T9");
    assert_eq!(ids[9], "T10");
    assert_eq!(ids[10], "T11");
    // 子任务同理
    let kids: Vec<String> = (0..11)
        .map(|i| mk(&conn, "s", Some("T1"), "k", i).id)
        .collect();
    assert_eq!(kids[10], "T1.11");
}

#[test]
fn deleted_numbers_are_not_reused_below_the_max() {
    let conn = db();
    mk(&conn, "s", None, "a", 1);
    mk(&conn, "s", None, "b", 2);
    mk(&conn, "s", None, "c", 3);
    delete_task(&conn, "s", "T2").expect("delete");
    assert_eq!(
        mk(&conn, "s", None, "d", 4).id,
        "T4",
        "最大编号 +1，不回填 T2 的空洞"
    );
    delete_task(&conn, "s", "T4").expect("delete max");
    assert_eq!(
        mk(&conn, "s", None, "e", 5).id,
        "T4",
        "删的是最大的那个 ⇒ 编号可以再用"
    );
}

#[test]
fn unparseable_sibling_ids_are_ignored_when_numbering() {
    let conn = db();
    ensure_task_schema(&conn).expect("ensure");
    conn.execute(
        "INSERT INTO task (id, session_id, status, summary, created_at, last_event_at) VALUES ('Tweird', 's', 'open', '', 1, 1)",
        [],
    )
    .expect("seed");
    assert_eq!(
        mk(&conn, "s", None, "a", 2).id,
        "T1",
        "解析不出数字的兄弟不参与取最大值"
    );
}

#[test]
fn create_task_writes_task_and_created_event_and_returns_the_row() {
    let conn = db();
    let t = create_task(
        &conn,
        "s",
        None,
        "实现登录",
        Some("external:claude:pending"),
        1_000,
    )
    .expect("create");
    assert_eq!(
        t,
        TaskRow {
            id: "T1".into(),
            session_id: "s".into(),
            parent_task_id: None,
            status: "open".into(),
            summary: "实现登录".into(),
            owner: Some("external:claude:pending".into()),
            created_at: 1_000,
            last_event_at: 1_000,
            ended_at: None,
        }
    );
    assert_eq!(list_tasks(&conn, "s").expect("list"), vec![t]);
    assert_eq!(
        events(&conn, "s", "T1"),
        vec![("created".to_string(), Some("实现登录".to_string()))]
    );
}

#[test]
fn list_tasks_orders_by_text_id_like_the_ts_query() {
    let conn = db();
    for i in 0..11 {
        mk(&conn, "s", None, "x", i);
    }
    let ids: Vec<String> = list_tasks(&conn, "s")
        .expect("list")
        .into_iter()
        .map(|t| t.id)
        .collect();
    assert_eq!(
        ids,
        ["T1", "T10", "T11", "T2", "T3", "T4", "T5", "T6", "T7", "T8", "T9"],
        "ORDER BY id 是文本序（与 TS 一致）；排序展示若要改是前端的事"
    );
}

// ───────────────────────────── transition ─────────────────────────────

#[test]
fn transition_walks_the_happy_path_and_records_events() {
    let conn = db();
    mk(&conn, "s", None, "原摘要", 10);
    let t = transition_task(&conn, "s", "T1", TaskEventKind::Started, None, 20).expect("started");
    assert_eq!(
        (
            t.status.as_str(),
            t.summary.as_str(),
            t.last_event_at,
            t.ended_at
        ),
        ("in_progress", "原摘要", 20, None),
        "summary = None 保留原摘要"
    );
    let t =
        transition_task(&conn, "s", "T1", TaskEventKind::Done, Some("做完了"), 30).expect("done");
    assert_eq!(
        (
            t.status.as_str(),
            t.summary.as_str(),
            t.last_event_at,
            t.ended_at
        ),
        ("done", "做完了", 30, Some(30)),
        "终态写 ended_at"
    );
    assert_eq!(list_tasks(&conn, "s").expect("list"), vec![t]);
    assert_eq!(
        events(&conn, "s", "T1"),
        vec![
            ("created".to_string(), Some("原摘要".to_string())),
            ("started".to_string(), None),
            ("done".to_string(), Some("做完了".to_string())),
        ]
    );
}

#[test]
fn transition_covers_blocked_retrying_and_back() {
    let conn = db();
    mk(&conn, "s", None, "x", 1);
    for (kind, want) in [
        (TaskEventKind::Started, "in_progress"),
        (TaskEventKind::Blocked, "blocked"),
        (TaskEventKind::Unblocked, "open"),
        (TaskEventKind::Started, "in_progress"),
        (TaskEventKind::Retrying, "retrying"),
        (TaskEventKind::Started, "in_progress"),
        (TaskEventKind::Unstarted, "open"),
    ] {
        let t = transition_task(&conn, "s", "T1", kind, None, 5).expect("transition");
        assert_eq!(t.status, want, "经 {} 后", kind.as_str());
    }
}

#[test]
fn terminal_tasks_ignore_everything_but_rename() {
    let conn = db();
    mk(&conn, "s", None, "x", 1);
    transition_task(&conn, "s", "T1", TaskEventKind::Started, None, 2).expect("started");
    let done = transition_task(&conn, "s", "T1", TaskEventKind::Done, Some("ok"), 3).expect("done");
    let before = events(&conn, "s", "T1");

    // 终态保护：no-op，返回未改动的行，不写事件
    for kind in [
        TaskEventKind::Started,
        TaskEventKind::Retrying,
        TaskEventKind::Created,
        TaskEventKind::Done,
    ] {
        let t = transition_task(&conn, "s", "T1", kind, Some("改"), 99).expect("no-op");
        assert_eq!(t, done, "{} 对终态是 no-op", kind.as_str());
    }
    assert_eq!(events(&conn, "s", "T1"), before);

    // renamed 例外：改摘要、写事件；状态保持 done。
    // ⚠️ 原样保留的 TS 行为：newStatus 仍是终态 ⇒ ended_at 被重写成这次的时间。
    let r = transition_task(&conn, "s", "T1", TaskEventKind::Renamed, Some("新名字"), 50)
        .expect("renamed");
    assert_eq!(
        (
            r.status.as_str(),
            r.summary.as_str(),
            r.last_event_at,
            r.ended_at
        ),
        ("done", "新名字", 50, Some(50))
    );
    assert_eq!(events(&conn, "s", "T1").len(), before.len() + 1);
}

#[test]
fn invalid_transition_is_a_noop_that_writes_nothing() {
    let conn = db();
    let created = mk(&conn, "s", None, "x", 1);
    // open → done 不在转换表里
    let t = transition_task(&conn, "s", "T1", TaskEventKind::Done, Some("x"), 9).expect("no-op");
    assert_eq!(t, created);
    assert_eq!(list_tasks(&conn, "s").expect("list"), vec![created]);
    assert_eq!(events(&conn, "s", "T1").len(), 1, "只有 created 事件");
}

#[test]
fn unknown_status_rows_only_accept_rename() {
    let conn = db();
    mk(&conn, "s", None, "x", 1);
    conn.execute("UPDATE task SET status = 'weird'", [])
        .expect("poison");
    let t = transition_task(&conn, "s", "T1", TaskEventKind::Started, None, 2).expect("no-op");
    assert_eq!(t.status, "weird");
    assert_eq!(events(&conn, "s", "T1").len(), 1);
    let t =
        transition_task(&conn, "s", "T1", TaskEventKind::Renamed, Some("n"), 3).expect("renamed");
    assert_eq!(
        (t.status.as_str(), t.summary.as_str(), t.ended_at),
        ("weird", "n", None)
    );
}

#[test]
fn transition_of_a_missing_task_is_an_error_and_writes_nothing() {
    let conn = db();
    let e =
        transition_task(&conn, "s", "T404", TaskEventKind::Started, None, 1).expect_err("应报错");
    assert!(e.contains("任务不存在") && e.contains("s/T404"), "{e}");
    assert_eq!(scalar(&conn, "SELECT COUNT(*) FROM task_event"), 0);
}

// ───────────────────────────── delete ─────────────────────────────

fn seed_tree(conn: &Connection, sid: &str) {
    mk(conn, sid, None, "r1", 1); // T1
    mk(conn, sid, Some("T1"), "c1", 2); // T1.1
    mk(conn, sid, Some("T1.1"), "g1", 3); // T1.1.1
    mk(conn, sid, Some("T1"), "c2", 4); // T1.2
    mk(conn, sid, None, "r2", 5); // T2
}

#[test]
fn delete_cascades_to_descendants_and_their_events_only_in_that_session() {
    let conn = db();
    seed_tree(&conn, "s");
    seed_tree(&conn, "other");
    let n = delete_task(&conn, "s", "T1").expect("delete");
    assert_eq!(n, 4, "T1 + T1.1 + T1.1.1 + T1.2");
    let left: Vec<String> = list_tasks(&conn, "s")
        .expect("list")
        .into_iter()
        .map(|t| t.id)
        .collect();
    assert_eq!(left, ["T2"]);
    assert_eq!(
        scalar(
            &conn,
            "SELECT COUNT(*) FROM task_event WHERE session_id = 's'"
        ),
        1,
        "只剩 T2 的 created"
    );
    assert_eq!(
        list_tasks(&conn, "other").expect("list").len(),
        5,
        "别的 session 原封不动"
    );
    assert_eq!(
        scalar(
            &conn,
            "SELECT COUNT(*) FROM task_event WHERE session_id = 'other'"
        ),
        5
    );
}

#[test]
fn deleting_a_leaf_or_a_missing_task() {
    let conn = db();
    seed_tree(&conn, "s");
    assert_eq!(delete_task(&conn, "s", "T1.1.1").expect("leaf"), 1);
    assert_eq!(list_tasks(&conn, "s").expect("list").len(), 4);
    // 不存在：与 TS 一致返回 1（ids 里至少有它自己），且什么都没删
    assert_eq!(delete_task(&conn, "s", "T404").expect("missing"), 1);
    assert_eq!(list_tasks(&conn, "s").expect("list").len(), 4);
}

#[test]
fn delete_survives_a_parent_cycle() {
    let conn = db();
    mk(&conn, "s", None, "a", 1);
    mk(&conn, "s", Some("T1"), "b", 2);
    conn.execute(
        "UPDATE task SET parent_task_id = 'T1.1' WHERE id = 'T1'",
        [],
    )
    .expect("造环");
    assert_eq!(delete_task(&conn, "s", "T1").expect("delete"), 2);
    assert_eq!(list_tasks(&conn, "s").expect("list"), vec![]);
}

// ───────────────────────────── 事务原子性 ─────────────────────────────

const BOOM_ON_EVENT_INSERT: &str =
    "CREATE TRIGGER boom BEFORE INSERT ON task_event BEGIN SELECT RAISE(ABORT, 'boom'); END;";

#[test]
fn create_task_is_atomic_when_the_event_insert_fails() {
    let conn = db();
    ensure_task_schema(&conn).expect("ensure");
    conn.execute_batch(BOOM_ON_EVENT_INSERT).expect("trigger");
    let e = create_task(&conn, "s", None, "x", None, 1).expect_err("事件写失败");
    assert!(e.contains("boom"), "{e}");
    assert_eq!(
        scalar(&conn, "SELECT COUNT(*) FROM task"),
        0,
        "task 行必须随事务回滚"
    );
}

#[test]
fn transition_is_atomic_when_the_task_update_fails() {
    let conn = db();
    mk(&conn, "s", None, "x", 1);
    conn.execute_batch(
        "CREATE TRIGGER boom BEFORE UPDATE ON task BEGIN SELECT RAISE(ABORT, 'boom'); END;",
    )
    .expect("trigger");
    let e =
        transition_task(&conn, "s", "T1", TaskEventKind::Started, None, 2).expect_err("更新失败");
    assert!(e.contains("boom"), "{e}");
    assert_eq!(
        events(&conn, "s", "T1").len(),
        1,
        "已写的 started 事件必须回滚"
    );
    assert_eq!(list_tasks(&conn, "s").expect("list")[0].status, "open");
}

#[test]
fn delete_is_atomic_when_a_task_delete_fails_midway() {
    let conn = db();
    seed_tree(&conn, "s");
    conn.execute_batch(
        "CREATE TRIGGER boom BEFORE DELETE ON task BEGIN SELECT RAISE(ABORT, 'boom'); END;",
    )
    .expect("trigger");
    let e = delete_task(&conn, "s", "T1").expect_err("删除失败");
    assert!(e.contains("boom"), "{e}");
    assert_eq!(list_tasks(&conn, "s").expect("list").len(), 5);
    assert_eq!(
        scalar(&conn, "SELECT COUNT(*) FROM task_event"),
        5,
        "先删掉的事件行必须随事务回滚（半删 = 树还在、历史没了）"
    );
}
