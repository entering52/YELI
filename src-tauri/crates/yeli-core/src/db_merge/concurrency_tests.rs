//! 多连接并发语义（原 `scripts/db-merge-concurrency.test.mjs` 的 4 条，移植成真实多连接 / 多线程 SQLite）。
//!
//! 前提变了但保护的东西没变：原先是「多个窗口各自跑一遍 ensureMerged」，现在是启动期单次同步执行——
//! 但目标库同时还有 anima 长连接、`with_frontend_db` 的短命连接在写同一个 WAL 文件，
//! 所以「两个连接同时过守卫后交替推进 / 同时写标记 / 同时复制同一批行」仍然必须幂等且不死锁、不损坏。
//! 每条连接都是生产同款（`open_target`：WAL + busy_timeout=5000）。

use super::test_kit::*;
use super::*;
use std::sync::Barrier;

/// 串行基线 seed：覆盖 chat_history / schema_version / task 三表。
const SERIAL_SEED: [&str; 5] = [
    "INSERT INTO chat_history (role, content, session_id, source) VALUES ('user', 'hello world', 'default', 'local')",
    "INSERT INTO chat_history (role, content, session_id, source) VALUES ('assistant', 'concurrent merge ok', 'default', 'local')",
    "INSERT INTO schema_version (version) VALUES (2)",
    "INSERT INTO task (id, session_id, status, summary, created_at, last_event_at) VALUES ('t1', 's1', 'open', 'summary 1', 1000, 1000)",
    "INSERT INTO task (id, session_id, status, summary, created_at, last_event_at) VALUES ('t2', 's1', 'open', 'summary 2', 2000, 2000)",
];

fn counts(conn: &Connection) -> Vec<(&'static str, usize)> {
    COPY_TABLES
        .iter()
        .map(|(t, _)| (*t, count(conn, t)))
        .collect()
}

fn marker_count(conn: &Connection) -> i64 {
    conn.query_row("SELECT COUNT(*) FROM _yeli_merge_state", [], |r| r.get(0))
        .expect("标记计数")
}

fn integrity(conn: &Connection) -> String {
    conn.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))
        .expect("integrity_check")
}

fn journal_mode(conn: &Connection) -> String {
    conn.query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0))
        .expect("journal_mode")
}

/// 串行基线：同 seed、独立目录、单连接跑完整合并。
fn serial_baseline() -> Vec<(&'static str, usize)> {
    let base = tmp();
    let legacy = legacy_path(base.path());
    build_legacy(&legacy, &SERIAL_SEED);
    let target = target_conn(base.path());
    assert_eq!(
        merge_legacy(&target, &legacy, NOW).outcome,
        MergeOutcome::Merged
    );
    counts(&target)
}

fn seed_chat_rows(path: &Path, n: usize) {
    let conn = Connection::open(path).expect("旧库");
    assert_eq!(create_target_tables(&conn), 0);
    exec(&conn, "BEGIN");
    {
        let mut ins = conn
            .prepare("INSERT INTO chat_history (role, content, session_id, source) VALUES ('user', ?1, 'default', 'local')")
            .expect("prepare");
        for i in 0..n {
            ins.execute([format!("row-{i}")]).expect("seed row");
        }
    }
    exec(&conn, "COMMIT");
}

