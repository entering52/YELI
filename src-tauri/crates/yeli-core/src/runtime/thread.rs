// runtime 线程层 — 照搬 codex codex_thread.rs + thread_manager.rs 骨架（2026-08-27）
// 对应 codex: core/src/codex_thread.rs（CodexThread: submit/start_or_steer/next_event/
//   shutdown_and_wait + load_history/read_thread/update_thread_metadata 透传 ThreadStore）
// + core/src/thread_manager.rs（ThreadManager: threads 注册表 + start/resume/remove/
//   shutdown_all_threads_bounded/fork_thread + spawn_subagent）。
// 裁剪: codex 的 environments/permission/guardian/extensions/MCP 面（yeli 无对应系统）；
//       保留线程生命周期、fork 血缘、子代理派生、有界关机语义。
//
// Thread = Arc<Session> 的门面（codex CodexThread ≈ session + io 门面）。
// ThreadManager = 全局线程注册表（HashMap<ThreadId, Arc<Thread>> + ThreadStore）。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{broadcast, mpsc, watch, RwLock};

use super::history::RolloutItem;
use super::protocol::{
    InterAgentMessage, Op, SessionId, ThreadEvent, ThreadId, ThreadStatus, ThreadStatusSnapshot,
    TurnInputRequest, TurnInputSubmission,
};
use super::session::Session;
use super::thread_store::{
    AppendThreadItemsParams, CreateThreadParams, ForkBoundary, ListThreadsParams,
    LoadThreadHistoryParams, LocalThreadStore, PrepareForkParams, StoredThread,
    StoredThreadHistory, ThreadStore,
};
use tauri::AppHandle;

/// 子代理 fork 模式（对应 codex SpawnAgentForkMode）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ForkMode {
    /// 复制源线程全部持久化历史。
    FullHistory,
    /// 只复制最近 N 个 turn（子代理上下文瘦身）。
    LastNTurns(usize),
    /// reference-backed fork（对应 codex prepare_fork）: 不复制条目，子线程以
    /// history_base 指针继承源 rollout 有界前缀，读取沿 lineage 拼接。
    /// boundary 选 Latest（含中断标记）/ ThroughTurn / BeforeTurn。
    Reference { boundary: ForkBoundary },
}

/// 线程来源（对应 codex SessionSource 的 Main/SubAgent 二分）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ThreadOrigin {
    /// 用户主线程（app-server 直接驱动）。
    Main,
    /// 子代理线程（AgentControl 派生；parent 为派生方）。
    SubAgent { parent_thread_id: ThreadId },
    /// fork 出的普通线程（用户手动分叉）。
    Fork { forked_from: ThreadId },
}

/// start_thread 选项（对应 codex StartThreadOptions，裁剪至 yeli 语义）。
#[derive(Clone, Debug)]
pub struct StartThreadOptions {
    pub title: String,
    pub originator: String,
    pub origin: ThreadOrigin,
    pub fork_mode: Option<ForkMode>,
    /// 预留线程 id（调用方先建宿主侧状态再启动）。
    pub reserved_thread_id: Option<ThreadId>,
    /// 前端会话标识（yeli: session_id = 前端会话名；线程与会话 1:1 映射）。
    pub session_id: Option<SessionId>,
}

impl StartThreadOptions {
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            originator: "main".into(),
            origin: ThreadOrigin::Main,
            fork_mode: None,
            reserved_thread_id: None,
            session_id: None,
        }
    }
}

/// start_thread 产物（对应 codex NewThread）。
pub struct NewThread {
    pub thread: Arc<Thread>,
    pub thread_id: ThreadId,
}

/// 关机报告（对应 codex ThreadShutdownReport）。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ThreadShutdownReport {
    pub requested: usize,
    pub completed: usize,
    pub timed_out: usize,
}

