//! 旧库合并（`db_merge`）的行为单测：全部是**真实 SQLite** 断言（tempfile 目录 + 真文件改名），
//! 不是 mock 调用序列。由两批旧门禁 1 对 1 移植而来：
//!  - `scripts/db-merge-upgrade.test.mjs`（升级 / 漂移 / 空库 / 无旧库 / 幂等 / 失败兜底 / 备份命名 / 配置自洽 /
//!    目标表缺失 / 标记写失败 / 旧表损坏）→ 本文件前半「升级路径」；
//!  - `tests/unit/core/dbMerge{Rename,CopyValues,Probe}.test.ts` 的判据 ①–⑰ → 本文件后半，测名带圈号。
//!
//! 故障注入用**真实 SQLite 手段**（触发器 RAISE / 把旧表换成指向不存在表的视图 / 把旧库换成非 SQLite 文件 /
//! 占位同名对象），而不是原先「往 mock 里塞一个会抛的 select」。

use super::test_kit::*;
use super::*;
use rusqlite::types::Value;

/// 让目标库某张表的 INSERT 必败（真实 SQLite 的故障注入，替代原先往 mock 里塞一个会抛的 select）。
const BOOM_ON_TASK: &str =
    "CREATE TRIGGER boom BEFORE INSERT ON task BEGIN SELECT RAISE(ABORT, 'boom'); END;";
const BOOM_ON_MARKER: &str =
    "CREATE TRIGGER boom BEFORE INSERT ON _yeli_merge_state BEGIN SELECT RAISE(ABORT, 'boom'); END;";

// ───────────────────────────── 升级路径（db-merge-upgrade.test.mjs）─────────────────────────────

#[test]
fn normal_upgrade_moves_all_business_data_intact() {
    let dir = tmp();
    let legacy = legacy_path(dir.path());
    build_legacy(&legacy, &SEED_BASIC);
    let target = target_conn(dir.path());

    let r = merge_legacy(&target, &legacy, NOW);
    assert_eq!(r.outcome, MergeOutcome::Merged, "正常升级应成功");

    assert_eq!(count(&target, "chat_history"), 2);
    assert_eq!(count(&target, "schema_version"), 1);
    assert_eq!(count(&target, "task"), 1);
    assert_eq!(r.copied_rows, 4);
    // 主键 / 内容完整
    let chat = rows_of(&target, "chat_history");
    assert_eq!(chat[0][0], Value::Integer(1));
    assert_eq!(chat[0][1], text("user"));
    assert_eq!(chat[0][2], text("hello shanghai weather"));
    // schema_version 保留
    assert_eq!(
        rows_of(&target, "schema_version"),
        vec![vec![Value::Integer(2)]]
    );
    assert!(merged(&target), "标记已写");
}

#[test]
fn schema_drift_legacy_keeps_common_columns_and_drops_drifted_ones() {
    let dir = tmp();
    let legacy = legacy_path(dir.path());
    build_legacy(
        &legacy,
        &[
            "ALTER TABLE chat_history ADD COLUMN legacy_extra TEXT",
            "INSERT INTO chat_history (role, content, session_id, source, legacy_extra) VALUES ('user', 'drift content intact', 'default', 'local', 'extra-value')",
        ],
    );
    let target = target_conn(dir.path());

    let r = merge_legacy(&target, &legacy, NOW);
    assert_eq!(r.outcome, MergeOutcome::Merged, "漂移旧库不应阻断合并");
    assert_eq!(count(&target, "chat_history"), 1);
    let row = &rows_of(&target, "chat_history")[0];
    assert_eq!(row[2], text("drift content intact"), "共同列内容应完整");
    assert!(
        !columns(&target, "chat_history").contains(&"legacy_extra".to_string()),
        "漂移列不应出现在目标库"
    );
}

#[test]
fn old_five_column_legacy_gets_target_defaults_for_missing_columns() {
    // 真实老版本形状：只有 id/role/content/created_at 四列（没有 session_id/source/…）
    let dir = tmp();
    let legacy = legacy_path(dir.path());
    let conn = raw_conn(&legacy);
    exec(
        &conn,
        "CREATE TABLE chat_history (id INTEGER PRIMARY KEY AUTOINCREMENT, role TEXT, content TEXT, created_at DATETIME DEFAULT (datetime('now')));
         INSERT INTO chat_history (role, content) VALUES ('user', 'old');",
    );
    drop(conn);
    let target = target_conn(dir.path());

    let r = merge_legacy(&target, &legacy, NOW);
    assert_eq!(r.outcome, MergeOutcome::Merged);
    let row = &rows_of(&target, "chat_history")[0];
    assert_eq!(row[1], text("user"));
    assert_eq!(row[4], text("default"), "session_id 走目标列默认值");
    assert_eq!(row[5], text("local"), "source 走目标列默认值");
}

