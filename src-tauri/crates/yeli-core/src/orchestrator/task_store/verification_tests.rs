//! 委托校验记录（阶段三 Commit 2）的单测：从 `tests.rs` 拆出（那边已逼近 800 行上限），
//! 共用的内存库 / 播种辅助经 `super::tests` 取用，不重复定义。

use super::tests::{db, mk, scalar};
use super::*;

// ───────────────────────────── 委托校验记录 ─────────────────────────────

fn new_v<'a>(sid: &'a str, tid: &'a str, scope: &'a [String]) -> NewVerification<'a> {
    NewVerification {
        session_id: sid,
        task_id: tid,
        target_agent: "claude",
        risk_tier: 1,
        declared_scope: scope,
        snapshot_ref: None,
    }
}

fn mkv(conn: &Connection, sid: &str, tid: &str, at: i64) -> i64 {
    create_verification_record(conn, &new_v(sid, tid, &[]), at).expect("create verification")
}

#[test]
fn create_verification_record_returns_the_rowid_and_stores_pending() {
    let conn = db();
    let scope = vec!["src/**".to_string(), "*.md".to_string()];
    let a = create_verification_record(
        &conn,
        &NewVerification {
            snapshot_ref: Some("snap-1"),
            risk_tier: 2,
            ..new_v("s", "T1", &scope)
        },
        500,
    )
    .expect("create");
    let b = mkv(&conn, "s", "T1", 600);
    assert_eq!((a, b), (1, 2));
    let rows = list_verifications(&conn, "s").expect("list");
    // started_at 倒序：b 在前
    assert_eq!(rows.iter().map(|r| r.id).collect::<Vec<_>>(), [2, 1]);
    assert_eq!(
        rows[1],
        VerificationRow {
            id: 1,
            session_id: "s".into(),
            task_id: "T1".into(),
            target_agent: "claude".into(),
            risk_tier: 2,
            declared_scope: Some(r#"["src/**","*.md"]"#.into()),
            snapshot_ref: Some("snap-1".into()),
            started_at: 500,
            completed_at: None,
            verification_result: Some("pending".into()),
            verification_details: None,
            final_action: None,
            retry_count: Some(0),
        }
    );
    assert_eq!(
        rows[0].declared_scope.as_deref(),
        Some("[]"),
        "空范围也落成 JSON `[]`，与 JSON.stringify 一致"
    );
}

#[test]
fn create_verification_record_rejects_a_risk_tier_above_two() {
    let conn = db();
    let e = create_verification_record(
        &conn,
        &NewVerification {
            risk_tier: 3,
            ..new_v("s", "T1", &[])
        },
        1,
    )
    .expect_err("越界风险等级");
    assert!(e.contains("risk_tier"), "{e}");
    assert_eq!(
        scalar(
            &conn,
            "SELECT COUNT(*) FROM sqlite_master WHERE name = 'delegation_verification'"
        ),
        0,
        "校验在建表前就拒了"
    );
}

#[test]
fn update_verification_result_stores_ts_identical_json_and_completion() {
    let conn = db();
    let id = mkv(&conn, "s", "T1", 1);
    let details = VerificationDetails {
        scope: CheckOutcome {
            passed: true,
            message: "所有改动在声明范围内".into(),
        },
        lint: None,
        build: Some(CheckOutcome {
            passed: false,
            message: "build 失败 (exit 1): \"boom\"".into(),
        }),
        test: None,
    };
    update_verification_result(
        &conn,
        id,
        VerificationResult::HardFail,
        &details,
        Some(FinalAction::Escalated),
        900,
    )
    .expect("update");
    let r = &list_verifications(&conn, "s").expect("list")[0];
    assert_eq!(r.verification_result.as_deref(), Some("hard_fail"));
    assert_eq!(r.final_action.as_deref(), Some("escalated"));
    assert_eq!(r.completed_at, Some(900));
    // 与前端 JSON.stringify(details) 逐字节一致：键序 scope, lint, build, test；缺项是 null；非 ASCII 不转义
    assert_eq!(
        r.verification_details.as_deref(),
        Some(
            r#"{"scope":{"passed":true,"message":"所有改动在声明范围内"},"lint":null,"build":{"passed":false,"message":"build 失败 (exit 1): \"boom\""},"test":null}"#
        )
    );

    // final_action = None（TS 的 null）⇒ 列写 NULL
    update_verification_result(&conn, id, VerificationResult::Passed, &details, None, 901)
        .expect("update");
    let r = &list_verifications(&conn, "s").expect("list")[0];
    assert_eq!(
        (r.verification_result.as_deref(), r.final_action.as_deref()),
        (Some("passed"), None)
    );

    // 不存在的 id：静默（与 TS 一致，collectAndReconcile 在 id === 0 时仍会走到这里）
    update_verification_result(&conn, 0, VerificationResult::Skipped, &details, None, 1)
        .expect("静默");
}

#[test]
fn verification_enums_roundtrip_their_wire_names() {
    for (name, v) in [
        ("passed", VerificationResult::Passed),
        ("soft_fail", VerificationResult::SoftFail),
        ("hard_fail", VerificationResult::HardFail),
        ("pending", VerificationResult::Pending),
        ("skipped", VerificationResult::Skipped),
    ] {
        assert_eq!(
            serde_json::from_value::<VerificationResult>(serde_json::json!(name)).expect("parse"),
            v
        );
        assert_eq!(v.as_str(), name);
    }
    for (name, v) in [
        ("accepted", FinalAction::Accepted),
        ("rolled_back", FinalAction::RolledBack),
        ("escalated", FinalAction::Escalated),
        ("retrying", FinalAction::Retrying),
    ] {
        assert_eq!(
            serde_json::from_value::<FinalAction>(serde_json::json!(name)).expect("parse"),
            v
        );
        assert_eq!(v.as_str(), name);
    }
    assert!(serde_json::from_value::<VerificationResult>(serde_json::json!("failed")).is_err());
    assert!(serde_json::from_value::<FinalAction>(serde_json::json!("rollback")).is_err());
}

#[test]
fn increment_retry_count_adds_one_each_time_and_ignores_missing_ids() {
    let conn = db();
    let id = mkv(&conn, "s", "T1", 1);
    increment_retry_count(&conn, id).expect("inc");
    increment_retry_count(&conn, id).expect("inc");
    assert_eq!(
        list_verifications(&conn, "s").expect("list")[0].retry_count,
        Some(2)
    );
    increment_retry_count(&conn, 12345).expect("不存在的 id 静默");
}

#[test]
fn list_verifications_is_scoped_to_the_session_and_newest_first() {
    let conn = db();
    mkv(&conn, "s", "T1", 10);
    mkv(&conn, "s", "T2", 30);
    mkv(&conn, "s", "T3", 20);
    mkv(&conn, "other", "T1", 99);
    let tasks: Vec<String> = list_verifications(&conn, "s")
        .expect("list")
        .into_iter()
        .map(|r| r.task_id)
        .collect();
    assert_eq!(tasks, ["T2", "T3", "T1"]);
}

/// 链：T1 ← T1.1 ← T1.1.1；T2 无关；`other` session 同名任务不参与。
fn seed_chain(conn: &Connection) {
    mk(conn, "s", None, "root", 1); // T1
    mk(conn, "s", Some("T1"), "mid", 2); // T1.1
    mk(conn, "s", Some("T1.1"), "leaf", 3); // T1.1.1
    mk(conn, "s", None, "unrelated", 4); // T2
}

#[test]
fn count_chain_retries_sums_the_task_and_all_its_ancestors_only() {
    let conn = db();
    seed_chain(&conn);
    let root = mkv(&conn, "s", "T1", 1);
    let leaf = mkv(&conn, "s", "T1.1.1", 2);
    let unrelated = mkv(&conn, "s", "T2", 3);
    let foreign = mkv(&conn, "other", "T1", 4);
    increment_retry_count(&conn, root).expect("inc");
    for _ in 0..5 {
        increment_retry_count(&conn, unrelated).expect("inc");
    }
    for _ in 0..7 {
        increment_retry_count(&conn, foreign).expect("inc");
    }
    let count = |tid: &str| count_chain_retries(&conn, "s", tid).expect("count");
    assert_eq!(count("T1.1.1"), 1, "叶子自己 0 + 祖先 T1 的 1");
    increment_retry_count(&conn, leaf).expect("inc");
    assert_eq!(count("T1.1.1"), 2, "叶子 1 + 祖先 T1 的 1");
    assert_eq!(count("T1.1"), 1, "只往上走：T1.1 看不到子孙 T1.1.1 的重试");
    assert_eq!(count("T1"), 1);
    assert_eq!(count("T2"), 5, "无关任务只算自己");
    assert_eq!(count("T404"), 0, "不存在的任务 = 0");
}

#[test]
fn count_chain_retries_counts_a_start_task_that_has_no_task_row() {
    // 与 TS 一致：起点 id 先入链再去查父；task 表里没有行也要把它自己的重试算上
    let conn = db();
    let id = mkv(&conn, "s", "GHOST", 1);
    for _ in 0..3 {
        increment_retry_count(&conn, id).expect("inc");
    }
    assert_eq!(count_chain_retries(&conn, "s", "GHOST").expect("count"), 3);
}

#[test]
fn count_chain_retries_terminates_on_a_parent_cycle() {
    let conn = db();
    seed_chain(&conn);
    let a = mkv(&conn, "s", "T1", 1);
    let b = mkv(&conn, "s", "T1.1", 2);
    increment_retry_count(&conn, a).expect("inc");
    increment_retry_count(&conn, b).expect("inc");
    // 造环：T1 的父 = T1.1.1
    conn.execute(
        "UPDATE task SET parent_task_id = 'T1.1.1' WHERE id = 'T1'",
        [],
    )
    .expect("造环");
    assert_eq!(
        count_chain_retries(&conn, "s", "T1.1.1").expect("count"),
        2,
        "环里每个任务只算一次"
    );
}
