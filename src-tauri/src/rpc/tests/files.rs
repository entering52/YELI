//! rpc 测试 · files（自原 `rpc.rs` 内联 `mod tests` 迁出，测试体逐字未改）。

use super::mock_app;
use crate::rpc::{rpc_handler_impl, FrontendCmd};
use serde_json::Value;
use tauri::Manager;

/// B6: FileExists 越界路径必须拒绝（限 app_data_dir 前缀）
#[tokio::test]
async fn test_rpc_file_exists_rejects_outside_appdata() {
    let (_app, handle, _store_lock) = mock_app();
    let outside = std::env::temp_dir().join("yeli-b6-outside.txt");
    let r = rpc_handler_impl::<tauri::test::MockRuntime>(
        handle,
        FrontendCmd::FileExists {
            path: outside.to_string_lossy().into_owned(),
        },
    )
    .await;
    let err = r.expect_err("app_data_dir 之外的路径必须被拒绝");
    assert_eq!(
        err.code, "CONFIG_ERROR",
        "错误码应为 CONFIG_ERROR: {}",
        err.message
    );
}

/// B1: CopyToAppData 路径穿越 filename 必须拒绝
#[tokio::test]
async fn test_rpc_copy_to_appdata_rejects_traversal() {
    let (_app, handle, _store_lock) = mock_app();
    for bad in ["../evil.png", "sub/evil.png", "C:\\evil.png"] {
        let h = handle.clone();
        let r = rpc_handler_impl::<tauri::test::MockRuntime>(
            h,
            FrontendCmd::CopyToAppData {
                source: "C:\\src.png".into(),
                filename: bad.into(),
            },
        )
        .await;
        let err = r.expect_err(&format!("filename {bad:?} 必须被拒绝"));
        assert_eq!(
            err.code, "CONFIG_ERROR",
            "错误码应为 CONFIG_ERROR: {}",
            err.message
        );
    }
}

/// B1: ClearHubBackground 路径门禁 —— 目录与文件名双重校验
#[tokio::test]
async fn test_rpc_clear_hub_background_rejects_bad_paths() {
    let (_app, handle, _store_lock) = mock_app();
    // 目录门禁：backgrounds 目录之外的路径必须拒绝
    let outside = std::env::temp_dir().join("hub_bg.evil.png");
    let r = rpc_handler_impl::<tauri::test::MockRuntime>(
        handle.clone(),
        FrontendCmd::ClearHubBackground {
            image_path: outside.to_string_lossy().into_owned(),
        },
    )
    .await;
    let err = r.expect_err("backgrounds 目录之外必须被拒绝");
    assert_eq!(
        err.code, "CONFIG_ERROR",
        "错误码应为 CONFIG_ERROR: {}",
        err.message
    );
    // 文件名门禁：backgrounds 目录内但不符合 hub_bg. / hub_bg_ 命名必须拒绝
    let app_data = handle.path().app_data_dir().expect("mock app_data_dir");
    let evil = app_data.join("backgrounds").join("other.png");
    let r = rpc_handler_impl::<tauri::test::MockRuntime>(
        handle,
        FrontendCmd::ClearHubBackground {
            image_path: evil.to_string_lossy().into_owned(),
        },
    )
    .await;
    let err = r.expect_err("非 hub_bg.* 文件名必须被拒绝");
    assert_eq!(
        err.code, "CONFIG_ERROR",
        "错误码应为 CONFIG_ERROR: {}",
        err.message
    );
}

/// ClearHubBackground 真实删除文件 + 幂等（重复删除返回 false）。
/// 两种合法前缀都必须可删：`hub_bg.` 与 `hub_bg_`（前端 ThemeSettings 实际生成的名字，
/// 门禁曾只认前者 → 清除/替换永远失败、磁盘堆孤儿文件）。
#[tokio::test]
async fn test_rpc_clear_hub_background_deletes_real_file() {
    let (_app, handle, _store_lock) = mock_app();
    let app_data = handle.path().app_data_dir().expect("mock app_data_dir");
    let bg_dir = app_data.join("backgrounds");
    std::fs::create_dir_all(&bg_dir).expect("create backgrounds dir");
    for name in ["hub_bg.123.png", "hub_bg_1789130702812.png"] {
        let file = bg_dir.join(name);
        std::fs::write(&file, b"fake-bg").expect("write bg file");
        let r = rpc_handler_impl::<tauri::test::MockRuntime>(
            handle.clone(),
            FrontendCmd::ClearHubBackground {
                image_path: file.to_string_lossy().into_owned(),
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{name} 首次删除应成功，实际: {}", e.message));
        assert_eq!(r, Value::Bool(true), "{name} 存在时应返回 true");
        assert!(!file.exists(), "{name} 必须被真正删除");
        // 幂等：再次删除应成功且返回 false（文件已不存在）
        let r = rpc_handler_impl::<tauri::test::MockRuntime>(
            handle.clone(),
            FrontendCmd::ClearHubBackground {
                image_path: file.to_string_lossy().into_owned(),
            },
        )
        .await
        .expect("重复删除应成功且幂等");
        assert_eq!(r, Value::Bool(false), "{name} 不存在时应返回 false");
    }
}

/// DeleteModelFolder 目录名门禁 —— 空/路径穿越/含分隔符一律拒绝
#[tokio::test]
async fn test_rpc_delete_model_folder_rejects_bad_names() {
    let (_app, handle, _store_lock) = mock_app();
    for bad in ["", "..", ".", "a/b", "a\\b", "..\\evil", "m/../evil"] {
        let r = rpc_handler_impl::<tauri::test::MockRuntime>(
            handle.clone(),
            FrontendCmd::DeleteModelFolder {
                dir_name: bad.into(),
            },
        )
        .await;
        let err = r.expect_err(&format!("dir_name {bad:?} 必须被拒绝"));
        assert_eq!(
            err.code, "CONFIG_ERROR",
            "错误码应为 CONFIG_ERROR: {}",
            err.message
        );
    }
}

/// DeleteModelFolder 真实删除目录 + 幂等（重复删除返回 false）
#[tokio::test]
async fn test_rpc_delete_model_folder_deletes_real_dir() {
    let (_app, handle, _store_lock) = mock_app();
    let app_data = handle.path().app_data_dir().expect("mock app_data_dir");
    let dir = app_data.join("models").join("testm_123");
    std::fs::create_dir_all(&dir).expect("create model dir");
    std::fs::write(dir.join("model.model3.json"), b"{}").expect("write model json");
    let r = rpc_handler_impl::<tauri::test::MockRuntime>(
        handle.clone(),
        FrontendCmd::DeleteModelFolder {
            dir_name: "testm_123".into(),
        },
    )
    .await
    .expect("首次删除应成功");
    assert_eq!(r, Value::Bool(true), "目录存在时应返回 true");
    assert!(!dir.exists(), "目录必须被真正删除");
    // 幂等：再次删除应成功且返回 false（目录已不存在）
    let r = rpc_handler_impl::<tauri::test::MockRuntime>(
        handle,
        FrontendCmd::DeleteModelFolder {
            dir_name: "testm_123".into(),
        },
    )
    .await
    .expect("重复删除应成功且幂等");
    assert_eq!(r, Value::Bool(false), "目录不存在时应返回 false");
}