/// Thread — 一条对话线程的运行时门面（对应 codex CodexThread）。
/// 持有: Session（submission_loop 已 spawn）+ Op 提交端 + 事件订阅 + 状态 watch。
pub struct Thread {
    session: Arc<Session>,
    op_tx: mpsc::Sender<Op>,
    origin: ThreadOrigin,
    /// 线程状态广播（TurnStarted→Running / TurnComplete→Idle / ThreadClosed→Closed）。
    status_tx: watch::Sender<ThreadStatus>,
    /// 状态更新任务持有的订阅端（Drop 即断开）。
    _status_task: tauri::async_runtime::JoinHandle<()>,
}

impl Thread {
    pub(crate) fn new(
        session: Arc<Session>,
        op_tx: mpsc::Sender<Op>,
        origin: ThreadOrigin,
    ) -> Arc<Self> {
        let (status_tx, _status_rx) = watch::channel(ThreadStatus::Idle);
        // 状态跟踪任务：消费自身事件流更新 watch（对应 codex agent_status 派生）。
        let mut ev_rx = session.subscribe();
        let stx = status_tx.clone();
        let _status_task = tauri::async_runtime::spawn(async move {
            while let Ok(event) = ev_rx.recv().await {
                let next = match event {
                    ThreadEvent::ThreadStarted { .. } => ThreadStatus::Idle,
                    ThreadEvent::TurnStarted { .. } => ThreadStatus::Running,
                    ThreadEvent::TurnComplete { .. } | ThreadEvent::TurnAborted { .. } => {
                        ThreadStatus::Idle
                    }
                    ThreadEvent::ThreadClosed { .. } => ThreadStatus::Closed,
                    _ => continue,
                };
                let _ = stx.send(next);
            }
        });
        Arc::new(Self {
            session,
            op_tx,
            origin,
            status_tx,
            _status_task,
        })
    }

    pub fn thread_id(&self) -> &ThreadId {
        &self.session.thread_id
    }

    pub fn session_id(&self) -> &str {
        &self.session.session_id
    }

    /// Session 直访（app_server 桥 / 命令适配层用: claim/poll/goal 引擎委托）。
    pub fn session(&self) -> &Arc<Session> {
        &self.session
    }

    pub fn origin(&self) -> &ThreadOrigin {
        &self.origin
    }

    /// 原始 Op 提交（对应 codex Thread::submit）。
    pub async fn submit(&self, op: Op) -> Result<(), String> {
        self.op_tx
            .send(op)
            .await
            .map_err(|_| format!("线程已关闭（thread={}）", self.session.thread_id))
    }

    /// start_or_steer 语义提交（对应 codex start_or_steer_turn）。
    pub async fn start_or_steer_turn(
        &self,
        request: TurnInputRequest,
    ) -> Result<TurnInputSubmission, String> {
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        self.op_tx
            .send(Op::TurnInput {
                request: Box::new(request),
                reply: reply_tx,
            })
            .await
            .map_err(|_| format!("线程已关闭（thread={}）", self.session.thread_id))?;
        reply_rx
            .await
            .map_err(|_| "提交通道在返回结果前关闭".into())
            .and_then(|r| r)
    }

    /// 中断当前活动回合（turn_id=None）或指定回合（对应 codex interrupt）。
    pub async fn interrupt(&self, turn_id: Option<String>) -> Result<(), String> {
        self.submit(Op::Interrupt { turn_id }).await
    }

    /// 线程间通信注入（AgentControl 用）。
    pub async fn send_inter_agent_message(&self, message: InterAgentMessage) -> Result<(), String> {
        self.submit(Op::InterAgentCommunication { message }).await
    }

    /// 订阅线程事件（app_server 桥 → 前端通知翻译）。
    pub fn subscribe(&self) -> broadcast::Receiver<ThreadEvent> {
        self.session.subscribe()
    }

    /// 当前线程状态（对应 codex agent_status）。
    pub async fn status(&self) -> ThreadStatus {
        *self.status_tx.subscribe().borrow()
    }

