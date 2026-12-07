//! rpc 测试 · IM 渠道控制面（阶段四 Commit 3）：线格式 + 无管理器兜底 + 经真实 `ImManager` 的分发。

use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tauri::{Listener, Manager};

use crate::events::{EVENT_IM_PAIRING_RESULT, EVENT_IM_STATUS_CHANGED};
use crate::im::manager::ImManager;
use crate::rpc::FrontendCmd;

type Mock = tauri::test::MockRuntime;

fn parse(v: Value) -> FrontendCmd {
    serde_json::from_value(v).expect("camelCase wire 应反序列化成功")
}

// ── 线格式：与 src/api/im.ts 的 invokeRpc 载荷逐字一致 ──

#[test]
fn control_commands_wire_matches_the_frontend_api() {
    assert!(matches!(
        parse(json!({ "type": "imStart", "channel": "qq" })),
        FrontendCmd::ImStart { channel } if channel == "qq"
    ));
    assert!(matches!(
        parse(json!({ "type": "imStop", "channel": "wechat" })),
        FrontendCmd::ImStop { channel } if channel == "wechat"
    ));
    assert!(matches!(
        parse(json!({ "type": "imRestart", "channel": "qq" })),
        FrontendCmd::ImRestart { .. }
    ));
    assert!(matches!(
        parse(json!({ "type": "imRequestStatus", "channel": "qq" })),
        FrontendCmd::ImRequestStatus { .. }
    ));
    assert!(matches!(
        parse(json!({ "type": "imLogin", "channel": "wechat" })),
        FrontendCmd::ImLogin { .. }
    ));
    assert!(matches!(
        parse(json!({ "type": "imLoginPoll", "channel": "wechat" })),
        FrontendCmd::ImLoginPoll { .. }
    ));
    assert!(matches!(
        parse(json!({ "type": "imLoginCancel", "channel": "wechat" })),
        FrontendCmd::ImLoginCancel { .. }
    ));
    match parse(json!({ "type": "imLoginInput", "channel": "wechat", "input": "123456" })) {
        FrontendCmd::ImLoginInput { channel, input } => {
            assert_eq!((channel.as_str(), input.as_str()), ("wechat", "123456"));
        }
        _ => panic!("unexpected variant"),
    }
    match parse(json!({ "type": "imPairingConfirm", "channel": "qq", "code": "654321" })) {
        FrontendCmd::ImPairingConfirm { channel, code } => {
            assert_eq!((channel.as_str(), code.as_str()), ("qq", "654321"));
        }
        _ => panic!("unexpected variant"),
    }
}

#[test]
fn channel_secrets_return_surface_is_gone() {
    // 阶段四审计：IM 密钥回传面整体移除——旧线格式必须反序列化失败（不得被当作未知命令以外的东西接住）
    assert!(
        serde_json::from_value::<FrontendCmd>(json!({ "type": "imGetChannelSecrets" })).is_err(),
        "imGetChannelSecrets 不再是合法的 FrontendCmd"
    );
}

#[test]
fn control_commands_reject_missing_fields() {
    for bad in [
        json!({ "type": "imStart" }),
        json!({ "type": "imLoginInput", "channel": "wechat" }),
        json!({ "type": "imPairingConfirm", "channel": "qq" }),
    ] {
        assert!(
            serde_json::from_value::<FrontendCmd>(bad.clone()).is_err(),
            "缺字段应在 IPC 边界被拒: {bad}"
        );
    }
}

#[test]
fn control_commands_are_settings_only() {
    use crate::acl::window_allows_app_cmd;
    let cmds = [
        FrontendCmd::ImStart {
            channel: "qq".into(),
        },
        FrontendCmd::ImStop {
            channel: "qq".into(),
        },
        FrontendCmd::ImRestart {
            channel: "qq".into(),
        },
        FrontendCmd::ImRequestStatus {
            channel: "qq".into(),
        },
        FrontendCmd::ImLogin {
            channel: "wechat".into(),
        },
        FrontendCmd::ImLoginPoll {
            channel: "wechat".into(),
        },
        FrontendCmd::ImLoginInput {
            channel: "wechat".into(),
            input: "1".into(),
        },
        FrontendCmd::ImLoginCancel {
            channel: "wechat".into(),
        },
        FrontendCmd::ImPairingConfirm {
            channel: "qq".into(),
            code: "000000".into(),
        },
    ];
    for (i, c) in cmds.iter().enumerate() {
        assert!(
            window_allows_app_cmd("settings", c),
            "settings 应放行: #{i}"
        );
        for other in ["hub", "chat-room", "deskpet", "agent-space", "console"] {
            assert!(
                !window_allows_app_cmd(other, c),
                "{other} 不应能调 IM 控制面 #{i}（配对码只能在本机设置页输入）"
            );
        }
    }
}

