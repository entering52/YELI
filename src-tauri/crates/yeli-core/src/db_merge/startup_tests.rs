//! 启动期入口（`run_startup_in`）的端到端单测 + 计时留痕——原 `scripts/db-startup-timing.test.mjs` 的 3 条移植：
//! 首启合并（10000 行 chat / 5 张表，同口径）、二次启动 `already-merged`、无旧库 `no-legacy`。
//!
//! 计时断言刻意松散（debug 构建、CI 机器抖动）：只钉「正确性 + 数量级不失控」，真实耗时进 `println!`
//! 与 `[DB][timing]` 日志，供启动耗时审计对比（迁移前后对比见提交说明）。

use super::test_kit::*;
use super::*;

const CHAT_ROWS: usize = 10_000;

/// 与原 JS 夹具同口径：chat_history 10000 行 + schema_version 1 行 + task 50 行（task_event / delegation_verification 空）。
fn seed_big_legacy(path: &Path) {
    let conn = Connection::open(path).expect("旧库");
    assert_eq!(create_target_tables(&conn), 0);
    exec(&conn, "BEGIN");
    {
        let mut chat = conn
            .prepare("INSERT INTO chat_history (role, content, session_id, source) VALUES (?1, ?2, 'default', 'local')")
            .expect("prepare chat");
        for i in 0..CHAT_ROWS {
            let role = if i % 2 == 0 { "user" } else { "assistant" };
            chat.execute(rusqlite::params![
                role,
                format!(
                    "message number {i} — 上海天气 beijing rain 这是一条用于启动耗时基线的聊天内容"
                )
            ])
            .expect("chat row");
        }
        let mut task = conn
            .prepare("INSERT INTO task (id, session_id, status, summary, created_at, last_event_at) VALUES (?1, 's1', 'open', ?2, ?3, ?3)")
            .expect("prepare task");
        for i in 0..50i64 {
            task.execute(rusqlite::params![
                format!("t{i}"),
                format!("task summary {i}"),
                1000 + i
            ])
            .expect("task row");
        }
    }
    exec(&conn, "INSERT INTO schema_version (version) VALUES (2)");
    exec(&conn, "COMMIT");
}

fn journal_mode_of(path: &Path) -> String {
    Connection::open(path)
        .expect("打开")
        .query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0))
        .expect("journal_mode")
}

fn max_version(conn: &Connection) -> i64 {
    conn.query_row(
        "SELECT COALESCE(MAX(version), 0) FROM schema_version",
        [],
        |r| r.get(0),
    )
    .expect("version")
}

#[test]
fn first_start_merges_then_migrates_then_renames_in_one_synchronous_pass() {
    let dir = tmp();
    build_legacy(&legacy_path(dir.path()), &SEED_BASIC);

    let r = run_startup_in(dir.path());
    assert_eq!(r.merge.outcome, MergeOutcome::Merged);
    assert!(r.schema_ok, "合并之后紧跟 schema 迁移");
    assert!(!legacy_path(dir.path()).exists(), "旧库已改名");
    assert_eq!(backup_files(dir.path()).len(), 1);

    let target_path = target_db_path(dir.path());
    assert_eq!(journal_mode_of(&target_path), "wal", "WAL 是文件级持久属性");
    let conn = open_target(&target_path).expect("目标库");
    assert_eq!(count(&conn, "chat_history"), 2);
    // 旧库带来的 schema_version=2 与迁移后的版本合并：最终停在 v9
    assert_eq!(max_version(&conn), 9);
    assert!(merged(&conn));

    // 第二次启动：没有旧库了 ⇒ no-legacy，迁移是空操作
    let r2 = run_startup_in(dir.path());
    assert_eq!(r2.merge.outcome, MergeOutcome::NoLegacy);
    assert!(r2.schema_ok);
    assert_eq!(count(&conn, "chat_history"), 2, "二次启动不改数据");
}

#[test]
fn fresh_install_creates_the_data_dir_and_all_frontend_tables_with_no_legacy() {
    let dir = tmp(); // 里面没有 data/，也没有旧库
    let r = run_startup_in(dir.path());
    assert_eq!(r.merge.outcome, MergeOutcome::NoLegacy);
    assert!(r.schema_ok);
    let conn = open_target(&target_db_path(dir.path())).expect("目标库应已被建出来");
    assert_eq!(max_version(&conn), 9);
    assert!(object_exists(&conn, "chat_history"));
    assert!(object_exists(&conn, "idx_session_id"));
    assert!(!merged(&conn), "无旧库 ⇒ 不写标记");
}

#[test]
fn already_merged_marker_with_a_leftover_legacy_file_gets_the_deferred_rename_at_startup() {
    let dir = tmp();
    let legacy = legacy_path(dir.path());
    build_legacy(&legacy, &SEED_BASIC);
    // 第一次启动正常合并 + 改名；再把备份挪回原名，模拟「上次 rename 失败」
    let first = run_startup_in(dir.path());
    assert_eq!(first.merge.outcome, MergeOutcome::Merged);
    let backup = first.merge.backup_path.expect("备份");
    std::fs::rename(&backup, &legacy).expect("还原");

    let r = run_startup_in(dir.path());
    assert_eq!(r.merge.outcome, MergeOutcome::AlreadyMerged);
    assert!(!legacy.exists(), "补了一次改名");
    let conn = open_target(&target_db_path(dir.path())).expect("目标库");
    assert_eq!(count(&conn, "chat_history"), 2, "不重复复制");
}