    /// 线程状态快照（粗粒度状态 + 活动回合 + resume mid-turn 线索的单次观测；
    /// codex app-server thread_state 聚合。全程同步锁，无 await）。
    pub fn status_snapshot(&self) -> ThreadStatusSnapshot {
        ThreadStatusSnapshot {
            thread_id: self.session.thread_id.clone(),
            status: *self.status_tx.subscribe().borrow(),
            active_turn: self.session.active_turn_snapshot(),
            ends_mid_turn: self.session.ends_mid_turn(),
        }
    }

    /// 关闭并等待收口（对应 codex shutdown_and_wait）:
    /// Op::Shutdown → submission_loop 退出 → rollout zstd 压缩 → ThreadClosed。
    pub async fn shutdown_and_wait(&self) -> Result<(), String> {
        let mut ev_rx = self.subscribe();
        self.submit(Op::Shutdown).await?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            match tokio::time::timeout_at(deadline, ev_rx.recv()).await {
                Ok(Ok(ThreadEvent::ThreadClosed { .. })) => return Ok(()),
                Ok(Ok(_)) => continue,
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                // 发送端 drop = Session 已释放（含正常收口）。
                Ok(Err(broadcast::error::RecvError::Closed)) => return Ok(()),
                Err(_) => {
                    return Err(format!(
                        "线程关机超时（30s，thread={}）",
                        self.session.thread_id
                    ))
                }
            }
        }
    }

    // ─── ThreadStore 透传（对应 codex CodexThread load_history/read_thread/...）───

    pub async fn load_history(&self) -> Result<StoredThreadHistory, String> {
        self.session
            .store
            .load_history(LoadThreadHistoryParams {
                thread_id: self.session.thread_id.clone(),
                include_archived: true,
            })
            .await
    }

    pub async fn read_thread(&self) -> Result<Option<StoredThread>, String> {
        self.session
            .store
            .read_thread(&self.session.thread_id)
            .await
    }

    pub async fn update_thread_metadata(&self, title: Option<String>) -> Result<(), String> {
        self.session
            .store
            .update_thread_metadata(&self.session.thread_id, title)
            .await
    }

    pub async fn append_rollout_items(&self, items: Vec<RolloutItem>) -> Result<(), String> {
        self.session
            .store
            .append_items(AppendThreadItemsParams {
                thread_id: self.session.thread_id.clone(),
                items,
            })
            .await
    }

    pub async fn flush_rollout(&self) -> Result<(), String> {
        self.session
            .store
            .flush_thread(&self.session.thread_id)
            .await
    }

    /// rollout 文件路径（冷线程诊断 / 前端导出用）。
    pub async fn rollout_path(&self) -> Option<PathBuf> {
        self.read_thread()
            .await
            .ok()
            .flatten()
            .map(|t| PathBuf::from(t.rollout_path))
    }

    /// in-memory token 用量（auto-compact 状态查询；ContextManager 直读）。
    pub async fn token_usage(&self) -> super::context::TokenUsage {
        self.session.context().lock().await.usage()
    }
}

/// ThreadManager 状态（对应 codex ThreadManagerState）。
pub struct ThreadManagerState {
    /// 活跃线程注册表。
    threads: RwLock<HashMap<ThreadId, Arc<Thread>>>,
    /// 全局线程存储。
    pub store: LocalThreadStore,
    /// 线程创建广播（app_server 桥订阅 → 前端 thread_list 刷新）。
    thread_created_tx: broadcast::Sender<ThreadId>,
}

impl ThreadManagerState {
    /// 取线程（codex ThreadManagerState::get_thread；AgentControl 共用）。
    pub(crate) async fn get_thread(&self, thread_id: &ThreadId) -> Result<Arc<Thread>, String> {
        self.threads
            .read()
            .await
            .get(thread_id)
            .cloned()
            .ok_or_else(|| format!("线程不存在: {thread_id}"))
    }

    /// 向线程提交 Op（codex ThreadManagerState::send_op；AgentControl 共用）。
    pub(crate) async fn send_op(&self, thread_id: &ThreadId, op: Op) -> Result<(), String> {
        let thread = self.get_thread(thread_id).await?;
        thread.submit(op).await
    }

