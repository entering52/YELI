//! IM 模块测试替身（仅 `cfg(test)`）：适配器桩 + router 宿主桩，router / registry / manager 单测共用。

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::Value;

use super::router::{RouterHost, TurnCompletedHandler, Unlisten};
use super::types::{
    ImBootContext, ImChannelAdapter, ImSendOutcome, InboundHandler, OutboundImMessage,
};
use super::ImChannelStatus;
use crate::events::TurnCompletedPayload;

/// 记录所有发送的适配器桩；回复令牌取 `raw.id`。
pub struct StubAdapter {
    id: String,
    label: String,
    pub sent: Mutex<Vec<OutboundImMessage>>,
    /// `Some(err)` ⇒ 之后每次发送都失败
    pub fail_send: Mutex<Option<String>>,
    /// 逐次发送前的人为延迟（FIFO 弹出；空则不延迟）
    pub delays: Mutex<VecDeque<Duration>>,
}

impl StubAdapter {
    pub fn new(id: &str, label: &str) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            sent: Mutex::new(Vec::new()),
            fail_send: Mutex::new(None),
            delays: Mutex::new(VecDeque::new()),
        }
    }

    pub fn texts(&self) -> Vec<String> {
        self.sent
            .lock()
            .iter()
            .map(|m| m.text.clone().unwrap_or_default())
            .collect()
    }
}

#[async_trait]
impl ImChannelAdapter for StubAdapter {
    fn channel_id(&self) -> &str {
        &self.id
    }
    fn label(&self) -> &str {
        &self.label
    }
    async fn boot(&self, _ctx: Arc<dyn ImBootContext>) -> Result<bool, String> {
        Ok(true)
    }
    async fn stop(&self) {}
    fn status(&self) -> ImChannelStatus {
        ImChannelStatus::Connected
    }
    fn on_message(&self, _handler: InboundHandler) {}
    async fn send(&self, msg: OutboundImMessage) -> ImSendOutcome {
        let delay = self.delays.lock().pop_front();
        if let Some(d) = delay {
            tokio::time::sleep(d).await;
        }
        let fail = self.fail_send.lock().clone();
        self.sent.lock().push(msg);
        match fail {
            Some(e) => ImSendOutcome::failure(e),
            None => ImSendOutcome::success(),
        }
    }
    fn extract_reply_token(&self, raw: &Value) -> Option<String> {
        raw.get("id").and_then(Value::as_str).map(str::to_string)
    }
}

struct Listener {
    handler: TurnCompletedHandler,
    active: bool,
}

/// router 宿主桩：可编排的配置/落库/投递结果 + 事件监听簿记。
pub struct MockHost {
    pub adapters: Mutex<HashMap<String, Arc<StubAdapter>>>,
    pub rate_limit: AtomicUsize,
    pub plain: Mutex<bool>,
    pub now: AtomicI64,
    pub has_provider: Mutex<bool>,
    pub interactions: AtomicUsize,
    pub fail_interaction: Mutex<bool>,
    pub inserted: Mutex<Vec<(String, String)>>,
    pub fail_insert: Mutex<bool>,
    pub pushed: Mutex<Vec<(String, String, String)>>,
    /// 每次成功 push 返回的 turn_id（与 `pushed` 同序；唯一，供 `fire_turn` 精确对号）
    pub pushed_turns: Mutex<Vec<String>>,
    turn_seq: AtomicUsize,
    pub push_error: Mutex<Option<String>>,
    pub emitted: Mutex<Vec<(String, Value)>>,
    pub listen_calls: AtomicUsize,
    listeners: Arc<Mutex<Vec<Listener>>>,
}

