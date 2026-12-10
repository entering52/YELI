// runtime 会话层 — 照搬 codex Session + submission_loop（2026-08-27 大爆炸重构）
// 对应 codex: core/src/session/handlers.rs submission_loop + session/turn_input.rs
//   （start_or_steer）+ core/src/session/mod.rs run（select 双通道）。
// 迁移自: session_loop/mod.rs（actor 主循环 + L2 GoalEngine 编排 + 心跳泵 + 1c 未认领表）。
// 单环不变量保持: 全进程唯一调用 run_chat_stream 的地方 = runtime::turn::run_turn（本模块
//   submission_loop 经 start_turn 驱动）。事件总线/单 actor 模型替换为 per-thread
//   submission_loop（Op 串行消费）+ ThreadStore rollout 持久化。

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::{broadcast, mpsc, Mutex as AsyncMutex};

use crate::ai_chat::tools::todo::{TodoItem, TodoStore};
use crate::ai_chat::types::{CancelToken, ChatMessage, ChatRequest, TurnKind};
use crate::events::{
    AgentProgressPayload, GoalDecompStepWire, GoalDecompositionPayload, GoalPauseReasonPayload,
    GoalStatePayload, TurnCompletedPayload, EVENT_AGENT_PROGRESS, EVENT_GOAL_DECOMPOSITION,
    EVENT_GOAL_STATE, EVENT_TURN_COMPLETED,
};
use crate::runtime::context::ContextManager;
use crate::runtime::history::{detect_mid_turn, now_ms, RolloutItem};
use crate::runtime::protocol::{
    ActiveTurnSnapshot, GoalOp, InterAgentKind, InterAgentMessage, Op, SessionId, ThreadEvent,
    ThreadId, TurnInputPayload, TurnInputRequest, TurnInputSubmission,
};
use crate::runtime::thread_store::{
    AppendThreadItemsParams, CreateThreadParams, LocalThreadStore, ThreadStore,
};
use crate::runtime::turn::run_turn;
use crate::session_loop::goal_checkpoint::{GoalCheckpoint, CUA_PLAN_UNAVAILABLE};
use crate::session_loop::goal_engine::{
    GoalControlAction, GoalEngine, GoalReport, GoalState, GoalStatus, InFlightKind, PauseReason,
    StationarityAction, StepOutcome, StepTurnResult,
};
use crate::session_loop::notification_drainer::NotificationDrainer;
use crate::session_loop::types::{
    TurnClaimResult, TurnInput, TurnLimits, TurnOutcome, TurnSource, UnclaimedTurn,
};

/// 输入优先级（对齐旧 PendingQueue 常量语义）。用户消息最高，goal 汇报同层，通知最低。
pub const PRIORITY_USER: u8 = 0;
pub const PRIORITY_GOAL_REPORT: u8 = 0;
pub const PRIORITY_NOTIFICATION: u8 = 1;
/// 会话级输入队列上限（溢出丢最老非用户消息并记日志）。
pub const MAX_INPUT_ITEMS: usize = 50;

// ─── 1c 累积契约（迁移自旧 session_loop/mod.rs §7）───
/// 未认领 turn 保留时长（24h）。
pub(crate) const UNCLAIMED_TTL_MS: i64 = 24 * 60 * 60 * 1000;
/// 未认领 turn 表上限（超出丢弃最老，记日志）。
pub(crate) const UNCLAIMED_MAX_ENTRIES: usize = 50;
/// 单 turn partial/full 文本上界（~100KB，超限截断记日志）。
pub(crate) const UNCLAIMED_TEXT_MAX_CHARS: usize = 100_000;

/// 1c 累积记录（claim_turn / turn_poll 服务；迁移自旧 mod.rs）。
pub(crate) struct UnclaimedTurnRecord {
    pub session_id: String,
    pub partial_text: String,
    pub full_text: Option<String>,
    pub context: Option<String>,
    pub created_at: i64,
    pub claimed_by: Option<String>,
}

/// 会话级输入队列项（优先级 + FIFO；TurnInputRequest 为载荷）。
struct QueuedInput {
    priority: u8,
    request: TurnInputRequest,
    /// M14 修复：入队时刻——队满牺牲项按时间序（真正最老）选取，
    /// 而非队列位置序（队首非用户项是优先级最高者，未必最老）。
    enqueued_at: std::time::Instant,
}

/// 会话级待处理输入队列（用户消息优先，同优 FIFO，上限 50）。
#[derive(Default)]
struct InputQueue {
    queue: VecDeque<QueuedInput>,
}

impl InputQueue {
    fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    fn enqueue(&mut self, priority: u8, request: TurnInputRequest) -> bool {
        if self.queue.len() >= MAX_INPUT_ITEMS {
            // 丢最老非用户消息（用户消息永不挤出）；全为用户消息则拒绝。
            // M14 修复：按 enqueued_at 最早选取（时间序），原 position 首个
            // 非用户项是优先级序的队首（如 Notification），尾部更老的
            // 低优先级项（Perception）反而永不被丢。
            let victim = self
                .queue
                .iter()
                .enumerate()
                .filter(|(_, i)| i.priority != PRIORITY_USER)
                .min_by_key(|(_, i)| i.enqueued_at)
                .map(|(idx, _)| idx);
            match victim {
                Some(idx) => {
                    self.queue.remove(idx);
                }
                None => return false,
            }
        }
        let insert_at = self
            .queue
            .iter()
            .position(|item| item.priority > priority)
            .unwrap_or(self.queue.len());
        self.queue.insert(
            insert_at,
            QueuedInput {
                priority,
                request,
                enqueued_at: std::time::Instant::now(),
            },
        );
        true
    }

    fn pop_front(&mut self) -> Option<TurnInputRequest> {
        self.queue.pop_front().map(|i| i.request)
    }

    fn cancel_by_turn_id(&mut self, turn_id: &str) -> usize {
        let before = self.queue.len();
        self.queue.retain(|i| i.request.turn_id != turn_id);
        before - self.queue.len()
    }
}

/// 运行中回合跟踪（submission_loop 局部状态；迁移自旧 mod.rs）。
/// pub(crate)：CUA 步骤回合（runtime/cua_goal.rs）与 LLM 回合共用 begin_turn 簿记。
pub(crate) struct RunningTurn {
    pub(crate) turn_id: String,
    pub(crate) source: TurnSource,
    pub(crate) cancel: CancelToken,
    /// GoalStep 回合所属目标（goal_cancel / goal_pause 定位运行中步骤回合用）。
    pub(crate) goal_id: Option<String>,
    /// GoalStep 回合种类（缺陷 H：Repair 超时降级判定用；非 GoalStep 回合为 None）。
    pub(crate) goal_kind: Option<InFlightKind>,
    /// 回合任务 JoinHandle（shutdown 时等待 turn 完成，避免 rollout 写入竞争）。
    pub(crate) join_handle: tauri::async_runtime::JoinHandle<()>,
}

