//! rpc 测试 · chat（自原 `rpc.rs` 内联 `mod tests` 迁出，测试体逐字未改）。

use super::{store_guard, StoreGuard};
use crate::rpc::{rpc_handler_impl, FrontendCmd};
use serde_json::Value;
use tauri::Manager;

// ---------- SessionLoop 交接（自 yeli-core session_loop/mod.rs 测试迁入，2026-08-24
// 骨架对齐：rpc_handler_impl/FrontendCmd 属 app 壳，交接测试随 IPC 分发层落位）----------

use crate::ai_chat::tools::todo::TodoStore;
use crate::ai_chat::types::ChatMessage;
use crate::runtime::app_server::RuntimeState;

fn mock_request(request_id: &str) -> crate::ai_chat::types::ChatRequest {
    crate::ai_chat::types::ChatRequest {
        session_id: "s1".into(),
        messages: vec![ChatMessage {
            role: "user".into(),
            content: "hello".into(),
        }],
        system_prompt: String::new(),
        provider: crate::ai_chat::types::ProviderConfig {
            id: "p1".into(),
            name: "p1".into(),
            provider: "openai".into(),
            base_url: "http://127.0.0.1:1".into(),
            model_name: "m".into(),
            api_key: String::new(),
            temperature: None,
            thinking_level: None,
            max_tokens: None,
        },
        tools: vec![],
        workspace_path: String::new(),
        temperature: None,
        round: 0,
        request_id: request_id.into(),
        turn_kind: crate::ai_chat::types::TurnKind::Normal,
        tools_curated: false,
        agent_mode: Default::default(),
        subject: String::new(),
    }
}

/// mock app：ConfigManager + TodoStore + RuntimeState（tempdir store root）。
/// 返回 (app, handle, store_lock)。线程由 StartChatStream 惰性建立。
async fn mock_app_with_runtime() -> (
    tauri::App<tauri::test::MockRuntime>,
    tauri::AppHandle<tauri::test::MockRuntime>,
    StoreGuard,
) {
    let _store_lock = store_guard();
    // 隔离 app_data 目录（同 `mock_app`：裸 mock_context 的 identifier 为空串 →
    // app_data_dir() = Roaming 根 → yeli_rust.json 等写进用户 profile）
    let app = tauri::test::mock_builder()
        .plugin(tauri_plugin_store::Builder::new().build())
        .build(crate::test_support::isolated_mock_context())
        .expect("mock app build failed");
    let handle = app.handle().clone();
    let cm = crate::config::ConfigManager::from_app(&handle)
        .expect("ConfigManager::from_app under mock runtime");
    // 每个 mock app 独占 app_data 目录 → store 天然为空；此处清空仅作幂等兜底
    use tauri_plugin_store::StoreExt;
    let store = handle.store("yeli_rust.json").expect("open store");
    store.clear();
    store.save().expect("save cleared store");
    handle.manage(cm);
    handle.manage(TodoStore::new());
    handle.manage(crate::session_loop::types::TurnTimerRegistry::default());
    handle.manage(crate::session_loop::types::TurnCancelRegistry::default());
    let dir = std::env::temp_dir().join(format!("yeli-rpc-{}", uuid::Uuid::new_v4()));
    let rt = RuntimeState::init_with_root(&handle, dir)
        .await
        .expect("RuntimeState::init_with_root");
    handle.manage(rt);
    (app, handle, _store_lock)
}

/// 大爆炸重构契约：StartChatStream → RuntimeState.submit_user_message：
/// 返回 task_id（= request_id）+ 会话线程惰性建立（manager 1 线程）。
#[tokio::test]
async fn test_start_chat_stream_submits_turn_to_runtime() {
    let (_app, handle, _store_lock) = mock_app_with_runtime().await;

    let request = mock_request("req-1");
    let r = rpc_handler_impl::<tauri::test::MockRuntime>(
        handle.clone(),
        FrontendCmd::StartChatStream { request },
    )
    .await
    .expect("提交路径不应失败");

    assert_eq!(
        r,
        Value::String("req-1".into()),
        "返回 task_id = request_id"
    );

    let rt = handle.state::<RuntimeState>();
    let threads = rt.inner().manager().list_thread_ids().await;
    assert_eq!(threads.len(), 1, "会话线程惰性建立: {threads:?}");
}

/// 同会话第二条消息复用同一线程（ensure 幂等——不重复建线程）。
#[tokio::test]
async fn test_start_chat_stream_reuses_session_thread() {
    let (_app, handle, _store_lock) = mock_app_with_runtime().await;

    let r1 = rpc_handler_impl::<tauri::test::MockRuntime>(
        handle.clone(),
        FrontendCmd::StartChatStream {
            request: mock_request("req-1"),
        },
    )
    .await
    .expect("第一条提交");
    assert_eq!(r1, Value::String("req-1".into()));

    let r2 = rpc_handler_impl::<tauri::test::MockRuntime>(
        handle.clone(),
        FrontendCmd::StartChatStream {
            request: mock_request("req-2"),
        },
    )
    .await
    .expect("第二条提交");
    assert_eq!(r2, Value::String("req-2".into()));

    let rt = handle.state::<RuntimeState>();
    let threads = rt.inner().manager().list_thread_ids().await;
    assert_eq!(threads.len(), 1, "同会话复用线程: {threads:?}");
}

/// CancelChatStream 无 RuntimeState 线程时幂等空操作（不 panic、返回 Null）。
#[tokio::test]
async fn test_cancel_chat_stream_noop_without_threads() {
    let (_app, handle, _store_lock) = mock_app_with_runtime().await;

    let r = rpc_handler_impl::<tauri::test::MockRuntime>(
        handle,
        FrontendCmd::CancelChatStream {
            task_id: "no-such".into(),
        },
    )
    .await
    .expect("cancel 不应失败");
    assert_eq!(r, Value::Null);
}

/// CancelChatStream 在回合提交后调用——interrupt 无害（未找到 = 空操作）。
#[tokio::test]
async fn test_cancel_chat_stream_after_submit_is_safe() {
    let (_app, handle, _store_lock) = mock_app_with_runtime().await;

    let r1 = rpc_handler_impl::<tauri::test::MockRuntime>(
        handle.clone(),
        FrontendCmd::StartChatStream {
            request: mock_request("req-1"),
        },
    )
    .await
    .expect("提交");
    assert_eq!(r1, Value::String("req-1".into()));

    let r2 = rpc_handler_impl::<tauri::test::MockRuntime>(
        handle,
        FrontendCmd::CancelChatStream {
            task_id: "req-1".into(),
        },
    )
    .await
    .expect("取消已提交回合不应失败");
    assert_eq!(r2, Value::Null);
}