    /// 注册表摘除（codex ThreadManagerState::remove_thread）。
    pub(crate) async fn remove_thread(&self, thread_id: &ThreadId) -> Option<Arc<Thread>> {
        self.threads.write().await.remove(thread_id)
    }
}

/// ThreadManager — 全局线程注册表 + 生命周期编排（对应 codex ThreadManager）。
#[derive(Clone)]
pub struct ThreadManager {
    state: Arc<ThreadManagerState>,
}

impl ThreadManager {
    /// 构建（应用启动时一次；store root = app_data_dir）。
    pub fn new(store: LocalThreadStore) -> Self {
        let (tx, _rx) = broadcast::channel::<ThreadId>(64);
        Self {
            state: Arc::new(ThreadManagerState {
                threads: RwLock::new(HashMap::new()),
                store,
                thread_created_tx: tx,
            }),
        }
    }

    /// 从既有状态重建门面（AgentControl 持 Weak<ThreadManagerState> 升级用）。
    pub(crate) fn from_state(state: Arc<ThreadManagerState>) -> Self {
        Self { state }
    }

    /// 状态句柄（AgentControl 构造时取 Weak 用）。
    pub(crate) fn state_handle(&self) -> Arc<ThreadManagerState> {
        self.state.clone()
    }

    /// 订阅线程创建事件（对应 codex subscribe_thread_created）。
    pub fn subscribe_thread_created(&self) -> broadcast::Receiver<ThreadId> {
        self.state.thread_created_tx.subscribe()
    }

    /// 线程存储（迁移 / 前端命令桥用）。
    pub fn store(&self) -> &LocalThreadStore {
        &self.state.store
    }

    /// 取线程（对应 codex get_thread；子代理线程对外同样可寻址）。
    pub async fn get_thread(&self, thread_id: &ThreadId) -> Result<Arc<Thread>, String> {
        self.state
            .threads
            .read()
            .await
            .get(thread_id)
            .cloned()
            .ok_or_else(|| format!("线程不存在: {thread_id}"))
    }

    /// 活跃线程 id 列表（对应 codex list_thread_ids）。
    pub async fn list_thread_ids(&self) -> Vec<ThreadId> {
        self.state.threads.read().await.keys().cloned().collect()
    }

    /// 持久化线程列表（含冷线程；对应 codex ThreadStore list 透传）。
    pub async fn list_threads(&self, include_archived: bool) -> Result<Vec<StoredThread>, String> {
        self.state
            .store
            .list_threads(ListThreadsParams {
                include_archived,
                session_id: None,
            })
            .await
    }

    /// 启动新线程（对应 codex start_thread: ThreadSpawnRequest → spawn_thread）。
    pub async fn start_thread<R: tauri::Runtime>(
        &self,
        app: &AppHandle<R>,
        options: StartThreadOptions,
    ) -> Result<NewThread, String> {
        self.start_thread_inner(app, options, None).await
    }

    /// 从既有 rollout 恢复线程（对应 codex resume_thread_from_rollout）。
    pub async fn resume_thread_from_rollout<R: tauri::Runtime>(
        &self,
        app: &AppHandle<R>,
        thread_id: ThreadId,
        title: impl Into<String>,
    ) -> Result<NewThread, String> {
        let (session, op_tx, _ev) =
            Session::resume(app, self.state.store.clone(), thread_id.clone()).await?;
        let thread = Thread::new(session.clone(), op_tx, ThreadOrigin::Main);
        let _ = self
            .state
            .threads
            .write()
            .await
            .insert(thread_id.clone(), thread.clone());
        let _ = thread.update_thread_metadata(Some(title.into())).await;
        let _ = self.state.thread_created_tx.send(thread_id.clone());
        Ok(NewThread { thread, thread_id })
    }

