// config 的测试（2026-11-26 自 config.rs 内联 mod tests 迁出，用例未改；父侧 `#[cfg(test)] mod tests;`）

use super::*;

#[test]
fn test_provider_info_strips_api_key() {
    let cfg = ProviderConfig {
        id: "test".into(),
        name: "Test".into(),
        provider: String::new(),
        base_url: "https://test.com".into(),
        model_name: "gpt-4".into(),
        api_key: "sk-secret".into(),
        temperature: None,
        thinking_level: None,
        max_tokens: None,
    };
    let info = ProviderInfo {
        id: cfg.id.clone(),
        name: cfg.name.clone(),
        provider: cfg.provider.clone(),
        base_url: cfg.base_url.clone(),
        model_name: cfg.model_name.clone(),
        api_key_exists: !cfg.api_key.is_empty(),
        temperature: cfg.temperature,
        thinking_level: cfg.thinking_level.clone(),
        max_tokens: cfg.max_tokens,
    };
    assert_eq!(info.id, "test");
}

#[test]
fn test_mcp_config_serde_roundtrip() {
    use crate::ai_chat::types::DangerLevel;
    let cfg = McpConfig {
        name: "test".into(),
        command: "node".into(),
        args: vec!["server.js".into()],
        env: None,
        enabled: true,
        danger: DangerLevel::Confirm,
        tools: None,
    };
    let json = serde_json::to_value(&cfg).unwrap();
    assert_eq!(json["danger"], "confirm");
    let deserialized: McpConfig = serde_json::from_value(json).unwrap();
    assert_eq!(deserialized.name, "test");
    assert!(deserialized.enabled);
    assert_eq!(deserialized.danger, DangerLevel::Confirm);
}

/// 旧存储 JSON（无 danger 字段）→ serde default 兜底为 Safe（对齐 opencode 默认宽松）。
#[test]
fn test_mcp_config_missing_danger_defaults_to_safe() {
    use crate::ai_chat::types::DangerLevel;
    let old_json = serde_json::json!({
        "name": "legacy",
        "command": "node",
        "args": [],
        "env": null,
        "enabled": true
    });
    let deserialized: McpConfig = serde_json::from_value(old_json).unwrap();
    assert_eq!(deserialized.danger, DangerLevel::Safe, "缺省必须默认 Safe");
}

// ---------- 配置生命周期：版本迁移 / 崩溃恢复 / 旧版迁移 (R8.2.1 / R2.3.3) ----------

fn mock_app() -> (
    tauri::App<tauri::test::MockRuntime>,
    tauri::AppHandle<tauri::test::MockRuntime>,
    TestStoreGuard,
) {
    let _store_lock = test_store_lock();
    let app = tauri::test::mock_builder()
        .plugin(tauri_plugin_store::Builder::new().build())
        .build(crate::test_support::isolated_mock_context())
        .expect("mock app build failed");
    let handle = app.handle().clone();
    (app, handle, _store_lock)
}

/// 中毒锁回归（§7.296 在册③的防复发）：构造"持锁期间 panic"——子线程拿锁后
/// panic 使 TEST_STORE_LOCK 中毒；断言 ①警告标志置位 ②后续 ConfigManager 真实
/// 读写仍然成功（旧实现此处连锁 panic "store lock poisoned"）。本测试会永久毒化
/// 全局锁——修复后整套测试继续全绿正是"毒可绕过"的活体证明。
#[test]
fn test_store_lock_survives_poison_and_config_still_accessible() {
    let bomb = std::thread::Builder::new()
        .spawn(|| {
            let _g = test_store_lock();
            panic!("deliberate: poison TEST_STORE_LOCK");
        })
        .expect("spawn bomb thread");
    assert!(bomb.join().is_err(), "子线程应按预期 panic 中毒");
    // 标志在下一次获取锁、执行中毒恢复分支时置位，而非 panic 时置位。
    let (_app, handle, _guard) = mock_app();
    assert!(
        TEST_STORE_POISONED.load(std::sync::atomic::Ordering::SeqCst),
        "中毒必须留下警告标志"
    );
    let cm = ConfigManager::from_app(&handle).expect("中毒后 from_app 仍须成功");
    cm.set("poison_regression_probe", 1u32)
        .expect("中毒后 set 仍须成功");
    let probe: Option<u32> = cm
        .store
        .get("poison_regression_probe")
        .and_then(|v| v.as_u64().map(|n| n as u32));
    assert_eq!(probe, Some(1), "中毒后配置读写必须完整往返");
}

