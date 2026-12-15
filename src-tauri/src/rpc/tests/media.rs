//! rpc 测试 · media（自原 `rpc.rs` 内联 `mod tests` 迁出，测试体逐字未改）。

use super::{mock_app, store_guard};
use crate::rpc::{rpc_handler_impl, FrontendCmd};
use std::sync::atomic::Ordering;
use tauri::Manager;

/// B12：AttachmentsCopy 把源文件复制进 app_data/attachments/<uuid>.<ext>，返回绝对路径。
#[tokio::test]
async fn test_rpc_attachments_copy_copies_file() {
    let (_app, handle, _store_lock) = mock_app();
    let src = std::env::temp_dir().join(format!("yeli-att-{}.png", uuid::Uuid::new_v4()));
    std::fs::write(&src, b"fake-png-bytes").expect("write source");
    let r = rpc_handler_impl::<tauri::test::MockRuntime>(
        handle,
        FrontendCmd::AttachmentsCopy {
            source_path: src.to_string_lossy().into_owned(),
        },
    )
    .await
    .expect("AttachmentsCopy 不应失败");
    let dest = r.as_str().expect("应返回目标绝对路径字符串").to_string();
    let dest_path = std::path::Path::new(&dest);
    assert!(dest_path.is_absolute(), "目标必须是绝对路径: {dest}");
    assert!(dest_path.exists(), "目标文件必须存在: {dest}");
    assert_eq!(
        dest_path
            .parent()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned()),
        Some("attachments".into()),
        "目标必须在 app_data/attachments/ 下: {dest}"
    );
    assert_eq!(
        std::fs::read(dest_path).expect("read target"),
        b"fake-png-bytes",
        "内容必须完整复制"
    );
    let fname = dest_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    assert!(fname.ends_with(".png"), "应保留原扩展名: {fname}");
    let _ = std::fs::remove_file(&src);
    let _ = std::fs::remove_file(dest_path);
}

