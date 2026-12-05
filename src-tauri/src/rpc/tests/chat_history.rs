//! rpc 测试 · chat_history（阶段三 Commit 1：6 条聊天记录命令）。
//!
//! 两层：wire（前端 `src/api/chatHistory.ts` 真发的 JSON 必须反序列化成对应变体）+ 分发
//! （经 `rpc_handler_impl` 走真 SQLite 的 mock app，覆盖「写 → 读 → 分叉 → 清」整条链与失败形态）。
//! 行为细节（边界 `<=` / `<`、缺表、逐表隔离）在 yeli-core 的 `chat_history/frontend_tests.rs`。

use super::mock_app;
use crate::rpc::{rpc_handler_impl, FrontendCmd};
use serde_json::{json, Value};
use tauri::Manager;

type Mock = tauri::test::MockRuntime;

async fn call(handle: &tauri::AppHandle<Mock>, cmd: FrontendCmd) -> Result<Value, String> {
    rpc_handler_impl::<Mock>(handle.clone(), cmd)
        .await
        .map_err(|e| format!("{}: {}", e.code, e.message))
}

fn parse(v: Value) -> FrontendCmd {
    serde_json::from_value(v).expect("前端发的 wire 必须能反序列化")
}

fn insert(role: &str, content: &str, sid: &str, turn: Option<&str>) -> FrontendCmd {
    FrontendCmd::ChatHistoryInsert {
        role: role.into(),
        content: content.into(),
        session_id: sid.into(),
        source: "local".into(),
        tool_entries: None,
        parts: None,
        turn_id: turn.map(str::to_string),
    }
}

// ───────────────────────────── wire ─────────────────────────────

#[test]
fn wire_fetch_and_stats_and_clear() {
    match parse(json!({"type":"chatHistoryFetch","sessionId":"s1","limit":50})) {
        FrontendCmd::ChatHistoryFetch { session_id, limit } => {
            assert_eq!(session_id, "s1");
            assert_eq!(limit, 50);
        }
        _ => panic!("unexpected variant"),
    }
    assert!(matches!(
        parse(json!({"type":"chatHistoryStats"})),
        FrontendCmd::ChatHistoryStats
    ));
    assert!(matches!(
        parse(json!({"type":"chatHistoryClear","sessionId":"s1"})),
        FrontendCmd::ChatHistoryClear { .. }
    ));
    assert!(matches!(
        parse(json!({"type":"clearFrontendTables"})),
        FrontendCmd::ClearFrontendTables
    ));
}

#[test]
fn wire_insert_accepts_explicit_nulls_and_omitted_optionals() {
    // `Database.ts::insertMessage` 对没给的可选列发的是显式 null
    let sent = json!({
        "type":"chatHistoryInsert","role":"user","content":"hi","sessionId":"s","source":"local",
        "toolEntries":null,"parts":null,"turnId":null
    });
    match parse(sent) {
        FrontendCmd::ChatHistoryInsert {
            tool_entries,
            parts,
            turn_id,
            ..
        } => assert!(tool_entries.is_none() && parts.is_none() && turn_id.is_none()),
        _ => panic!("unexpected variant"),
    }
    // 省略也行（#[serde(default)]）
    assert!(matches!(
        parse(
            json!({"type":"chatHistoryInsert","role":"user","content":"hi","sessionId":"s","source":"im"})
        ),
        FrontendCmd::ChatHistoryInsert { .. }
    ));
}

#[test]
fn wire_copy_session_boundary_shapes() {
    use crate::runtime::thread_store::ForkBoundarySpec;
    let base = |b: Value| {
        parse(json!({
            "type":"chatHistoryCopySession","sourceSessionId":"a","targetSessionId":"b","boundary":b
        }))
    };
    let boundary = |c: FrontendCmd| match c {
        FrontendCmd::ChatHistoryCopySession { boundary, .. } => boundary,
        _ => panic!("unexpected variant"),
    };
    assert_eq!(boundary(base(Value::Null)), None, "省略 / null = latest");
    assert_eq!(
        boundary(base(json!({"kind":"through_turn","turnId":"t2"}))),
        Some(ForkBoundarySpec::ThroughTurn {
            turn_id: "t2".into()
        })
    );
    assert_eq!(
        boundary(base(json!({"kind":"before_turn","turnId":"t3"}))),
        Some(ForkBoundarySpec::BeforeTurn {
            turn_id: "t3".into()
        })
    );
}

#[test]
fn wire_rejects_a_negative_limit_instead_of_wrapping_it() {
    let r = serde_json::from_value::<FrontendCmd>(
        json!({"type":"chatHistoryFetch","sessionId":"s","limit":-1}),
    );
    assert!(r.is_err(), "u32 字段不许接收负数");
}

// ───────────────────────────── 分发（真 SQLite）─────────────────────────────

