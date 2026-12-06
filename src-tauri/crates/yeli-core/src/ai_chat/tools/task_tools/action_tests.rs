// `task` 单一入口（action 分流）的测试（从 tests.rs 拆出：单文件不得超 800 行）。
use super::tests::mock_app_with_todo;
use super::*;

/// `task` 单一入口：按 `action` 分流；缺省 / 未知 action 报错并列出允许值。
#[tokio::test]
async fn execute_task_routes_by_action_and_rejects_bad_action() {
    let (_app, handle, _g) = mock_app_with_todo();
    let kind = TurnKind::Normal;
    let out = execute_task(
        &handle,
        r#"{"action":"create","title":"路由","exec":false}"#,
        "s-1",
        "",
        &kind,
    )
    .await
    .unwrap();
    let id = serde_json::from_str::<serde_json::Value>(&out).unwrap()["task_id"]
        .as_str()
        .unwrap()
        .to_string();
    let got = execute_task(
        &handle,
        &serde_json::json!({"action":"get","task_id":id}).to_string(),
        "s-1",
        "",
        &kind,
    )
    .await
    .unwrap();
    assert!(got.contains("路由"), "{got}");
    for bad in [
        r#"{}"#,
        r#"{"action":""}"#,
        r#"{"action":"task_get"}"#,
        r#"{"action":"purge"}"#,
    ] {
        let err = execute_task(&handle, bad, "s-1", "", &kind)
            .await
            .unwrap_err();
        for a in TASK_ACTIONS {
            assert!(err.contains(a), "错误文案应列出允许的 action `{a}`: {err}");
        }
    }
}

/// `view` 只许用户对话回合：内部回合经 `task` 入口同样被拒（窗口联动不可被隐藏回合触发）。
#[tokio::test]
async fn execute_task_view_is_rejected_outside_normal_turns() {
    let (_app, handle, _g) = mock_app_with_todo();
    let err = execute_task(
        &handle,
        r#"{"action":"view","task_id":"x"}"#,
        "s-1",
        "",
        &TurnKind::HiddenReport,
    )
    .await
    .unwrap_err();
    assert!(err.contains("仅用户对话回合"), "{err}");
}