    /// fork 线程（对应 codex fork_thread）: 源线程历史原样拷贝（Interrupted 语义），
    /// 新线程记录 forked_from 血缘。源线程须在注册表内（确保 rollout 已 flush）。
    pub async fn fork_thread<R: tauri::Runtime>(
        &self,
        app: &AppHandle<R>,
        source_thread_id: &ThreadId,
        options: StartThreadOptions,
    ) -> Result<NewThread, String> {
        // 源线程收口后拷贝（活跃线程先 flush，保证 fork 快照完整）。
        if let Ok(source) = self.get_thread(source_thread_id).await {
            source.flush_rollout().await?;
        }
        let forked_from = source_thread_id.clone();
        let mut opts = options;
        opts.origin = ThreadOrigin::Fork {
            forked_from: forked_from.clone(),
        };
        self.start_thread_inner(app, opts, Some(forked_from)).await
    }

    /// 派生子代理线程（对应 codex spawn_subagent: fork 源历史 + SubAgent origin）。
    /// AgentControl 调用；fork_mode 决定上下文拷贝范围。
    pub async fn spawn_subagent<R: tauri::Runtime>(
        &self,
        app: &AppHandle<R>,
        parent_thread_id: &ThreadId,
        fork_mode: ForkMode,
        title: impl Into<String>,
    ) -> Result<NewThread, String> {
        if let Ok(parent) = self.get_thread(parent_thread_id).await {
            parent.flush_rollout().await?;
        }
        let parent_id = parent_thread_id.clone();
        let options = StartThreadOptions {
            title: title.into(),
            originator: "subagent".into(),
            origin: ThreadOrigin::SubAgent {
                parent_thread_id: parent_id,
            },
            fork_mode: Some(fork_mode),
            reserved_thread_id: None,
            session_id: None,
        };
        self.start_thread_inner(app, options, Some(parent_thread_id.clone()))
            .await
    }

    async fn start_thread_inner<R: tauri::Runtime>(
        &self,
        app: &AppHandle<R>,
        options: StartThreadOptions,
        forked_from: Option<ThreadId>,
    ) -> Result<NewThread, String> {
        let thread_id = options
            .reserved_thread_id
            .clone()
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let parent_thread = match &options.origin {
            ThreadOrigin::SubAgent { parent_thread_id } => Some(parent_thread_id.clone()),
            _ => None,
        };
        // fork: 拷贝语义（子代理）复制源历史; reference 语义（用户分叉）只落
        // history_base 指针——fork_thread/prepare_fork 内部均已完成新线程建档
        // （row + live recorder），后续 create 跳过。
        let (initial_history, forked_persisted) = match (&options.fork_mode, &forked_from) {
            (Some(mode), Some(source)) => match mode {
                ForkMode::Reference { boundary } => {
                    // reference-backed: 冻结源前缀 → 独立 rollout_id 建档续号。
                    let prepared = self
                        .state
                        .store
                        .prepare_fork(PrepareForkParams {
                            thread_id: source.clone(),
                            boundary: boundary.clone(),
                        })
                        .await?;
                    let session_id = options
                        .session_id
                        .clone()
                        .unwrap_or_else(|| "default".into());
                    self.state
                        .store
                        .create_thread(CreateThreadParams {
                            thread_id: thread_id.clone(),
                            session_id,
                            originator: options.originator.clone(),
                            forked_from: Some(source.clone()),
                            parent_thread: parent_thread.clone(),
                            title: options.title.clone(),
                            rollout_id: Some(uuid::Uuid::new_v4().to_string()),
                            history_base: prepared.history_base.clone(),
                            interrupted_turn: prepared.interrupted_turn.clone(),
                        })
                        .await?;
                    (prepared.model_context.as_ref().clone(), true)
                }
                ForkMode::FullHistory | ForkMode::LastNTurns(_) => {
                    let forked = self
                        .state
                        .store
                        .fork_thread(
                            source,
                            CreateThreadParams {
                                thread_id: thread_id.clone(),
                                session_id: options
                                    .session_id
                                    .clone()
                                    .unwrap_or_else(|| "default".into()),
                                originator: options.originator.clone(),
                                forked_from: Some(source.clone()),
                                parent_thread: parent_thread.clone(),
                                title: options.title.clone(),
                                rollout_id: None,
                                history_base: None,
                                interrupted_turn: None,
                            },
                        )
                        .await?;
                    let items = match mode {
                        ForkMode::FullHistory => forked.items,
                        ForkMode::LastNTurns(n) => truncate_to_last_n_turns(forked.items, *n),
                        ForkMode::Reference { .. } => unreachable!(),
                    };
                    (items, true)
                }
            },
            _ => (Vec::new(), false),
        };
        let params = CreateThreadParams {
            thread_id: thread_id.clone(),
            session_id: options
                .session_id
                .clone()
                .unwrap_or_else(|| "default".into()),
            originator: options.originator.clone(),
            forked_from: forked_from.filter(|_| options.fork_mode.is_some()),
            parent_thread,
            title: options.title.clone(),
            rollout_id: None,
            history_base: None,
            interrupted_turn: None,
        };
        // 建档责任上移（codex spawn_thread: 先建 ThreadStore 档再起 Session 运行时）。
        // create 幂等: 已有线程（reserved id 复用/冷残留）复用既有 rollout。
        if !forked_persisted {
            self.state.store.create_thread(params.clone()).await?;
        }
        let (session, op_tx, _ev) =
            Session::spawn(app, self.state.store.clone(), params, initial_history).await?;
        let thread = Thread::new(session, op_tx, options.origin);
        self.state
            .threads
            .write()
            .await
            .insert(thread_id.clone(), thread.clone());
        let _ = self.state.thread_created_tx.send(thread_id.clone());
        Ok(NewThread { thread, thread_id })
    }