/// 回合完成通知（spawned 回合任务 → submission_loop）。
pub(crate) struct TurnCompletion {
    pub(crate) turn_id: String,
    pub(crate) session_id: String,
    pub(crate) outcome: TurnOutcome,
}

/// Session — 一个线程的运行时（对应 codex Session）。
/// 拥有: submission_loop 任务、in-memory 上下文、pending_input（steer 队列）、
///       GoalEngine sidecar、NotificationDrainer、1c 未认领表、turn token 表。
pub struct Session {
    pub thread_id: ThreadId,
    pub session_id: SessionId,
    pub store: LocalThreadStore,
    context: AsyncMutex<ContextManager>,
    /// steer 注入的待排空输入（run_turn 循环内 drain；codex pending input 语义）。
    pending_input: AsyncMutex<Vec<TurnInputRequest>>,
    /// 会话级待处理输入队列（优先级: 用户 > goal 汇报 > 通知）。
    input_queue: AsyncMutex<InputQueue>,
    /// 线程事件广播（app_server 桥消费 → 前端通知）。
    events: broadcast::Sender<ThreadEvent>,
    /// L2 GoalEngine sidecar（原样迁移；跨任务访问经 tokio Mutex）。
    pub(crate) goal_engine: AsyncMutex<GoalEngine>,
    /// 重启只恢复 CUA 归属，永不重建专用计划/预算。与 GoalState wire 分离；
    /// 生命周期内保持此闩锁（包括压栈、再次保存），同 ID 不能靠重新注册解锁。
    restored_cua_goal: Option<(String, Vec<String>)>,
    /// 委托终态过滤器 + 隐藏回合合成器（原样迁移）。
    drainer: NotificationDrainer,
    /// turn_id → CancelToken（Op::Interrupt 注入）。pub(crate)：CUA 步骤回合共用注册。
    pub(crate) turn_tokens: AsyncMutex<HashMap<String, CancelToken>>,
    /// 1c 未认领回合累积表（std Mutex：EVENT_STREAM 监听回调与命令共用，临界区极短）。
    pub(crate) unclaimed_turns: StdMutex<HashMap<String, UnclaimedTurnRecord>>,
    /// 活动回合观测槽（std Mutex：begin_turn / handle_turn_end 写，status_snapshot 读；
    /// codex ThreadState.active_turn_snapshot 语义——submission_loop 局部 running_turn
    /// 对外不可见，快照经此槽暴露）。pub(crate)：CUA 步骤回合共用。
    pub(crate) active_turn: StdMutex<Option<ActiveTurnSnapshot>>,
    /// resume 载入历史是否中止在回合中途（spawn 时 detect_mid_turn 一次性判定；
    /// codex snapshot_turn_state.ends_mid_turn 语义——崩溃/强杀恢复线索）。
    ends_mid_turn: bool,
    /// 关机翻转标志（RuntimeState::shutdown_all 置 false）。
    pub running: Arc<AtomicBool>,
    /// Op 提交通道（外部入口 = RuntimeState / commands 适配层）。
    op_tx: mpsc::Sender<Op>,
    /// 本线程是否为子代理线程（AgentControl 派生；影响完成通知路由）。
    pub parent_thread: Option<ThreadId>,
    /// 压缩进行中标志（Op::Compact 异步任务与 run_turn 内 auto-compact 并发门控；
    /// Drop 守卫复位——任务异常退出不会卡死后续压缩）。
    pub(crate) compacting: Arc<AtomicBool>,
}

impl Session {
    /// 启动一个线程运行时（对应 codex Session::new + run）。
    /// 建档责任在调用方（codex spawn_thread 语义）: 调用前须已完成 store 建档
    /// （create_thread / fork_thread / resume_thread——live recorder 或索引行就位），
    /// 本函数只构建 Session + spawn submission_loop，不触碰 ThreadStore 建档面。
    pub async fn spawn<R: tauri::Runtime>(
        app: &AppHandle<R>,
        store: LocalThreadStore,
        params: CreateThreadParams,
        initial_history: Vec<RolloutItem>,
    ) -> Result<
        (
            Arc<Session>,
            mpsc::Sender<Op>,
            broadcast::Receiver<ThreadEvent>,
        ),
        String,
    > {
        // resume 检测: 载入历史中止在回合中途（崩溃/强杀恢复线索；一次性判定）。
        let mid = detect_mid_turn(&initial_history);
        let context = ContextManager::from_stored(initial_history);
        let (op_tx, op_rx) = mpsc::channel::<Op>(256);
        let (ev_tx, ev_rx) = broadcast::channel::<ThreadEvent>(128);
        let running = Arc::new(AtomicBool::new(true));
        crate::session_loop::goal_checkpoint::cleanup_stale_checkpoints(app);
        let checkpoint =
            crate::session_loop::goal_checkpoint::load_checkpoint(app, &params.thread_id);
        let restored_cua_goal = checkpoint
            .as_ref()
            .and_then(|cp| cp.cua_ownership().map(|ids| (cp.goal_id.clone(), ids)));
        let sess = Arc::new(Session {
            thread_id: params.thread_id.clone(),
            session_id: params.session_id.clone(),
            store,
            context: AsyncMutex::new(context),
            pending_input: AsyncMutex::new(Vec::new()),
            input_queue: AsyncMutex::new(InputQueue::default()),
            events: ev_tx,
            goal_engine: AsyncMutex::new(GoalEngine::new()),
            restored_cua_goal,
            drainer: NotificationDrainer::new(),
            turn_tokens: AsyncMutex::new(HashMap::new()),
            unclaimed_turns: StdMutex::new(HashMap::new()),
            active_turn: StdMutex::new(None),
            ends_mid_turn: mid.ends_mid_turn,
            running: running.clone(),
            op_tx: op_tx.clone(),
            parent_thread: params.parent_thread.clone(),
            compacting: Arc::new(AtomicBool::new(false)),
        });

        // 注册即由 RAII 接管；spawn 的 future 尚未 poll/异常退出也不会泄漏监听。
        let listeners = listeners::SessionListeners::register(&sess, app);
        // ThreadStarted 事件（对应 codex SessionConfigured 首事件契约）。
        sess.send_event(ThreadEvent::ThreadStarted {
            thread_id: sess.thread_id.clone(),
        });
        crate::emit_log(
            app,
            "info",
            "Runtime",
            &format!(
                "线程已启动（thread={} session={} parent={:?}）",
                sess.thread_id, sess.session_id, sess.parent_thread
            ),
        );
        if mid.ends_mid_turn {
            crate::emit_log(
                app,
                "warn",
                "Runtime",
                &format!(
                    "resume 历史中止在回合中途（thread={} 截断回合 turn_id={:?}）——上次运行未正常收束（崩溃/强杀）",
                    sess.thread_id, mid.turn_id
                ),
            );
        }

        // Phase 11: 目标检查点恢复——上次运行未完成的目标从最近步骤边界续跑
        // （completed 步骤不重跑；普通目标可 resume，CUA 缺专用计划则禁止继续）。
        if let Some(cp) = checkpoint {
            let completed = cp.completed_count();
            let restored_terminal = {
                let mut ge = sess.goal_engine.lock().await;
                ge.restore_from_checkpoint(cp);
                // M13 修复：全步骤完成的检查点恢复为 Completed（终态）——
                // 同时清理检查点（目标生命周期结束），防反复复活。
                ge.active
                    .as_ref()
                    .is_some_and(|a| matches!(a.status, GoalStatus::Completed))
            };
            if restored_terminal {
                crate::session_loop::goal_checkpoint::remove_checkpoint(app, &sess.thread_id);
            }
            // 步骤镜像同步 TodoStore（前端计划卡可见恢复进度）。
            sync_goal_steps_to_todo(&sess, app).await;
            if !restored_terminal {
                if let Some((goal_id, _)) = &sess.restored_cua_goal {
                    pause_unavailable_cua_goal(&sess, app, goal_id).await;
                }
            }
            crate::emit_log(
                app,
                "info",
                "Runtime",
                &format!(
                    "目标检查点已恢复（thread={} goal={}，已完成 {completed} 步，{}）",
                    sess.thread_id,
                    sess.goal_engine
                        .lock()
                        .await
                        .active
                        .as_ref()
                        .map(|a| a.goal_id.clone())
                        .unwrap_or_default(),
                    if restored_terminal {
                        "全部完成"
                    } else if sess.restored_cua_goal.is_some() {
                        CUA_PLAN_UNAVAILABLE
                    } else {
                        "Paused 等待 resume"
                    }
                ),
            );
        }

        let loop_sess = sess.clone();
        let loop_app = app.clone();
        tauri::async_runtime::spawn(async move {
            submission_loop(loop_sess, loop_app, op_rx, listeners).await;
        });
        Ok((sess, op_tx, ev_rx))
    }

