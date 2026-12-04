// Session 监听生命周期：注册时生效，随 submission_loop future Drop 释放。
// AppHandle 保留在泛型守卫中，Session 本身不引入运行时泛型。
use super::{Session, UNCLAIMED_TEXT_MAX_CHARS};
use crate::ai_chat::types::{StreamEventEnvelope, YeliStreamEvent};
use crate::events::EVENT_STREAM;
use crate::session_loop::notification_drainer::NotificationRegistration;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tauri::{AppHandle, Listener};

#[must_use = "the submission loop must own its listener guard"]
pub(super) struct SessionListeners<R: tauri::Runtime> {
    app: AppHandle<R>,
    notification: NotificationRegistration,
    stream_id: Option<tauri::EventId>,
}

impl<R: tauri::Runtime> SessionListeners<R> {
    pub(super) fn register(sess: &Arc<Session>, app: &AppHandle<R>) -> Self {
        let mut guard = Self {
            app: app.clone(),
            notification: sess.drainer.register_route(
                app,
                &sess.session_id,
                &sess.thread_id,
                sess.running.clone(),
                Some(sess.op_sender()),
            ),
            stream_id: None,
        };
        guard.stream_id = Some(register_unclaimed_listener(sess, app));
        guard
    }

    /// 在等待 turn/压缩/rollout 收口之前停止接收；Drop 再调用也是幂等的。
    pub(super) fn shutdown(&mut self) {
        self.notification.shutdown();
        if let Some(id) = self.stream_id.take() {
            self.app.unlisten(id);
        }
    }
}

impl<R: tauri::Runtime> Drop for SessionListeners<R> {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// 只累积登记过的 request_id。闭包不能强持 Session，否则 app 事件表会让它永生。
fn register_unclaimed_listener<R: tauri::Runtime>(
    sess: &Arc<Session>,
    app: &AppHandle<R>,
) -> tauri::EventId {
    let weak = Arc::downgrade(sess);
    let app_cb = app.clone();
    app.listen(EVENT_STREAM, move |event| {
        let Some(sess) = weak.upgrade() else {
            return;
        };
        if !sess.running.load(Ordering::SeqCst) {
            return;
        }
        let envelope: StreamEventEnvelope = match serde_json::from_str(event.payload()) {
            Ok(p) => p,
            Err(e) => {
                crate::emit_log(
                    &app_cb,
                    "warn",
                    "Runtime",
                    &format!("agent://stream payload 解析失败: {e}"),
                );
                return;
            }
        };
        let truncated = {
            let mut records = sess
                .unclaimed_turns
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            // 解析期间可能已经开始关闭；晚到回调不能继续累积。
            if !sess.running.load(Ordering::SeqCst) {
                return;
            }
            let Some(record) = records.get_mut(&envelope.request_id) else {
                return;
            };
            let YeliStreamEvent::TextDelta { content } = &envelope.event else {
                return;
            };
            let room = UNCLAIMED_TEXT_MAX_CHARS.saturating_sub(record.partial_text.chars().count());
            if content.chars().count() > room {
                record.partial_text.extend(content.chars().take(room));
                true
            } else {
                record.partial_text.push_str(content);
                false
            }
        };
        if truncated {
            crate::emit_log(
                &app_cb,
                "warn",
                "Runtime",
                &format!(
                    "unclaimed turn {} 文本超上限截断（>{} 字符）",
                    envelope.request_id, UNCLAIMED_TEXT_MAX_CHARS
                ),
            );
        }
    })
}
