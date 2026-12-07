//! IM 路由核心（移植自前端 `router.ts::IMRouter`，阶段四 Commit 1）。
//!
//! 一条入站消息的旅程：
//! 1. 每用户限流（`channel:externalUserId` 滑窗，默认每分钟 10 条，超限静默丢弃）；
//! 2. owner 鉴权（单用户口径）：已绑定主人 → 其余身份**一律静默丢弃**（fail-closed，不给陌生
//!    会话任何可探测的反馈）；渠道尚未绑定 → 发配对码挑战（码必须由主人在本机确认才绑定），
//!    确认之前该会话的消息绝不进 agent；
//! 3. 非文本消息（图片/语音/文件/视频）→ 友好提示而非静默丢弃；
//! 4. `anima` 关系记账（owner 单一账户 `local:owner`，不按渠道+外部 ID 分账）；
//! 5. 未配置 AI → 提示；`chat_history` 落 user 行（source=`im`）——写失败**不得**投递；
//! 6. 经 `RuntimeState::push_im_message`（单环不变量：全局同一时刻一个 LLM turn）投递到固定会话
//!    [`OWNER_SESSION_ID`]，按 FIFO 弹出待回复队列、把 `turn://completed` 的回复发回原渠道
//!    并广播 `im://message`。
//!
//! # FIFO 回复与并发
//! `push_im_message` 在 Rust 里能拿到 turn_id，但回复仍按 session 维护 FIFO 待回复队列
//! （与前端版同语义，且对「回合被 steer 合并 / 被取消」这类 turn_id 与消息不再一一对应的
//! 情形更稳）：每个 `turn://completed` 弹出队首并回发。**弹出发生在事件回调里同步完成**
//! （事件到达顺序 = 弹出顺序），**发送交给单消费者任务串行执行**——两条回复不会因为并发
//! 发送而在渠道里乱序。队列清空即退订监听；队首消息保留 30s 超时兜底。
//!
//! # 可测性
//! 所有外部依赖（适配器查找、配置、落库、投递、事件、时钟）收在 [`RouterHost`] 一个 trait
//! 后面；生产实现见 `host.rs`（`TauriRouterHost`），本文件的单测用内存替身。

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use serde_json::{json, Value};
use tokio::runtime::Handle;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use super::markdown::markdown_to_plain;
use super::pairing::{OwnerStore, PairingManager};
use super::types::{ImChannelAdapter, InboundImMessage, OutboundImMessage};
use crate::events::{TurnCompletedPayload, EVENT_IM_MESSAGE};

/// 单用户口径：owner 消息跨通道统一映射到固定会话 `im-owner`。QQ/微信只是传输方式，
/// 换通道不换人：会话、上下文、历史跨通道共享。
pub const OWNER_SESSION_ID: &str = "im-owner";

/// 队首消息的回合超时兜底（对齐全局工具 / LLM 回合超时，慢回合不应被 30s 误判超时）。
pub const STREAM_TIMEOUT: Duration = Duration::from_secs(120);
/// 每用户每分钟默认上限。
pub const DEFAULT_RATE_LIMIT_PER_MINUTE: usize = 10;
/// 「已超时回合」登记簿上限：超出后淘汰最旧的。turn_id 是 UUID，不会与其它回合撞车，
/// 登记满后的唯一代价是极老的迟到 completed 不再被识别（退回到队首弹出）。
const STALE_TURNS_CAP: usize = 256;
const RATE_WINDOW_MS: i64 = 60_000;
/// 限流表超过该规模时顺手清扫已全部过期的键。
const RATE_PRUNE_THRESHOLD: usize = 64;

const MSG_AI_NOT_CONFIGURED: &str = "AI 未配置哦！";
const MSG_PERSIST_FAILED: &str = "消息保存失败了，请稍后重试。";
const MSG_NON_TEXT: &str = "图片/语音这类消息我还看不懂，发文字给我吧～";
const MSG_EMPTY_REPLY: &str = "唔... 大脑一片空白，不知道说什么好了。";
const MSG_TIMEOUT: &str = "这次思考太久了，我有点累了...";
const MSG_NETWORK: &str = "网络不太稳定，稍后再试";
const MSG_API_KEY_INVALID: &str = "API Key 好像失效了，去设置里看看吧？";
const MSG_RATE_LIMIT_REACHED: &str = "呼... 说得太快了，歇一会儿再聊吧。";