#[test]
fn startup_marker_carries_a_fresh_wallclock_timestamp_and_the_legacy_path() {
    // 标记里的 merged_at 必须是**本次启动的时刻**（下次启动读到的「何时合并的」不能是假的）
    let dir = tmp();
    build_legacy(&legacy_path(dir.path()), &SEED_BASIC);
    let before = crate::orchestrator::task_store::now_ms();
    let r = run_startup_in(dir.path());
    let after = crate::orchestrator::task_store::now_ms();
    assert_eq!(r.merge.outcome, MergeOutcome::Merged);

    let conn = open_target(&target_db_path(dir.path())).expect("目标库");
    let (id, at, src): (i64, i64, String) = conn
        .query_row(
            "SELECT id, merged_at, source_db FROM _yeli_merge_state",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .expect("标记行");
    assert_eq!(id, 1);
    assert!(
        at >= before && at <= after,
        "merged_at={at} 不在本次调用区间 [{before}, {after}]"
    );
    assert_eq!(src, legacy_path(dir.path()).to_string_lossy());
}

#[test]
fn unopenable_target_database_is_reported_not_panicked_and_touches_nothing() {
    let dir = tmp();
    let legacy = legacy_path(dir.path());
    build_legacy(&legacy, &SEED_BASIC);
    let original = std::fs::read(&legacy).expect("原字节");
    // `data` 是普通文件：create_dir_all 与 open 都必然失败
    std::fs::write(dir.path().join("data"), b"not-a-dir").expect("占位文件");

    let r = run_startup_in(dir.path());
    assert_eq!(r.merge.outcome, MergeOutcome::TargetUnavailable);
    assert!(!r.schema_ok);
    assert_eq!(
        std::fs::read(&legacy).expect("原位"),
        original,
        "目标库打不开 ⇒ 旧库一个字节都不碰"
    );
    assert!(backup_files(dir.path()).is_empty());
}

#[test]
fn startup_timing_10000_chat_rows_across_five_tables() {
    let dir = tmp();
    seed_big_legacy(&legacy_path(dir.path()));

    // ── 首启合并 ──
    let r = run_startup_in(dir.path());
    let m = &r.merge;
    println!(
        "[DB][timing][rust] merged outcome={} total={:.1}ms probe={:.1} state={:.1} ddl={:.1} openLegacy={:.1} copy={:.1} tables={}/{}rows [{}] marker={:.1} backup={:.1} | startup total={:.1}ms load={:.1} schema={:.1}",
        m.outcome.as_str(),
        m.total_ms,
        m.probe_ms,
        m.state_ms,
        m.ddl_ms,
        m.open_legacy_ms,
        m.copy_ms,
        m.tables.len(),
        m.copied_rows,
        m.tables.iter().map(|t| format!("{}={}", t.name, t.rows)).collect::<Vec<_>>().join(","),
        m.marker_ms,
        m.backup_ms,
        r.total_ms,
        r.load_ms,
        r.schema_ms,
    );
    assert_eq!(m.outcome, MergeOutcome::Merged);
    assert_eq!(
        m.copied_rows,
        CHAT_ROWS + 1 + 50,
        "10051 行：chat 10000 + schema_version 1 + task 50"
    );
    assert!(m.tables.iter().all(|t| t.ok));
    let conn = open_target(&target_db_path(dir.path())).expect("目标库");
    assert_eq!(count(&conn, "chat_history"), CHAT_ROWS);
    assert_eq!(count(&conn, "task"), 50);
    assert!(merged(&conn));
    // 松散上限：debug 构建下也该是秒级；失控到分钟级说明复制退化成了逐行自动提交之类
    assert!(m.total_ms < 30_000.0, "首启合并 {:.0}ms 失控", m.total_ms);

    // ── 二次启动：already-merged 直接跳过（耗时仅探测 + 标记检查）──
    let backup = m.backup_path.clone().expect("备份");
    std::fs::rename(&backup, legacy_path(dir.path())).expect("还原旧库（模拟改名失败遗留）");
    let r2 = run_startup_in(dir.path());
    println!(
        "[DB][timing][rust] already-merged total={:.1}ms probe={:.1} state={:.1} backup={:.1} | startup total={:.1}ms",
        r2.merge.total_ms, r2.merge.probe_ms, r2.merge.state_ms, r2.merge.backup_ms, r2.total_ms
    );
    assert_eq!(r2.merge.outcome, MergeOutcome::AlreadyMerged);
    assert!(
        r2.merge.tables.is_empty() && r2.merge.copy_ms == 0.0,
        "不复制"
    );
    assert!(
        r2.merge.total_ms < 2_000.0,
        "already-merged 路径应近乎瞬时：{:.0}ms",
        r2.merge.total_ms
    );

    // ── 无旧库：no-legacy 直接返回（全新安装 / 早已搬完）──
    let r3 = run_startup_in(dir.path());
    println!(
        "[DB][timing][rust] no-legacy total={:.1}ms | startup total={:.1}ms",
        r3.merge.total_ms, r3.total_ms
    );
    assert_eq!(r3.merge.outcome, MergeOutcome::NoLegacy);
    assert!(
        r3.merge.total_ms < 500.0,
        "no-legacy 只做一次 stat：{:.0}ms",
        r3.merge.total_ms
    );
    assert_eq!(count(&conn, "chat_history"), CHAT_ROWS, "后续启动不改数据");
}