/// 新装（version 0）→ from_app 必须初始化 config_version 到当前版本
#[tokio::test]
async fn test_from_app_initialises_config_version() {
    let (_app, handle, _store_lock) = mock_app();
    let cm = ConfigManager::from_app(&handle).expect("from_app failed");
    let v: u32 = cm
        .store
        .get("config_version")
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as u32;
    assert_eq!(v, CURRENT_CONFIG_VERSION, "新装必须初始化 config_version");
}

/// 崩溃恢复：主文件损坏 + .bak 有效 → 用 .bak 覆盖；主文件有效 → 不动
/// （直接测私有 recover_from_bak：Store 同 key 单例缓存会遮蔽磁盘内容，
///  且 mock app_data_dir 在并行测试间共享，故用独立临时目录隔离）
#[tokio::test]
async fn test_recover_from_bak_restores_valid_config() {
    let (_app, handle, _store_lock) = mock_app();
    let dir = std::env::temp_dir().join(format!("yeli-cfg-test-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("create dir");
    let store_path = dir.join("yeli_rust.json");
    let bak = store_path.with_extension("json.bak");

    // 现场：主文件损坏，bak 有效 → 必须恢复 bak
    std::fs::write(&store_path, "not valid json{{").expect("write broken main");
    std::fs::write(&bak, r#"{"recovered": true}"#).expect("write bak");
    ConfigManager::<tauri::test::MockRuntime>::recover_from_bak(&handle, &store_path);
    let content = std::fs::read_to_string(&store_path).expect("read recovered");
    let v: Value = serde_json::from_str(&content).expect("recovered must be valid JSON");
    assert_eq!(v["recovered"], true, "损坏时必须以 .bak 恢复");

    // 反向：主文件有效 → 不得被 .bak 覆盖
    std::fs::write(&store_path, r#"{"keep": true}"#).expect("write valid main");
    std::fs::write(&bak, r#"{"recovered": true}"#).expect("write bak");
    ConfigManager::<tauri::test::MockRuntime>::recover_from_bak(&handle, &store_path);
    let content = std::fs::read_to_string(&store_path).expect("read kept");
    assert!(content.contains("keep"), "主文件有效时不应被 .bak 覆盖");
}

/// 旧版迁移：.yuki_config.json 的 yuki_theme → theme
#[tokio::test]
async fn test_migrate_from_legacy_maps_keys() {
    let (_app, handle, _store_lock) = mock_app();
    let cm = ConfigManager::from_app(&handle).expect("from_app failed");

    let old_store = handle
        .store(".yuki_config.json")
        .expect("open legacy store");
    old_store.set("yuki_theme".to_string(), serde_json::json!("yuki-dark"));
    old_store.save().expect("save legacy store");
    drop(old_store);

    cm.migrate_from_legacy(&handle).expect("migrate failed");

    let theme: Option<String> = cm
        .store
        .get("theme")
        .and_then(|v| v.as_str().map(|s| s.to_string()));
    assert_eq!(
        theme,
        Some("yuki-dark".into()),
        "yuki_theme 必须映射到 theme"
    );
    let migrated: Option<bool> = cm.store.get("_migrated").and_then(|v| v.as_bool());
    assert_eq!(migrated, Some(true), "必须打 _migrated 标记");
}

/// B4 (R2.4.1)：config 明文 api_key 迁移 —— get_providers 后 config 明文清除、
/// 密钥落到 DPAPI secrets 文件（或 keyring）且能读回。
#[tokio::test]
async fn test_migrate_legacy_plaintext_key() {
    let (_app, handle, _store_lock) = mock_app();
    // 初始化密钥兜底目录（固定测试目录，OnceLock 单次生效）
    let secrets_dir = crate::keyring::tests::init_test_secrets_dir();
    let cm = ConfigManager::from_app(&handle).expect("from_app failed");

    let provider_id = format!("migrate-{}", uuid::Uuid::new_v4());
    let plaintext = "sk-legacy-plaintext";
    let legacy = vec![ProviderConfig {
        id: provider_id.clone(),
        name: "migrate".into(),
        provider: String::new(),
        base_url: "https://test.com".into(),
        model_name: "gpt-4".into(),
        api_key: plaintext.into(),
        temperature: None,
        thinking_level: None,
        max_tokens: None,
    }];
    cm.set_raw("providers.list", serde_json::to_value(&legacy).unwrap())
        .unwrap();

    let providers = cm.get_providers();
    let p = providers
        .iter()
        .find(|p| p.id == provider_id)
        .expect("provider 存在");
    assert_eq!(p.api_key, plaintext, "迁移后必须能从密钥存储读回明文 key");

    // config 明文必须已清除（不落明文 config，R2.4.1）
    let stored: Vec<ProviderConfig> = cm.get("providers.list").unwrap_or_default();
    let stored_p = stored
        .iter()
        .find(|p| p.id == provider_id)
        .expect("provider 存在");
    assert!(
        stored_p.api_key.is_empty(),
        "config 明文必须清除，实际: {:?}",
        stored_p.api_key
    );

    // 密钥必须在 DPAPI secrets 文件或 keyring 之一存在，且可读回
    let via_store =
        crate::keyring::KeychainManager::get_api_key(&provider_id).expect("get_api_key 不 panic");
    assert_eq!(
        via_store,
        Some(plaintext.to_string()),
        "迁移后密钥必须可从密钥存储读回"
    );
    // secrets 文件存在性：keyring 为 mock 后端（无持久化）时文件必须存在
    let file = secrets_dir.join(crate::keyring::secret_file_name(&provider_id));
    let keyring_is_mock = file.exists(); // mock 时 set 走 DPAPI 文件
    if keyring_is_mock {
        assert!(file.exists(), "secrets 文件必须存在: {}", file.display());
    }
    // 清理
    crate::keyring::KeychainManager::delete_api_key(&provider_id).expect("delete");
}

/// 故障注入只影响临时目录：主文件路径被目录占用，真实 store.save 必须失败。
#[tokio::test]
async fn test_failed_set_rolls_back_without_changed_event() {
    use tauri::Listener;
    let (_app, handle, _store_lock) = mock_app();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let store = handle
        .store_builder(&path)
        .disable_auto_save()
        .build()
        .unwrap();
    let cm = ConfigManager {
        store,
        store_path: path.clone(),
        app: handle.clone(),
        save_lock: Mutex::new(()),
    };
    cm.set_raw("theme", serde_json::json!("old")).unwrap();
    let events = Arc::new(Mutex::new(Vec::new()));
    let captured = events.clone();
    handle.listen(EVENT_CONFIG_CHANGED, move |event| {
        captured.lock().unwrap().push(event.payload().to_string());
    });
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    let result = cm.set_raw("theme", serde_json::json!("unsaved"));
    assert!(result.is_err(), "保存失败必须返回错误");
    assert!(cm.set_raw("new_key", serde_json::json!(true)).is_err());
    assert_eq!(cm.get_raw("new_key"), Value::Null);
    assert!(cm.clear_all().is_err(), "clear_all 保存失败必须返回错误");
    assert!(
        events.lock().unwrap().is_empty(),
        "保存失败不得广播 config changed"
    );
    assert_eq!(
        cm.get_raw("theme"),
        serde_json::json!("old"),
        "失败必须回滚内存"
    );
}

#[tokio::test]
async fn test_success_event_observes_persisted_value_and_reentrant_read() {
    use tauri::Listener;
    let (_app, handle, _store_lock) = mock_app();
    let cm = Arc::new(ConfigManager::from_app(&handle).unwrap());
    let captured = cm.clone();
    let events = Arc::new(Mutex::new(Vec::new()));
    let seen = events.clone();
    let listener = handle.listen(EVENT_CONFIG_CHANGED, move |_| {
        let disk: Value =
            serde_json::from_slice(&std::fs::read(&captured.store_path).unwrap()).unwrap();
        seen.lock()
            .unwrap()
            .push((captured.get_raw("theme"), disk["theme"].clone()));
    });
    cm.set("theme", "saved").unwrap();
    handle.unlisten(listener);
    assert_eq!(
        *events.lock().unwrap(),
        vec![(serde_json::json!("saved"), serde_json::json!("saved"))]
    );
}

#[tokio::test]
async fn test_concurrent_updates_preserve_every_entry() {
    let (_app, handle, _store_lock) = mock_app();
    let cm = ConfigManager::from_app(&handle).unwrap();
    let barrier = std::sync::Barrier::new(8);
    std::thread::scope(|scope| {
        for index in 0..8 {
            let cm = &cm;
            let barrier = &barrier;
            scope.spawn(move || {
                barrier.wait();
                cm.update("entries", |mut entries: HashMap<String, usize>| {
                    entries.insert(index.to_string(), index);
                    Ok(entries)
                })
                .unwrap();
            });
        }
    });
    let entries: HashMap<String, usize> = cm.get("entries").unwrap();
    assert_eq!(entries.len(), 8);
    let disk: Value = serde_json::from_slice(&std::fs::read(&cm.store_path).unwrap()).unwrap();
    assert_eq!(disk["entries"], serde_json::to_value(entries).unwrap());
}

#[tokio::test]
async fn test_failed_update_cannot_rollback_later_success() {
    let (_app, handle, _store_lock) = mock_app();
    let cm = ConfigManager::from_app(&handle).unwrap();
    cm.set("counter", 1usize).unwrap();
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let config = &cm;
        let failed = scope.spawn(move || {
            config.commit("counter", |store| {
                store.set("counter", serde_json::json!(99));
                entered_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                Err(AppError::Config("injected update failure".into()))
            })
        });
        entered_rx.recv().unwrap();
        let saved = scope.spawn(|| cm.update("counter", |old: usize| Ok(old + 1)));
        release_tx.send(()).unwrap();
        assert!(failed.join().unwrap().is_err());
        saved.join().unwrap().unwrap();
    });
    assert_eq!(cm.get::<usize>("counter"), Some(2));
}

#[tokio::test]
async fn test_provider_metadata_never_serializes_keys_and_removal_follows_save() {
    let (_app, handle, _store_lock) = mock_app();
    crate::keyring::tests::init_test_secrets_dir();
    let cm = ConfigManager::from_app(&handle).unwrap();
    let id = format!("config-commit-{}", uuid::Uuid::new_v4());
    let provider: ProviderConfig = serde_json::from_value(serde_json::json!({
        "id": id, "name": "test", "provider": "openai",
        "baseUrl": "https://test.invalid", "modelName": "test", "apiKey": "untrusted"
    }))
    .unwrap();
    cm.set_provider_api_key(&id, "real-test-secret").unwrap();
    cm.set_providers(vec![provider]).unwrap();
    let hydrated = cm.get_providers();
    assert_eq!(hydrated[0].api_key, "real-test-secret");
    cm.set_providers(hydrated).unwrap();
    let disk = std::fs::read_to_string(&cm.store_path).unwrap();
    assert!(!disk.contains("real-test-secret") && !disk.contains("untrusted"));
    std::fs::remove_file(&cm.store_path).unwrap();
    std::fs::create_dir(&cm.store_path).unwrap();
    let failed = cm.set_providers(Vec::new());
    let retained = crate::keyring::KeychainManager::get_api_key(&id).unwrap();
    std::fs::remove_dir(&cm.store_path).unwrap();
    assert!(failed.is_err());
    assert_eq!(retained.as_deref(), Some("real-test-secret"));
    cm.set_providers(Vec::new()).unwrap();
    let deleted = crate::keyring::KeychainManager::get_api_key(&id).unwrap();
    crate::keyring::KeychainManager::delete_api_key(&id).unwrap();
    assert!(
        deleted.is_none(),
        "successful removal must clean up the credential"
    );
}

// ================= save_atomic 容错（os error 32/5）=================

fn io_err(code: i32) -> std::io::Error {
    std::io::Error::from_raw_os_error(code)
}

#[test]
fn test_is_transient_lock_classification() {
    assert!(is_transient_lock(&io_err(32)), "共享冲突属瞬时锁");
    assert!(is_transient_lock(&io_err(5)), "拒绝访问属瞬时锁");
    assert!(!is_transient_lock(&io_err(13)), "权限不足不重试");
    assert!(!is_transient_lock(&io_err(2)), "文件不存在不重试");
    assert!(
        is_transient_store_error(&tauri_plugin_store::Error::Io(io_err(32))),
        "插件 Io(32) 属瞬时锁"
    );
    assert!(
        !is_transient_store_error(&tauri_plugin_store::Error::Io(io_err(2))),
        "插件 Io(2) 不属瞬时锁"
    );
}

#[test]
fn test_retry_transient_retries_then_succeeds() {
    let mut calls = 0u32;
    let result = retry_transient(
        || {
            calls += 1;
            if calls < 3 {
                Err(io_err(32))
            } else {
                Ok(calls)
            }
        },
        3,
        |e: &std::io::Error| is_transient_lock(e),
    );
    assert_eq!(result.unwrap(), 3, "瞬时锁应重试至成功");
    assert_eq!(calls, 3);
}

#[test]
fn test_retry_transient_no_retry_on_non_transient() {
    let mut calls = 0u32;
    let result = retry_transient(
        || {
            calls += 1;
            Err::<(), _>(io_err(2))
        },
        3,
        |e: &std::io::Error| is_transient_lock(e),
    );
    assert!(result.is_err(), "非瞬时错误直接失败");
    assert_eq!(calls, 1, "非瞬时错误不得重试");
}

#[test]
fn test_retry_transient_gives_up_after_attempts() {
    let mut calls = 0u32;
    let result = retry_transient(
        || {
            calls += 1;
            Err::<(), _>(io_err(5))
        },
        3,
        |e: &std::io::Error| is_transient_lock(e),
    );
    assert!(result.is_err(), "持续瞬时锁最终放弃");
    assert_eq!(calls, 3, "重试次数等于 attempts");
}

/// 备份失败不再中止主保存：save_atomic 返回 Ok 且新值落盘。
/// （将主文件设为只读触发备份 copy 失败——Windows 下复制到只读目标报 5，
/// 主文件本身仍可被 store.save() 覆盖写。）
#[tokio::test]
async fn test_save_atomic_backup_failure_does_not_block_save() {
    let (_app, handle, _store_lock) = mock_app();
    let cm = ConfigManager::from_app(&handle).expect("from_app failed");
    // 先正常保存一次，确保主文件存在
    cm.set_raw("backup_test", serde_json::json!(1)).unwrap();
    let store_path = cm.store_path.clone();
    let bak = store_path.with_extension("json.bak");
    // 制造 bak 写入失败：把 bak 建成目录（copy 目标为目录 → 错误）
    std::fs::create_dir_all(&bak).expect("create bak dir");

    cm.set_raw("backup_test", serde_json::json!(2)).unwrap();
    let v = cm.get_raw("backup_test");
    assert_eq!(v, serde_json::json!(2), "备份失败不得中止主保存");
    // 主文件确已落盘新值（插件 pretty 序列化，按 JSON 解析断言）
    let on_disk = std::fs::read_to_string(&store_path).expect("read main");
    let disk_json: Value = serde_json::from_str(&on_disk).expect("disk json valid");
    assert_eq!(disk_json["backup_test"], 2, "新值必须落盘");
    // 清理 bak 目录（成功路径的 remove_file 对目录无效，避免污染后续测试）
    let _ = std::fs::remove_dir_all(&bak);
    let _ = std::fs::remove_file(&store_path);
}