/// 按「通道 + 会话」分账的会话命名（旧口径，router 已不使用）。
/// 保留原因：当前非 owner 消息一律静默丢弃，但若未来开放多用户/多人会话，非 owner 身份
/// 必须用本函数按通道+身份分账——**绝不允许映射进 `im-owner`**，否则会把不同的人混进同一
/// 会话（隐私事故，见 wiki/13-安全模型.md §8）。
pub fn session_namespace(channel: &str, conversation_id: &str) -> String {
    format!("im-{channel}-{conversation_id}")
}

pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;
/// 取消 `turn://completed` 订阅。
pub type Unlisten = Box<dyn FnOnce() + Send>;
/// `turn://completed` 回调：**必须同步、快速返回**（在事件发射线程上被调用）。
pub type TurnCompletedHandler = Arc<dyn Fn(TurnCompletedPayload) + Send + Sync>;

/// router 的全部外部依赖（生产：`TauriRouterHost`；测试：内存替身）。
#[async_trait]
pub trait RouterHost: Send + Sync {
    fn adapter(&self, channel: &str) -> Option<Arc<dyn ImChannelAdapter>>;
    /// `im.rateLimitPerMinute`（缺省 [`DEFAULT_RATE_LIMIT_PER_MINUTE`]）
    fn rate_limit_per_minute(&self) -> usize;
    /// `im.plainTextReply`（缺省 `true`）
    fn plain_text_reply(&self) -> bool;
    fn now_ms(&self) -> i64;
    /// 是否存在可用的激活 AI 提供商
    async fn has_active_provider(&self) -> bool;
    /// 记一次 owner 单账户（`local:owner`）关系互动（best-effort，失败只留痕）
    async fn record_owner_interaction(&self) -> Result<(), String>;
    /// `chat_history` 落一条 user 行（`source = "im"`）；写失败返回 `Err`
    async fn insert_user_message(&self, session_id: &str, text: &str) -> Result<(), String>;
    /// 经 SessionLoop 投递（`RuntimeState::push_im_message`），返回 turn_id
    async fn push_im_message(
        &self,
        session_id: &str,
        user_id: &str,
        text: &str,
    ) -> Result<String, String>;
    fn listen_turn_completed(&self, handler: TurnCompletedHandler) -> Result<Unlisten, String>;
    fn emit(&self, event: &str, payload: Value);
}

/// SessionLoop 待回复消息：FIFO 队列项。
struct QueueItem {
    id: u64,
    msg: InboundImMessage,
    adapter: Arc<dyn ImChannelAdapter>,
    timer: Option<JoinHandle<()>>,
    /// `push_im_message` 返回的回合 id（push 返回前为 `None`）：超时弹出时据此登记「已超时回合」。
    turn_id: Option<String>,
}

impl QueueItem {
    fn cancel_timer(&mut self) {
        if let Some(t) = self.timer.take() {
            t.abort();
        }
    }
}

/// 每 session 的待回复队列 + 共享监听器。
struct SessionState {
    queue: VecDeque<QueueItem>,
    /// 监听器世代：旧监听器（尚未被消费者退订）的回调凭此识别并忽略，防双弹出
    generation: u64,
    unlisten: Option<Unlisten>,
}

/// 已超时被弹出、但回合可能仍在跑的消息登记簿。其迟到的 `turn://completed` 按 **turn_id 精确识别并丢弃**，
/// 否则会错弹出后面的消息、把前一条的回复发给后一条（FIFO 错位）。
///
/// 相比「待跳过计数器」：登记的是身份而不是次数，所以 completed 永远不来时只留下一条无害的旧 id，
/// 不会误吞下一条真实回复；且登记簿挂在 router 上、不随 session 状态删除而丢失，队列清空后再来新消息也认得。
#[derive(Default)]
struct StaleTurns {
    /// 已知 turn_id 的超时回合（有界，最旧的先淘汰）
    ids: VecDeque<String>,
    /// 超时时 push 尚未返回、turn_id 未知的队列项 id：push 返回后补登
    in_flight: HashSet<u64>,
}

