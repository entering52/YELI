//! send_sticker 单测（从 sticker.rs 拆出：file-size 棘轮，该文件不许破 800 行）。

use super::*;
use std::collections::HashSet;
use std::path::PathBuf;
use tauri::Manager;

fn stickers_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../public/stickers")
}

#[test]
fn manifest_loads_and_every_file_exists() {
    let cat = catalog();
    assert_eq!(cat.len(), 66, "清单应含 66 张表情");
    let mut ids = HashSet::new();
    for s in cat {
        assert!(ids.insert(&s.id), "id 重复: {}", s.id);
        assert!(
            CANONICAL_EMOTIONS.contains(&s.emotion.as_str()),
            "{} 的 emotion 非规范值: {}",
            s.id,
            s.emotion
        );
        assert!(
            !s.label.is_empty() && !s.tags.is_empty(),
            "{} 缺 label/tags",
            s.id
        );
        assert!(
            s.file.is_ascii() && !s.file.contains(['/', '\\']),
            "{} 文件名须 ASCII 且无路径分隔符",
            s.id
        );
        assert!(
            stickers_dir().join(&s.file).is_file(),
            "{} 的文件缺失: {}",
            s.id,
            s.file
        );
    }
    // 8 个情绪都至少有一张，否则 emotion 检索会落空
    for e in CANONICAL_EMOTIONS {
        assert!(cat.iter().any(|s| s.emotion == e), "情绪 {e} 无表情");
    }
}

#[test]
fn resolve_by_id_accepts_bare_number_and_case() {
    assert_eq!(
        resolve(Some("s17"), None, None, 0).unwrap().label,
        "让我想想"
    );
    assert_eq!(resolve(Some("17"), None, None, 0).unwrap().id, "s17");
    assert_eq!(resolve(Some(" S17 "), None, None, 0).unwrap().id, "s17");
}

#[test]
fn unknown_id_is_clear_error_not_fallback() {
    let e = resolve(Some("s999"), Some("happy"), None, 0).unwrap_err();
    assert!(
        e.contains("未知表情 id") && e.contains("s999") && e.contains("list"),
        "{e}"
    );
}

#[test]
fn resolve_by_emotion_returns_that_emotion_and_rotates() {
    let a = resolve(None, Some("sad"), None, 0).unwrap();
    assert_eq!(a.emotion, "sad");
    let sads: HashSet<_> = (0..10)
        .map(|p| resolve(None, Some("sad"), None, p).unwrap().id.clone())
        .collect();
    assert!(sads.len() > 1, "同情绪应能轮换");
}

#[test]
fn resolve_by_query_prefers_label_then_tag() {
    assert_eq!(resolve(None, None, Some("晚安"), 0).unwrap().label, "晚安");
    // 标签命中
    assert_eq!(resolve(None, None, Some("奶茶"), 0).unwrap().id, "s62");
    // 重复标签（两张晚安）pick 轮换覆盖两张
    let ids: HashSet<_> = (0..2)
        .map(|p| resolve(None, None, Some("晚安"), p).unwrap().id.clone())
        .collect();
    assert_eq!(ids.len(), 2);
    // query 强于 emotion
    assert_eq!(
        resolve(None, Some("happy"), Some("晚安"), 0).unwrap().label,
        "晚安"
    );
}

#[test]
fn bad_inputs_are_errors() {
    assert!(resolve(None, None, None, 0).is_err());
    assert!(resolve(None, Some("furious"), None, 0)
        .unwrap_err()
        .contains("emotion"));
    assert!(resolve(None, None, Some("zzzz不存在"), 0)
        .unwrap_err()
        .contains("没有匹配"));
}

#[test]
fn list_is_compact_and_filterable() {
    let all = list_compact(None);
    assert!(all.contains("s17:让我想想"));
    assert_eq!(all.split(' ').count(), 66);
    let sleepy = list_compact(Some("sleepy"));
    assert!(sleepy.contains("s45:晚安") && !sleepy.contains("s17:"));
}

