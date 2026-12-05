//! 复制时的**绑定值**与标记内容——旧 `tests/unit/core/dbMergeCopyValues.test.ts` 的 ⑪ ⑫ 两条（外加类型保真）：
//! 原先是「mock 池上断言 `INSERT` 的实参数组」，现在是**真 SQLite 里读回来逐值比**——列序按列名对位、
//! 按类型补默认、可空列的 NULL 保留、旧库独有列被丢弃、动态类型（整数 / 浮点 / 文本 / BLOB / NULL）原样落库、
//! 标记行的列 ↔ 值配对与绑定（路径里带引号 / 分号也不破坏 SQL）。

use super::test_kit::*;
use super::*;
use rusqlite::types::Value;

#[test]
fn c11_binding_values_column_order_defaults_nulls_and_batch_boundary() {
    // 旧库只有一张「形状不同」的 task：列序与目标相反 + 多出旧版独有列 + 缺目标的 parent_task_id/status/ended_at；
    // 101 行跨过原 JS 的 COPY_CHUNK_SIZE=100 边界（Rust 无 IPC，已不分批——这里钉的是「第 101 行也对」）。
    let dir = tmp();
    let legacy = legacy_path(dir.path());
    let conn = raw_conn(&legacy);
    exec(
        &conn,
        "CREATE TABLE task (legacy_extra TEXT, summary TEXT, last_event_at INTEGER, created_at INTEGER, session_id TEXT, id TEXT, owner TEXT);",
    );
    {
        let mut ins = conn
            .prepare("INSERT INTO task (legacy_extra, summary, last_event_at, created_at, session_id, id, owner) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)")
            .expect("prepare");
        // 首行：目标 id / session_id（TEXT）与 created_at（INTEGER）三个 NOT NULL 无默认列同时为 NULL
        ins.execute(rusqlite::params![
            "x",
            "a",
            5i64,
            Option::<i64>::None,
            Option::<String>::None,
            Option::<String>::None,
            "o0"
        ])
        .expect("row0");
        for i in 1..=100i64 {
            let owner: Option<String> = if i == 100 {
                None
            } else {
                Some(format!("o{i}"))
            };
            ins.execute(rusqlite::params![
                "x",
                format!("sum{i}"),
                2000 + i,
                1000 + i,
                "s",
                format!("t{i}"),
                owner
            ])
            .expect("row");
        }
    }
    drop(conn);
    let target = target_conn(dir.path());

    let r = merge_legacy(&target, &legacy, NOW);
    assert_eq!(
        r.outcome,
        MergeOutcome::Merged,
        "旧库只有 task 一张表也算有待迁移表（⑭）"
    );
    assert_eq!(timing_of(&r, "task").rows, 101);

    type Row = (
        String,
        String,
        Option<String>,
        String,
        String,
        Option<String>,
        i64,
        i64,
        Option<i64>,
    );
    let mut stmt = target
        .prepare("SELECT id, session_id, parent_task_id, status, summary, owner, created_at, last_event_at, ended_at FROM task ORDER BY id")
        .expect("prepare");
    let rows: Vec<Row> = stmt
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get(8)?,
            ))
        })
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows");
    assert_eq!(rows.len(), 101, "含第 101 行");

    // 补默认：NULL 的 TEXT NOT NULL 列 → ''，INTEGER NOT NULL 列 → 0；其它列照旧库的值
    let first = &rows[0];
    assert_eq!(
        (
            first.0.as_str(),
            first.1.as_str(),
            first.6,
            first.7,
            first.4.as_str()
        ),
        ("", "", 0, 5, "a"),
        "按类型补默认 + 列序按列名对位（旧库列序与目标相反）"
    );
    // 目标独有且有默认值的列走默认；目标独有的可空列保持 NULL；旧库独有列被丢弃
    assert_eq!(
        (first.2.as_deref(), first.3.as_str(), first.8),
        (None, "open", None)
    );
    // 每行取自己的值：不是被复用成首行
    let t50 = rows.iter().find(|r| r.0 == "t50").expect("t50");
    assert_eq!(
        (t50.4.as_str(), t50.6, t50.7, t50.5.as_deref()),
        ("sum50", 1050, 2050, Some("o50"))
    );
    // 可空列的真 NULL 原样传下去，不被补默认策略改写（目标库的 NOT NULL 才是要负责的那层）
    let t100 = rows.iter().find(|r| r.0 == "t100").expect("t100");
    assert_eq!(
        (t100.4.as_str(), t100.5.as_deref(), t100.6),
        ("sum100", None, 1100)
    );
    assert!(!columns(&target, "task").contains(&"legacy_extra".to_string()));
}