impl StaleTurns {
    fn mark(&mut self, turn_id: String) {
        if self.ids.contains(&turn_id) {
            return;
        }
        if self.ids.len() >= STALE_TURNS_CAP {
            self.ids.pop_front();
        }
        self.ids.push_back(turn_id);
    }

    fn contains(&self, turn_id: &str) -> bool {
        self.ids.iter().any(|t| t == turn_id)
    }
}

/// 串行发送队列的任务。
enum Delivery {
    /// 一条回合回复（需要格式适配 + `im://message` 广播）
    Reply {
        item: QueueItem,
        payload: TurnCompletedPayload,
        session_id: String,
        unlisten: Option<Unlisten>,
    },
    /// 一条纯通知（超时/空回复提示）
    Notice {
        adapter: Arc<dyn ImChannelAdapter>,
        msg: OutboundImMessage,
    },
    /// 屏障：消费者处理到这里即回执（测试/停机用）
    Barrier(oneshot::Sender<()>),
}

pub struct ImRouter {
    host: Arc<dyn RouterHost>,
    owners: Arc<dyn OwnerStore>,
    pairing: Arc<PairingManager>,
    rt: Handle,
    timeout: Duration,
    rate: Mutex<HashMap<String, Vec<i64>>>,
    sessions: Mutex<HashMap<String, SessionState>>,
    /// 锁序：先 `sessions` 后 `stale`，不可反向。
    stale: Mutex<StaleTurns>,
    next_id: AtomicU64,
    deliver_tx: mpsc::UnboundedSender<Delivery>,
    weak: Weak<ImRouter>,
}

impl ImRouter {
    pub fn new(
        host: Arc<dyn RouterHost>,
        owners: Arc<dyn OwnerStore>,
        pairing: Arc<PairingManager>,
        rt: Handle,
    ) -> Arc<Self> {
        Self::with_timeout(host, owners, pairing, rt, STREAM_TIMEOUT)
    }

    /// 自定义超时（测试用）。
    pub fn with_timeout(
        host: Arc<dyn RouterHost>,
        owners: Arc<dyn OwnerStore>,
        pairing: Arc<PairingManager>,
        rt: Handle,
        timeout: Duration,
    ) -> Arc<Self> {
        let (deliver_tx, deliver_rx) = mpsc::unbounded_channel();
        let router = Arc::new_cyclic(|weak| ImRouter {
            host,
            owners,
            pairing,
            rt: rt.clone(),
            timeout,
            rate: Mutex::new(HashMap::new()),
            sessions: Mutex::new(HashMap::new()),
            stale: Mutex::new(StaleTurns::default()),
            next_id: AtomicU64::new(1),
            deliver_tx,
            weak: weak.clone(),
        });
        rt.spawn(delivery_loop(Arc::downgrade(&router), deliver_rx));
        router
    }

    fn next_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    /// 每用户限流：允许返回 `true`；超限返回 `false`（调用方静默丢弃）。
    fn check_rate_limit(&self, msg: &InboundImMessage) -> bool {
        let limit = self.host.rate_limit_per_minute();
        let key = format!("{}:{}", msg.channel, msg.external_user_id);
        let now = self.host.now_ms();
        let mut map = self.rate.lock();
        let allowed = {
            let stamps = map.entry(key.clone()).or_default();
            stamps.retain(|t| now - *t < RATE_WINDOW_MS);
            if stamps.len() >= limit {
                tracing::warn!(
                    "限流：丢弃消息 key={key} recent={} limit={limit}",
                    stamps.len()
                );
                false
            } else {
                stamps.push(now);
                true
            }
        };
        if map.len() > RATE_PRUNE_THRESHOLD {
            map.retain(|_, ts| ts.iter().any(|t| now - *t < RATE_WINDOW_MS));
        }
        allowed
    }

