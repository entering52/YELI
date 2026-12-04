// L3 Agent 核心层 — SessionLoop PendingQueue
// 职责: VecDeque 优先插入队列（用户消息优先、同优 FIFO、5s 去重、上限 50、可取消）
// 规则: R8.6.4（文件头注释）, R2.2.1（禁止 unwrap/expect/panic）
// 设计见 docs/SESSIONLOOP_PHASE1_PLAN.md §6 PendingQueue + §6 NotificationDrainer（限流沿用）。
//
// 队列不变量：
// - 按 priority 升序排列（0 最优先），同 priority 保持 FIFO（入队插在同优段末尾）。
// - 5s 去重窗口：相同 `dedup_key`（委托 task_id）在 5s 内命中 → **替换**旧槽
//   （同任务多终态以最后到达为准，见 drainer 的 D8 过滤 + 本窗口共同实现）。
// - 上限 50：超出丢弃最老**非用户消息**并记日志；用户消息永不丢弃。

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use crate::session_loop::types::TurnInput;

/// 用户消息优先级（最高）。
pub const PRIORITY_USER: u8 = 0;
/// 委托终态汇报（隐藏回合）优先级；与 GoalStep 同档，低于用户消息。
pub const PRIORITY_NOTIFICATION: u8 = 1;
/// L3 定时器/自省优先级（Phase 1 不产生，预留）。
pub const PRIORITY_TIMER: u8 = 2;
/// 队列上限（超出丢弃最老非用户消息）。
pub const MAX_PENDING_ITEMS: usize = 50;
/// 相同 dedup_key 的去重窗口。
pub const DEDUP_WINDOW: Duration = Duration::from_secs(5);

/// 入队结果（调用方据此记日志）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EnqueueOutcome {
    /// 正常入队。
    Accepted,
    /// 5s 去重窗口内命中相同 dedup_key：**替换**旧槽（同任务多终态以最后到达为准）。
    ReplacedDedup,
    /// 队列满，丢弃最老非用户消息后入队。
    DroppedOldestNonUser,
    /// 队列满且无法腾位（全部为用户消息），拒绝入队。
    RejectedFull,
}

/// 队列项。
#[derive(Clone, Debug)]
pub struct PendingInput {
    pub priority: u8,
    pub turn: TurnInput,
    /// 去重键（委托 task_id）；用户消息为 None（不参与 5s 去重）。
    pub dedup_key: Option<String>,
    pub enqueued_at: Instant,
}

impl PendingInput {
    pub fn new(priority: u8, turn: TurnInput, dedup_key: Option<String>) -> Self {
        Self {
            priority,
            turn,
            dedup_key,
            enqueued_at: Instant::now(),
        }
    }

    /// 该回合是否用户消息（priority 0）——上限溢出时永不丢弃。
    pub fn is_user_message(&self) -> bool {
        self.priority == PRIORITY_USER
    }

    pub fn turn_id(&self) -> &str {
        &self.turn.turn_id
    }
}

/// 待处理输入队列。
#[derive(Default)]
pub struct PendingQueue {
    queue: VecDeque<PendingInput>,
    /// dedup_key → 最近入队时刻（5s 窗口；窗口过期即视作新事件）。
    last_seen: HashMap<String, Instant>,
}

impl PendingQueue {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    pub fn len(&self) -> usize {
        self.queue.len()
    }

    /// 队列中是否存在用户消息（优先调度判定）。
    pub fn has_user_message(&self) -> bool {
        self.queue.iter().any(PendingInput::is_user_message)
    }

    /// 队首（最高优先级）项，不弹出。
    pub fn peek_front(&self) -> Option<&PendingInput> {
        self.queue.front()
    }