#[test]
fn two_connections_interleaving_every_step_stay_idempotent() {
    let baseline = serial_baseline();

    let dir = tmp();
    let legacy = legacy_path(dir.path());
    build_legacy(&legacy, &SERIAL_SEED);
    drop(target_conn(dir.path())); // 先建库并落 WAL（持久属性），再开两条「窗口」连接
    let a = target_conn(dir.path());
    let b = target_conn(dir.path());
    let src_a = Connection::open(&legacy).expect("旧库 A");
    let src_b = Connection::open(&legacy).expect("旧库 B");

    // ① 两个窗口都先过标记守卫 → 都看到「未合并」（并发里最危险的竞态：守卫前都未写标记）
    ensure_marker_table(&a).expect("A 标记表");
    let merged_a = is_merged(&a).expect("A 守卫");
    ensure_marker_table(&b).expect("B 标记表");
    let merged_b = is_merged(&b).expect("B 守卫");
    assert!(!merged_a && !merged_b, "两个窗口并发通过守卫");

    // ② 交替建目标表
    assert_eq!(create_target_tables(&a), 0);
    assert_eq!(create_target_tables(&b), 0);

    // ③ 交替从旧库复制（B 复制时同批行被 OR IGNORE 跳过，不因已复制而失败）
    assert!(copy_all(&src_a, &a), "窗口 A 复制应成功");
    assert!(copy_all(&src_b, &b), "窗口 B 复制应成功（OR IGNORE 幂等）");

    // ④ 交替写标记（INSERT OR REPLACE → 最终仅一行）
    write_marker(&a, NOW, "legacy").expect("A 写标记");
    write_marker(&b, NOW, "legacy").expect("B 写标记（OR REPLACE 覆盖）");

    assert_eq!(
        marker_count(&a),
        1,
        "标记必须唯一（id=1 单行，INSERT OR REPLACE 契约）"
    );
    assert_eq!(marker_count(&b), 1, "另一连接读到的标记同样唯一");
    assert_eq!(counts(&a), baseline, "并发后行数必须与串行基线一致");
    assert_eq!(counts(&b), baseline, "两连接读取的数据必须一致");
    assert_eq!(integrity(&a), "ok", "无死锁/无损坏");
    assert_eq!(journal_mode(&a), "wal", "保持 WAL 模式");
}