    pub async fn handle_message(&self, msg: InboundImMessage) {
        let Some(adapter) = self.host.adapter(&msg.channel) else {
            return;
        };

        if !self.check_rate_limit(&msg) {
            return;
        }

        // Owner 绑定校验（单用户口径）：owner 绑定之外的任何 IM 身份都不进 agent。
        let bound = self.owners.bound_owner(&msg.channel);
        if bound.as_deref() != Some(msg.external_user_id.as_str()) {
            if bound.is_some() {
                // 已绑定主人：其他一切身份一律静默丢弃——fail-closed
                tracing::warn!(
                    "非 owner 消息已丢弃 channel={} (用户 ID 与预览不入日志)",
                    msg.channel
                );
                return;
            }
            // 渠道尚未绑定主人：可能是主人本人的新账号，也可能陌生人——一律先当陌生人。
            let code = self
                .pairing
                .challenge_for(&msg.channel, &msg.external_user_id);
            let text = format!(
                "我还不认识这个账号呢。如果你是我的主人，请在电脑上打开「夜璃 → 设置 → IM 接入」，在「主人配对」里输入配对码 {code} 确认是你本人（10 分钟内有效）。"
            );
            self.send_reply(&adapter, &msg, text).await;
            return;
        }

        // 非文本消息（图片/语音/文件/视频，或空文本）：暂不支持解析，友好告知而非静默丢弃
        let Some(text) = msg.text.clone().filter(|t| !t.is_empty()) else {
            self.send_reply(&adapter, &msg, MSG_NON_TEXT.to_string())
                .await;
            return;
        };

        self.handle_chat(msg, adapter, text).await;
    }

    async fn handle_chat(
        &self,
        msg: InboundImMessage,
        adapter: Arc<dyn ImChannelAdapter>,
        text: String,
    ) {
        // 关系记忆：到达这里的只有主人本人，交互一律记到 owner 单一关系账户（best-effort）
        if let Err(e) = self.host.record_owner_interaction().await {
            tracing::warn!("关系互动记账失败: {e}");
        }

        if !self.host.has_active_provider().await {
            self.send_reply(&adapter, &msg, MSG_AI_NOT_CONFIGURED.to_string())
                .await;
            return;
        }

        // owner 消息统一映射到固定会话 im-owner
        let session_id = OWNER_SESSION_ID;
        if let Err(e) = self.host.insert_user_message(session_id, &text).await {
            tracing::error!("消息持久化失败: {e}");
            self.send_reply(&adapter, &msg, MSG_PERSIST_FAILED.to_string())
                .await;
            return;
        }

        self.handle_chat_via_session_loop(msg, adapter, text, session_id)
            .await;
    }

    /// 经 SessionLoop 串行驱动（唯一路径）：确保监听 → 入队 → push → 等 `turn://completed`。
    async fn handle_chat_via_session_loop(
        &self,
        msg: InboundImMessage,
        adapter: Arc<dyn ImChannelAdapter>,
        text: String,
        session_id: &str,
    ) {
        let user_id = msg.external_user_id.clone();
        let item_id = self.next_id();

        let reply_msg = msg.clone();
        let reply_adapter = adapter.clone();
        // B1 零窗口：先确保监听已建立再投递（同一 session 的并发消息共享监听器）
        let item = QueueItem {
            id: item_id,
            msg,
            adapter,
            timer: None,
            turn_id: None,
        };
        if let Err(e) = self.enqueue_with_listener(session_id, item) {
            tracing::error!("订阅 turn://completed 失败: {e}");
            self.send_reply(&reply_adapter, &reply_msg, MSG_NETWORK.to_string())
                .await;
            return;
        }

        match self.host.push_im_message(session_id, &user_id, &text).await {
            Ok(turn_id) => self.bind_turn_id(session_id, item_id, turn_id),
            Err(e) => {
                // push 异常：该消息未进入 SessionLoop，从本地队列移除（不等待回复）
                self.stale.lock().in_flight.remove(&item_id);
                self.dequeue_item(session_id, item_id);
                tracing::error!("SessionLoop IM 投递失败: {e}");
                let feedback = if e.contains("API_KEY_INVALID") {
                    MSG_API_KEY_INVALID
                } else if e.contains("RATE_LIMIT_REACHED") {
                    MSG_RATE_LIMIT_REACHED
                } else {
                    MSG_NETWORK
                };
                self.send_reply(&reply_adapter, &reply_msg, feedback.to_string())
                    .await;
            }
        }
    }

