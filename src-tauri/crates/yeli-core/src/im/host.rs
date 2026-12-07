//! router / pairing 的 Tauri 宿主适配（生产实现）。
//!
//! - [`TauriEventSink`]：`ImEventSink` → `AppHandle::emit`（失败只留痕，不影响主流程）；
//! - [`TauriRouterHost`]：`RouterHost` → ConfigManager / chat_history / anima / RuntimeState /
//!   Tauri 事件总线。router 本体不依赖 Tauri，所有宿主耦合收在这一个文件里。

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;
use tauri::{Emitter, Listener, Manager};

use super::registry::AdapterRegistry;
use super::router::{RouterHost, TurnCompletedHandler, Unlisten, DEFAULT_RATE_LIMIT_PER_MINUTE};
use super::types::{ImChannelAdapter, ImEventSink};
use crate::config::ConfigManager;
use crate::events::{TurnCompletedPayload, EVENT_TURN_COMPLETED};

/// 配置键（与设置页 / 前端一致，勿改名）。
const KEY_RATE_LIMIT: &str = "im.rateLimitPerMinute";
const KEY_PLAIN_TEXT: &str = "im.plainTextReply";

pub struct TauriEventSink<R: tauri::Runtime> {
    app: tauri::AppHandle<R>,
}

impl<R: tauri::Runtime> TauriEventSink<R> {
    pub fn new(app: tauri::AppHandle<R>) -> Self {
        Self { app }
    }
}

impl<R: tauri::Runtime> ImEventSink for TauriEventSink<R> {
    fn emit(&self, event: &str, payload: Value) {
        if let Err(e) = self.app.emit(event, payload) {
            tracing::warn!("emit {event} 失败: {e}");
        }
    }
}

pub struct TauriRouterHost<R: tauri::Runtime> {
    app: tauri::AppHandle<R>,
    registry: Arc<AdapterRegistry>,
}

impl<R: tauri::Runtime> TauriRouterHost<R> {
    pub fn new(app: tauri::AppHandle<R>, registry: Arc<AdapterRegistry>) -> Self {
        Self { app, registry }
    }

    fn config(&self) -> Option<tauri::State<'_, ConfigManager<R>>> {
        self.app.try_state::<ConfigManager<R>>()
    }
}

#[async_trait]
impl<R: tauri::Runtime> RouterHost for TauriRouterHost<R> {
    fn adapter(&self, channel: &str) -> Option<Arc<dyn ImChannelAdapter>> {
        self.registry.adapter(channel)
    }

    fn rate_limit_per_minute(&self) -> usize {
        self.config()
            .and_then(|cm| cm.get::<u64>(KEY_RATE_LIMIT))
            .map_or(DEFAULT_RATE_LIMIT_PER_MINUTE, |n| {
                usize::try_from(n).unwrap_or(DEFAULT_RATE_LIMIT_PER_MINUTE)
            })
    }

    fn plain_text_reply(&self) -> bool {
        self.config()
            .and_then(|cm| cm.get::<bool>(KEY_PLAIN_TEXT))
            .unwrap_or(true)
    }

    fn now_ms(&self) -> i64 {
        crate::runtime::history::now_ms()
    }

    async fn has_active_provider(&self) -> bool {
        self.config().is_some_and(|cm| {
            cm.get_active_provider_id()
                .is_some_and(|id| cm.get_provider_by_id(&id).is_some())
        })
    }

    async fn record_owner_interaction(&self) -> Result<(), String> {
        // 单用户口径：一律记到 owner 单一关系账户（subject = "local:owner"）；
        // 不传 user_name，避免每次 IM 交互覆盖用户在关系卡片里设置的昵称。
        crate::anima::relations::anima_relation_interact(
            self.app.clone(),
            "local".to_string(),
            "owner".to_string(),
            None,
        )
        .await
        .map(|_| ())
        .map_err(|e| format!("{e:?}"))
    }

    async fn insert_user_message(&self, session_id: &str, text: &str) -> Result<(), String> {
        let session_id = session_id.to_string();
        let text = text.to_string();
        crate::chat_history::with_frontend_db(&self.app, move |conn| {
            crate::chat_history::insert_message(
                conn,
                &crate::chat_history::NewChatMessage {
                    role: "user",
                    content: &text,
                    session_id: &session_id,
                    source: "im",
                    tool_entries: None,
                    parts: None,
                    turn_id: None,
                },
            )
            .map(|_| ())
        })
        .await
    }

    async fn push_im_message(
        &self,
        session_id: &str,
        user_id: &str,
        text: &str,
    ) -> Result<String, String> {
        if text.trim().is_empty() {
            return Err("IM 消息内容为空".into());
        }
        let runtime = self
            .app
            .try_state::<crate::runtime::app_server::RuntimeState>()
            .ok_or_else(|| "运行时未初始化".to_string())?;
        runtime
            .inner()
            .push_im_message(&self.app, session_id, user_id, text)
            .await
    }

    fn listen_turn_completed(&self, handler: TurnCompletedHandler) -> Result<Unlisten, String> {
        let id = self.app.listen(
            EVENT_TURN_COMPLETED,
            move |event| match serde_json::from_str::<TurnCompletedPayload>(event.payload()) {
                Ok(p) => handler(p),
                Err(e) => tracing::warn!("turn://completed 载荷解析失败: {e}"),
            },
        );
        let app = self.app.clone();
        Ok(Box::new(move || app.unlisten(id)))
    }