#[test]
fn legacy_without_frontend_tables_is_skipped_without_marker() {
    let dir = tmp();
    let legacy = legacy_path(dir.path());
    let conn = raw_conn(&legacy);
    exec(&conn, "CREATE TABLE unrelated (id INTEGER)"); // 非待迁移表
    drop(conn);
    let target = target_conn(dir.path());

    let r = merge_legacy(&target, &legacy, NOW);
    assert_eq!(r.outcome, MergeOutcome::EmptyLegacy);
    assert!(!merged(&target), "空旧库不应写标记");
    assert!(legacy.exists(), "空旧库原样保留，不改名");
    assert!(r.backup_path.is_none());
}

#[test]
fn missing_legacy_returns_immediately_and_creates_nothing() {
    let dir = tmp();
    let legacy = dir.path().join("missing.db");
    let target = target_conn(dir.path());

    let r = merge_legacy(&target, &legacy, NOW);
    assert_eq!(r.outcome, MergeOutcome::NoLegacy);
    assert!(!legacy.exists(), "探测不得把不存在的旧库新建出来");
    assert!(
        !object_exists(&target, MERGE_STATE_TABLE),
        "无旧库时标记表都不建，目标库一个字节都不碰"
    );
    assert!(!object_exists(&target, "chat_history"));
}

#[test]
fn rerun_is_idempotent_and_never_recopies_once_marked() {
    let dir = tmp();
    let legacy = legacy_path(dir.path());
    build_legacy(
        &legacy,
        &[
            "INSERT INTO chat_history (role, content) VALUES ('user', 'once')",
            "INSERT INTO schema_version (version) VALUES (1)",
        ],
    );
    let target = target_conn(dir.path());
    let first = merge_legacy(&target, &legacy, NOW);
    assert_eq!(first.outcome, MergeOutcome::Merged);
    let backup = first.backup_path.clone().expect("应已改名备份");

    // 模拟「上次 rename 失败、旧库仍以原名常驻」：把备份挪回原名
    std::fs::rename(&backup, &legacy).expect("还原旧库");
    let second = merge_legacy(&target, &legacy, NOW + 1);
    assert_eq!(
        second.outcome,
        MergeOutcome::AlreadyMerged,
        "标记已写 → 直接跳过"
    );
    assert!(second.tables.is_empty(), "已合并过不再复制任何表");
    assert_eq!(count(&target, "chat_history"), 1);
    assert_eq!(count(&target, "schema_version"), 1);
}

#[test]
fn rerun_after_losing_the_marker_does_not_duplicate_rows() {
    // 断点续传的最坏形状：数据已经进来了，标记却没落（或被清）⇒ 重跑靠 OR IGNORE 保证不重复
    let dir = tmp();
    let legacy = legacy_path(dir.path());
    build_legacy(&legacy, &SEED_BASIC);
    let target = target_conn(dir.path());
    let first = merge_legacy(&target, &legacy, NOW);
    std::fs::rename(first.backup_path.expect("备份"), &legacy).expect("还原旧库");
    exec(&target, "DELETE FROM _yeli_merge_state");

    let again = merge_legacy(&target, &legacy, NOW + 1);
    assert_eq!(again.outcome, MergeOutcome::Merged);
    assert_eq!(
        count(&target, "chat_history"),
        2,
        "主键保留 + OR IGNORE ⇒ 不重复"
    );
    assert_eq!(count(&target, "task"), 1);
    assert_eq!(count(&target, "schema_version"), 1);
}