    /// push 返回后把回合 id 绑到队列项上（超时弹出时据此登记「已超时回合」）。
    /// 若该项已不在队列里：是「push 返回前就超时被弹出」的补登；否则（已被正常回复弹出）无需任何登记。
    fn bind_turn_id(&self, session_id: &str, item_id: u64, turn_id: String) {
        let mut sessions = self.sessions.lock();
        if let Some(item) = sessions
            .get_mut(session_id)
            .and_then(|st| st.queue.iter_mut().find(|i| i.id == item_id))
        {
            item.turn_id = Some(turn_id);
            return;
        }
        let mut stale = self.stale.lock();
        if stale.in_flight.remove(&item_id) {
            stale.mark(turn_id);
        }
    }

    /// 把消息入队，并确保该 session 已注册共享的 `turn://completed` 监听器
    /// （并发首次进入时去重，只保留一个）。**“存在已建监听”的判断与入队在同一次加锁内完成**，
    /// 避免「刚确认有监听、队列却被前一条的完成事件拆掉」导致消息没进队的窗口。
    fn enqueue_with_listener(&self, session_id: &str, item: QueueItem) -> Result<(), String> {
        let item = {
            let mut sessions = self.sessions.lock();
            match sessions.get_mut(session_id) {
                Some(st) if st.unlisten.is_some() => {
                    self.push_item(st, session_id, item);
                    return Ok(());
                }
                _ => item,
            }
        };
        let generation = self.next_id();
        let weak = self.weak.clone();
        let sid = session_id.to_string();
        let handler: TurnCompletedHandler = Arc::new(move |p| {
            if let Some(router) = weak.upgrade() {
                router.on_turn_completed(p, &sid, generation);
            }
        });
        let unlisten = self.host.listen_turn_completed(handler)?;

        let mut sessions = self.sessions.lock();
        let st = sessions
            .entry(session_id.to_string())
            .or_insert_with(|| SessionState {
                queue: VecDeque::new(),
                generation,
                unlisten: None,
            });
        let extra = if st.unlisten.is_some() {
            // 并发竞态：别人已建好监听，丢掉自己多注册的这个
            Some(unlisten)
        } else {
            st.generation = generation;
            st.unlisten = Some(unlisten);
            None
        };
        self.push_item(st, session_id, item);
        drop(sessions);
        if let Some(u) = extra {
            u();
        }
        Ok(())
    }

    /// 入队；队首消息的回合即刻开始 → 启动超时兜底，非队首等成为队首时再计时。
    fn push_item(&self, st: &mut SessionState, session_id: &str, item: QueueItem) {
        let is_head = st.queue.is_empty();
        st.queue.push_back(item);
        if is_head {
            self.schedule_head_timeout(st, session_id);
        }
    }

    /// `turn://completed` 到达（事件发射线程上同步执行）：弹出该 session 队首并交给串行消费者回发。
    fn on_turn_completed(&self, p: TurnCompletedPayload, session_id: &str, generation: u64) {
        if p.session_id != session_id {
            return;
        }
        let delivery = {
            let mut sessions = self.sessions.lock();
            let Some(st) = sessions.get_mut(session_id) else {
                return;
            };
            if st.generation != generation {
                return; // 已被取代的旧监听器
            }
            if self.stale.lock().contains(&p.turn_id) {
                // 已超时消息的迟到 completed：按 turn_id 识别并丢弃，不弹出后面的消息，
                // 也不发送 / 退订。不从登记簿里删：多个监听器同时收到同一事件时都应丢弃。
                return;
            }
            let Some(mut item) = st.queue.pop_front() else {
                // 无待回复消息（杂散/乱序 completed）→ 忽略，防双发
                return;
            };
            item.cancel_timer();
            let mut unlisten = None;
            if st.queue.is_empty() {
                // 队列清空：移除状态；退订交给消费者（不在事件回调栈里反向操作监听表）
                unlisten = sessions.remove(session_id).and_then(|s| s.unlisten);
            } else {
                // 下一条消息成为队首 → 启动其超时兜底
                self.schedule_head_timeout(st, session_id);
            }
            Delivery::Reply {
                item,
                payload: p,
                session_id: session_id.to_string(),
                unlisten,
            }
        };
        if self.deliver_tx.send(delivery).is_err() {
            tracing::warn!("回复投递通道已关闭，回复丢弃");
        }
    }