// ── 分发 ──

fn mock_app() -> (tauri::App<Mock>, tauri::AppHandle<Mock>) {
    let app = tauri::test::mock_builder()
        .plugin(tauri_plugin_store::Builder::new().build())
        .build(crate::test_support::isolated_mock_context())
        .expect("mock app build failed");
    let handle = app.handle().clone();
    (app, handle)
}

#[tokio::test]
async fn control_commands_without_manager_fail_with_a_clear_error() {
    let (_app, handle) = mock_app();
    let err = super::super::im::dispatch(
        handle,
        FrontendCmd::ImStart {
            channel: "qq".into(),
        },
    )
    .await
    .expect_err("管理器未 manage 应报错");
    assert!(format!("{err:?}").contains("IM 管理器未就绪"), "{err:?}");
}

#[tokio::test]
async fn status_commands_broadcast_disconnected_for_idle_channels() {
    let (app, handle) = mock_app();
    handle.manage(ImManager::new(handle.clone()));
    let seen: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let s2 = seen.clone();
    app.listen(EVENT_IM_STATUS_CHANGED, move |ev| {
        if let Ok(v) = serde_json::from_str::<Value>(ev.payload()) {
            s2.lock().expect("lock").push(v);
        }
    });
    for cmd in [
        FrontendCmd::ImRequestStatus {
            channel: "wechat".into(),
        },
        FrontendCmd::ImStop {
            channel: "wechat".into(),
        },
        // 未注册渠道：start 是空操作、不报错，事后仍补发状态
        FrontendCmd::ImStart {
            channel: "nope".into(),
        },
    ] {
        let out = super::super::im::dispatch(handle.clone(), cmd)
            .await
            .expect("应成功");
        assert_eq!(out, Value::Null);
    }
    let seen = seen.lock().expect("lock").clone();
    assert_eq!(seen.len(), 3);
    assert!(
        seen.iter().all(|v| v["status"] == "disconnected"),
        "{seen:?}"
    );
    assert_eq!(seen[0]["channel"], "wechat");
    assert_eq!(seen[2]["channel"], "nope");
}

#[tokio::test]
async fn pairing_confirm_without_challenge_is_rejected_and_broadcast() {
    let (app, handle) = mock_app();
    handle.manage(ImManager::new(handle.clone()));
    let results: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let r2 = results.clone();
    app.listen(EVENT_IM_PAIRING_RESULT, move |ev| {
        if let Ok(v) = serde_json::from_str::<Value>(ev.payload()) {
            r2.lock().expect("lock").push(v);
        }
    });
    let out = super::super::im::dispatch(
        handle,
        FrontendCmd::ImPairingConfirm {
            channel: "qq".into(),
            code: "000000".into(),
        },
    )
    .await
    .expect("分发本身成功，业务拒绝在返回体里");
    assert_eq!(out["ok"], false);
    assert!(out["error"].is_string());
    assert!(out.get("externalUserId").is_none());
    let results = results.lock().expect("lock").clone();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["channel"], "qq");
    assert_eq!(results[0]["ok"], false);
}

#[tokio::test]
async fn login_side_commands_are_accepted_for_unknown_channels() {
    let (_app, handle) = mock_app();
    handle.manage(ImManager::new(handle.clone()));
    for cmd in [
        FrontendCmd::ImLoginCancel {
            channel: "wechat".into(),
        },
        FrontendCmd::ImLoginInput {
            channel: "wechat".into(),
            input: "1".into(),
        },
    ] {
        assert_eq!(
            super::super::im::dispatch(handle.clone(), cmd)
                .await
                .expect("应成功"),
            Value::Null
        );
    }
}
