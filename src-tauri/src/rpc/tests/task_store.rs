//! rpc 测试 · task_store（阶段三 Commit 2：任务树 4 条 + 委托校验记录 5 条命令）。
//!
//! 两层：wire（前端 `src/api/taskStore.ts` 真发的 JSON 必须反序列化成对应变体）+ 分发
//! （经 `rpc_handler_impl` 走真 SQLite 的 mock app，覆盖整条链与失败形态）。
//! 状态机 / 选号 / 事务原子性 / 链式重试的行为细节在 yeli-core 的 `orchestrator/task_store/tests.rs`。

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

/// 解析前端 wire 后直接派发（比手搓 `FrontendCmd` 更贴近真实调用）。
async fn send(handle: &tauri::AppHandle<Mock>, wire: Value) -> Result<Value, String> {
    call(handle, parse(wire)).await
}

// ───────────────────────────── wire ─────────────────────────────

#[test]
fn wire_task_commands_parse_with_explicit_nulls_and_omitted_optionals() {
    use crate::orchestrator::task_store::TaskEventKind;
    assert!(matches!(
        parse(json!({"type":"taskList","sessionId":"s"})),
        FrontendCmd::TaskList { .. }
    ));
    // `tree.ts::createTask` 对没给的可选参数发的是显式 null
    match parse(json!({
        "type":"taskCreate","sessionId":"s","parentTaskId":null,"summary":"x","owner":null
    })) {
        FrontendCmd::TaskCreate {
            parent_task_id,
            owner,
            ..
        } => assert!(parent_task_id.is_none() && owner.is_none()),
        _ => panic!("unexpected variant"),
    }
    match parse(json!({
        "type":"taskCreate","sessionId":"s","parentTaskId":"T1","summary":"x","owner":"external:claude:pending"
    })) {
        FrontendCmd::TaskCreate {
            parent_task_id,
            owner,
            ..
        } => assert_eq!(
            (parent_task_id.as_deref(), owner.as_deref()),
            (Some("T1"), Some("external:claude:pending"))
        ),
        _ => panic!("unexpected variant"),
    }
    // summary 省略（undefined 在 JSON 里整个键消失）
    match parse(json!({"type":"taskTransition","sessionId":"s","taskId":"T1","kind":"started"})) {
        FrontendCmd::TaskTransition { kind, summary, .. } => {
            assert_eq!(kind, TaskEventKind::Started);
            assert!(summary.is_none());
        }
        _ => panic!("unexpected variant"),
    }
    assert!(matches!(
        parse(json!({"type":"taskDelete","sessionId":"s","taskId":"T1"})),
        FrontendCmd::TaskDelete { .. }
    ));
}

#[test]
fn wire_unknown_task_event_kind_is_rejected_at_the_boundary() {
    let bad = serde_json::from_value::<FrontendCmd>(
        json!({"type":"taskTransition","sessionId":"s","taskId":"T1","kind":"deleted"}),
    );
    assert!(bad.is_err(), "未知 kind 必须在反序列化处被拒，而不是写进库");
}