    /// 为队首消息启动超时兜底（该消息的回合开始计时）；队列为空则 no-op。
    fn schedule_head_timeout(&self, st: &mut SessionState, session_id: &str) {
        let Some(head) = st.queue.front_mut() else {
            return;
        };
        head.cancel_timer();
        let weak = self.weak.clone();
        let sid = session_id.to_string();
        let item_id = head.id;
        let dur = self.timeout;
        // 截止时刻在「安排」时确定（而不是计时任务首次被调度时）：任务排队延迟不计入 30s 预算，
        // 也让暂停时钟下的测试确定性可控。
        let deadline = tokio::time::Instant::now() + dur;
        head.timer = Some(self.rt.spawn(async move {
            tokio::time::sleep_until(deadline).await;
            if let Some(router) = weak.upgrade() {
                router.on_head_timeout(&sid, item_id);
            }
        }));
    }

    /// 队首超时：弹出该消息并（经串行队列）回发超时文案。
    fn on_head_timeout(&self, session_id: &str, item_id: u64) {
        let (item, unlisten) = {
            let mut sessions = self.sessions.lock();
            let Some(st) = sessions.get_mut(session_id) else {
                return;
            };
            if st.queue.front().map(|h| h.id) != Some(item_id) {
                return; // 已收到回复被弹出，此计时器失效
            }
            let Some(mut item) = st.queue.pop_front() else {
                return;
            };
            // 计时器任务就是当前任务：不 abort 自己，只摘掉句柄
            item.timer = None;
            // 该消息的回合可能仍在跑：登记其 turn_id，迟到的 completed 不能算到后面（或队列清空后新来）的消息头上。
            // 无论队列是否为空都要登记：队列清空后会退订、删除 session 状态，之后新消息会重建监听。
            match item.turn_id.take() {
                Some(turn_id) => self.stale.lock().mark(turn_id),
                None => {
                    // push 尚未返回，turn_id 未知：等 push 返回时补登
                    self.stale.lock().in_flight.insert(item.id);
                }
            }
            let mut unlisten = None;
            if st.queue.is_empty() {
                unlisten = sessions.remove(session_id).and_then(|s| s.unlisten);
            } else {
                self.schedule_head_timeout(st, session_id);
            }
            (item, unlisten)
        };
        if let Some(u) = unlisten {
            u();
        }
        let out = self.reply(&item.adapter, &item.msg, MSG_TIMEOUT.to_string());
        self.enqueue_notice(item.adapter.clone(), out);
    }

    /// 从队列移除指定消息（push 失败等无需等待回复的场景），必要时推进队首计时 / 拆除监听。
    fn dequeue_item(&self, session_id: &str, item_id: u64) {
        let unlisten = {
            let mut sessions = self.sessions.lock();
            let Some(st) = sessions.get_mut(session_id) else {
                return;
            };
            let Some(idx) = st.queue.iter().position(|i| i.id == item_id) else {
                return;
            };
            if let Some(mut item) = st.queue.remove(idx) {
                item.cancel_timer();
            }
            if st.queue.is_empty() {
                sessions.remove(session_id).and_then(|s| s.unlisten)
            } else {
                if idx == 0 {
                    self.schedule_head_timeout(st, session_id);
                }
                None
            }
        };
        if let Some(u) = unlisten {
            u();
        }
    }

    fn enqueue_notice(&self, adapter: Arc<dyn ImChannelAdapter>, msg: OutboundImMessage) {
        if self
            .deliver_tx
            .send(Delivery::Notice { adapter, msg })
            .is_err()
        {
            tracing::warn!("通知投递通道已关闭，通知丢弃");
        }
    }

    /// 出站格式适配：`im.plainTextReply` 开启（默认）时剥离 Markdown 标记——IM 渠道不渲染。
    fn format_outgoing(&self, text: &str) -> String {
        if self.host.plain_text_reply() {
            markdown_to_plain(text)
        } else {
            text.to_string()
        }
    }

    fn reply(
        &self,
        adapter: &Arc<dyn ImChannelAdapter>,
        msg: &InboundImMessage,
        text: String,
    ) -> OutboundImMessage {
        // 被动回复令牌的提取下沉到 adapter（QQ 的 msg_id / 微信的 contextToken）
        OutboundImMessage {
            channel: msg.channel.clone(),
            external_user_id: msg.external_user_id.clone(),
            external_conversation_id: msg.external_conversation_id.clone(),
            text: Some(text),
            media: None,
            reply_token: adapter.extract_reply_token(&msg.raw),
        }
    }