#[tokio::test]
async fn insert_fetch_stats_roundtrip_and_response_shapes() {
    let (_app, handle, _g) = mock_app();
    let id = call(&handle, insert("user", "你好", "s1", None))
        .await
        .expect("insert");
    assert!(id.is_i64(), "成功写入 ⇒ 返回新行 rowid（数字）：{id}");
    call(&handle, insert("assistant", "在的", "s1", Some("t1")))
        .await
        .expect("insert 2");
    call(&handle, insert("user", "别的会话", "s2", None))
        .await
        .expect("insert 3");

    let rows = call(
        &handle,
        FrontendCmd::ChatHistoryFetch {
            session_id: "s1".into(),
            limit: 50,
        },
    )
    .await
    .expect("fetch");
    let rows = rows.as_array().expect("fetch 应返回数组");
    assert_eq!(rows.len(), 2, "只含 s1");
    // 字段名沿用 SQL 列名 snake_case（前端 ChatHistoryRow 零变化）
    let first = &rows[0];
    for key in [
        "id",
        "role",
        "content",
        "tool_entries",
        "parts",
        "turn_id",
        "created_at",
        "source",
    ] {
        assert!(first.get(key).is_some(), "行里缺 {key}：{first}");
    }
    assert_eq!(first["content"], "你好");
    assert_eq!(first["tool_entries"], Value::Null);
    assert_eq!(rows[1]["turn_id"], "t1");
    assert!(rows[0]["id"].as_i64() < rows[1]["id"].as_i64(), "升序");

    let stats = call(&handle, FrontendCmd::ChatHistoryStats)
        .await
        .expect("stats");
    assert_eq!(stats, json!({ "total": 3 }), "总数含全部会话");
}

#[tokio::test]
async fn copy_then_clear_through_the_rpc_layer() {
    let (_app, handle, _g) = mock_app();
    call(&handle, insert("user", "u1", "src", None))
        .await
        .expect("u1");
    call(&handle, insert("assistant", "a1", "src", Some("t1")))
        .await
        .expect("a1");
    call(&handle, insert("assistant", "a2", "src", Some("t2")))
        .await
        .expect("a2");

    let copy = |boundary| FrontendCmd::ChatHistoryCopySession {
        source_session_id: "src".into(),
        target_session_id: "dst".into(),
        boundary,
    };
    use crate::runtime::thread_store::ForkBoundarySpec as B;
    let n = call(
        &handle,
        copy(Some(B::BeforeTurn {
            turn_id: "t2".into(),
        })),
    )
    .await
    .expect("copy");
    assert_eq!(n, json!(2), "before_turn t2：u1(NULL) + a1(t1)，不含 t2");
    // latest（显式）与省略一样是全量；再复制一次到同一目标 ⇒ 追加，不去重（原语义）
    let n = call(&handle, copy(Some(B::Latest)))
        .await
        .expect("copy all");
    assert_eq!(n, json!(3));

    let cleared = call(
        &handle,
        FrontendCmd::ChatHistoryClear {
            session_id: "dst".into(),
        },
    )
    .await
    .expect("clear");
    assert_eq!(cleared, Value::Null);
    let stats = call(&handle, FrontendCmd::ChatHistoryStats)
        .await
        .expect("stats");
    assert_eq!(stats, json!({ "total": 3 }), "只清了 dst，src 的 3 行都在");
}

#[tokio::test]
async fn clear_frontend_tables_empties_chat_history_and_reports_nothing() {
    let (_app, handle, _g) = mock_app();
    call(&handle, insert("user", "要被清掉的", "s", None))
        .await
        .expect("seed");
    let failed = call(&handle, FrontendCmd::ClearFrontendTables)
        .await
        .expect("清理命令永不 Err");
    assert_eq!(failed, json!([]), "task 等表不存在 = 无内容可清，不算失败");
    let stats = call(&handle, FrontendCmd::ChatHistoryStats)
        .await
        .expect("stats");
    assert_eq!(stats, json!({ "total": 0 }));
}

// ───────────────────────────── 失败形态 ─────────────────────────────

/// 把 `app_data/data` 造成一个**普通文件**：`create_dir_all` 与 `open` 都必然失败 ⇒
/// 「库打不开」这条故障路径可以在不碰权限/磁盘的前提下稳定复现。
fn break_data_dir(handle: &tauri::AppHandle<Mock>) {
    let app_data = handle.path().app_data_dir().expect("app_data_dir");
    std::fs::create_dir_all(&app_data).expect("app_data");
    let data = app_data.join("data");
    if data.is_dir() {
        std::fs::remove_dir_all(&data).expect("清掉已存在的 data/");
    }
    std::fs::write(&data, b"not-a-dir").expect("占位文件");
}

#[tokio::test]
async fn unopenable_database_is_an_error_for_reads_and_writes_never_empty_data() {
    let (_app, handle, _g) = mock_app();
    break_data_dir(&handle);

    let fetch = call(
        &handle,
        FrontendCmd::ChatHistoryFetch {
            session_id: "s".into(),
            limit: 10,
        },
    )
    .await;
    assert!(fetch.is_err(), "库打不开 ≠ 查无数据：{fetch:?}");
    let ins = call(&handle, insert("user", "x", "s", None)).await;
    assert!(
        ins.is_err(),
        "写失败必须是错误，不许返回 null 假装成功：{ins:?}"
    );
    let stats = call(&handle, FrontendCmd::ChatHistoryStats).await;
    assert!(stats.is_err(), "总数读不到 ≠ 0 条：{stats:?}");
    let clear = call(
        &handle,
        FrontendCmd::ChatHistoryClear {
            session_id: "s".into(),
        },
    )
    .await;
    assert!(clear.is_err());
}

#[tokio::test]
async fn unopenable_database_means_every_frontend_table_is_reported_as_not_cleared() {
    let (_app, handle, _g) = mock_app();
    break_data_dir(&handle);
    // 清理命令的契约：**不报错**，而是把「一张都没清」翻译成全部表名交回调用方
    let failed = call(&handle, FrontendCmd::ClearFrontendTables)
        .await
        .expect("清理命令永不 Err");
    assert_eq!(
        failed,
        json!([
            "chat_history",
            "task",
            "task_event",
            "evolution_candidate",
            "delegation_verification"
        ])
    );
}