#[test]
fn wire_verification_commands_parse() {
    match parse(json!({
        "type":"delegationVerificationCreate","sessionId":"s","taskId":"T1","targetAgent":"claude",
        "riskTier":2,"declaredScope":["src/**"],"snapshotRef":null
    })) {
        FrontendCmd::DelegationVerificationCreate {
            risk_tier,
            declared_scope,
            snapshot_ref,
            ..
        } => {
            assert_eq!(risk_tier, 2);
            assert_eq!(declared_scope, ["src/**"]);
            assert!(snapshot_ref.is_none());
        }
        _ => panic!("unexpected variant"),
    }
    // `runVerification` 产出的详情：缺项是显式 null
    match parse(json!({
        "type":"delegationVerificationUpdate","id":7,"verificationResult":"hard_fail",
        "details":{"scope":{"passed":false,"message":"越界"},"lint":null,"build":{"passed":false,"message":"b"},"test":null},
        "finalAction":"escalated"
    })) {
        FrontendCmd::DelegationVerificationUpdate {
            id,
            details,
            final_action,
            ..
        } => {
            assert_eq!(id, 7);
            assert!(!details.scope.passed && details.lint.is_none() && details.build.is_some());
            assert!(final_action.is_some());
        }
        _ => panic!("unexpected variant"),
    }
    // finalAction 可以是 null（TS 的 `FinalAction = … | null`）
    match parse(json!({
        "type":"delegationVerificationUpdate","id":1,"verificationResult":"passed",
        "details":{"scope":{"passed":true,"message":""},"lint":null,"build":null,"test":null},
        "finalAction":null
    })) {
        FrontendCmd::DelegationVerificationUpdate { final_action, .. } => {
            assert!(final_action.is_none())
        }
        _ => panic!("unexpected variant"),
    }
    assert!(matches!(
        parse(json!({"type":"delegationVerificationList","sessionId":"s"})),
        FrontendCmd::DelegationVerificationList { .. }
    ));
    assert!(matches!(
        parse(json!({"type":"delegationVerificationIncrementRetry","id":3})),
        FrontendCmd::DelegationVerificationIncrementRetry { id: 3 }
    ));
    assert!(matches!(
        parse(
            json!({"type":"delegationVerificationCountChainRetries","sessionId":"s","taskId":"T1"})
        ),
        FrontendCmd::DelegationVerificationCountChainRetries { .. }
    ));
}

#[test]
fn wire_rejects_out_of_range_or_malformed_verification_fields() {
    // riskTier 是 u8：负数 / 超界在反序列化处就被拒（> 2 的合法 u8 由 task_store 拒，见其单测）
    for tier in [json!(-1), json!(256), json!("1")] {
        let bad = serde_json::from_value::<FrontendCmd>(json!({
            "type":"delegationVerificationCreate","sessionId":"s","taskId":"T1","targetAgent":"a",
            "riskTier":tier,"declaredScope":[],"snapshotRef":null
        }));
        assert!(bad.is_err());
    }
    let bad = serde_json::from_value::<FrontendCmd>(json!({
        "type":"delegationVerificationUpdate","id":1,"verificationResult":"failed",
        "details":{"scope":{"passed":true,"message":""},"lint":null,"build":null,"test":null}
    }));
    assert!(bad.is_err(), "未知 verificationResult 必须被拒");
}

// ───────────────────────────── 分发 ─────────────────────────────