    /// 从既有 rollout 恢复线程（对应 codex resume_thread + history 重建）。
    pub async fn resume<R: tauri::Runtime>(
        app: &AppHandle<R>,
        store: LocalThreadStore,
        thread_id: ThreadId,
    ) -> Result<
        (
            Arc<Session>,
            mpsc::Sender<Op>,
            broadcast::Receiver<ThreadEvent>,
        ),
        String,
    > {
        let stored = store
            .load_history(crate::runtime::thread_store::LoadThreadHistoryParams {
                thread_id: thread_id.clone(),
                include_archived: false,
            })
            .await?;
        let meta_session = stored
            .items
            .iter()
            .find_map(|i| match i {
                RolloutItem::SessionMeta(m) => Some(m.session_id.clone()),
                _ => None,
            })
            .unwrap_or_else(|| "default".into());
        store.resume_thread(&thread_id).await?;
        Self::spawn(
            app,
            store,
            CreateThreadParams {
                thread_id,
                session_id: meta_session,
                title: String::new(),
                originator: "main".into(),
                forked_from: None,
                parent_thread: None,
                rollout_id: None,
                history_base: None,
                interrupted_turn: None,
            },
            stored.items,
        )
        .await
    }

    /// 外部 Op 提交端（RuntimeState / agent_control 用）。
    pub fn op_sender(&self) -> mpsc::Sender<Op> {
        self.op_tx.clone()
    }

    /// 线程事件订阅端（app_server 桥用）。
    pub fn subscribe(&self) -> broadcast::Receiver<ThreadEvent> {
        self.events.subscribe()
    }

    /// in-memory 上下文访问（run_turn / compact 共用）。
    pub fn context(&self) -> &AsyncMutex<ContextManager> {
        &self.context
    }

    /// 记录条目: in-memory 上下文 + rollout 追加（run_turn / compact 调用）。
    pub async fn record_item(&self, item: RolloutItem) {
        let recorded = self.context.lock().await.record(item.clone());
        let _ = self
            .store
            .append_items(AppendThreadItemsParams {
                thread_id: self.thread_id.clone(),
                items: vec![recorded],
            })
            .await;
    }

    /// 线程事件广播（对应 codex send_event → app-server Notifications；无订阅者时忽略）。
    pub fn send_event(&self, event: ThreadEvent) {
        let _ = self.events.send(event);
    }

    /// steer 注入（codex steer_input 语义）: 活动回合运行中把输入塞进 pending 队列，
    /// 由 run_turn 循环在采样边界 drain。返回 false = 无活动回合（调用方转 start）。
    pub async fn steer_input(&self, request: TurnInputRequest) -> bool {
        self.pending_input.lock().await.push(request);
        true
    }

    /// run_turn 循环 drain steer 注入的输入。
    pub async fn take_pending_input(&self) -> Vec<TurnInputRequest> {
        std::mem::take(&mut *self.pending_input.lock().await)
    }

    pub async fn has_pending_input(&self) -> bool {
        !self.pending_input.lock().await.is_empty()
    }

    /// 模型请求折叠上下文（context_fold 工具调用）；`summary` = 交接摘要，None = 无摘要重置。
    pub async fn request_context_fold(&self, summary: Option<String>) {
        self.context.lock().await.request_context_fold(summary);
    }

    /// 取走折叠请求（get-and-clear；turn 循环 should_roll_over / pre-sampling 消费）。
    pub async fn take_context_fold_request(&self) -> Option<Option<String>> {
        self.context.lock().await.take_context_fold_request()
    }

    /// 活动回合快照（None = 空闲；codex ThreadState.active_turn_snapshot）。
    pub fn active_turn_snapshot(&self) -> Option<ActiveTurnSnapshot> {
        self.active_turn.lock().ok().and_then(|g| g.clone())
    }

    /// resume 载入历史是否中止在回合中途（spawn 时一次性判定）。
    pub fn ends_mid_turn(&self) -> bool {
        self.ends_mid_turn
    }

    /// 清空活动回合槽（关机兜底：cancel_all_turns 后 TurnCompletion 不会再被消费）。
    pub fn clear_active_turn(&self) {
        if let Ok(mut g) = self.active_turn.lock() {
            *g = None;
        }
    }

    /// 待处理队列是否为空。
    pub async fn queue_empty(&self) -> bool {
        self.input_queue.lock().await.is_empty()
    }

    /// I-1 关机兜底：取消所有运行中回合的 CancelToken。
    pub async fn cancel_all_turns(&self) {
        let mut tokens = self.turn_tokens.lock().await;
        for token in tokens.values() {
            token.cancel();
        }
        tokens.clear();
        self.clear_active_turn();
    }

    // ─── 1c 渲染交接：累积 + 认领 + 轮询（迁移自旧 mod.rs）─────────