impl MockHost {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            adapters: Mutex::new(HashMap::new()),
            rate_limit: AtomicUsize::new(10),
            plain: Mutex::new(true),
            now: AtomicI64::new(1_000_000),
            has_provider: Mutex::new(true),
            interactions: AtomicUsize::new(0),
            fail_interaction: Mutex::new(false),
            inserted: Mutex::new(Vec::new()),
            fail_insert: Mutex::new(false),
            pushed: Mutex::new(Vec::new()),
            pushed_turns: Mutex::new(Vec::new()),
            turn_seq: AtomicUsize::new(0),
            push_error: Mutex::new(None),
            emitted: Mutex::new(Vec::new()),
            listen_calls: AtomicUsize::new(0),
            listeners: Arc::new(Mutex::new(Vec::new())),
        })
    }

    pub fn add_adapter(&self, adapter: Arc<StubAdapter>) {
        self.adapters
            .lock()
            .insert(adapter.channel_id().to_string(), adapter);
    }

    /// 当前仍订阅的监听器数。
    pub fn active_listeners(&self) -> usize {
        self.listeners.lock().iter().filter(|l| l.active).count()
    }

    /// 模拟 `turn://completed`：投递给**所有仍订阅**的监听器（与 Tauri 事件总线一致）。
    pub fn fire(&self, session_id: &str, reply: &str) {
        self.fire_turn(session_id, &format!("t-{reply}"), reply);
    }

    /// 同 `fire`，但指定 `turn_id`（可传 `pushed_turns` 里的真实 id，模拟某条消息自己的回合完成）。
    pub fn fire_turn(&self, session_id: &str, turn_id: &str, reply: &str) {
        let payload = TurnCompletedPayload {
            turn_id: turn_id.into(),
            session_id: session_id.into(),
            reply_text: reply.into(),
            source: "im".into(),
        };
        let handlers: Vec<TurnCompletedHandler> = self
            .listeners
            .lock()
            .iter()
            .filter(|l| l.active)
            .map(|l| l.handler.clone())
            .collect();
        for h in handlers {
            h(payload.clone());
        }
    }

    pub fn emitted_count(&self, event: &str) -> usize {
        self.emitted
            .lock()
            .iter()
            .filter(|(e, _)| e == event)
            .count()
    }
}

#[async_trait]
impl RouterHost for MockHost {
    fn adapter(&self, channel: &str) -> Option<Arc<dyn ImChannelAdapter>> {
        self.adapters
            .lock()
            .get(channel)
            .map(|a| a.clone() as Arc<dyn ImChannelAdapter>)
    }
    fn rate_limit_per_minute(&self) -> usize {
        self.rate_limit.load(Ordering::SeqCst)
    }
    fn plain_text_reply(&self) -> bool {
        *self.plain.lock()
    }
    fn now_ms(&self) -> i64 {
        self.now.load(Ordering::SeqCst)
    }
    async fn has_active_provider(&self) -> bool {
        *self.has_provider.lock()
    }
    async fn record_owner_interaction(&self) -> Result<(), String> {
        self.interactions.fetch_add(1, Ordering::SeqCst);
        if *self.fail_interaction.lock() {
            return Err("anima unavailable".into());
        }
        Ok(())
    }
    async fn insert_user_message(&self, session_id: &str, text: &str) -> Result<(), String> {
        if *self.fail_insert.lock() {
            return Err("disk full".into());
        }
        self.inserted.lock().push((session_id.into(), text.into()));
        Ok(())
    }
    async fn push_im_message(
        &self,
        session_id: &str,
        user_id: &str,
        text: &str,
    ) -> Result<String, String> {
        if let Some(e) = self.push_error.lock().clone() {
            return Err(e);
        }
        self.pushed
            .lock()
            .push((session_id.into(), user_id.into(), text.into()));
        let turn_id = format!("turn-{}", self.turn_seq.fetch_add(1, Ordering::SeqCst) + 1);
        self.pushed_turns.lock().push(turn_id.clone());
        Ok(turn_id)
    }
    fn listen_turn_completed(&self, handler: TurnCompletedHandler) -> Result<Unlisten, String> {
        self.listen_calls.fetch_add(1, Ordering::SeqCst);
        let idx = {
            let mut l = self.listeners.lock();
            l.push(Listener {
                handler,
                active: true,
            });
            l.len() - 1
        };
        let listeners = self.listeners.clone();
        Ok(Box::new(move || {
            if let Some(l) = listeners.lock().get_mut(idx) {
                l.active = false;
            }
        }))
    }
    fn emit(&self, event: &str, payload: Value) {
        self.emitted.lock().push((event.into(), payload));
    }
}

/// 可编排的 boot 上下文：配置/凭证内存化，`persist` 记录调用并写回 `store`。
#[derive(Default)]
pub struct TestCtx {
    pub config: Mutex<super::ImConfig>,
    pub secrets: Mutex<super::ImChannelSecrets>,
    pub store: Mutex<HashMap<String, Value>>,
    pub persisted: Mutex<Vec<(String, Value)>>,
}

impl TestCtx {
    pub fn arc() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn last_persisted(&self, key: &str) -> Option<Value> {
        self.persisted
            .lock()
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
    }
}

impl ImBootContext for TestCtx {
    fn config(&self) -> super::ImConfig {
        self.config.lock().clone()
    }
    fn secrets(&self) -> super::ImChannelSecrets {
        self.secrets.lock().clone()
    }
    fn get(&self, key: &str) -> Option<Value> {
        self.store.lock().get(key).cloned()
    }
    fn persist(&self, key: &str, value: Value) -> Result<(), String> {
        self.store.lock().insert(key.to_string(), value.clone());
        self.persisted.lock().push((key.to_string(), value));
        Ok(())
    }
}