#[test]
fn failed_table_leaves_no_marker_and_retry_completes() {
    let dir = tmp();
    let legacy = legacy_path(dir.path());
    build_legacy(&legacy, &SEED_BASIC);
    let target = target_conn(dir.path());
    assert_eq!(create_target_tables(&target), 0);
    exec(&target, BOOM_ON_TASK); // task 复制必失败（瞬时故障）

    let r1 = merge_legacy(&target, &legacy, NOW);
    assert_eq!(r1.outcome, MergeOutcome::CopyFailed);
    assert!(!merged(&target), "失败时不应写标记");
    assert!(
        legacy.exists() && backup_files(dir.path()).is_empty(),
        "失败时绝不改名旧库"
    );
    assert!(!timing_of(&r1, "task").ok);
    assert_eq!(count(&target, "chat_history"), 2, "前面已复制成功的表保留");

    // 恢复正常 → 合并完成（已复制行被 OR IGNORE 跳过）
    exec(&target, "DROP TRIGGER boom");
    let r2 = merge_legacy(&target, &legacy, NOW + 1);
    assert_eq!(r2.outcome, MergeOutcome::Merged);
    assert_eq!(count(&target, "chat_history"), 2);
    assert_eq!(count(&target, "task"), 1);
    assert!(merged(&target));
}

#[test]
fn backup_name_derives_from_the_single_source_of_truth() {
    assert_eq!(
        crate::LEGACY_BACKUP_PREFIX,
        format!("{}.bak-", crate::LEGACY_MEMORY_DB_FILE)
    );
    assert_eq!(crate::LEGACY_MEMORY_DB_FILE, "yeli_memory.db");
}

#[test]
fn config_is_self_consistent() {
    let conn = rusqlite::Connection::open_in_memory().expect("内存库");
    assert_eq!(create_target_tables(&conn), 0);
    // 每个 COPY 表在目标库都有建表 DDL（真的建出来了），且整张清单就是这五张
    let names: Vec<&str> = COPY_TABLES.iter().map(|(n, _)| *n).collect();
    assert_eq!(
        names,
        [
            "chat_history",
            "schema_version",
            "task",
            "task_event",
            "delegation_verification"
        ]
    );
    for t in names {
        assert!(object_exists(&conn, t), "目标库缺 {t}");
    }
    // 死条目（活库里不存在，裁决 D3）既不在清单里，也不会被建出来
    for dead in [
        "memory_meta",
        "memory_fts",
        "history_fts",
        "evolution_candidate",
    ] {
        assert!(!object_exists(&conn, dead), "不应建出死条目 {dead}");
    }
    // chat_history 建表形状含 meta（与迁移 v7 形状一致）
    assert!(columns(&conn, "chat_history").contains(&"meta".to_string()));
    // 常量与实际建出的列逐列一致（task 三表另有 task_store 单测钉死列序）
    assert_eq!(
        columns(&conn, "chat_history"),
        [
            "id",
            "role",
            "content",
            "created_at",
            "session_id",
            "source",
            "tool_entries",
            "parts",
            "turn_id",
            "meta"
        ]
    );
    assert_eq!(columns(&conn, "schema_version"), ["version"]);
    assert_eq!(
        columns(&conn, MERGE_STATE_TABLE),
        Vec::<String>::new(),
        "标记表此时还没建"
    );
    assert_eq!(
        COPY_TABLES.len(),
        5,
        "LEGACY_PROBE_SQL 的占位符个数与清单个数必须一致"
    );
}

#[test]
fn missing_target_table_fails_fast_then_retry_succeeds() {
    let dir = tmp();
    let legacy = legacy_path(dir.path());
    build_legacy(&legacy, &SEED_BASIC);
    let target = target_conn(dir.path());
    assert_eq!(create_target_tables(&target), 0);
    exec(&target, "DROP TABLE task"); // 模拟目标 task 表 DDL 失败

    let src = raw_conn(&legacy);
    let chat = copy_table(&src, &target, "chat_history", "SELECT * FROM chat_history");
    let task = copy_table(&src, &target, "task", "SELECT * FROM task");
    drop(src);
    assert!(chat.ok);
    assert!(
        !task.ok,
        "旧库有行却无处落表 ⇒ 必须 fail-fast，不能静默跳过"
    );
    assert_eq!(task.rows, 1);
    assert!(!merged(&target));
    assert!(!object_exists(&target, "task"));
    assert_eq!(
        count(&target, "chat_history"),
        2,
        "其它已完成复制的表数据保留"
    );

    // 重试：目标表可重建 ⇒ 合并成功，task 数据不丢
    let r = merge_legacy(&target, &legacy, NOW);
    assert_eq!(r.outcome, MergeOutcome::Merged);
    assert_eq!(count(&target, "task"), 1, "task 数据在重试后应完整复制");
    assert_eq!(
        count(&target, "chat_history"),
        2,
        "重复复制不产生重复行（OR IGNORE）"
    );
    assert!(merged(&target));
}