    /// 登记一个未认领回合（start_turn 启动隐藏/用户回合前调用）。
    pub(crate) fn register_unclaimed_turn(
        &self,
        turn_id: &str,
        session_id: &str,
        context: Option<String>,
    ) -> bool {
        let mut guard = match self.unclaimed_turns.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        if guard.len() >= UNCLAIMED_MAX_ENTRIES {
            let oldest = guard
                .iter()
                .filter(|(_, r)| r.claimed_by.is_none())
                .min_by_key(|(_, r)| r.created_at)
                .map(|(id, _)| id.clone())
                .or_else(|| {
                    guard
                        .iter()
                        .min_by_key(|(_, r)| r.created_at)
                        .map(|(id, _)| id.clone())
                });
            if let Some(oldest) = oldest {
                guard.remove(&oldest);
            }
        }
        guard.insert(
            turn_id.to_string(),
            UnclaimedTurnRecord {
                session_id: session_id.to_string(),
                partial_text: String::new(),
                full_text: None,
                context,
                created_at: now_ms(),
                claimed_by: None,
            },
        );
        true
    }

    /// `claim_turn` 核心逻辑（commands 适配层薄包装）。
    pub(crate) fn try_claim_turn(
        &self,
        turn_id: &str,
        window_label: &str,
    ) -> Result<TurnClaimResult, String> {
        let mut guard = self
            .unclaimed_turns
            .lock()
            .map_err(|e| format!("unclaimed_turns 锁中毒: {e}"))?;
        let now = now_ms();
        if let Some(r) = guard.get(turn_id) {
            if now - r.created_at > UNCLAIMED_TTL_MS {
                guard.remove(turn_id);
                return Ok(rejected_claim("已过期"));
            }
        }
        guard.retain(|_, r| now - r.created_at <= UNCLAIMED_TTL_MS);
        match guard.get_mut(turn_id) {
            None => Ok(rejected_claim("turn 不存在")),
            Some(record) => {
                if record.claimed_by.is_some() {
                    return Ok(rejected_claim("已认领"));
                }
                record.claimed_by = Some(window_label.to_string());
                match &record.full_text {
                    Some(full) => Ok(TurnClaimResult {
                        accepted: true,
                        reason: None,
                        mode: "retrofill".into(),
                        partial_text: None,
                        full_text: Some(full.clone()),
                        context: record.context.clone(),
                    }),
                    None => Ok(TurnClaimResult {
                        accepted: true,
                        reason: None,
                        mode: "live".into(),
                        partial_text: Some(record.partial_text.clone()),
                        full_text: None,
                        context: record.context.clone(),
                    }),
                }
            }
        }
    }

    /// `turn_poll` 核心逻辑：返回该 session 未认领 + 已完成（full_text Some）的 turns。
    pub(crate) fn poll_unclaimed(&self, session_id: &str) -> Result<Vec<UnclaimedTurn>, String> {
        let mut guard = self
            .unclaimed_turns
            .lock()
            .map_err(|e| format!("unclaimed_turns 锁中毒: {e}"))?;
        let now = now_ms();
        guard.retain(|_, r| now - r.created_at <= UNCLAIMED_TTL_MS);
        let mut out: Vec<UnclaimedTurn> = guard
            .iter()
            .filter(|(_, r)| r.session_id == session_id && r.claimed_by.is_none())
            .filter_map(|(turn_id, r)| {
                r.full_text.as_ref().map(|full| UnclaimedTurn {
                    turn_id: turn_id.clone(),
                    session_id: r.session_id.clone(),
                    full_text: full.clone(),
                })
            })
            .collect();
        out.sort_by(|a, b| a.turn_id.cmp(&b.turn_id));
        Ok(out)
    }

    /// 窗口销毁释放该窗口全部认领（lib.rs WindowEvent::Destroyed 钩子调用）。
    pub fn release_claims_for_window(&self, window_label: &str) -> usize {
        let mut guard = match self.unclaimed_turns.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        let mut released = 0;
        for r in guard.values_mut() {
            if r.claimed_by.as_deref() == Some(window_label) {
                r.claimed_by = None;
                released += 1;
            }
        }
        released
    }
}

/// claim_turn 预期拒绝响应。
pub(crate) fn rejected_claim(reason: &str) -> TurnClaimResult {
    TurnClaimResult {
        accepted: false,
        reason: Some(reason.into()),
        mode: String::new(),
        partial_text: None,
        full_text: None,
        context: None,
    }
}

// ──────────────────────────────────────────────
// submission_loop（照搬 codex handlers.rs submission_loop 骨架）
// ──────────────────────────────────────────────

/// 提交循环: 逐个串行消费 Op；回合完成通知经 turn_done 通道并入 select（保持旧
/// actor「事件→pump」驱动节奏，即 codex 中由 task 系统回投 Op 的角色）。
/// 退出条件: Op::Shutdown / 所有提交端关闭 / running=false。
async fn submission_loop<R: tauri::Runtime>(
    sess: Arc<Session>,
    app: AppHandle<R>,
    mut rx_sub: mpsc::Receiver<Op>,
    mut listeners: listeners::SessionListeners<R>,
) {
    let mut shutdown_received = false;
    let (turn_done_tx, mut turn_done_rx) = mpsc::channel::<TurnCompletion>(4);
    let mut running_turn: Option<RunningTurn> = None;

    loop {
        if !sess.running.load(Ordering::Relaxed) {
            break;
        }
        tokio::select! {
            sub = rx_sub.recv() => match sub {
                Some(op) => {
                    let should_exit = handle_op(&sess, &app, &mut running_turn, &turn_done_tx, op).await;
                    if should_exit {
                        shutdown_received = true;
                        break;
                    }
                }
                None => break, // 所有提交端 drop → 通道关闭，退出
            },
            done = turn_done_rx.recv() => if let Some(done) = done {
                handle_turn_end(&sess, &app, &mut running_turn, done).await;
            },
        }
        if !sess.running.load(Ordering::Relaxed) {
            break;
        }
        // 心跳泵：任何 Op / 回合结束都触发一轮泵（对齐旧 actor 主循环节奏）。
        pump(&sess, &app, &turn_done_tx, &mut running_turn).await;
    }

    // 关机开始即停止监听/置 running=false；先清理，再 await 回合及落盘收口。
    listeners.shutdown();
    rx_sub.close();
    // 收口: rollout 落盘 + zstd 压缩（对应 codex shutdown → live_thread.shutdown）。
    sess.cancel_all_turns().await;
    // 等待运行中回合完成（避免 rollout 写入竞争）：10s 超时后放弃等待。
    if let Some(rt) = running_turn.take() {
        match tokio::time::timeout(Duration::from_secs(10), rt.join_handle).await {
            Ok(Ok(())) => {
                tracing::debug!("运行中回合已完成（turn_id={}）", rt.turn_id);
            }
            Ok(Err(e)) => {
                tracing::warn!("运行中回合任务 panic（turn_id={}）: {e}", rt.turn_id);
            }
            Err(_) => {
                tracing::warn!(
                    "运行中回合超时未完成（turn_id={}），强制继续 shutdown",
                    rt.turn_id
                );
            }
        }
    }
    // 压缩任务在 submission_loop 外运行（Op::Compact 异步化）: 有界等待其收尾，
    // 避免压缩 append 与 rollout zstd 收口交错产生孤儿 .jsonl。
    wait_compaction_done(&sess, &app, Duration::from_secs(10)).await;
    if let Err(e) = sess.store.shutdown_thread(&sess.thread_id).await {
        crate::emit_log(
            &app,
            "warn",
            "Runtime",
            &format!("线程收口失败（thread={}）: {e}", sess.thread_id),
        );
    }
    sess.send_event(ThreadEvent::ThreadClosed {
        thread_id: sess.thread_id.clone(),
    });
    crate::emit_log(
        &app,
        "info",
        "Runtime",
        &format!(
            "submission_loop 退出（thread={} explicit={}）",
            sess.thread_id, shutdown_received
        ),
    );
}