#[tokio::test]
async fn task_lifecycle_through_the_rpc_layer() {
    let (_app, handle, _g) = mock_app();
    assert_eq!(
        send(&handle, json!({"type":"taskList","sessionId":"s"}))
            .await
            .expect("list 空库"),
        json!([]),
        "空库 = 空数组（表由 Rust 侧首次访问时建出，不依赖前端 initTaskTables）"
    );

    let root = send(
        &handle,
        json!({"type":"taskCreate","sessionId":"s","parentTaskId":null,"summary":"实现登录","owner":"external:claude:pending"}),
    )
    .await
    .expect("create root");
    assert_eq!(root["id"], "T1");
    assert_eq!(root["status"], "open");
    assert_eq!(root["parentTaskId"], Value::Null);
    assert_eq!(root["endedAt"], Value::Null);
    for key in [
        "id",
        "sessionId",
        "parentTaskId",
        "status",
        "summary",
        "owner",
        "createdAt",
        "lastEventAt",
        "endedAt",
    ] {
        assert!(root.get(key).is_some(), "TaskRow 缺 {key}：{root}");
    }
    assert!(
        root["createdAt"]
            .as_i64()
            .is_some_and(|t| t > 1_600_000_000_000),
        "毫秒时间戳：{root}"
    );

    let child = send(
        &handle,
        json!({"type":"taskCreate","sessionId":"s","parentTaskId":"T1","summary":"子任务","owner":null}),
    )
    .await
    .expect("create child");
    assert_eq!(child["id"], "T1.1");
    assert_eq!(child["parentTaskId"], "T1");

    let started = send(
        &handle,
        json!({"type":"taskTransition","sessionId":"s","taskId":"T1.1","kind":"started"}),
    )
    .await
    .expect("started");
    assert_eq!(started["status"], "in_progress");
    assert_eq!(started["summary"], "子任务", "未给 summary ⇒ 保留原摘要");

    // 非法转换：in_progress → 不能直接 started；no-op 返回未改动的行
    let noop = send(
        &handle,
        json!({"type":"taskTransition","sessionId":"s","taskId":"T1.1","kind":"started"}),
    )
    .await
    .expect("no-op 不是错误");
    assert_eq!(noop, started);

    let done = send(
        &handle,
        json!({"type":"taskTransition","sessionId":"s","taskId":"T1.1","kind":"done","summary":"完成"}),
    )
    .await
    .expect("done");
    assert_eq!(done["status"], "done");
    assert_eq!(done["endedAt"], done["lastEventAt"]);

    let listed = send(&handle, json!({"type":"taskList","sessionId":"s"}))
        .await
        .expect("list");
    assert_eq!(listed.as_array().map(Vec::len), Some(2));
    assert_eq!(listed[0]["id"], "T1");
    assert_eq!(listed[1]["summary"], "完成");

    let n = send(
        &handle,
        json!({"type":"taskDelete","sessionId":"s","taskId":"T1"}),
    )
    .await
    .expect("delete");
    assert_eq!(n, json!(2), "T1 + 后代 T1.1");
    assert_eq!(
        send(&handle, json!({"type":"taskList","sessionId":"s"}))
            .await
            .expect("list"),
        json!([])
    );

    // 任务不存在：错误（wire 上是通用文案，原因在日志层）
    let e = send(
        &handle,
        json!({"type":"taskTransition","sessionId":"s","taskId":"T404","kind":"started"}),
    )
    .await
    .expect_err("不存在的任务");
    assert!(e.starts_with("INTERNAL_ERROR"), "{e}");
}

#[tokio::test]
async fn verification_lifecycle_and_chain_retries_through_the_rpc_layer() {
    let (_app, handle, _g) = mock_app();
    send(
        &handle,
        json!({"type":"taskCreate","sessionId":"s","parentTaskId":null,"summary":"root","owner":null}),
    )
    .await
    .expect("root");
    send(
        &handle,
        json!({"type":"taskCreate","sessionId":"s","parentTaskId":"T1","summary":"retry","owner":null}),
    )
    .await
    .expect("child");

    let create = |task: &'static str| {
        json!({
            "type":"delegationVerificationCreate","sessionId":"s","taskId":task,"targetAgent":"claude",
            "riskTier":1,"declaredScope":["src/**"],"snapshotRef":null
        })
    };
    let root_v = send(&handle, create("T1")).await.expect("create");
    let child_v = send(&handle, create("T1.1")).await.expect("create");
    assert_eq!((&root_v, &child_v), (&json!(1), &json!(2)));

    let count = |task: &'static str| json!({"type":"delegationVerificationCountChainRetries","sessionId":"s","taskId":task});
    assert_eq!(send(&handle, count("T1.1")).await.expect("count"), json!(0));
    let inc = send(
        &handle,
        json!({"type":"delegationVerificationIncrementRetry","id":1}),
    )
    .await
    .expect("inc");
    assert_eq!(inc, Value::Null);
    assert_eq!(
        send(&handle, count("T1.1")).await.expect("count"),
        json!(1),
        "子任务自己 0 + 祖先 T1 的 1：一次后端查询走完祖先链"
    );
    assert_eq!(send(&handle, count("T1")).await.expect("count"), json!(1));

    let updated = send(
        &handle,
        json!({
            "type":"delegationVerificationUpdate","id":2,"verificationResult":"soft_fail",
            "details":{"scope":{"passed":true,"message":"ok"},"lint":{"passed":false,"message":"warn"},"build":null,"test":null},
            "finalAction":"accepted"
        }),
    )
    .await
    .expect("update");
    assert_eq!(updated, Value::Null);

    let rows = send(
        &handle,
        json!({"type":"delegationVerificationList","sessionId":"s"}),
    )
    .await
    .expect("list");
    let rows = rows.as_array().expect("array");
    assert_eq!(rows.len(), 2);
    for key in [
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
        "retry_count",
    ] {
        assert!(rows[0].get(key).is_some(), "行里缺 {key}：{}", rows[0]);
    }
    let by_id = |id: i64| rows.iter().find(|r| r["id"] == id).expect("行");
    let updated_row = by_id(2);
    assert_eq!(updated_row["verification_result"], "soft_fail");
    assert_eq!(updated_row["final_action"], "accepted");
    assert_eq!(updated_row["declared_scope"], r#"["src/**"]"#);
    assert_eq!(
        updated_row["verification_details"],
        r#"{"scope":{"passed":true,"message":"ok"},"lint":{"passed":false,"message":"warn"},"build":null,"test":null}"#
    );
    assert!(updated_row["completed_at"].is_i64());
    assert_eq!(by_id(1)["verification_result"], "pending");
    assert_eq!(by_id(1)["retry_count"], 1);

    let e = send(
        &handle,
        json!({
            "type":"delegationVerificationCreate","sessionId":"s","taskId":"T1","targetAgent":"claude",
            "riskTier":9,"declaredScope":[],"snapshotRef":null
        }),
    )
    .await
    .expect_err("风险等级越界");
    assert!(e.starts_with("INTERNAL_ERROR"), "{e}");
}