#[test]
fn marker_written_twice_keeps_one_row_and_the_later_writer_wins() {
    let dir = tmp();
    drop(target_conn(dir.path()));
    let a = target_conn(dir.path());
    let b = target_conn(dir.path());
    ensure_marker_table(&a).expect("A 标记表");
    ensure_marker_table(&b).expect("B 标记表");
    assert!(
        !is_merged(&a).expect("A") && !is_merged(&b).expect("B"),
        "都不存在（并发通过守卫）"
    );

    write_marker(&a, 1, "legacy#window-A").expect("A");
    write_marker(&b, 2, "legacy#window-B").expect("B");

    assert_eq!(marker_count(&a), 1, "INSERT OR REPLACE 后标记仅一行");
    assert_eq!(marker_count(&b), 1);
    let row = |c: &Connection| -> (i64, i64, String) {
        c.query_row(
            "SELECT id, merged_at, source_db FROM _yeli_merge_state",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .expect("标记行")
    };
    assert_eq!(
        row(&a),
        (1, 2, "legacy#window-B".to_string()),
        "后写者胜出（OR REPLACE 覆盖先写者）"
    );
    assert_eq!(row(&a), row(&b), "两连接后续读到的标记一致");
    assert_eq!(integrity(&a), "ok");
}

#[test]
fn marker_written_by_two_threads_at_once_is_serialized_by_busy_timeout() {
    let dir = tmp();
    drop(target_conn(dir.path()));
    let setup = target_conn(dir.path());
    ensure_marker_table(&setup).expect("标记表");
    let path = dir.path().join("yeli.db");
    let barrier = Barrier::new(2);
    const SRC: &str = "legacy#concurrent";

    std::thread::scope(|s| {
        for _ in 0..2 {
            s.spawn(|| {
                let conn = open_target(&path).expect("窗口连接");
                barrier.wait(); // 两个线程同时放手
                write_marker(&conn, NOW, SRC)
                    .expect("并发写标记应被 busy_timeout 退避，而不是抛 locked");
            });
        }
    });

    assert_eq!(marker_count(&setup), 1, "并发写后标记仅一行");
    let src: String = setup
        .query_row(
            "SELECT source_db FROM _yeli_merge_state WHERE id = 1",
            [],
            |r| r.get(0),
        )
        .expect("标记行");
    assert_eq!(src, SRC, "两写者内容相同 ⇒ 无撕裂 / 无丢失");
    assert_eq!(integrity(&setup), "ok");
}

#[test]
fn copying_the_same_250_rows_from_two_connections_never_duplicates() {
    // 250 行跨 3 个旧 COPY_CHUNK_SIZE=100 批次；两连接交替 + 同时复制同一批
    let dir = tmp();
    let legacy = legacy_path(dir.path());
    seed_chat_rows(&legacy, 250);
    drop(target_conn(dir.path()));
    let setup = target_conn(dir.path());
    assert_eq!(create_target_tables(&setup), 0);

    // 交替
    let (a, b) = (target_conn(dir.path()), target_conn(dir.path()));
    let (sa, sb) = (
        Connection::open(&legacy).expect("旧库 A"),
        Connection::open(&legacy).expect("旧库 B"),
    );
    assert!(copy_table(&sa, &a, "chat_history", "SELECT * FROM chat_history").ok);
    assert!(copy_table(&sb, &b, "chat_history", "SELECT * FROM chat_history").ok);
    assert_eq!(
        count(&setup, "chat_history"),
        250,
        "交替复制同一批 ⇒ 无重复行、无主键冲突"
    );

    // 同时（新目录，从空开始，才测得到真实争用）
    let dir2 = tmp();
    let legacy2 = legacy_path(dir2.path());
    seed_chat_rows(&legacy2, 250);
    drop(target_conn(dir2.path()));
    let setup2 = target_conn(dir2.path());
    assert_eq!(create_target_tables(&setup2), 0);
    let path2 = dir2.path().join("yeli.db");
    let barrier = Barrier::new(2);
    std::thread::scope(|s| {
        for _ in 0..2 {
            s.spawn(|| {
                let target = open_target(&path2).expect("目标连接");
                let src = Connection::open(&legacy2).expect("旧库连接");
                barrier.wait();
                let r = copy_table(&src, &target, "chat_history", "SELECT * FROM chat_history");
                assert!(
                    r.ok,
                    "同时复制同一批行：IMMEDIATE 事务被 busy_timeout 串行化，不死锁、不失败"
                );
            });
        }
    });
    assert_eq!(count(&setup2, "chat_history"), 250, "同时复制 ⇒ 无重复行");
    assert_eq!(integrity(&setup2), "ok");
}

#[test]
fn two_full_merges_racing_each_other_converge_to_the_serial_result() {
    // 比原 JS 更狠的一条：两个线程各开连接、同时跑**完整** merge_legacy（含改名竞争）
    let baseline = serial_baseline();
    let dir = tmp();
    let legacy = legacy_path(dir.path());
    build_legacy(&legacy, &SERIAL_SEED);
    drop(target_conn(dir.path()));
    let setup = target_conn(dir.path());
    let path = dir.path().join("yeli.db");
    let barrier = Barrier::new(2);

    let outcomes: Vec<MergeOutcome> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..2)
            .map(|_| {
                s.spawn(|| {
                    let conn = open_target(&path).expect("窗口连接");
                    barrier.wait();
                    merge_legacy(&conn, &legacy, NOW).outcome
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("线程不得 panic"))
            .collect()
    });

    assert!(
        outcomes.contains(&MergeOutcome::Merged),
        "至少有一个赢家完成合并：{outcomes:?}"
    );
    for o in &outcomes {
        assert!(
            matches!(
                o,
                MergeOutcome::Merged
                    | MergeOutcome::AlreadyMerged
                    | MergeOutcome::NoLegacy
                    | MergeOutcome::CopyFailed
            ),
            "竞争里只允许这几种结局：{o:?}"
        );
    }
    assert_eq!(
        counts(&setup),
        baseline,
        "无论谁先谁后，数据都等于串行结果、不重复"
    );
    assert_eq!(marker_count(&setup), 1);
    assert_eq!(integrity(&setup), "ok");
    // Windows 上另一条线程恰好还握着旧库句柄时改名会失败（只告警、原位保留）⇒ 最多一份备份，绝不会有第二份 / 删除
    assert!(
        backup_files(dir.path()).len() <= 1,
        "旧库至多被改名一次、绝不被删除"
    );
}