#[test]
fn marker_write_failure_keeps_legacy_and_retry_completes() {
    let dir = tmp();
    let legacy = legacy_path(dir.path());
    build_legacy(&legacy, &SEED_BASIC);
    let target = target_conn(dir.path());
    ensure_marker_table(&target).expect("标记表");
    exec(&target, BOOM_ON_MARKER);

    let r1 = merge_legacy(&target, &legacy, NOW);
    assert_eq!(
        r1.outcome,
        MergeOutcome::CopyFailed,
        "标记失败应视为未完成，允许重试"
    );
    assert!(!merged(&target));
    assert_eq!(count(&target, "chat_history"), 2, "复制完成的数据不丢");
    // ③ 标记写失败：绝不改名（否则下次探针认为「无旧库」⇒ 数据永久丢失）
    assert!(legacy.exists() && backup_files(dir.path()).is_empty());

    exec(&target, "DROP TRIGGER boom");
    let r2 = merge_legacy(&target, &legacy, NOW + 1);
    assert_eq!(r2.outcome, MergeOutcome::Merged, "重跑应补写标记并成功");
    assert_eq!(count(&target, "chat_history"), 2, "数据不应重复");
    assert!(merged(&target));
}

#[test]
fn corrupt_legacy_table_fails_fast_instead_of_being_skipped() {
    // 「表存在但 SELECT 抛错」：把旧 task 换成指向不存在底表的视图——sqlite_master 里它存在（type=view），读却必失败
    let dir = tmp();
    let legacy = legacy_path(dir.path());
    build_legacy(&legacy, &SEED_BASIC);
    let conn = raw_conn(&legacy);
    exec(
        &conn,
        "DROP TABLE task; CREATE VIEW task AS SELECT * FROM table_that_is_gone;",
    );
    drop(conn);
    let target = target_conn(dir.path());

    let r1 = merge_legacy(&target, &legacy, NOW);
    assert_eq!(
        r1.outcome,
        MergeOutcome::CopyFailed,
        "表损坏必须 fail-fast，不能静默跳过"
    );
    assert!(!merged(&target), "表损坏不应写标记");
    assert!(legacy.exists() && backup_files(dir.path()).is_empty());
    assert_eq!(count(&target, "chat_history"), 2, "其它已复制表数据保留");

    // 恢复正常 → 合并成功，task 数据不丢
    let conn = raw_conn(&legacy);
    exec(&conn, "DROP VIEW task");
    assert_eq!(create_target_tables(&conn), 0);
    exec(
        &conn,
        "INSERT INTO task (id, session_id, status, summary, created_at, last_event_at) VALUES ('t1', 's1', 'open', 's', 1, 1)",
    );
    drop(conn);
    let r2 = merge_legacy(&target, &legacy, NOW + 1);
    assert_eq!(r2.outcome, MergeOutcome::Merged);
    assert_eq!(count(&target, "task"), 1, "重试后 task 应完整复制");
    assert!(merged(&target));
}

// ───────────────────────────── ①–⑥ 什么时候不许改名（dbMergeRename）─────────────────────────────

#[test]
fn c01_marker_written_then_legacy_is_renamed_to_bak_never_deleted() {
    let dir = tmp();
    let legacy = legacy_path(dir.path());
    build_legacy(&legacy, &SEED_BASIC);
    let original = std::fs::read(&legacy).expect("旧库原字节");
    let target = target_conn(dir.path());

    let r = merge_legacy(&target, &legacy, NOW);
    assert_eq!(r.outcome, MergeOutcome::Merged);
    assert!(!legacy.exists(), "旧库已改走");
    let backups = backup_files(dir.path());
    assert_eq!(backups.len(), 1);
    let suffix = backups[0]
        .strip_prefix(crate::LEGACY_BACKUP_PREFIX)
        .expect("前缀");
    assert!(
        suffix.len() >= 10 && suffix.chars().all(|c| c.is_ascii_digit()),
        "后缀是时间戳：{suffix}"
    );
    assert_eq!(suffix, NOW.to_string());
    assert_eq!(
        r.backup_path.as_deref(),
        Some(dir.path().join(&backups[0]).as_path())
    );
    // 只改名不删除、不重写：备份字节与原旧库逐字节一致
    assert_eq!(
        std::fs::read(dir.path().join(&backups[0])).expect("备份"),
        original
    );
}