#[tokio::test]
async fn clear_frontend_tables_also_empties_the_task_tables() {
    let (_app, handle, _g) = mock_app();
    send(
        &handle,
        json!({"type":"taskCreate","sessionId":"s","parentTaskId":null,"summary":"要被清掉的","owner":null}),
    )
    .await
    .expect("seed task");
    send(
        &handle,
        json!({
            "type":"delegationVerificationCreate","sessionId":"s","taskId":"T1","targetAgent":"claude",
            "riskTier":0,"declaredScope":[],"snapshotRef":null
        }),
    )
    .await
    .expect("seed verification");

    let failed = call(&handle, FrontendCmd::ClearFrontendTables)
        .await
        .expect("清理命令永不 Err");
    assert_eq!(
        failed,
        json!([]),
        "task / task_event / delegation_verification 都存在且都清得掉"
    );
    assert_eq!(
        send(&handle, json!({"type":"taskList","sessionId":"s"}))
            .await
            .expect("list"),
        json!([])
    );
    assert_eq!(
        send(
            &handle,
            json!({"type":"delegationVerificationList","sessionId":"s"})
        )
        .await
        .expect("list"),
        json!([])
    );
}

// ───────────────────────────── 失败形态 ─────────────────────────────

/// 把 `app_data/data` 造成一个**普通文件**：`create_dir_all` 与 `open` 都必然失败。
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
async fn unopenable_database_is_an_error_for_task_reads_and_writes_never_empty_data() {
    let (_app, handle, _g) = mock_app();
    break_data_dir(&handle);
    for wire in [
        json!({"type":"taskList","sessionId":"s"}),
        json!({"type":"taskCreate","sessionId":"s","parentTaskId":null,"summary":"x","owner":null}),
        json!({"type":"taskTransition","sessionId":"s","taskId":"T1","kind":"started"}),
        json!({"type":"taskDelete","sessionId":"s","taskId":"T1"}),
        json!({"type":"delegationVerificationList","sessionId":"s"}),
        json!({"type":"delegationVerificationCountChainRetries","sessionId":"s","taskId":"T1"}),
        json!({"type":"delegationVerificationIncrementRetry","id":1}),
    ] {
        let tag = wire["type"].as_str().unwrap_or("?").to_string();
        let r = send(&handle, wire).await;
        assert!(r.is_err(), "{tag}：库打不开 ≠ 查无数据 / 写成功：{r:?}");
    }
}