/// B12 边界：AttachmentsCopy 源不是普通文件（目录）必须拒绝。
#[tokio::test]
async fn test_rpc_attachments_copy_rejects_directory_source() {
    let (_app, handle, _store_lock) = mock_app();
    let dir = std::env::temp_dir().join(format!("yeli-att-dir-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("create dir");
    let r = rpc_handler_impl::<tauri::test::MockRuntime>(
        handle,
        FrontendCmd::AttachmentsCopy {
            source_path: dir.to_string_lossy().into_owned(),
        },
    )
    .await;
    let err = r.expect_err("目录源必须被拒绝");
    assert_eq!(
        err.code, "CONFIG_ERROR",
        "错误码应为 CONFIG_ERROR: {}",
        err.message
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 图片统一入场：真实 PNG 源 → 规范化持久存储 + 引用事实；ImageRefPath 可回解路径。
/// 双锁：TEST_LOCK（全局 image_store 根串行化）先于 mock_app 的 TEST_STORE_LOCK，
/// 全仓只有本测试同时持有两把且顺序固定 → 无死锁。
#[tokio::test]
async fn test_rpc_image_admit_and_ref_path_roundtrip() {
    let _img_lock = crate::ai_chat::tools::image_store::test_lock();
    let (_app, handle, _store_lock) = mock_app();
    crate::ai_chat::tools::image_store::mem_clear();
    let src = std::env::temp_dir().join(format!("yeli-img-{}.png", uuid::Uuid::new_v4()));
    std::fs::write(
        &src,
        crate::ai_chat::tools::image_store::test_png_bytes(3, 3, [7, 77, 177]),
    )
    .expect("write source");
    let r = rpc_handler_impl::<tauri::test::MockRuntime>(
        handle.clone(),
        FrontendCmd::ImageAdmit {
            source_path: src.to_string_lossy().into_owned(),
        },
    )
    .await
    .expect("ImageAdmit 不应失败");
    let obj = r.as_object().expect("应返回引用对象");
    let id = obj["id"].as_str().expect("id 字段").to_string();
    assert!(id.starts_with("sha256:"), "id 形状: {id}");
    let path = obj["path"].as_str().expect("path 字段").to_string();
    assert!(
        path.contains("attachments"),
        "落盘须在 attachments 下: {path}"
    );
    assert!(
        std::path::Path::new(&path).exists(),
        "持久化文件必须存在: {path}"
    );
    assert_eq!(obj["mediaType"], "image/png");
    assert_eq!(obj["width"], 3);
    assert_eq!(obj["height"], 3);
    assert!(obj["bytes"].as_u64().unwrap() > 0);
    // 引用回解（前端渲染路径）
    let r2 = rpc_handler_impl::<tauri::test::MockRuntime>(
        handle.clone(),
        FrontendCmd::ImageRefPath { id },
    )
    .await
    .expect("ImageRefPath 不应失败");
    let obj2 = r2.as_object().expect("应返回路径对象");
    assert_eq!(obj2["path"].as_str().unwrap(), path, "路径必须一致");
    assert_eq!(obj2["mediaType"], "image/png");
    // 非法 id → null
    let r3 = rpc_handler_impl::<tauri::test::MockRuntime>(
        handle.clone(),
        FrontendCmd::ImageRefPath {
            id: "sha256:bad".into(),
        },
    )
    .await
    .expect("ImageRefPath 不应失败");
    assert!(r3.is_null(), "非法 id 应返回 null");
    // 清理（mock app_data 并行共享；content-addressed 名跨测试稳定）
    let _ = std::fs::remove_file(&src);
    let _ = std::fs::remove_file(&path);
}

/// ImageAdmit 边界：非图片字节必须拒绝（解码失败路径）。
#[tokio::test]
async fn test_rpc_image_admit_rejects_garbage() {
    let _img_lock = crate::ai_chat::tools::image_store::test_lock();
    let (_app, handle, _store_lock) = mock_app();
    crate::ai_chat::tools::image_store::mem_clear();
    let src = std::env::temp_dir().join(format!("yeli-img-{}.png", uuid::Uuid::new_v4()));
    std::fs::write(&src, b"definitely-not-an-image").expect("write source");
    let r = rpc_handler_impl::<tauri::test::MockRuntime>(
        handle,
        FrontendCmd::ImageAdmit {
            source_path: src.to_string_lossy().into_owned(),
        },
    )
    .await;
    let err = r.expect_err("非图片字节必须被拒绝");
    assert_eq!(
        err.code, "CONFIG_ERROR",
        "错误码应为 CONFIG_ERROR: {}",
        err.message
    );
    let _ = std::fs::remove_file(&src);
}

/// 粘贴图片字节入场：base64 → image_store::admit 与 ImageAdmit 同管线、同响应结构。
#[tokio::test]
async fn test_rpc_image_admit_bytes_roundtrip_and_rejects_bad_base64() {
    use base64::Engine as _;
    let _img_lock = crate::ai_chat::tools::image_store::test_lock();
    let (_app, handle, _store_lock) = mock_app();
    crate::ai_chat::tools::image_store::mem_clear();
    let png = crate::ai_chat::tools::image_store::test_png_bytes(5, 4, [10, 20, 30]);
    let data_b64 = base64::engine::general_purpose::STANDARD.encode(&png);
    let r = rpc_handler_impl::<tauri::test::MockRuntime>(
        handle.clone(),
        FrontendCmd::ImageAdmitBytes {
            data_base64: data_b64.clone(),
        },
    )
    .await
    .expect("ImageAdmitBytes 不应失败");
    let obj = r.as_object().expect("应返回引用对象");
    let id = obj["id"].as_str().expect("id 字段").to_string();
    assert!(id.starts_with("sha256:"), "id 形状: {id}");
    let path = obj["path"].as_str().expect("path 字段").to_string();
    assert!(
        std::path::Path::new(&path).exists(),
        "持久化文件必须存在: {path}"
    );
    assert_eq!(obj["mediaType"], "image/png");
    assert_eq!(obj["width"], 5);
    assert_eq!(obj["height"], 4);
    assert!(obj["bytes"].as_u64().unwrap() > 0);

    // 同一份字节走 ImageAdmit → 同一引用 id（同一 image_store 管线）
    let src = std::env::temp_dir().join(format!("yeli-img-{}.png", uuid::Uuid::new_v4()));
    std::fs::write(&src, &png).expect("write source");
    let r2 = rpc_handler_impl::<tauri::test::MockRuntime>(
        handle.clone(),
        FrontendCmd::ImageAdmit {
            source_path: src.to_string_lossy().into_owned(),
        },
    )
    .await
    .expect("ImageAdmit 不应失败");
    assert_eq!(r2["id"], id, "两条入场路径必须产出同一引用 id");

    // 非法 base64 → CONFIG_ERROR
    let err = rpc_handler_impl::<tauri::test::MockRuntime>(
        handle,
        FrontendCmd::ImageAdmitBytes {
            data_base64: "%%%not-base64%%%".into(),
        },
    )
    .await
    .expect_err("非法 base64 必须被拒绝");
    assert_eq!(
        err.code, "CONFIG_ERROR",
        "错误码应为 CONFIG_ERROR: {}",
        err.message
    );
    let _ = std::fs::remove_file(&src);
    let _ = std::fs::remove_file(&path);
}

// ---------- VoiceGetStatus arm（mock SherpaState + ConfigManager） ----------

/// 默认（voice.engine 未设）：返回 sherpa-onnx + 当前 init 状态 + error 原文。
#[tokio::test]
async fn test_rpc_voice_get_status_default() {
    let (_app, handle, _store_lock) = mock_app();
    handle.manage(crate::sherpa::SherpaState::new());
    let r = rpc_handler_impl::<tauri::test::MockRuntime>(handle, FrontendCmd::VoiceGetStatus)
        .await
        .expect("VoiceGetStatus 不应失败");
    let obj = r.as_object().expect("应返回 JSON 对象");
    assert_eq!(obj["engine"], serde_json::json!("sherpa-onnx"));
    assert_eq!(obj["initStatus"], serde_json::json!(0));
    assert_eq!(obj["error"], serde_json::json!(""));
}

/// 已配置 external + init_status=1 → JSON 反映配置与就绪状态。
#[tokio::test]
async fn test_rpc_voice_get_status_configured_ready() {
    let (_app, handle, _store_lock) = mock_app();
    handle.manage(crate::sherpa::SherpaState::new());
    let h = handle.clone();
    rpc_handler_impl::<tauri::test::MockRuntime>(
        h,
        FrontendCmd::ConfigSet {
            key: "voice.engine".into(),
            value: serde_json::json!("external"),
        },
    )
    .await
    .expect("ConfigSet voice.engine 失败");
    let st = handle.state::<crate::sherpa::SherpaState>();
    st.init_status.store(1, Ordering::Relaxed);
    *st.init_error.lock().await = "".into();
    let r = rpc_handler_impl::<tauri::test::MockRuntime>(handle, FrontendCmd::VoiceGetStatus)
        .await
        .expect("VoiceGetStatus 不应失败");
    let obj = r.as_object().expect("应返回 JSON 对象");
    assert_eq!(obj["engine"], serde_json::json!("external"));
    assert_eq!(obj["initStatus"], serde_json::json!(1));
    assert_eq!(obj["error"], serde_json::json!(""));
}

/// error 状态透传：init_status=2 + init_error 原文 → JSON.error 携带原因。
#[tokio::test]
async fn test_rpc_voice_get_status_error_propagated() {
    let (_app, handle, _store_lock) = mock_app();
    handle.manage(crate::sherpa::SherpaState::new());
    let st = handle.state::<crate::sherpa::SherpaState>();
    st.init_status.store(2, Ordering::Relaxed);
    *st.init_error.lock().await = "SenseVoice 模型缺失: C:/xx".into();
    let r = rpc_handler_impl::<tauri::test::MockRuntime>(handle, FrontendCmd::VoiceGetStatus)
        .await
        .expect("VoiceGetStatus 不应失败");
    let obj = r.as_object().expect("应返回 JSON 对象");
    assert_eq!(obj["initStatus"], serde_json::json!(2));
    assert_eq!(
        obj["error"],
        serde_json::json!("SenseVoice 模型缺失: C:/xx")
    );
}

/// B4: ConfigManager 未 manage（降级启动）时 VoiceGetStatus 回退默认引擎，不 panic。
#[tokio::test]
async fn test_rpc_voice_get_status_no_configmanager_degrades() {
    let _store_lock = store_guard();
    let app = tauri::test::mock_builder()
        .plugin(tauri_plugin_store::Builder::new().build())
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .expect("mock app build failed");
    let handle = app.handle().clone();
    handle.manage(crate::sherpa::SherpaState::new());
    // 故意不 manage ConfigManager —— 模拟 from_app 失败后的降级启动状态
    let r = rpc_handler_impl::<tauri::test::MockRuntime>(handle, FrontendCmd::VoiceGetStatus)
        .await
        .expect("VoiceGetStatus 在 ConfigManager 缺失时必须降级而非 panic");
    let obj = r.as_object().expect("应返回 JSON 对象");
    assert_eq!(obj["engine"], serde_json::json!("sherpa-onnx"));
    assert_eq!(obj["initStatus"], serde_json::json!(0));
}