#[test]
fn c11b_value_types_survive_the_copy_exactly() {
    // 动态类型：INTEGER / REAL / TEXT / BLOB / NULL 逐类原样落库（不被文本化）
    let dir = tmp();
    let legacy = legacy_path(dir.path());
    let conn = raw_conn(&legacy);
    exec(
        &conn,
        "CREATE TABLE task_event (id INTEGER PRIMARY KEY, session_id TEXT, task_id TEXT, at, kind TEXT, summary);
         INSERT INTO task_event VALUES (1, 's', 'T1', 1.5, 'k', x'00ff10');
         INSERT INTO task_event VALUES (2, 's', 'T1', 7, 'k', NULL);
         INSERT INTO task_event VALUES (3, 's', 'T1', 'text-in-int-col', 'k', 'ünïcode 中文');",
    );
    drop(conn);
    let target = target_conn(dir.path());
    assert_eq!(
        merge_legacy(&target, &legacy, NOW).outcome,
        MergeOutcome::Merged
    );
    let rows = rows_of(&target, "task_event");
    assert_eq!(rows[0][3], Value::Real(1.5));
    assert_eq!(rows[0][5], Value::Blob(vec![0x00, 0xff, 0x10]));
    assert_eq!(rows[1][3], Value::Integer(7));
    assert_eq!(rows[1][5], Value::Null);
    assert_eq!(rows[2][3], text("text-in-int-col"));
    assert_eq!(rows[2][5], text("ünïcode 中文"));
}

#[test]
fn c12_marker_row_content_and_binding() {
    let dir = tmp();
    let legacy = legacy_path(dir.path());
    build_legacy(&legacy, &SEED_BASIC);
    let target = target_conn(dir.path());
    assert_eq!(
        merge_legacy(&target, &legacy, NOW).outcome,
        MergeOutcome::Merged
    );

    let mut stmt = target
        .prepare("SELECT id, merged_at, source_db FROM _yeli_merge_state")
        .expect("prepare");
    let rows: Vec<(i64, i64, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .expect("query")
        .collect::<Result<_, _>>()
        .expect("rows");
    // 列 ↔ 值的配对（换了列序 / 把 merged_at 与 source_db 写反，真库上不报错但探针照认已合并）
    assert_eq!(rows, vec![(1, NOW, legacy.to_string_lossy().into_owned())]);
}

#[test]
fn c12b_marker_source_is_bound_not_interpolated() {
    // source_db 是这条路径上唯一带用户可控字符的写入：带引号 / 分号的路径必须原样落库，不能破坏 SQL
    let conn = rusqlite::Connection::open_in_memory().expect("内存库");
    ensure_marker_table(&conn).expect("标记表");
    let nasty = "C:\\Users\\o'brien\\a\";DROP TABLE x;--\\yeli_memory.db";
    write_marker(&conn, NOW, nasty).expect("写标记");
    let got: String = conn
        .query_row(
            "SELECT source_db FROM _yeli_merge_state WHERE id = 1",
            [],
            |r| r.get(0),
        )
        .expect("读标记");
    assert_eq!(got, nasty);
}