    /// 直接发送一条回复并记录失败（不入串行队列：用于 handle_message 内的即时提示）。
    async fn send_reply(
        &self,
        adapter: &Arc<dyn ImChannelAdapter>,
        msg: &InboundImMessage,
        text: String,
    ) {
        let out = self.reply(adapter, msg, text);
        let result = adapter.send(out).await;
        if !result.ok {
            tracing::warn!(
                "回复发送失败: {}",
                result.error.as_deref().unwrap_or("未知错误")
            );
        }
    }

    /// 串行消费者里处理一条回合回复。
    async fn deliver_reply(
        &self,
        item: QueueItem,
        payload: TurnCompletedPayload,
        session_id: String,
        unlisten: Option<Unlisten>,
    ) {
        if let Some(u) = unlisten {
            u();
        }
        if payload.reply_text.trim().is_empty() {
            let out = self.reply(&item.adapter, &item.msg, MSG_EMPTY_REPLY.to_string());
            self.send_logged(&item.adapter, out).await;
            return;
        }
        // assistant 落库已由 Rust 侧 persist_turn_history 统一负责（带 parts）——这里不再写库
        let outgoing = self.format_outgoing(&payload.reply_text);
        let out = self.reply(&item.adapter, &item.msg, outgoing);
        self.send_logged(&item.adapter, out).await;
        self.host.emit(
            EVENT_IM_MESSAGE,
            json!({
                "sessionId": session_id,
                "channel": item.msg.channel,
                "title": format!("[{}] {}", item.adapter.label(), item.msg.external_user_id),
                "updatedAt": self.host.now_ms(),
            }),
        );
    }

    async fn send_logged(&self, adapter: &Arc<dyn ImChannelAdapter>, out: OutboundImMessage) {
        let result = adapter.send(out).await;
        if !result.ok {
            tracing::warn!(
                "回复发送失败: {}",
                result.error.as_deref().unwrap_or("未知错误")
            );
        }
    }

    /// 等待此前入队的全部回复/通知发送完毕（测试 + 优雅停机用）。
    pub async fn flush(&self) {
        let (tx, rx) = oneshot::channel();
        if self.deliver_tx.send(Delivery::Barrier(tx)).is_err() {
            return;
        }
        if rx.await.is_err() {
            tracing::warn!("flush 屏障被丢弃（消费者已退出）");
        }
    }

    /// 停机：取消全部计时器与监听、清空待回复队列。已入串行队列的回复仍会发完。
    pub fn shutdown(&self) {
        let drained: Vec<SessionState> = {
            let mut sessions = self.sessions.lock();
            sessions.drain().map(|(_, st)| st).collect()
        };
        for mut st in drained {
            for item in st.queue.iter_mut() {
                item.cancel_timer();
            }
            if let Some(u) = st.unlisten.take() {
                u();
            }
        }
    }

    /// 某 session 当前待回复条数（诊断/测试）。
    pub fn pending_count(&self, session_id: &str) -> usize {
        self.sessions
            .lock()
            .get(session_id)
            .map_or(0, |st| st.queue.len())
    }
}

/// 串行消费者：按入队顺序逐条发送，保证渠道侧回复顺序 = 回合完成顺序。
async fn delivery_loop(weak: Weak<ImRouter>, mut rx: mpsc::UnboundedReceiver<Delivery>) {
    while let Some(d) = rx.recv().await {
        match d {
            Delivery::Barrier(tx) => {
                if tx.send(()).is_err() {
                    tracing::debug!("flush 等待方已离开");
                }
            }
            Delivery::Notice { adapter, msg } => {
                let result = adapter.send(msg).await;
                if !result.ok {
                    tracing::warn!(
                        "通知发送失败: {}",
                        result.error.as_deref().unwrap_or("未知错误")
                    );
                }
            }
            Delivery::Reply {
                item,
                payload,
                session_id,
                unlisten,
            } => {
                let Some(router) = weak.upgrade() else {
                    break;
                };
                router
                    .deliver_reply(item, payload, session_id, unlisten)
                    .await;
            }
        }
    }
}

#[cfg(test)]
mod tests;