#[test]
fn c02_already_merged_but_legacy_still_there_gets_one_deferred_rename() {
    let dir = tmp();
    let legacy = legacy_path(dir.path());
    build_legacy(&legacy, &SEED_BASIC);
    let target = target_conn(dir.path());
    ensure_marker_table(&target).expect("标记表");
    write_marker(&target, 42, "old-source").expect("预置标记");

    let r = merge_legacy(&target, &legacy, NOW);
    assert_eq!(r.outcome, MergeOutcome::AlreadyMerged);
    assert!(!legacy.exists());
    assert_eq!(backup_files(dir.path()).len(), 1);
    // 分支身份：不复制、不补写标记、不多跑 DDL
    assert!(r.tables.is_empty());
    assert!(
        !object_exists(&target, "chat_history"),
        "已合并分支不建目标表"
    );
    let m: (i64, String) = target
        .query_row(
            "SELECT merged_at, source_db FROM _yeli_merge_state",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .expect("标记行");
    assert_eq!(m, (42, "old-source".to_string()), "标记原样，不被覆盖");
}

#[test]
fn c03_marker_failure_never_renames() {
    // 与 marker_write_failure_keeps_legacy_and_retry_completes 同一条守卫，这里补「反向判据」：
    // 不是因为流程压根没走到标记那一步才碰巧没改名——复制已完成、标记触发器确实被触发过。
    let dir = tmp();
    let legacy = legacy_path(dir.path());
    build_legacy(&legacy, &SEED_BASIC);
    let target = target_conn(dir.path());
    ensure_marker_table(&target).expect("标记表");
    exec(&target, BOOM_ON_MARKER);

    let r = merge_legacy(&target, &legacy, NOW);
    assert_eq!(r.outcome, MergeOutcome::CopyFailed);
    assert_eq!(r.tables.len(), COPY_TABLES.len(), "走到了逐表复制全程");
    assert!(
        r.tables.iter().all(|t| t.ok),
        "复制本身全部成功，失败只发生在标记那一步"
    );
    assert!(r.backup_path.is_none() && legacy.exists());
}

#[test]
fn c04_copy_failure_neither_marks_nor_renames() {
    let dir = tmp();
    let legacy = legacy_path(dir.path());
    build_legacy(&legacy, &SEED_BASIC);
    let target = target_conn(dir.path());
    assert_eq!(create_target_tables(&target), 0);
    exec(&target, "DROP TABLE task"); // 目标表缺失 ⇒ copyTable 按 P0 fail-fast 判失败

    // merge_legacy 会自己重建 task，所以这里按步复刻它的复制 + 判定
    let src = raw_conn(&legacy);
    let all = copy_all(&src, &target);
    drop(src);
    assert!(!all, "至少一张表失败");
    assert!(!merged(&target));
    assert!(legacy.exists() && backup_files(dir.path()).is_empty());

    // 同一守卫经完整流程再走一遍（task 触发器注入）：CopyFailed ⇒ 既不写标记也不改名
    assert_eq!(create_target_tables(&target), 0);
    exec(&target, BOOM_ON_TASK);
    let r = merge_legacy(&target, &legacy, NOW);
    assert_eq!(r.outcome, MergeOutcome::CopyFailed);
    assert!(!merged(&target) && legacy.exists() && backup_files(dir.path()).is_empty());
}

#[test]
fn c05_unopenable_legacy_neither_marks_nor_renames_and_never_panics() {
    // 入口 A：旧库是一个不是 SQLite 的文件（损坏 / 被别的东西占位）
    let dir = tmp();
    let legacy = legacy_path(dir.path());
    let garbage = b"this is definitely not a sqlite database file".to_vec();
    std::fs::write(&legacy, &garbage).expect("垃圾文件");
    let target = target_conn(dir.path());
    let r = merge_legacy(&target, &legacy, NOW);
    assert_eq!(r.outcome, MergeOutcome::CopyFailed);
    assert!(!merged(&target));
    assert_eq!(
        std::fs::read(&legacy).expect("原位"),
        garbage,
        "原位保留且一个字节不动"
    );
    assert!(backup_files(dir.path()).is_empty());

    // 入口 B：旧库路径是一个目录——存在，但打不开
    let dir2 = tmp();
    let legacy2 = legacy_path(dir2.path());
    std::fs::create_dir(&legacy2).expect("目录占位");
    let target2 = target_conn(dir2.path());
    let r2 = merge_legacy(&target2, &legacy2, NOW);
    assert_eq!(r2.outcome, MergeOutcome::CopyFailed);
    assert!(!merged(&target2));
    assert!(legacy2.is_dir() && backup_files(dir2.path()).is_empty());
}

#[test]
fn c06_unreadable_existing_table_marks_nothing_and_renames_nothing() {
    // 与 corrupt_legacy_table_fails_fast_instead_of_being_skipped 同一条臂，这里钉「探针确实判到了『表在』」：
    // 旧库的其它表读取成功、仅 task 失败 ⇒ 失败发生在按名探针之后，而不是提前 return 才碰巧没改名
    let dir = tmp();
    let legacy = legacy_path(dir.path());
    build_legacy(&legacy, &SEED_BASIC);
    let conn = raw_conn(&legacy);
    exec(
        &conn,
        "DROP TABLE task; CREATE VIEW task AS SELECT * FROM gone_table;",
    );
    drop(conn);
    let target = target_conn(dir.path());

    let r = merge_legacy(&target, &legacy, NOW);
    assert_eq!(r.outcome, MergeOutcome::CopyFailed);
    assert!(timing_of(&r, "chat_history").ok, "别的表照常复制");
    assert!(!timing_of(&r, "task").ok, "失败正是出在 task 这一张");
    assert!(!merged(&target) && r.backup_path.is_none() && legacy.exists());
}

// ───────────────────────────── ⑦–⑯ 复制 / 标记 / 探针做得对不对（dbMergeCopyValues）─────────────────────────────

#[test]
fn c07_every_table_really_gets_copied_with_identical_values() {
    // ①–⑥ 全是负向判据；这条是正向的：旧库每张表都有行 ⇒ 目标每张表都得**逐行逐值相同**
    let dir = tmp();
    let legacy = legacy_path(dir.path());
    build_legacy(
        &legacy,
        &[
            "INSERT INTO schema_version (version) VALUES (7)",
            "INSERT INTO task (id, session_id, parent_task_id, status, summary, owner, created_at, last_event_at, ended_at) VALUES ('T1', 's1', NULL, 'done', '摘要', 'orchestrator', 1, 2, 3)",
            "INSERT INTO task_event (session_id, task_id, at, kind, summary) VALUES ('s1', 'T1', 9, 'created', NULL)",
            "INSERT INTO delegation_verification (session_id, task_id, target_agent, risk_tier, declared_scope, snapshot_ref, started_at, completed_at, verification_result, verification_details, final_action, retry_count) VALUES ('s1', 'T1', 'claude', 2, '[\"a\"]', NULL, 5, 6, 'passed', '{}', 'accepted', 1)",
        ],
    );
    // 带引号 / 方括号的 JSON 文本值走绑定参数（不拼进 SQL 文本）
    raw_conn(&legacy)
        .execute(
            "INSERT INTO chat_history (role, content, session_id, source, tool_entries, parts, turn_id, meta) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            rusqlite::params!["user", "你好", "s1", "im", "[1]", r#"[{"k":1}]"#, "t1", r#"{"model":"m"}"#],
        )
        .expect("seed chat row");
    let before = snapshot(&raw_conn(&legacy));
    let target = target_conn(dir.path());

    let r = merge_legacy(&target, &legacy, NOW);
    assert_eq!(r.outcome, MergeOutcome::Merged);
    for (table, rows) in &before {
        assert_eq!(rows.len(), 1, "夹具里 {table} 有一行");
        assert_eq!(
            &rows_of(&target, table),
            rows,
            "{table} 逐行逐值必须与旧库一致"
        );
    }
}

#[test]
fn c08_unreadable_target_columns_fail_fast() {
    // 目标 task 是一张指向不存在底表的坏视图：占住了名字（建表 IF NOT EXISTS 建不出真表），
    // 列信息读不出来（或为空）——两种形状都必须 fail-fast：不写标记、不改名
    let dir = tmp();
    let legacy = legacy_path(dir.path());
    build_legacy(&legacy, &SEED_BASIC);
    let target = target_conn(dir.path());
    exec(
        &target,
        "CREATE VIEW task AS SELECT * FROM table_that_is_gone",
    );

    let r = merge_legacy(&target, &legacy, NOW);
    assert_eq!(r.outcome, MergeOutcome::CopyFailed);
    assert!(!timing_of(&r, "task").ok);
    assert!(!merged(&target) && r.backup_path.is_none() && legacy.exists());
}

#[test]
fn c09_insert_failing_midway_rolls_back_the_whole_table_and_blocks_marker() {
    let dir = tmp();
    let legacy = legacy_path(dir.path());
    build_legacy(
        &legacy,
        &[
            "INSERT INTO task (id, session_id, status, summary, created_at, last_event_at) VALUES ('t1', 's', 'open', 'a', 1, 1)",
            "INSERT INTO task (id, session_id, status, summary, created_at, last_event_at) VALUES ('t2', 's', 'open', 'b', 2, 2)",
            "INSERT INTO task (id, session_id, status, summary, created_at, last_event_at) VALUES ('t3', 's', 'open', 'c', 3, 3)",
        ],
    );
    let target = target_conn(dir.path());
    assert_eq!(create_target_tables(&target), 0);
    exec(
        &target,
        "CREATE TRIGGER boom BEFORE INSERT ON task WHEN NEW.id = 't3' BEGIN SELECT RAISE(ABORT, 'boom'); END;",
    );

    let r = merge_legacy(&target, &legacy, NOW);
    assert_eq!(r.outcome, MergeOutcome::CopyFailed);
    assert_eq!(
        count(&target, "task"),
        0,
        "第 3 行失败 ⇒ 前 2 行也必须回滚（单表单事务）"
    );
    assert!(!merged(&target) && legacy.exists() && backup_files(dir.path()).is_empty());

    exec(&target, "DROP TRIGGER boom");
    let r2 = merge_legacy(&target, &legacy, NOW + 1);
    assert_eq!(r2.outcome, MergeOutcome::Merged);
    assert_eq!(count(&target, "task"), 3);
}

#[test]
fn c10_legacy_is_never_written_only_the_target_is() {
    let dir = tmp();
    let legacy = legacy_path(dir.path());
    build_legacy(&legacy, &SEED_BASIC);
    let original = std::fs::read(&legacy).expect("旧库原字节");
    let before = snapshot(&raw_conn(&legacy));

    // 失败路径（旧库原位保留）：字节逐一不变
    let target = target_conn(dir.path());
    assert_eq!(create_target_tables(&target), 0);
    exec(&target, BOOM_ON_TASK);
    let r = merge_legacy(&target, &legacy, NOW);
    assert_eq!(r.outcome, MergeOutcome::CopyFailed);
    assert_eq!(
        std::fs::read(&legacy).expect("原位"),
        original,
        "读旧库不改旧库的任何字节"
    );
    assert_eq!(snapshot(&raw_conn(&legacy)), before);

    // 成功路径：备份字节也与原件一致（只改名）
    exec(&target, "DROP TRIGGER boom");
    let r2 = merge_legacy(&target, &legacy, NOW + 1);
    assert_eq!(r2.outcome, MergeOutcome::Merged);
    let backup = r2.backup_path.expect("备份");
    assert_eq!(std::fs::read(backup).expect("备份字节"), original);
    // 目标库确实收到了数据（⑩ 的正向：写落在目标侧）
    assert_eq!(count(&target, "chat_history"), 2);
}

#[test]
fn c13_existence_probe_asks_the_legacy_db_not_the_target() {
    // 旧库一张前端表都没有（n=0）；目标库刚按 DDL 建出来，五张表永远都在（问它就恒 n>0）
    let dir = tmp();
    let legacy = legacy_path(dir.path());
    let conn = raw_conn(&legacy);
    exec(
        &conn,
        "CREATE TABLE unrelated (id INTEGER); INSERT INTO unrelated VALUES (1);",
    );
    drop(conn);
    let original = std::fs::read(&legacy).expect("原字节");
    let target = target_conn(dir.path());

    let r = merge_legacy(&target, &legacy, NOW);
    assert_eq!(
        r.outcome,
        MergeOutcome::EmptyLegacy,
        "探针若改问目标库，这里会走完空复制"
    );
    assert!(
        object_exists(&target, "chat_history"),
        "目标库确实五张表都在——所以问它恒有"
    );
    assert!(!merged(&target), "早退里不许顺手补写标记");
    assert!(r.tables.is_empty());
    assert!(
        r.backup_path.is_none() && backup_files(dir.path()).is_empty(),
        "早退前不许改名"
    );
    assert_eq!(
        std::fs::read(&legacy).expect("原位"),
        original,
        "旧文件原样保留"
    );
}

#[test]
fn c14_legacy_missing_some_tables_is_skipped_and_still_counts_as_merged() {
    let dir = tmp();
    let legacy = legacy_path(dir.path());
    build_legacy(&legacy, &SEED_BASIC);
    let conn = raw_conn(&legacy);
    exec(
        &conn,
        "DROP TABLE task; DROP TABLE task_event; DROP TABLE delegation_verification;",
    );
    drop(conn);
    let target = target_conn(dir.path());

    let r = merge_legacy(&target, &legacy, NOW);
    assert_eq!(
        r.outcome,
        MergeOutcome::Merged,
        "缺表臂 = 跳过 = 仍算成功（旧库只有部分前端表是真实常态）"
    );
    assert!(timing_of(&r, "task").ok && timing_of(&r, "task").rows == 0);
    assert_eq!(count(&target, "chat_history"), 2);
    assert_eq!(count(&target, "task"), 0);
    assert!(
        merged(&target) && r.backup_path.is_some(),
        "标记照写一次、旧库照改名一次"
    );
}

#[test]
fn c16_ddl_failure_only_warns_and_never_blocks_the_migration() {
    // 一张叫 idx_task_session 的**表**占了名字 ⇒ `CREATE INDEX IF NOT EXISTS idx_task_session` 失败
    let dir = tmp();
    let legacy = legacy_path(dir.path());
    build_legacy(&legacy, &SEED_BASIC);
    let target = target_conn(dir.path());
    exec(&target, "CREATE TABLE idx_task_session (x INTEGER)");

    let r = merge_legacy(&target, &legacy, NOW);
    assert!(
        r.ddl_failures >= 1,
        "容错分支确实被驱动过，不是『压根没失败』"
    );
    assert_eq!(r.outcome, MergeOutcome::Merged, "DDL 失败只告警，不阻断");
    assert_eq!(count(&target, "chat_history"), 2);
    assert!(merged(&target) && r.backup_path.is_some());
}

// ───────────────────────────── ⑰ 探针按语义数到旧库里真有的那张表（dbMergeProbe）─────────────────────────────

#[test]
fn c17_probe_counts_the_table_that_really_exists_even_if_it_is_the_last_in_the_list() {
    // 旧库里只有清单**最后一张**有数据：探针问错对象类型（view）或实参被砍成前几张 ⇒ 被当成『无可迁』
    let dir = tmp();
    let legacy = legacy_path(dir.path());
    build_legacy(
        &legacy,
        &["INSERT INTO delegation_verification (session_id, task_id, target_agent, risk_tier, started_at) VALUES ('s', 'T1', 'claude', 1, 5)"],
    );
    let conn = raw_conn(&legacy);
    exec(
        &conn,
        "DROP TABLE chat_history; DROP TABLE schema_version; DROP TABLE task; DROP TABLE task_event;",
    );
    drop(conn);
    let target = target_conn(dir.path());

    let r = merge_legacy(&target, &legacy, NOW);
    assert_eq!(
        r.outcome,
        MergeOutcome::Merged,
        "探针数到了最后那张 ⇒ 不早退"
    );
    assert_eq!(
        count(&target, "delegation_verification"),
        1,
        "那张确实存在的前端表真被复制"
    );
    for t in ["chat_history", "schema_version", "task", "task_event"] {
        assert_eq!(
            count(&target, t),
            0,
            "缺表的另外四张走『跳过』臂 ⇒ 不许有行"
        );
    }
    assert!(merged(&target) && r.backup_path.is_some());
}

#[test]
fn c17b_probe_only_counts_real_tables_not_views() {
    // 旧库里 task 是 view（不是 table）、其它都没有 ⇒ 谓词是 type='table' ⇒ n=0 ⇒ EmptyLegacy
    let dir = tmp();
    let legacy = legacy_path(dir.path());
    let conn = raw_conn(&legacy);
    exec(&conn, "CREATE VIEW task AS SELECT 1 AS id;");
    drop(conn);
    let target = target_conn(dir.path());
    let r = merge_legacy(&target, &legacy, NOW);
    assert_eq!(r.outcome, MergeOutcome::EmptyLegacy);
}