    /// 移除线程（对应 codex remove_thread: 注册表摘除，不主动关机）。
    pub async fn remove_thread(&self, thread_id: &ThreadId) -> Option<Arc<Thread>> {
        self.state.threads.write().await.remove(thread_id)
    }

    /// 有界全量关机（对应 codex shutdown_all_threads_bounded）:
    /// 并发驱动所有线程 Op::Shutdown + 等收口（FuturesUnordered），超时线程计入
    /// timed_out（进程退出前调用）。并发等待——总耗时为最慢线程而非串行累加（P1-4）。
    pub async fn shutdown_all_threads_bounded(
        &self,
        per_thread_timeout: Duration,
    ) -> ThreadShutdownReport {
        let targets: Vec<Arc<Thread>> = {
            let mut guard = self.state.threads.write().await;
            guard.drain().map(|(_, t)| t).collect()
        };
        let mut report = ThreadShutdownReport {
            requested: targets.len(),
            ..Default::default()
        };
        let mut futs: futures_util::stream::FuturesUnordered<_> = targets
            .into_iter()
            .map(|thread| async move {
                tokio::time::timeout(per_thread_timeout, thread.shutdown_and_wait()).await
            })
            .collect();
        while let Some(result) = futures_util::StreamExt::next(&mut futs).await {
            match result {
                Ok(Ok(())) => report.completed += 1,
                Ok(Err(_)) | Err(_) => report.timed_out += 1,
            }
        }
        report
    }

    /// 冷线程归档/删除/恢复元数据（不经过注册表，直接走 store）。
    pub async fn archive_thread(&self, thread_id: &ThreadId) -> Result<(), String> {
        if let Some(thread) = self.remove_thread(thread_id).await {
            let _ = thread.shutdown_and_wait().await;
        }
        self.state.store.archive_thread(thread_id).await
    }

    pub async fn unarchive_thread(&self, thread_id: &ThreadId) -> Result<StoredThread, String> {
        self.state.store.unarchive_thread(thread_id).await
    }

    pub async fn delete_thread(&self, thread_id: &ThreadId) -> Result<(), String> {
        if let Some(thread) = self.remove_thread(thread_id).await {
            let _ = thread.shutdown_and_wait().await;
        }
        self.state.store.delete_thread(thread_id).await
    }
}