    fn emit(&self, event: &str, payload: Value) {
        if let Err(e) = self.app.emit(event, payload) {
            tracing::warn!("emit {event} 失败: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::im::router::OWNER_SESSION_ID;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tauri::test::MockRuntime;

    type Mock = MockRuntime;

    fn mock_app() -> (
        tauri::App<Mock>,
        tauri::AppHandle<Mock>,
        crate::config::TestStoreGuard,
    ) {
        let lock = crate::config::test_store_lock();
        let app = tauri::test::mock_builder()
            .plugin(tauri_plugin_store::Builder::new().build())
            .build(crate::test_support::isolated_mock_context())
            .expect("mock app build failed");
        let handle = app.handle().clone();
        handle.manage(
            ConfigManager::from_app(&handle).expect("ConfigManager::from_app under mock runtime"),
        );
        use tauri_plugin_store::StoreExt;
        let store = handle.store("yeli_rust.json").expect("open store");
        store.clear();
        store.save().expect("save cleared store");
        (app, handle, lock)
    }

    fn host(handle: &tauri::AppHandle<Mock>) -> TauriRouterHost<Mock> {
        TauriRouterHost::new(handle.clone(), Arc::new(AdapterRegistry::new()))
    }

    #[test]
    fn config_defaults_match_the_frontend_contract() {
        let (_app, handle, _lock) = mock_app();
        let h = host(&handle);
        assert_eq!(
            h.rate_limit_per_minute(),
            10,
            "im.rateLimitPerMinute 缺省 10"
        );
        assert!(h.plain_text_reply(), "im.plainTextReply 缺省 true");
    }

    #[test]
    fn config_overrides_are_honoured() {
        let (_app, handle, _lock) = mock_app();
        let cm = handle.state::<ConfigManager<Mock>>();
        cm.set(KEY_RATE_LIMIT, 3u64).expect("set rate");
        cm.set(KEY_PLAIN_TEXT, false).expect("set plain");
        let h = host(&handle);
        assert_eq!(h.rate_limit_per_minute(), 3);
        assert!(!h.plain_text_reply());
    }

    #[tokio::test]
    async fn no_active_provider_by_default() {
        let (_app, handle, _lock) = mock_app();
        assert!(!host(&handle).has_active_provider().await);
    }

    #[tokio::test]
    async fn push_without_runtime_state_fails_cleanly_and_blank_is_rejected() {
        let (_app, handle, _lock) = mock_app();
        let h = host(&handle);
        let err = h
            .push_im_message(OWNER_SESSION_ID, "u", "hi")
            .await
            .expect_err("RuntimeState 未 manage 应报错");
        assert!(err.contains("运行时未初始化"), "{err}");
        let err = h
            .push_im_message(OWNER_SESSION_ID, "u", "   ")
            .await
            .expect_err("空白内容应拒绝");
        assert!(err.contains("为空"), "{err}");
    }

    #[tokio::test]
    async fn user_message_lands_in_chat_history_with_im_source() {
        let (_app, handle, _lock) = mock_app();
        let h = host(&handle);
        h.insert_user_message(OWNER_SESSION_ID, "你好，来自 IM")
            .await
            .expect("insert");
        let rows = crate::chat_history::with_frontend_db(&handle, |conn| {
            crate::chat_history::fetch_history(conn, OWNER_SESSION_ID, 10)
        })
        .await
        .expect("fetch");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].role.as_deref(), Some("user"));
        assert_eq!(rows[0].content.as_deref(), Some("你好，来自 IM"));
        assert_eq!(rows[0].source.as_deref(), Some("im"));
    }

    #[test]
    fn turn_completed_listener_receives_payload_and_unlisten_stops_it() {
        let (_app, handle, _lock) = mock_app();
        let h = host(&handle);
        let hits = Arc::new(AtomicUsize::new(0));
        let hits2 = hits.clone();
        let unlisten = h
            .listen_turn_completed(Arc::new(move |p| {
                if p.session_id == "im-owner" && p.reply_text == "hello" {
                    hits2.fetch_add(1, Ordering::SeqCst);
                }
            }))
            .expect("listen");
        let payload = serde_json::json!({
            "turnId": "t1", "sessionId": "im-owner", "replyText": "hello", "source": "im",
        });
        handle
            .emit(EVENT_TURN_COMPLETED, payload.clone())
            .expect("emit");
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        unlisten();
        handle.emit(EVENT_TURN_COMPLETED, payload).expect("emit");
        assert_eq!(hits.load(Ordering::SeqCst), 1, "退订后不再收到");
    }

    #[test]
    fn event_sink_and_host_emit_reach_listeners() {
        let (_app, handle, _lock) = mock_app();
        let got = Arc::new(AtomicUsize::new(0));
        let g2 = got.clone();
        let payload = serde_json::json!({
            "turnId": "t1", "sessionId": "im-owner", "replyText": "ok", "source": "im",
        });
        handle.listen(EVENT_TURN_COMPLETED, move |_| {
            g2.fetch_add(1, Ordering::SeqCst);
        });
        TauriEventSink::new(handle.clone()).emit(EVENT_TURN_COMPLETED, payload.clone());
        host(&handle).emit(EVENT_TURN_COMPLETED, payload);
        assert_eq!(got.load(Ordering::SeqCst), 2);
    }
}