    /// 按优先级 + FIFO 入队。返回入队结果。
    ///
    /// 去重语义：相同 dedup_key 在 5s 窗口内 → **替换**旧槽（同任务多终态以最后到达为准），
    /// 而非简单丢弃。超过 5s 窗口 → 视为新事件，正常入队。
    pub fn enqueue(&mut self, input: PendingInput) -> EnqueueOutcome {
        self.prune_stale_dedup();

        // 5s 去重窗口：命中则替换旧槽（保持旧槽的优先级位置；旧槽内容被新终态覆盖）
        if let Some(ref key) = input.dedup_key {
            if self.last_seen.contains_key(key) {
                if let Some(idx) = self
                    .queue
                    .iter()
                    .position(|item| item.dedup_key.as_deref() == Some(key.as_str()))
                {
                    let replaced = &mut self.queue[idx];
                    replaced.turn = input.turn;
                    replaced.enqueued_at = Instant::now();
                    self.last_seen.insert(key.clone(), Instant::now());
                    return EnqueueOutcome::ReplacedDedup;
                }
            }
        }

        // 上限检查：满时尝试丢最老非用户消息腾位
        // M14 修复：牺牲项按 enqueued_at 最早选取（时间序）——原 position 首个
        // 非用户项是优先级序的队首，尾部更老的低优先级项（Perception）永不被丢，
        // 与头注释「丢弃最老非用户消息」矛盾。
        if self.queue.len() >= MAX_PENDING_ITEMS {
            let victim = self
                .queue
                .iter()
                .enumerate()
                .filter(|(_, item)| !item.is_user_message())
                .min_by_key(|(_, item)| item.enqueued_at)
                .map(|(idx, _)| idx);
            if let Some(idx) = victim {
                self.queue.remove(idx);
                self.insert_by_priority(input);
                return EnqueueOutcome::DroppedOldestNonUser;
            }
            // 全部为用户消息：拒绝，用户消息永不被挤出（调用方记日志）
            return EnqueueOutcome::RejectedFull;
        }

        self.insert_by_priority(input);
        EnqueueOutcome::Accepted
    }

    /// 弹出最高优先级项（队首，同优 FIFO 已由插入顺序保证）。
    pub fn pop_front(&mut self) -> Option<PendingInput> {
        self.queue.pop_front()
    }

    /// 按 turn_id 取消：从队列中移除匹配项，返回移除数量。
    pub fn cancel_by_turn_id(&mut self, turn_id: &str) -> usize {
        let before = self.queue.len();
        self.queue.retain(|item| item.turn_id() != turn_id);
        before - self.queue.len()
    }

    /// 按 dedup_key（委托 task_id）取消：从队列中移除匹配项并清去重记录，返回移除数量。
    pub fn cancel_by_dedup_key(&mut self, dedup_key: &str) -> usize {
        let before = self.queue.len();
        self.queue
            .retain(|item| item.dedup_key.as_deref() != Some(dedup_key));
        let removed = before - self.queue.len();
        if removed > 0 {
            self.last_seen.remove(dedup_key);
        }
        removed
    }

    fn insert_by_priority(&mut self, input: PendingInput) {
        let dedup_key = input.dedup_key.clone();
        let priority = input.priority;
        // 同优段末尾插入（FIFO）：找第一个 priority > 新项的索引
        let insert_at = self
            .queue
            .iter()
            .position(|item| item.priority > priority)
            .unwrap_or(self.queue.len());
        self.queue.insert(insert_at, input);
        if let Some(key) = dedup_key {
            self.last_seen.insert(key, Instant::now());
        }
    }