/// fork 历史裁剪（对应 codex truncate_rollout_to_last_n_fork_turns）:
/// 保留 SessionMeta + 最近 N 个 turn 的条目（Compacted 归入保留段头部）。
fn truncate_to_last_n_turns(items: Vec<RolloutItem>, n: usize) -> Vec<RolloutItem> {
    if n == 0 {
        return items
            .into_iter()
            .filter(|i| matches!(i, RolloutItem::SessionMeta(_)))
            .collect();
    }
    // 反向扫描统计"最近 N 个 turn"：有 turn_id 的条目按 tid 去重合并为一个 turn；
    // turn_id: None 的条目无法归并到任何 turn，各自计为一个独立 turn 纳入同一 N
    // 配额——避免其无条件全部保留从而使 LastNTurns(n) 失去上限约束（按原始下标
    // 记录，保留其在裁剪窗口内的相对位置）。
    let mut turn_ids: Vec<String> = Vec::new();
    let mut keep_none_indices: std::collections::HashSet<usize> = std::collections::HashSet::new();
    for (idx, item) in items.iter().enumerate().rev() {
        if let RolloutItem::ResponseItem(env) = item {
            match &env.turn_id {
                Some(tid) => {
                    if !turn_ids.contains(tid) {
                        turn_ids.push(tid.clone());
                        if turn_ids.len() >= n {
                            break;
                        }
                    }
                }
                None => {
                    keep_none_indices.insert(idx);
                    if turn_ids.len() + keep_none_indices.len() >= n {
                        break;
                    }
                }
            }
        }
    }
    let keep: std::collections::HashSet<&String> = turn_ids.iter().collect();
    items
        .into_iter()
        .enumerate()
        .filter(|(idx, item)| match item {
            RolloutItem::SessionMeta(_) | RolloutItem::Compacted(_) => true,
            RolloutItem::ResponseItem(env) => match &env.turn_id {
                Some(tid) => keep.contains(tid),
                None => keep_none_indices.contains(idx),
            },
            _ => true,
        })
        .map(|(_, item)| item)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::history::{ResponseItem, ResponseItemEnvelope, SessionMeta};

    fn mk(turn: Option<&str>) -> RolloutItem {
        RolloutItem::ResponseItem(ResponseItemEnvelope {
            item: ResponseItem::Message {
                id: None,
                role: "user".into(),
                content: "x".into(),
            },
            turn_id: turn.map(|s| s.into()),
        })
    }

    #[test]
    fn truncate_keeps_meta_and_last_n_turns() {
        let meta = RolloutItem::SessionMeta(SessionMeta {
            version: 1,
            thread_id: "t1".into(),
            session_id: "s".into(),
            originator: "main".into(),
            forked_from: None,
            parent_thread: None,
            rollout_id: None,
            history_base: None,
            created_at_ms: 0,
        });
        let items = vec![
            meta,
            mk(Some("t-a")),
            mk(Some("t-a")),
            mk(Some("t-b")),
            mk(Some("t-c")),
        ];
        let out = truncate_to_last_n_turns(items, 2);
        assert_eq!(
            out.len(),
            3,
            "meta + t-b + t-c（t-a 两条被裁）实际: {out:?}"
        );
    }

    #[test]
    fn truncate_zero_keeps_only_meta() {
        let items = vec![mk(Some("t-a")), mk(Some("t-b"))];
        assert!(truncate_to_last_n_turns(items, 0).is_empty());
    }

    #[test]
    fn truncate_bounds_none_turn_items() {
        // 3 个 turn_id: None 的条目 + 2 个具名 turn，n=2 时配额应被具名 turn 耗尽，
        // None 条目不应无条件保留（否则 LastNTurns(n) 失去上限约束）。
        let items = vec![
            mk(None),
            mk(None),
            mk(None),
            mk(Some("t-a")),
            mk(Some("t-b")),
        ];
        let out = truncate_to_last_n_turns(items, 2);
        assert_eq!(
            out.len(),
            2,
            "仅保留 t-a、t-b，None 条目应被裁掉，实际: {out:?}"
        );
    }
}