fn mock_app() -> (
    tauri::App<tauri::test::MockRuntime>,
    tauri::AppHandle<tauri::test::MockRuntime>,
    crate::config::TestStoreGuard,
) {
    let _store_lock = crate::config::test_store_lock();
    let app = tauri::test::mock_builder()
        .plugin(tauri_plugin_store::Builder::new().build())
        .build(crate::test_support::isolated_mock_context())
        .expect("mock app build failed");
    let handle = app.handle().clone();
    // 与 chat_history 测试同理：Connection::open 不建父目录，缺 data/ 时表情落库静默失败
    let data_dir = tauri::Manager::path(&handle)
        .app_data_dir()
        .expect("app_data_dir");
    std::fs::create_dir_all(data_dir.join("data")).expect("create data dir");
    handle.manage(
        crate::config::ConfigManager::from_app(&handle)
            .expect("ConfigManager::from_app under mock runtime"),
    );
    use tauri_plugin_store::StoreExt;
    let store = handle.store("yeli_rust.json").expect("open store");
    store.clear();
    store.save().expect("save cleared store");
    handle.manage(crate::im::manager::ImManager::new(handle.clone()));
    (app, handle, _store_lock)
}

#[tokio::test]
async fn tool_entry_list_chat_im_and_arg_errors() {
    let (_app, handle, _lock) = mock_app();
    let l = execute_send_sticker_tool(&handle, r#"{"list":true}"#, "sess1", None)
        .await
        .unwrap();
    assert!(l.contains("s17:让我想想"));
    // chat：结构化注入（事件 + 落库），不再返回让模型照抄的 markdown
    let c = execute_send_sticker_tool(&handle, r#"{"id":"s17","channel":"chat"}"#, "sess1", None)
        .await
        .unwrap();
    assert!(c.contains("s17") && !c.contains("!["), "{c}");
    // im：未绑定 owner 时明确拒绝
    let im = execute_send_sticker_tool(&handle, r#"{"id":"s17","channel":"im"}"#, "sess1", None)
        .await
        .unwrap_err();
    assert!(im.contains("owner"), "{im}");
    assert!(
        execute_send_sticker_tool(&handle, r#"{"id":"nope","channel":"chat"}"#, "sess1", None)
            .await
            .unwrap_err()
            .contains("未知表情")
    );
    assert!(
        execute_send_sticker_tool(&handle, r#"{"channel":"tv","id":"s17"}"#, "sess1", None)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn chat_channel_emits_event_scoped_to_session() {
    use tauri::{Listener, Manager};
    let (app, handle, _lock) = mock_app();
    let (tx, rx) = std::sync::mpsc::channel::<serde_json::Value>();
    let _l = app.listen(crate::events::EVENT_STICKER_CHAT, move |ev| {
        let p: serde_json::Value = serde_json::from_str(ev.payload()).expect("payload JSON");
        let _ = tx.send(p);
    });
    execute_send_sticker_tool(
        &handle,
        r#"{"id":"s17","channel":"chat"}"#,
        "sess-A",
        Some(("turn-A", "call-17")),
    )
    .await
    .unwrap();
    let p = rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("应收到 sticker://chat");
    assert_eq!(p["sessionId"].as_str(), Some("sess-A"));
    assert_eq!(p["label"].as_str(), Some("让我想想"));
    assert_eq!(p["url"].as_str(), Some("/stickers/s17.png"));
    assert_eq!(p["userAdded"].as_bool(), Some(false));
    assert_eq!(
        p["placement"],
        serde_json::json!({ "turnId": "turn-A", "afterToolId": "call-17" })
    );
    let db_path = handle
        .path()
        .app_data_dir()
        .unwrap()
        .join("data")
        .join("yeli.db");
    let conn = rusqlite::Connection::open(db_path).unwrap();
    let (parts, turn_id, meta): (String, String, String) = conn
        .query_row(
            "SELECT parts, turn_id, meta FROM chat_history WHERE session_id = 'sess-A'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    let parts: serde_json::Value = serde_json::from_str(&parts).unwrap();
    assert_eq!(parts[0]["sticker"]["placement"], p["placement"]);
    assert_eq!(turn_id, "turn-A");
    let meta: serde_json::Value = serde_json::from_str(&meta).unwrap();
    assert_eq!(meta["placement"], p["placement"]);
}

#[tokio::test]
async fn im_channel_sends_base64_media_via_qq() {
    let (_app, handle, _lock) = mock_app();
    handle
        .state::<crate::config::ConfigManager<tauri::test::MockRuntime>>()
        .set("im.qq.ownerOpenId", "owner_1".to_string())
        .unwrap();
    let stub = std::sync::Arc::new(crate::im::test_doubles::StubAdapter::new("qq", "QQ"));
    handle
        .state::<crate::im::manager::ImManager<tauri::test::MockRuntime>>()
        .registry()
        .register_adapter(stub.clone());
    let ok = execute_send_sticker_tool(&handle, r#"{"id":"s17","channel":"im"}"#, "sess1", None)
        .await
        .expect("发送应成功");
    assert!(ok.contains("QQ"), "{ok}");
    let sent = stub.sent.lock().clone();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].channel, "qq");
    assert_eq!(sent[0].external_user_id, "owner_1");
    assert!(sent[0].text.is_none(), "表情消息不应带文本");
    let media = sent[0].media.as_ref().expect("应带媒体载荷");
    assert_eq!(media.file_name, "s17.png");
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    let bytes = STANDARD.decode(&media.data_base64).expect("合法 base64");
    assert!(!bytes.is_empty());
}

#[tokio::test]
async fn im_channel_without_ready_qq_reports_failure() {
    let (_app, handle, _lock) = mock_app();
    handle
        .state::<crate::config::ConfigManager<tauri::test::MockRuntime>>()
        .set("im.qq.ownerOpenId", "owner_1".to_string())
        .unwrap();
    let err = execute_send_sticker_tool(&handle, r#"{"id":"s17","channel":"im"}"#, "sess1", None)
        .await
        .unwrap_err();
    assert!(err.contains("未启动"), "{err}");
}

#[test]
fn builtin_bytes_embedded() {
    let (name, bytes) = BUILTIN_STICKER_BYTES
        .iter()
        .find(|(f, _)| *f == "s17.png")
        .expect("s17.png 应在嵌入表");
    assert_eq!(*name, "s17.png");
    assert!(bytes.len() > 100, "嵌入字节应非空");
}

#[test]
fn user_catalog_scans_dir_and_overrides_builtin() {
    let dir = tempfile::tempdir().unwrap();
    // 无元数据的新表情：自动入录，缺省 label=文件名、emotion=neutral
    std::fs::write(dir.path().join("custom.png"), b"png").unwrap();
    // 与内置同 id：用户覆盖内置
    std::fs::write(dir.path().join("s17.png"), b"png").unwrap();
    // 带元数据的表情 + 非图片文件（应忽略）
    std::fs::write(dir.path().join("cheer.gif"), b"gif").unwrap();
    std::fs::write(dir.path().join("notes.txt"), b"x").unwrap();
    std::fs::write(
        dir.path().join("stickers.json"),
        r#"[{"id":"whatever","file":"cheer.gif","label":"加油鸭","tags":["加油"],"emotion":"happy"}]"#,
    )
    .unwrap();

    let user = load_user_catalog(dir.path());
    assert_eq!(user.len(), 3, "txt 文件不应入录: {user:?}");
    let custom = user.iter().find(|s| s.id == "custom").unwrap();
    assert!(custom.user_added && custom.emotion == "neutral" && custom.label == "custom");
    let cheer = user.iter().find(|s| s.id == "cheer").unwrap();
    assert_eq!(cheer.label, "加油鸭");
    assert_eq!(cheer.emotion, "happy");
    assert!(cheer.user_added);

    let mut cat = catalog().to_vec();
    merge_user(&mut cat, user);
    assert_eq!(cat.len(), 66 + 2, "custom/cheer 新增、s17 覆盖不增数");
    let s17 = resolve_in(&cat, Some("s17"), None, None, 0).unwrap();
    assert!(s17.user_added, "同 id 用户表情应覆盖内置");
    assert!(resolve_in(&cat, Some("custom"), None, None, 0).is_ok());
    // 用户表情的 query 检索（元数据标签命中）
    assert_eq!(
        resolve_in(&cat, None, None, Some("加油鸭"), 0).unwrap().id,
        "cheer"
    );
}

// ── 缺省 channel 按上下文自动推导（2026-12-08）───────────────────────────────────────────

type Events = std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>>;

fn collect_events(app: &tauri::App<tauri::test::MockRuntime>, event: &str) -> Events {
    use tauri::Listener;
    let got: Events = Events::default();
    let g = got.clone();
    app.listen_any(event, move |e| {
        if let Ok(v) = serde_json::from_str(e.payload()) {
            g.lock().unwrap().push(v);
        }
    });
    got
}

async fn settle() {
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
}

/// 绑定 QQ owner + 注册桩适配器，返回桩（查看实际发送的消息）
fn bind_stub_qq(
    handle: &tauri::AppHandle<tauri::test::MockRuntime>,
) -> std::sync::Arc<crate::im::test_doubles::StubAdapter> {
    handle
        .state::<crate::config::ConfigManager<tauri::test::MockRuntime>>()
        .set("im.qq.ownerOpenId", "owner_1".to_string())
        .unwrap();
    let stub = std::sync::Arc::new(crate::im::test_doubles::StubAdapter::new("qq", "QQ"));
    handle
        .state::<crate::im::manager::ImManager<tauri::test::MockRuntime>>()
        .registry()
        .register_adapter(stub.clone());
    stub
}

#[test]
fn default_channel_prefers_im_then_visible_chat_room_then_float() {
    // IM 会话：无论聊天室是否可见都走 im
    for sid in ["im-owner", "im-qq-abc", "im-wechat-x"] {
        assert_eq!(default_channel(sid, false), "im", "{sid}");
        assert_eq!(default_channel(sid, true), "im", "{sid}");
    }
    // 非 IM 会话：聊天室可见 → chat，否则 float
    for sid in ["sess1", "hub-main", "", "imx", "my-im-owner"] {
        assert_eq!(default_channel(sid, true), "chat", "{sid:?}");
        assert_eq!(default_channel(sid, false), "float", "{sid:?}");
    }
}

#[tokio::test]
async fn im_owner_session_without_channel_routes_to_im() {
    let (app, handle, _lock) = mock_app();
    let stub = bind_stub_qq(&handle);
    let floats = collect_events(&app, crate::events::EVENT_FLOAT_SHOW);
    let chats = collect_events(&app, crate::events::EVENT_STICKER_CHAT);

    let ok = execute_send_sticker_tool(&handle, r#"{"id":"s17"}"#, "im-owner", None)
        .await
        .expect("IM 会话未传 channel 应自动走 im");
    assert!(ok.contains("QQ"), "{ok}");
    let sent = stub.sent.lock().clone();
    assert_eq!(sent.len(), 1, "应经 QQ 发出一张");
    assert_eq!(sent[0].external_user_id, "owner_1");
    assert_eq!(sent[0].media.as_ref().unwrap().file_name, "s17.png");
    settle().await;
    assert!(floats.lock().unwrap().is_empty(), "不得再弹屏幕浮窗");
    assert!(chats.lock().unwrap().is_empty(), "不得插聊天气泡");
}

/// 未绑定 owner 时同样走 im 路径（报 owner 错误），而不是静默改道到浮窗/气泡。
#[tokio::test]
async fn im_session_without_bound_owner_still_takes_the_im_path() {
    let (app, handle, _lock) = mock_app();
    let floats = collect_events(&app, crate::events::EVENT_FLOAT_SHOW);
    let chats = collect_events(&app, crate::events::EVENT_STICKER_CHAT);
    let err = execute_send_sticker_tool(&handle, r#"{"id":"s17"}"#, "im-qq-1", None)
        .await
        .unwrap_err();
    assert!(err.contains("owner"), "{err}");
    settle().await;
    assert!(floats.lock().unwrap().is_empty());
    assert!(chats.lock().unwrap().is_empty());
}

#[tokio::test]
async fn normal_session_without_visible_chat_room_defaults_to_float() {
    let (app, handle, _lock) = mock_app();
    let _live = crate::session_loop::perception::blockers::pin_detect_live(
        crate::session_loop::perception::blockers::HardState::default,
    );
    crate::ai_chat::tools::float_window::reset_float_state_for_test();
    assert!(
        handle.get_webview_window("chat-room").is_none(),
        "前提：没有聊天室窗口"
    );
    let floats = collect_events(&app, crate::events::EVENT_FLOAT_SHOW);
    let chats = collect_events(&app, crate::events::EVENT_STICKER_CHAT);

    let r = execute_send_sticker_tool(&handle, r#"{"id":"s17"}"#, "sess1", None)
        .await
        .expect("普通会话、无聊天室时应走 float");
    assert!(!r.contains("聊天气泡"), "{r}");
    settle().await;
    let fl = floats.lock().unwrap();
    assert_eq!(fl.len(), 1, "{fl:?}");
    assert_eq!(fl[0]["style"], "sticker");
    assert_eq!(fl[0]["image"], "/stickers/s17.png");
    assert!(chats.lock().unwrap().is_empty(), "float 不得落到 chat 通道");
}

#[tokio::test]
async fn visible_chat_room_without_channel_inserts_chat_bubble() {
    let (app, handle, _lock) = mock_app();
    tauri::WebviewWindowBuilder::new(
        &handle,
        "chat-room",
        tauri::WebviewUrl::App("index.html".into()),
    )
    .build()
    .expect("mock chat-room window");
    let floats = collect_events(&app, crate::events::EVENT_FLOAT_SHOW);
    let chats = collect_events(&app, crate::events::EVENT_STICKER_CHAT);

    let r = execute_send_sticker_tool(&handle, r#"{"id":"s17"}"#, "sess1", None)
        .await
        .expect("聊天室可见时应走 chat");
    assert!(r.contains("聊天气泡"), "{r}");
    settle().await;
    assert_eq!(chats.lock().unwrap().len(), 1);
    assert!(floats.lock().unwrap().is_empty(), "chat 不得再弹浮窗");
}

#[tokio::test]
async fn explicit_channel_beats_auto_inference() {
    let (app, handle, _lock) = mock_app();
    let stub = bind_stub_qq(&handle);
    let floats = collect_events(&app, crate::events::EVENT_FLOAT_SHOW);

    // IM 会话 + 显式 chat：严格走 chat，不往 QQ 发
    let r = execute_send_sticker_tool(
        &handle,
        r#"{"id":"s17","channel":"chat"}"#,
        "im-owner",
        None,
    )
    .await
    .expect("显式 chat");
    assert!(r.contains("聊天气泡"), "{r}");
    assert!(stub.sent.lock().is_empty(), "显式 chat 不得走 im");

    // 普通会话 + 显式 im：严格走 im（跨端指定），不因为不是 IM 会话而改道
    let ok = execute_send_sticker_tool(&handle, r#"{"id":"s17","channel":"im"}"#, "sess1", None)
        .await
        .expect("显式 im");
    assert!(ok.contains("QQ"), "{ok}");
    assert_eq!(stub.sent.lock().len(), 1);
    settle().await;
    assert!(floats.lock().unwrap().is_empty());

    // 非法显式值仍然报错，不被自动推导吃掉
    assert!(
        execute_send_sticker_tool(&handle, r#"{"id":"s17","channel":"tv"}"#, "im-owner", None)
            .await
            .is_err()
    );
}