    fn prune_stale_dedup(&mut self) {
        let now = Instant::now();
        self.last_seen
            .retain(|_, ts| now.duration_since(*ts) < DEDUP_WINDOW);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai_chat::types::TurnKind;
    use crate::session_loop::types::{TurnInput, TurnSource};

    fn make_turn(id: &str, session: &str) -> TurnInput {
        TurnInput {
            turn_id: id.into(),
            session_id: session.into(),
            turn_kind: TurnKind::Normal,
            source: TurnSource::UserMessage,
            user_message: Some(format!("msg {id}")),
            system_prompt_override: None,
            turn_limits: None,
            request: None,
        }
    }

    fn user_input(id: &str, session: &str) -> PendingInput {
        PendingInput::new(PRIORITY_USER, make_turn(id, session), None)
    }

    fn notification_input(id: &str, session: &str, task_id: &str) -> PendingInput {
        let mut turn = make_turn(id, session);
        turn.source = TurnSource::Notification(task_id.into());
        PendingInput::new(PRIORITY_NOTIFICATION, turn, Some(task_id.into()))
    }

    #[test]
    fn priority_user_before_notification_before_timer() {
        let mut q = PendingQueue::new();
        let mut t = make_turn("t3", "s");
        t.source = TurnSource::GoalCompletion;
        q.enqueue(PendingInput::new(PRIORITY_TIMER, t, None));
        q.enqueue(notification_input("n1", "s", "T1"));
        q.enqueue(user_input("u1", "s"));

        assert_eq!(q.pop_front().unwrap().turn_id(), "u1", "user 最优先");
        assert_eq!(q.pop_front().unwrap().turn_id(), "n1", "notification 次之");
        assert_eq!(q.pop_front().unwrap().turn_id(), "t3", "timer 最后");
        assert!(q.is_empty());
    }

    #[test]
    fn same_priority_fifo() {
        let mut q = PendingQueue::new();
        for i in 0..5 {
            q.enqueue(user_input(&format!("u{i}"), "s"));
        }
        let order: Vec<String> = (0..5)
            .map(|_| q.pop_front().unwrap().turn_id().to_string())
            .collect();
        assert_eq!(order, vec!["u0", "u1", "u2", "u3", "u4"], "同优 FIFO");
    }

    #[test]
    fn dedup_replaces_same_task_id() {
        let mut q = PendingQueue::new();
        q.enqueue(notification_input("n1", "s", "T1"));
        // 同一 task_id 5s 内再次到达 → 替换旧槽（同任务多终态以最后到达为准）
        let outcome = q.enqueue(notification_input("n2", "s", "T1"));
        assert_eq!(outcome, EnqueueOutcome::ReplacedDedup);
        assert_eq!(q.len(), 1, "同 task_id 去重后只留一个槽");
        assert_eq!(q.peek_front().unwrap().turn_id(), "n2", "旧槽被新终态覆盖");
    }

    #[test]
    fn dedup_window_expires() {
        let mut q = PendingQueue::new();
        q.enqueue(notification_input("n1", "s", "T1"));
        // 手动让 last_seen 过期（模拟超过 5s）
        q.last_seen
            .insert("T1".into(), Instant::now() - Duration::from_secs(6));
        let outcome = q.enqueue(notification_input("n2", "s", "T1"));
        assert_eq!(outcome, EnqueueOutcome::Accepted, "窗口过期视为新事件");
        assert_eq!(q.len(), 2);
    }

    #[test]
    fn cap_drops_oldest_non_user() {
        let mut q = PendingQueue::new();
        // 先塞满 49 个 notification（priority 1）+ 1 个 user
        for i in 0..49 {
            q.enqueue(notification_input(&format!("n{i}"), "s", &format!("T{i}")));
        }
        q.enqueue(user_input("u0", "s"));
        assert_eq!(q.len(), MAX_PENDING_ITEMS);

        // 再入一条 notification → 丢最老非用户消息（最早的 notification n0）腾位
        let outcome = q.enqueue(notification_input("n49", "s", "T49"));
        assert_eq!(outcome, EnqueueOutcome::DroppedOldestNonUser);
        assert_eq!(q.len(), MAX_PENDING_ITEMS);
        assert!(q.has_user_message(), "user 消息仍在");
        assert_eq!(q.peek_front().unwrap().turn_id(), "u0", "user 不被挤出");
    }

    #[test]
    fn user_message_never_dropped() {
        let mut q = PendingQueue::new();
        for i in 0..MAX_PENDING_ITEMS {
            q.enqueue(user_input(&format!("u{i}"), "s"));
        }
        assert_eq!(q.len(), MAX_PENDING_ITEMS);
        let outcome = q.enqueue(user_input("u-over", "s"));
        assert_eq!(outcome, EnqueueOutcome::RejectedFull);
        assert_eq!(q.len(), MAX_PENDING_ITEMS);
    }

    #[test]
    fn cancel_by_turn_id_removes() {
        let mut q = PendingQueue::new();
        q.enqueue(user_input("u1", "s"));
        q.enqueue(user_input("u2", "s"));
        q.enqueue(user_input("u3", "s"));
        assert_eq!(q.cancel_by_turn_id("u2"), 1);
        assert_eq!(q.len(), 2);
        assert_eq!(q.pop_front().unwrap().turn_id(), "u1");
        assert_eq!(q.pop_front().unwrap().turn_id(), "u3");
    }

    #[test]
    fn cancel_by_dedup_key_removes_and_clears() {
        let mut q = PendingQueue::new();
        q.enqueue(notification_input("n1", "s", "T1"));
        assert_eq!(q.cancel_by_dedup_key("T1"), 1);
        assert!(q.is_empty());
        // 清除后同一 task_id 重新入队 → 不被去重
        assert_eq!(
            q.enqueue(notification_input("n2", "s", "T1")),
            EnqueueOutcome::Accepted
        );
    }
}