/// 有界等待进行中的压缩收尾（submission_loop 退出路径；压缩任务在循环外运行）。
async fn wait_compaction_done<R: tauri::Runtime>(
    sess: &Session,
    app: &AppHandle<R>,
    timeout: Duration,
) {
    let deadline = tokio::time::Instant::now() + timeout;
    while sess.compacting.load(Ordering::SeqCst) {
        if tokio::time::Instant::now() >= deadline {
            crate::emit_log(app, "warn", "Runtime", "压缩收尾等待超时（继续关机）");
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Op 分发（对应 codex submission_loop 的 match sub.op 臂）。返回 true = 退出循环。
async fn handle_op<R: tauri::Runtime>(
    sess: &Arc<Session>,
    app: &AppHandle<R>,
    running_turn: &mut Option<RunningTurn>,
    turn_done_tx: &mpsc::Sender<TurnCompletion>,
    op: Op,
) -> bool {
    match op {
        Op::TurnInput { request, reply } => {
            let result = start_or_steer(sess, app, running_turn, turn_done_tx, *request).await;
            let _ = reply.send(result);
            false
        }
        Op::Interrupt { turn_id } => {
            interrupt(sess, app, running_turn, turn_id).await;
            false
        }
        Op::InterAgentCommunication { message } => {
            inter_agent_communication(sess, app, running_turn, message).await;
            false
        }
        Op::Compact => {
            // 异步 CompactTask（codex spawn_task(CompactTask) 语义）: submission_loop
            // 不被摘要 LLM 调用阻塞。并发门控在 run_compact 内（与 run_turn 内
            // auto/pre-sampling 压缩共用同一 AtomicBool）。
            let sess = sess.clone();
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                if let Err(e) = crate::runtime::compact::run_compact(&sess, &app, "manual").await {
                    crate::emit_log(&app, "warn", "Runtime", &format!("手动压缩失败: {e}"));
                }
            });
            false
        }
        Op::ThreadRollback { num_turns } => {
            thread_rollback(sess, app, running_turn, num_turns).await;
            false
        }
        Op::Goal(goal_op) => {
            handle_goal_op(sess, app, running_turn, goal_op).await;
            false
        }
        Op::Pump => {
            // 无负载唤醒（drainer 终态入队后注入）：handle_op 不做事，select 返回后主循环统一跑 pump。
            crate::emit_log(app, "debug", "Runtime", "收到 Pump（驱动泵）");
            false
        }
        // 返回后循环立即由监听守卫在路由锁内置 running=false 并注销，再异步收口。
        Op::Shutdown => true,
    }
}

/// start_or_steer（照搬 codex turn_input.rs start_or_steer 决策骨架；yeli 裁剪）:
/// - 无活动回合 → 启动新回合（Started）。
/// - 活动回合为 GoalStep → 双 lane 抢占（pause(Preempted) + cancel）后入队（Queued），
///   用户回合结束后泵自动恢复目标。
/// - 其它活动回合（Normal/隐藏汇报）→ 入队（Queued）串行执行——yeli 前端契约
///   （request_id = turn_id 流过滤）要求新消息独立回合；steer 通道保留给
///   InterAgentCommunication 指令注入。
async fn start_or_steer<R: tauri::Runtime>(
    sess: &Arc<Session>,
    app: &AppHandle<R>,
    running_turn: &mut Option<RunningTurn>,
    turn_done_tx: &mpsc::Sender<TurnCompletion>,
    request: TurnInputRequest,
) -> Result<TurnInputSubmission, String> {
    // M2 修复：感知观察「有则更好」语义——submit_perception 三道闸与实际入列之间
    // 存在 TOCTOU 窗口（用户回合恰好启动）。此处（Op 处理串行点）直接丢弃，
    // 防止观察回合以 PRIORITY_USER 排队在用户回合结束后补跑（污染上下文）。
    if matches!(request.source, TurnSource::Perception) && running_turn.is_some() {
        crate::emit_log(app, "info", "Runtime", "感知观察已丢弃（用户回合运行中）");
        return Ok(TurnInputSubmission::Queued);
    }
    if running_turn.is_some() {
        // 双 lane 抢占: GoalStep 长回合运行中用户/IM 消息让位（用户回合结束后自动恢复）。
        preempt_goal_step_for_user(sess, app, running_turn).await;
        let queued = sess
            .input_queue
            .lock()
            .await
            .enqueue(PRIORITY_USER, request.clone());
        if !queued {
            // M14 修复：队满且全为用户消息——用户消息被拒属异常状态（上游有 50 上限），
            // 强制 warn 留痕（原静默返回 Queued，消息无声丢失无回执）。
            crate::emit_log(
                app,
                "warn",
                "Runtime",
                &format!(
                    "输入队列已满（{} 项全为用户消息），新用户消息被拒（turn_id={}）",
                    MAX_INPUT_ITEMS, request.turn_id
                ),
            );
            return Ok(TurnInputSubmission::Queued);
        }
        crate::emit_log(
            app,
            "info",
            "Runtime",
            &format!("输入已排队（活动回合运行中，turn_id={}）", request.turn_id),
        );
        return Ok(TurnInputSubmission::Queued);
    }
    start_turn(sess, app, turn_done_tx, running_turn, request.clone(), None).await;
    Ok(TurnInputSubmission::Started {
        turn_id: request.turn_id,
    })
}

/// 中断（对应 codex handlers interrupt + 旧 Event::CancelTurn 语义合并）:
/// 运行中（turn_id 匹配或 None=当前回合）CancelToken 中断 + 队列/drainer 待处理移除。
async fn interrupt<R: tauri::Runtime>(
    sess: &Arc<Session>,
    app: &AppHandle<R>,
    running_turn: &mut Option<RunningTurn>,
    turn_id: Option<String>,
) {
    let Some(target) = turn_id else {
        // 中断当前活动回合（无指定 turn_id）。
        if let Some(running) = running_turn.as_ref() {
            running.cancel.cancel();
            crate::emit_log(
                app,
                "info",
                "Runtime",
                &format!("中断运行中回合 {}", running.turn_id),
            );
        }
        return;
    };
    if let Some(running) = running_turn.as_ref() {
        if running.turn_id == target {
            running.cancel.cancel();
            crate::emit_log(app, "info", "Runtime", &format!("取消运行中回合 {target}"));
        }
    }
    let removed_queue = sess.input_queue.lock().await.cancel_by_turn_id(&target);
    let removed_drainer = sess.drainer.cancel_by_turn_id(&target);
    if removed_queue + removed_drainer > 0 {
        crate::emit_log(
            app,
            "info",
            "Runtime",
            &format!(
                "已从队列移除回合 {target}（queue={removed_queue}, drainer={removed_drainer}）"
            ),
        );
    }
}

/// 线程间通信（对应 codex handlers inter_agent_communication）:
/// - Result（子代理结果回收）→ 合成汇报回合（trigger_turn 时）入队。
/// - Instruction（父线程指令）→ 活动回合运行中且 !trigger_turn → steer 注入；
///   否则入队开新回合。
async fn inter_agent_communication<R: tauri::Runtime>(
    sess: &Arc<Session>,
    _app: &AppHandle<R>,
    running_turn: &mut Option<RunningTurn>,
    message: InterAgentMessage,
) {
    // 持久化（审计线）。
    sess.record_item(RolloutItem::InterAgentCommunication(message.clone()))
        .await;
    match message.kind {
        InterAgentKind::Result => {
            let template = format!(
                "子代理线程（thread_id: {}）已返回结果。内容：{}\n请审阅并继续你的任务；如需细节可查该线程的 rollout。",
                message.from_thread, message.content
            );
            let request = TurnInputRequest {
                turn_id: uuid::Uuid::new_v4().to_string(),
                session_id: sess.session_id.clone(),
                thread_id: Some(sess.thread_id.clone()),
                turn_kind: TurnKind::HiddenReport,
                source: TurnSource::GoalCompletion,
                payload: TurnInputPayload::Instruction {
                    user_message: None,
                    system_prompt_override: Some(template),
                },
                limits: Some(TurnLimits::new(
                    Some(3),
                    Some(std::time::Duration::from_secs(180)),
                    false,
                )),
                created_at_ms: now_ms(),
            };
            if message.trigger_turn {
                let _ = sess
                    .input_queue
                    .lock()
                    .await
                    .enqueue(PRIORITY_NOTIFICATION, request);
            }
        }
        InterAgentKind::Instruction => {
            if !message.trigger_turn && running_turn.is_some() {
                // steer: 注入运行中回合的 pending 输入（下个采样边界 drain）。
                let request = TurnInputRequest {
                    turn_id: uuid::Uuid::new_v4().to_string(),
                    session_id: sess.session_id.clone(),
                    thread_id: Some(sess.thread_id.clone()),
                    turn_kind: TurnKind::Normal,
                    source: TurnSource::UserMessage,
                    payload: TurnInputPayload::Instruction {
                        user_message: Some(message.content.clone()),
                        system_prompt_override: None,
                    },
                    limits: None,
                    created_at_ms: now_ms(),
                };
                sess.steer_input(request).await;
                return;
            }
            let request = TurnInputRequest {
                turn_id: uuid::Uuid::new_v4().to_string(),
                session_id: sess.session_id.clone(),
                thread_id: Some(sess.thread_id.clone()),
                turn_kind: TurnKind::Normal,
                source: TurnSource::UserMessage,
                payload: TurnInputPayload::Instruction {
                    user_message: Some(message.content.clone()),
                    system_prompt_override: None,
                },
                limits: None,
                created_at_ms: now_ms(),
            };
            let _ = sess
                .input_queue
                .lock()
                .await
                .enqueue(PRIORITY_USER, request);
        }
    }
}

/// 回滚最近 N 个回合（对应 codex handlers thread_rollback）:
/// in-memory 上下文移除最近 N 个 turn 的 ResponseItem + rollout 追加 ThreadRolledBack
/// 标记（from_stored 重放消费 → 回滚跨 resume 持久生效；JSONL 只增不删，审计线完整）。
async fn thread_rollback<R: tauri::Runtime>(
    sess: &Arc<Session>,
    app: &AppHandle<R>,
    running_turn: &Option<RunningTurn>,
    num_turns: u32,
) {
    if num_turns == 0 {
        crate::emit_log(app, "warn", "Runtime", "回滚请求数必须 ≥ 1");
        return;
    }
    if running_turn.is_some() {
        crate::emit_log(
            app,
            "warn",
            "Runtime",
            "回合进行中，拒绝回滚（codex 同语义）",
        );
        return;
    }
    let removed = sess.context.lock().await.drop_last_n_turns(num_turns);
    // 持久化标记（record 侧跳过——不进模型上下文，仅 rollout 审计/重放线）。
    sess.record_item(RolloutItem::ThreadRolledBack(
        crate::runtime::history::ThreadRolledBackEvent {
            num_turns,
            created_at_ms: now_ms(),
        },
    ))
    .await;
    crate::emit_log(
        app,
        "info",
        "Runtime",
        &format!(
            "线程回滚（thread={} turns={num_turns} 移除 {removed} 条，已持久化标记）",
            sess.thread_id
        ),
    );
}

/// 目标完成/暂停汇报回合入队（优先级 0，与用户消息同层——保证先于旧目标恢复执行）。
/// pub(crate)：CUA 步骤回合（runtime/cua_goal.rs）挂起路径共用。
pub(crate) async fn enqueue_goal_report<R: tauri::Runtime>(
    sess: &Arc<Session>,
    app: &AppHandle<R>,
    report: &GoalReport,
) {
    let session_id = {
        let ge = sess.goal_engine.lock().await;
        ge.active
            .as_ref()
            .map(|a| a.session_id.clone())
            .unwrap_or_default()
    };
    let request = TurnInputRequest {
        turn_id: uuid::Uuid::new_v4().to_string(),
        session_id,
        thread_id: Some(sess.thread_id.clone()),
        turn_kind: TurnKind::GoalCompletionReport,
        source: TurnSource::GoalCompletion,
        payload: TurnInputPayload::Instruction {
            user_message: None,
            system_prompt_override: Some(report.result_summary.clone()),
        },
        limits: Some(TurnLimits::new(
            Some(3),
            Some(std::time::Duration::from_secs(60)),
            false,
        )),
        created_at_ms: now_ms(),
    };
    let _ = sess
        .input_queue
        .lock()
        .await
        .enqueue(PRIORITY_GOAL_REPORT, request);
    crate::emit_log(
        app,
        "info",
        "Runtime",
        &format!("目标汇报回合已入队（goal_id={}）", report.goal_id),
    );
}

/// 广播 goal://state（emit_all，前端过滤）。pub(crate)：CUA 挂起/取消路径共用。
pub(crate) async fn emit_goal_state<R: tauri::Runtime>(
    sess: &Arc<Session>,
    app: &AppHandle<R>,
    goal_id: &str,
    status: GoalStatus,
    step_id: Option<String>,
    reason: Option<GoalPauseReasonPayload>,
) {
    if matches!(status, GoalStatus::Completed | GoalStatus::Cancelled) {
        crate::runtime::cua_goal::remove_cua_plan(app, goal_id);
    }
    let _ = app.emit(
        EVENT_GOAL_STATE,
        GoalStatePayload {
            goal_id: goal_id.to_string(),
            status: status.as_str().to_string(),
            step_id,
            reason,
        },
    );
    // Phase 11 检查点咽喉: 所有 goal 状态转移在此同步快照/清理。
    // 非终态 → 保存（步骤边界进度）；终态 → 删除（目标生命周期结束）。
    // 保存/删除失败仅记日志（检查点是恢复兜底，不阻断主流程）。
    if matches!(status, GoalStatus::Completed | GoalStatus::Cancelled) {
        crate::session_loop::goal_checkpoint::remove_checkpoint(app, &sess.thread_id);
    } else {
        let snapshot = {
            let ge = sess.goal_engine.lock().await;
            ge.active
                .as_ref()
                .filter(|a| a.goal_id == goal_id)
                .and_then(|a| goal_checkpoint_snapshot(sess, app, a))
        };
        if let Some(cp) = snapshot {
            if let Err(e) = crate::session_loop::goal_checkpoint::save_checkpoint(app, &cp) {
                crate::emit_log(app, "warn", "Runtime", &format!("目标检查点保存失败: {e}"));
            }
        }
    }
}

/// C3 修复：步骤边界检查点落盘（handle_step_result 每个非终态分支调用）。
/// 快照语义与 emit_goal_state 咽喉一致：from_goal_state 自动跳过终态/空步骤目标；
/// 保存失败仅记日志（检查点是恢复兜底，不阻断主流程）。pub(crate)：CUA 路径共用。
pub(crate) async fn save_goal_checkpoint<R: tauri::Runtime>(
    sess: &Arc<Session>,
    app: &AppHandle<R>,
) {
    let snapshot = {
        let ge = sess.goal_engine.lock().await;
        ge.active
            .as_ref()
            .and_then(|a| goal_checkpoint_snapshot(sess, app, a))
    };
    if let Some(cp) = snapshot {
        if let Err(e) = crate::session_loop::goal_checkpoint::save_checkpoint(app, &cp) {
            crate::emit_log(app, "warn", "Runtime", &format!("目标检查点保存失败: {e}"));
        }
    }
}

/// 镜像 GoalEngine 步骤到 TodoStore plan。pub(crate)：CUA 挂起/取消路径共用。
pub(crate) async fn sync_goal_steps_to_todo<R: tauri::Runtime>(
    sess: &Arc<Session>,
    app: &AppHandle<R>,
) {
    let steps = {
        let ge = sess.goal_engine.lock().await;
        ge.active.as_ref().map(|a| a.steps.clone())
    };
    let Some(steps) = steps else {
        return;
    };
    if let Some(store) = app.try_state::<TodoStore>() {
        store
            .apply(app, |s| {
                s.steps = steps;
            })
            .await;
    }
}

/// 心跳泵（非定时器，D14：只在有潜在可续事件时被调用；迁移自旧 mod.rs）。
async fn pump<R: tauri::Runtime>(
    sess: &Arc<Session>,
    app: &AppHandle<R>,
    turn_done_tx: &mpsc::Sender<TurnCompletion>,
    running_turn: &mut Option<RunningTurn>,
) {
    if !sess.running.load(Ordering::Relaxed) {
        return;
    }
    loop {
        if running_turn.is_some() {
            break;
        }
        // maybe_start_pending_task（用户消息优先）
        let next = sess.input_queue.lock().await.pop_front();
        if let Some(request) = next {
            start_turn(sess, app, turn_done_tx, running_turn, request, None).await;
            break;
        }
        // 双 lane 恢复（抢占恢复优先于压栈目标恢复与通知处理）
        if maybe_resume_preempted_active(sess, app).await {
            continue;
        }
        // maybe_continue_goal（Active/Running 目标推进）
        if maybe_continue_goal(sess, app, turn_done_tx, running_turn).await {
            break;
        }
        // maybe_auto_resume_paused_goal（仅恢复 Preempted 栈顶）
        if maybe_auto_resume_paused_goal(sess, app).await {
            continue;
        }
        // maybe_drain_notification（仅当目标无下一步 / 暂停 / 完成时）
        if let Some(legacy_turn) = sess.drainer.next() {
            let request = from_legacy_turn(legacy_turn, &sess.thread_id);
            start_turn(sess, app, turn_done_tx, running_turn, request, None).await;
            break;
        }
        break;
    }
}

/// 启动一个回合（spawn 子任务跑 run_turn；submission_loop 继续收 Op）。
async fn start_turn<R: tauri::Runtime>(
    sess: &Arc<Session>,
    app: &AppHandle<R>,
    turn_done_tx: &mpsc::Sender<TurnCompletion>,
    running_turn: &mut Option<RunningTurn>,
    request: TurnInputRequest,
    goal_id: Option<String>,
) {
    // 簿记已抽到 runtime/turn_begin.rs（与 CUA 步骤回合共用；2026-11-02 行数棘轮回退）。
    // 回合体差异注入：LLM 回合 = run_turn + panic 守卫（I-2 / M1 语义不变）。
    let log_app = app.clone();
    crate::runtime::turn_begin::begin_turn(
        sess,
        app,
        turn_done_tx,
        running_turn,
        request,
        goal_id,
        Box::new(
            move |executor_sess, executor_app, request, cancel, done_tx| {
                let panic_turn_id = request.turn_id.clone();
                let panic_session_id = request.session_id.clone();
                tauri::async_runtime::spawn(async move {
                    let run_fut = run_turn(executor_sess, executor_app, request, cancel);
                    crate::runtime::turn_begin::run_turn_guarded::<R>(
                        log_app,
                        panic_turn_id,
                        panic_session_id,
                        done_tx,
                        run_fut,
                    )
                    .await;
                })
            },
        ),
    )
    .await;
}

/// 回合结束清理：移除 token、广播 turn://completed、清 running_turn、喂 GoalEngine。
async fn handle_turn_end<R: tauri::Runtime>(
    sess: &Arc<Session>,
    app: &AppHandle<R>,
    running_turn: &mut Option<RunningTurn>,
    completion: TurnCompletion,
) {
    let TurnCompletion {
        turn_id,
        session_id,
        outcome,
    } = completion;

    sess.turn_tokens.lock().await.remove(&turn_id);

    // Phase 3(a) 观测读点（2026-09-19）：本回合「有文件改动但没跑过验证」的候选信号。
    //
    // ⚠️ 用 `tracing::warn!`（落 `%TEMP%/yeli_logs`，**不广播**）而**不是** `emit_log`
    // ——后者会 `app.emit` 全局广播进前端 Console，那**不是零行为**（MUTOBS 已立同款先例）。
    // ⚠️ **只记录，不做任何判定**：不进 `TurnCompletion` 之外的任何结构、不影响
    // `outcome.error`/`cancelled`、不进 GoalEngine 的步骤成功判定——后者是**独立产品决策
    // D6**，未拍板前不得做（`runtime/verify.rs` 模块头与验收标准文档 §3 都写死了这条）。
    if !outcome.warnings.is_empty() {
        for w in &outcome.warnings {
            tracing::warn!(
                "回合观测（turn_id={}, session_id={}）: {}",
                turn_id,
                session_id,
                w
            );
        }
    }

    // 活动回合槽: 仅当完成回合即当前活动回合时清空（迟到的旧回合完成不清新回合）。
    if let Ok(mut slot) = sess.active_turn.lock() {
        if slot.as_ref().is_some_and(|s| s.turn_id == turn_id) {
            *slot = None;
        }
    }

    // 1c：完成时以 full_text 覆盖 partial（retrofill claim / turn_poll 使用）。
    if let Ok(mut g) = sess.unclaimed_turns.lock() {
        if let Some(record) = g.get_mut(&turn_id) {
            record.full_text = Some(outcome.reply_text.clone());
        }
    }

    if let Some(running) = running_turn.as_ref() {
        if running.turn_id == turn_id {
            let source = running.source.clone();
            let goal_id_of_turn = running.goal_id.clone();
            // 缺陷 H：带走回合种类再清槽（Repair 超时降级判定要用）
            let running_goal_kind = running.goal_kind;
            let is_goal_step = matches!(source, TurnSource::GoalStep);
            // 具身阶段 2 · PR2：感知观察回合同样不广播 turn://completed
            //（观察笔记非用户会话内容，前端零渲染）
            let is_perception = matches!(source, TurnSource::Perception);
            if !is_goal_step && !is_perception {
                let _ = app.emit(
                    EVENT_TURN_COMPLETED,
                    TurnCompletedPayload {
                        turn_id: turn_id.clone(),
                        session_id: session_id.clone(),
                        reply_text: outcome.reply_text.clone(),
                        source: source.as_wire_str(),
                    },
                );
            }
            sess.send_event(ThreadEvent::TurnComplete {
                thread_id: sess.thread_id.clone(),
                turn_id: turn_id.clone(),
                session_id: session_id.clone(),
                reply_text: outcome.reply_text.clone(),
                source: source.clone(),
                cancelled: outcome.cancelled,
            });
            // 关键事件存档（审计线；对应 codex RolloutItem::Event）。
            sess.record_item(RolloutItem::Event(
                crate::runtime::history::ArchivedEvent::from(&ThreadEvent::TurnComplete {
                    thread_id: sess.thread_id.clone(),
                    turn_id: turn_id.clone(),
                    session_id: session_id.clone(),
                    reply_text: outcome.reply_text.clone(),
                    source: source.clone(),
                    cancelled: outcome.cancelled,
                }),
            ))
            .await;
            crate::emit_log(
                app,
                "info",
                "Runtime",
                &format!(
                    "回合完成 turn_id={turn_id} session={session_id} cancelled={}",
                    outcome.cancelled
                ),
            );
            *running_turn = None;
            // L2：GoalStep 回合 → 喂结果给 GoalEngine（P0：携带 goal 归属）。
            if is_goal_step {
                let turn_goal_id = goal_id_of_turn.clone();
                handle_goal_step_completed(
                    sess,
                    app,
                    &turn_id,
                    &outcome,
                    turn_goal_id.as_deref(),
                    running_goal_kind,
                )
                .await;
            }
            // 具身阶段 2 · PR2：Perception 回合产出 → anima 观察记忆沉淀
            //（tags=observation，走 anima_remember 完整管线：embed → 情绪注解 →
            // 节律折扣 → insert；取消回合不沉淀——半截笔记无价值）
            if is_perception && !outcome.cancelled {
                let note = outcome.reply_text.trim().to_string();
                if !note.is_empty() {
                    let app_for_anima = app.clone();
                    tauri::async_runtime::spawn(async move {
                        let input = crate::anima::model::RememberInput {
                            content: note,
                            memory_type: Some(crate::anima::model::MemoryType::Episodic),
                            importance: Some(0.3),
                            tags: Some(vec!["observation".to_string()]),
                            // 感知观察回合的产物：来源是"感知"，事实种类是"推断"
                            //（观察笔记是她的解读，不是用户说过的话）
                            source: Some("perception".to_string()),
                            fact_kind: Some("inferred".to_string()),
                            confidence: Some(0.5),
                            ..Default::default()
                        };
                        if let Err(e) =
                            crate::anima::commands::anima_remember(app_for_anima.clone(), input)
                                .await
                        {
                            crate::emit_log(
                                &app_for_anima,
                                "warn",
                                "Anima",
                                &format!("观察记忆写入失败: {}", e.message),
                            );
                        }
                    });
                }
            }
        }
    }
}

/// 旧 TurnInput（drainer / GoalEngine 迁移产物）→ TurnInputRequest 转换。
pub(crate) fn from_legacy_turn(input: TurnInput, thread_id: &ThreadId) -> TurnInputRequest {
    let payload = match input.request {
        Some(req) => TurnInputPayload::ChatRequest(Box::new(req)),
        None => TurnInputPayload::Instruction {
            user_message: input.user_message,
            system_prompt_override: input.system_prompt_override,
        },
    };
    TurnInputRequest {
        turn_id: input.turn_id,
        session_id: input.session_id,
        thread_id: Some(thread_id.to_string()),
        turn_kind: input.turn_kind,
        source: input.source,
        payload,
        limits: input.turn_limits,
        created_at_ms: now_ms(),
    }
}

/// 评审 R6（2026-09-25）：本文件此前 0 个测试，而它是 L2「回合结果 → 目标状态机」的
/// 唯一接线层。这里覆盖**纯判定**（StepOutcome 分类表、stationarity 输入过滤、拆解输出
/// 解析、输入队列优先级/溢出语义）；失败链与 Paused 压栈在 `goal_engine.rs` 已有测试，不重复。
#[cfg(test)]
mod tests;

#[cfg(test)]
mod cua_recovery_tests;

mod cua_recovery;
// Goal 控制面与任务拆解 / GoalStep 结果分类与推进钩子（2026-12-09 自本文件拆出）
mod goal_ops;
mod goal_runner;
mod listeners;

#[cfg(test)]
mod listener_tests;
use cua_recovery::{goal_checkpoint_snapshot, pause_unavailable_cua_goal};
#[cfg(test)]
use goal_ops::{handle_goal_cancel, handle_goal_resume, parse_decomposition_steps};
use goal_ops::{handle_goal_op, preempt_goal_step_for_user};
#[cfg(test)]
use goal_runner::{
    classify_step_outcome, goal_step_turn_limits, hash_tool_sequence, non_readonly_tool_names,
    repair_turn_timed_out, todo_signal_for_turn_kind,
};
use goal_runner::{
    handle_goal_step_completed, maybe_auto_resume_paused_goal, maybe_continue_goal,
    maybe_resume_preempted_active,
};
