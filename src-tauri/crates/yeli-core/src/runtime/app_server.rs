// runtime 前端桥层 — 照搬 codex app-server 职责骨架（2026-08-27）
// 对应 codex: app-server/src/lib.rs（AppState: thread_manager + 线程注册表）+
// message_processor.rs（turn/start / turn/interrupt 提交面）+
// request_processors/thread_lifecycle.rs（ensure_conversation_listener / 惰性加载）。
// 裁剪: 多连接/JSON-RPC 传输（yeli = Tauri 单前端 command + 事件桥）；
//       30min 无订阅卸载（桌面常驻不适用）；turn_cost/attestation/extensions（无对应系统）。
//
// 桥接职责（对旧 SessionLoopState 的完整替代）:
//   - session ↔ thread 映射（前端会话名 → 线程；惰性 start/resume——codex ensure 语义）
//   - StartChatStream / CancelChatStream / push_im_message / goal_* / claim_turn /
//     turn_poll / compact 的统一入口（Op 提交面）
//   - 关机: shutdown_all_threads_bounded（ordered_shutdown 调用）
//
// 事件面不需要独立 listener task: ThreadEvent 的前端翻译（turn://available 等）
// 已由 session.rs 内部直接 emit（对应 codex bespoke_event_handling 的就地化）。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use tauri::Manager;
use tokio::sync::{Mutex, RwLock};

use super::protocol::{
    Op, SessionId, ThreadId, TurnInputPayload, TurnInputRequest, TurnInputSubmission,
};
use super::thread::{StartThreadOptions, Thread, ThreadManager};
use super::thread_store::{LocalThreadStore, ThreadStore};
use crate::ai_chat::tools::todo::TodoItem;
use crate::ai_chat::types::{ChatRequest, TurnKind};
use crate::session_loop::goal_engine::{GoalControlAction, GoalControlRequest, GoalStatus};
use crate::session_loop::types::{TurnClaimResult, TurnLimits, TurnSource, UnclaimedTurn};

/// RuntimeState — Tauri managed 全局状态（对应 codex AppState）。
/// 前端所有会话/回合入口经此提交；线程存储与会话映射的单一事实源。
pub struct RuntimeState {
    manager: ThreadManager,
    /// 会话 → 线程映射（惰性建立；线程关闭后可重建——resume 语义）。
    session_threads: RwLock<HashMap<SessionId, ThreadId>>,
    /// goal_id → 持有线程（goal_confirm 登记的同步真相）。命令层 goal_id 寻址
    /// 不经引擎扫描——Op 提交后引擎异步建目标，扫描存在「未建先查」竞态；
    /// 同线程 Op 通道 FIFO 保证映射登记即最终持有（Goal 控制序列全同线程有序）。
    goal_threads: RwLock<HashMap<String, ThreadId>>,
    /// ensure_thread_for_session 单飞锁（per-session，P1-3）：并发 ensure 只允许一个
    /// 进入 resume/start 临界区，其余等锁后 double-check 直连——避免同一冷线程被
    /// 重复 resume（双 submission_loop）或同会话双 start（孤儿线程）。锁常驻（会话
    /// 数有限，移除会与等锁方产生「旧锁等待者 + 新锁进入者」并发窗口）。
    ensure_locks: RwLock<HashMap<SessionId, Arc<Mutex<()>>>>,
    /// 最近本地聊天会话（具身阶段 2 · PR2）：submit_user_message 每次更新；
    /// 感知观察回合（Perception）的投递目标——只投给有本地对话上下文的线程
    ///（IM 会话不经此路径，观察不打扰远程渠道）。
    last_local_session: RwLock<Option<String>>,
}

impl RuntimeState {
    /// 应用启动初始化（lib.rs setup 调用）:
    /// store root = app_data_dir/rollouts；chat_history 迁移（一次性）。
    pub async fn init<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> Result<Self, String> {
        let data_dir: PathBuf = app
            .path()
            .app_data_dir()
            .map_err(|e| format!("app_data_dir: {e}"))?;
        Self::init_with_root(app, data_dir).await
    }

    /// 指定 store root 的初始化（init 的可测变体——MockRuntime 无 app_data_dir）。
    pub async fn init_with_root<R: tauri::Runtime>(
        app: &tauri::AppHandle<R>,
        data_dir: PathBuf,
    ) -> Result<Self, String> {
        let store = LocalThreadStore::new(data_dir.clone())?;
        // 一次性迁移: chat_history DB 会话 → rollout 线程（幂等，标记文件守门）。
        if let Err(e) = super::migrate::migrate_chat_history_to_rollouts(&store, &data_dir).await {
            crate::emit_log(
                app,
                "warn",
                "Runtime",
                &format!("chat_history → rollout 迁移失败（不阻断启动）: {e}"),
            );
        }
        let manager = ThreadManager::new(store);
        crate::emit_log(
            app,
            "info",
            "Runtime",
            "RuntimeState 已初始化（线程惰性启动）",
        );
        Ok(Self {
            manager,
            session_threads: RwLock::new(HashMap::new()),
            goal_threads: RwLock::new(HashMap::new()),
            ensure_locks: RwLock::new(HashMap::new()),
            last_local_session: RwLock::new(None),
        })
    }

    pub fn manager(&self) -> &ThreadManager {
        &self.manager
    }

    /// 会话线程查找（活跃优先，冷线程按 store 索引 resume）:
    /// 对应 codex ensure_conversation_listener 的「已加载直连 / 冷线程 resume」二分。
    /// 单飞锁（P1-3）: per-session 互斥 + 锁内 double-check，杜绝并发 ensure 的
    /// 重复 resume（双 submission_loop）/ 重复 start（孤儿线程）竞态。
    pub async fn ensure_thread_for_session<R: tauri::Runtime>(
        &self,
        app: &tauri::AppHandle<R>,
        session_id: &str,
    ) -> Result<Arc<Thread>, String> {
        // 快路径: 活跃映射直连（读锁短临界，无单飞锁开销）。
        if let Some(thread) = self.lookup_live_thread(session_id).await {
            return Ok(thread);
        }
        // 单飞: 获取（或创建）per-session 锁。
        let lock = {
            let mut locks = self.ensure_locks.write().await;
            locks
                .entry(session_id.to_string())
                .or_insert_with(|| Arc::new(Mutex::new(())))
                .clone()
        };
        let _guard = lock.lock().await;
        // double-check（锁内）: 等锁期间可能已被并发调用建立。
        if let Some(thread) = self.lookup_live_thread(session_id).await {
            return Ok(thread);
        }
        // 2) 冷线程: store 按 session_id 查最近未归档线程 → resume。
        let cold = self
            .manager
            .store()
            .list_threads(super::thread_store::ListThreadsParams {
                include_archived: false,
                session_id: Some(session_id.to_string()),
            })
            .await
            .unwrap_or_default();
        if let Some(latest) = cold.iter().max_by_key(|t| t.updated_at_ms) {
            let thread_id = latest.thread_id.clone();
            let new_thread = self
                .manager
                .resume_thread_from_rollout(app, thread_id.clone(), latest.title.clone())
                .await?;
            crate::emit_log(
                app,
                "info",
                "Runtime",
                &format!(
                    "会话线程已恢复（session={} thread={} items={}）",
                    session_id, thread_id, latest.item_count
                ),
            );
            self.session_threads
                .write()
                .await
                .insert(session_id.to_string(), thread_id);
            return Ok(new_thread.thread);
        }
        // 3) 新线程。
        let options = StartThreadOptions {
            title: session_id.to_string(),
            originator: "main".into(),
            origin: super::thread::ThreadOrigin::Main,
            fork_mode: None,
            reserved_thread_id: None,
            session_id: Some(session_id.to_string()),
        };
        let new_thread = self.manager.start_thread(app, options).await?;
        self.session_threads
            .write()
            .await
            .insert(session_id.to_string(), new_thread.thread_id.clone());
        Ok(new_thread.thread)
    }

    /// 活跃映射直连（映射已登记且线程仍在注册表 → 返回；否则 None）。
    async fn lookup_live_thread(&self, session_id: &str) -> Option<Arc<Thread>> {
        let thread_id = self.session_threads.read().await.get(session_id).cloned()?;
        self.manager.get_thread(&thread_id).await.ok()
    }

    /// 活跃线程直查（无副作用: 不 resume 冷线程）。
    /// 工具侧寻址 Session 用（new_context_window 等——回合运行中线程必然活跃，
    /// ensure 会错误触发 resume/建档路径）。
    /// 用户此刻是否**正在与 AI 对话中**（有最近本地会话，且其线程有运行中的回合）。
    ///
    /// 为什么需要它（2026-09-14，感知关怀系统 §六.5）："用户主动开聊时禁止任何独立 UI"
    /// 这条约束要求投递方能在**投放前的那一刻**知道这个状态——而它只能由持有会话
    /// 与线程的 `RuntimeState` 回答。感知侧自己推不出来（它看不见回合）。
    ///
    /// 判据取"有运行中的回合"而不是"有会话"：`last_local_session` 在用户关掉聊天窗后
    /// 仍然存在（它记的是"最近聊过谁"），拿它当"正在聊天"会让关怀在用户早已离开时
    /// 永远降级为素材（永不弹窗）——静默失效，比误弹更难发现。
    pub async fn local_session_busy(&self) -> bool {
        let Some(session_id) = self.last_local_session.read().await.clone() else {
            return false;
        };
        match self.find_live_thread(&session_id).await {
            Some(t) => t.status_snapshot().active_turn.is_some(),
            None => false,
        }
    }

    pub async fn find_live_thread(&self, session_id: &str) -> Option<Arc<Thread>> {
        self.lookup_live_thread(session_id).await
    }

    /// 线程状态快照（观测面: 运行中回合 + resume mid-turn 恢复线索；
    /// codex app-server thread_state。无活跃线程 → None）。
    pub async fn thread_status_snapshot(
        &self,
        session_id: &str,
    ) -> Option<super::protocol::ThreadStatusSnapshot> {
        self.lookup_live_thread(session_id)
            .await
            .map(|t| t.status_snapshot())
    }

    /// 用户消息提交（rpc.rs StartChatStream 桥；对应 codex turn/start）。
    /// 返回 turn_id（= request_id，前端流过滤契约不变）。
    pub async fn submit_user_message<R: tauri::Runtime>(
        &self,
        app: &tauri::AppHandle<R>,
        mut request: ChatRequest,
    ) -> Result<String, String> {
        if request.request_id.is_empty() {
            request.request_id = uuid::Uuid::new_v4().to_string();
        }
        let session_id = request.session_id.clone();
        let turn_id = request.request_id.clone();
        let thread = self.ensure_thread_for_session(app, &session_id).await?;
        // 具身阶段 2 · PR2：登记最近本地聊天会话（感知观察回合投递目标）。
        *self.last_local_session.write().await = Some(session_id.clone());
        let submission = TurnInputRequest {
            turn_id: turn_id.clone(),
            session_id,
            thread_id: Some(thread.thread_id().clone()),
            turn_kind: request.turn_kind.clone(),
            source: TurnSource::UserMessage,
            payload: TurnInputPayload::ChatRequest(Box::new(request)),
            limits: None,
            created_at_ms: super::history::now_ms(),
        };
        match thread.start_or_steer_turn(submission).await {
            Ok(TurnInputSubmission::Started { turn_id }) => Ok(turn_id),
            Ok(TurnInputSubmission::Steered { turn_id }) => Ok(turn_id),
            Ok(TurnInputSubmission::Queued) => Ok(turn_id),
            Err(e) => Err(e),
        }
    }

    /// 最近本地聊天会话 id（spontaneous 自发消息的落库归属——她主动说话时
    /// 接着「上次聊到的地方」进历史；None = 本次运行尚无本地对话）。
    pub(crate) async fn current_local_session(&self) -> Option<String> {
        self.last_local_session.read().await.clone()
    }

    /// 感知观察回合提交（具身阶段 2 · PR2；env_perception ProactiveEngine 规则
    /// 命中后调用）。关联函数风格（env-sampler spawn 侧经 app.try_state 取用，
    /// 避免 State 引用生命周期进入 spawn）。
    ///
    /// 投递三道丢弃闸（观察的「有则更好」语义——绝不为此拉起线程/打断回合）:
    /// 1. 无最近本地聊天会话（last_local_session None）→ 丢弃（无对话上下文不观察）
    /// 2. 线程不活跃（find_live_thread miss）→ 丢弃（不 resume 冷线程）
    /// 3. 线程有运行中回合 → 丢弃（观察不 steer——半路注入污染用户回合上下文）
    pub async fn submit_perception<R: tauri::Runtime>(
        app: &tauri::AppHandle<R>,
        observation_template: String,
    ) {
        let state = match app.try_state::<RuntimeState>() {
            Some(s) => s,
            None => return,
        };
        let session_id = match state.last_local_session.read().await.clone() {
            Some(s) => s,
            None => return,
        };
        let thread = match state.find_live_thread(&session_id).await {
            Some(t) => t,
            None => return,
        };
        if thread.status_snapshot().active_turn.is_some() {
            return;
        }
        let submission = TurnInputRequest {
            turn_id: uuid::Uuid::new_v4().to_string(),
            session_id: session_id.clone(),
            thread_id: Some(thread.thread_id().clone()),
            turn_kind: TurnKind::Perception,
            source: TurnSource::Perception,
            payload: TurnInputPayload::Instruction {
                user_message: None,
                system_prompt_override: Some(observation_template),
            },
            // 观察笔记单轮采样：无工具轮次 + 60s 预算（空工具集由 stream 注入）
            limits: Some(TurnLimits::new(
                Some(1),
                Some(std::time::Duration::from_secs(60)),
                false,
            )),
            created_at_ms: super::history::now_ms(),
        };
        match thread.start_or_steer_turn(submission).await {
            Ok(_) => crate::emit_log(app, "info", "Runtime", "感知观察回合已提交（perception）"),
            Err(e) => crate::emit_log(
                app,
                "warn",
                "Runtime",
                &format!("感知观察回合提交失败: {e}"),
            ),
        }
    }

    /// 取消回合（rpc.rs CancelChatStream 桥；对应 codex turn/interrupt）。
    /// task_id = turn_id；无会话上下文——全线程扫描（turn 只存在于一个线程，
    /// interrupt 对不持有该 turn 的线程是无害空操作）。
    pub async fn cancel_turn<R: tauri::Runtime>(&self, _app: &tauri::AppHandle<R>, turn_id: &str) {
        for thread_id in self.manager.list_thread_ids().await {
            if let Ok(thread) = self.manager.get_thread(&thread_id).await {
                let _ = thread.interrupt(Some(turn_id.to_string())).await;
            }
        }
    }

    /// IM 消息提交（push_im_message 桥）。返回 turn_id。
    pub async fn push_im_message<R: tauri::Runtime>(
        &self,
        app: &tauri::AppHandle<R>,
        session_id: &str,
        user_id: &str,
        content: &str,
    ) -> Result<String, String> {
        let thread = self.ensure_thread_for_session(app, session_id).await?;
        let turn_id = uuid::Uuid::new_v4().to_string();
        let submission = TurnInputRequest {
            turn_id: turn_id.clone(),
            session_id: session_id.to_string(),
            thread_id: Some(thread.thread_id().clone()),
            turn_kind: crate::ai_chat::types::TurnKind::Normal,
            source: TurnSource::ImMessage,
            payload: TurnInputPayload::ImMessage {
                user_id: user_id.to_string(),
                content: content.to_string(),
            },
            limits: None,
            created_at_ms: super::history::now_ms(),
        };
        thread.start_or_steer_turn(submission).await?;
        Ok(turn_id)
    }

    /// 手动压缩（对应 codex thread/compact 请求）。
    pub async fn compact<R: tauri::Runtime>(
        &self,
        app: &tauri::AppHandle<R>,
        session_id: &str,
    ) -> Result<(), String> {
        let thread = self.ensure_thread_for_session(app, session_id).await?;
        thread.submit(Op::Compact).await
    }

    // ─── L2 GoalEngine 桥（goal_* 命令 + goal_control 工具共用）─────────

    /// 目标提案确认（返回 goal_id；对应旧 Event::GoalConfirm）。
    /// goal_threads 映射同步登记（goal_id 寻址的竞态免疫——见字段注释）。
    pub async fn goal_confirm<R: tauri::Runtime>(
        &self,
        app: &tauri::AppHandle<R>,
        goal: &str,
        session_id: &str,
    ) -> Result<String, String> {
        if goal.trim().is_empty() {
            return Err("目标内容为空".into());
        }
        let thread = self.ensure_thread_for_session(app, session_id).await?;
        let goal_id = uuid::Uuid::new_v4().to_string();
        self.goal_threads
            .write()
            .await
            .insert(goal_id.clone(), thread.thread_id().clone());
        thread
            .submit(Op::Goal(super::protocol::GoalOp::Confirm {
                goal_id: goal_id.clone(),
                goal: goal.to_string(),
                session_id: session_id.to_string(),
            }))
            .await?;
        Ok(goal_id)
    }

    /// 目标步骤确认（对应旧 Event::GoalConfirmSteps）。
    /// 前端 wire 只带 goal_id（无 session_id）——先按 goal_id 全线程定位持有者；
    /// 无持有者且无 session_id 锚 → 幂等 Ok（旧行为: goal 不存在 = 拒绝日志 + no-op）；
    /// 有锚 → 退回会话线程（线程内 confirm_steps 拒绝时同旧语义仅日志）。
    pub async fn goal_confirm_steps<R: tauri::Runtime>(
        &self,
        app: &tauri::AppHandle<R>,
        session_id: &str,
        goal_id: &str,
        steps: Option<Vec<TodoItem>>,
        auto_start: bool,
    ) -> Result<(), String> {
        if goal_id.trim().is_empty() {
            return Err("goal_id 为空".into());
        }
        let thread = match self.find_goal_thread(app, session_id, goal_id).await {
            Ok(thread) => thread,
            Err(_) if session_id.is_empty() => return Ok(()),
            Err(_) => self.ensure_thread_for_session(app, session_id).await?,
        };
        thread
            .submit(Op::Goal(super::protocol::GoalOp::ConfirmSteps {
                goal_id: goal_id.to_string(),
                steps,
                auto_start,
            }))
            .await
    }

    /// 目标取消 / 暂停 / 恢复（对应旧 Event::GoalCancel/Pause/Resume）。
    /// 前端 wire 只带 goal_id: find_goal_thread 全线程定位持有者；
    /// 无持有者且无 session_id 锚 → 幂等 Ok（旧行为: 目标不存在 = actor 内 no-op）；
    /// 有 session_id 锚 → 退回会话线程投递（Op 被忽略无害）。
    pub async fn goal_lifecycle<R: tauri::Runtime>(
        &self,
        app: &tauri::AppHandle<R>,
        session_id: &str,
        goal_id: &str,
        op: GoalLifecycleOp,
    ) -> Result<(), String> {
        if goal_id.trim().is_empty() {
            return Err("goal_id 为空".into());
        }
        let goal_op = goal_op_clone(&op, goal_id);
        let thread = match self.find_goal_thread(app, session_id, goal_id).await {
            Ok(thread) => thread,
            Err(_) if session_id.is_empty() => return Ok(()),
            Err(_) => {
                // 目标无活跃持有者（线程已关闭/重启后）——退回会话线程投递。
                self.ensure_thread_for_session(app, session_id).await?
            }
        };
        thread.submit(goal_op).await
    }

    /// goal_control 工具入口（对应旧 try_goal_control）:
    /// self-控制防护（GoalStep 回合禁自行 pause/cancel/skip）+ Op::Goal(Control) 提交。
    pub async fn try_goal_control<R: tauri::Runtime>(
        &self,
        app: &tauri::AppHandle<R>,
        req: GoalControlRequest,
    ) -> Result<(), String> {
        let GoalControlRequest {
            session_id,
            turn_kind,
            action,
            goal_id,
            step_id,
            reason,
        } = req;
        let thread = self.find_goal_thread(app, &session_id, &goal_id).await?;
        // self-控制防护: GoalStep 回合内禁自行 pause/cancel/skip 当前运行目标。
        if matches!(turn_kind, crate::ai_chat::types::TurnKind::GoalStep)
            && matches!(
                action,
                GoalControlAction::Pause | GoalControlAction::Cancel | GoalControlAction::SkipStep
            )
        {
            let self_control = {
                let ge = thread.session().goal_engine.lock().await;
                ge.active
                    .as_ref()
                    .map(|a| a.goal_id == goal_id && a.status == GoalStatus::Running)
                    .unwrap_or(false)
            };
            if self_control {
                return Err(
                    "步骤执行中不能自行暂停/取消/跳过当前目标（self-控制防护）。如确需控制，请等待步骤完成，或由用户明确指示。"
                        .to_string(),
                );
            }
        }
        thread
            .submit(Op::Goal(super::protocol::GoalOp::Control {
                action,
                goal_id,
                step_id,
                reason,
            }))
            .await
    }

    /// 定位持有目标的线程:
    /// 1) goal_threads 映射（goal_confirm 同步登记——异步建目标前的竞态免疫）；
    /// 2) 全线程 goal 引擎扫描（映射缺失兜底: active + paused 栈）。
    ///
    /// 无副作用（不创建线程）——工具回调语境的安全查找。
    async fn find_goal_thread<R: tauri::Runtime>(
        &self,
        _app: &tauri::AppHandle<R>,
        session_id: &str,
        goal_id: &str,
    ) -> Result<Arc<Thread>, String> {
        let _ = session_id;
        // 1) 映射直连（登记即持有——同线程 Op FIFO 保证目标在引擎建立前即可寻址）。
        if let Some(thread_id) = self.goal_threads.read().await.get(goal_id) {
            if let Ok(thread) = self.manager.get_thread(thread_id).await {
                return Ok(thread);
            }
        }
        // 1b) 短 id 前缀解析（缺陷 G 残余，realtest4）：真机 AI 拿 8 位短 id
        //（如 43671967）调 goal_control——完整 uuid 精确匹配查不到，误报
        //「目标不存在」逼上层重建目标（单轮堆 8 个新目标）。≥4 位前缀唯一
        // 命中即解析为完整 id；多命中报歧义（防误恢复到别的目标）。
        if goal_id.len() >= 4 {
            let keys: Vec<String> = self.goal_threads.read().await.keys().cloned().collect();
            match resolve_short_goal_id(&keys, goal_id) {
                GoalIdResolution::Unique(full) => {
                    if let Some(thread_id) = self.goal_threads.read().await.get(&full) {
                        if let Ok(thread) = self.manager.get_thread(thread_id).await {
                            return Ok(thread);
                        }
                    }
                }
                // 注册表内歧义：把候选完整 id 报给 AI，让它直接用完整 id 重试
                GoalIdResolution::Ambiguous(cands) => {
                    return Err(format!(
                        "目标 {goal_id} 前缀歧义（同时匹配 {}）——请用完整目标 ID 重试",
                        cands.join(" / ")
                    ));
                }
                _ => {}
            }
        }
        // 2) 引擎扫描（active + paused 栈都算——暂停目标同样可 resume/cancel）。
        // 前缀匹配跨线程唯一才算命中（多命中歧义拒绝，不猜）。
        let mut hits: Vec<Arc<Thread>> = Vec::new();
        for thread_id in self.manager.list_thread_ids().await {
            if let Ok(thread) = self.manager.get_thread(&thread_id).await {
                if session_holds_goal(&thread, goal_id).await {
                    hits.push(thread);
                    if hits.len() > 1 {
                        break; // 歧义——提前结束扫描
                    }
                }
            }
        }
        match hits.len() {
            1 => return Ok(hits.pop().expect("len==1")),
            n if n > 1 => {
                return Err(format!(
                    "目标 {goal_id} 前缀歧义（{n} 个会话持有以此开头的目标）——请用完整目标 ID"
                ));
            }
            _ => {}
        }
        // 缺陷 G（realtest3）：真机上 AI 反复拿**步骤 id**（cua-…-N）来 goal_control，
        // 得到"目标不存在"后没有指引，越试越错。报错要教会它区分：
        // 目标 id 才能用于 goal_control；步骤 id 只用于 todo/步骤级操作。
        Err(format!(
            "目标 {goal_id} 不存在（线程已关闭或未创建）。提示：goal_control 只接受**目标 ID**\
             （desktop_task 创建任务时返回的那个）；cua- 开头带序号的是**步骤 ID**，\
             不能当目标 ID 用，步骤状态请用 todo 工具查看。"
        ))
    }

    // ─── 1c 渲染交接（claim_turn / turn_poll 委托到 Session）─────────

    /// 认领回合（对应旧 SessionLoopState::try_claim_turn）:
    /// 未完成 → live + partial_text；已完成 → retrofill + full_text。
    /// 跨会话扫描（隐藏汇报回合可能属于任一会话线程）；全线程无该回合 → 拒绝。
    pub async fn claim_turn(
        &self,
        turn_id: &str,
        window_label: &str,
    ) -> Result<TurnClaimResult, String> {
        let mut first_rejection: Option<TurnClaimResult> = None;
        for thread_id in self.manager.list_thread_ids().await {
            if let Ok(thread) = self.manager.get_thread(&thread_id).await {
                if let Ok(result) = thread.session().try_claim_turn(turn_id, window_label) {
                    if result.accepted {
                        return Ok(result);
                    }
                    first_rejection.get_or_insert(result);
                }
            }
        }
        Ok(first_rejection.unwrap_or_else(|| TurnClaimResult {
            accepted: false,
            reason: Some("turn 不存在".into()),
            mode: String::new(),
            partial_text: None,
            full_text: None,
            context: None,
        }))
    }

    /// 拉取会话未认领回合（对应旧 poll_unclaimed）。
    pub async fn turn_poll(&self, session_id: &str) -> Result<Vec<UnclaimedTurn>, String> {
        let mut out = Vec::new();
        // 会话线程优先。
        if let Some(thread_id) = self.session_threads.read().await.get(session_id) {
            if let Ok(thread) = self.manager.get_thread(thread_id).await {
                out.extend(
                    thread
                        .session()
                        .poll_unclaimed(session_id)
                        .unwrap_or_default(),
                );
            }
        }
        // 兜底: 全线程（会话切换后残留的隐藏汇报）。
        if out.is_empty() {
            for thread_id in self.manager.list_thread_ids().await {
                if let Ok(thread) = self.manager.get_thread(&thread_id).await {
                    out.extend(
                        thread
                            .session()
                            .poll_unclaimed(session_id)
                            .unwrap_or_default(),
                    );
                }
            }
        }
        Ok(out)
    }

    /// 窗口销毁释放认领（lib.rs WindowEvent::Destroyed 钩子）。
    pub async fn release_claims_for_window(&self, window_label: &str) -> usize {
        let mut released = 0;
        for thread_id in self.manager.list_thread_ids().await {
            if let Ok(thread) = self.manager.get_thread(&thread_id).await {
                released += thread.session().release_claims_for_window(window_label);
            }
        }
        released
    }

    // ─── 关机（ordered_shutdown 桥）─────────

    /// 有界全量关机（对应 codex shutdown_all_threads_bounded）:
    /// 逐线程 Op::Shutdown + rollout zstd 收口；超时线程计 timed_out。
    /// bound 2s——外层壳层 crate 的 ordered_shutdown 只有 3s 总预算，而这 2s 之后还剩
    /// shell/plugins/shell_env/pty/a2a/ACP 六处回收与 200ms 音频等待。⇒ 真正"错过即丢"的
    /// 两步（WAL checkpoint、窗口位置）已被挪到本调用**之后立即执行**，不受后面回收超时影响。
    pub async fn shutdown_all<R: tauri::Runtime>(&self, app: &tauri::AppHandle<R>) {
        let report = self
            .manager
            .shutdown_all_threads_bounded(std::time::Duration::from_secs(2))
            .await;
        crate::emit_log(
            app,
            "info",
            "Runtime",
            &format!(
                "线程关机完成（requested={} completed={} timed_out={}）",
                report.requested, report.completed, report.timed_out
            ),
        );
    }

    // ─── 线程管理透传（前端线程 UI / fork; 2026-08-28 已经 rpc.rs 暴露——
    // ListThreads / ThreadStatusSnapshot / ForkSessionThread，UI 消费方待建）─────────

    pub async fn list_threads(
        &self,
        include_archived: bool,
    ) -> Result<Vec<super::thread_store::StoredThread>, String> {
        self.manager.list_threads(include_archived).await
    }

    /// fork 会话线程（对应 codex thread/fork; 新线程登记进会话映射）。
    /// reference-backed: 子线程不复制条目，history_base 指针继承源 rollout
    /// 有界前缀（boundary 默认 Latest; turn 级边界供回溯分叉）。
    pub async fn fork_session_thread<R: tauri::Runtime>(
        &self,
        app: &tauri::AppHandle<R>,
        source_session_id: &str,
        new_session_id: &str,
        boundary: Option<super::thread_store::ForkBoundarySpec>,
    ) -> Result<String, String> {
        let source = self
            .ensure_thread_for_session(app, source_session_id)
            .await?;
        let options = StartThreadOptions {
            title: new_session_id.to_string(),
            originator: "main".into(),
            origin: super::thread::ThreadOrigin::Fork {
                forked_from: source.thread_id().clone(),
            },
            fork_mode: Some(super::thread::ForkMode::Reference {
                boundary: boundary
                    .unwrap_or(super::thread_store::ForkBoundarySpec::Latest)
                    .into(),
            }),
            reserved_thread_id: None,
            session_id: Some(new_session_id.to_string()),
        };
        let new_thread = self
            .manager
            .fork_thread(app, source.thread_id(), options)
            .await?;
        self.session_threads
            .write()
            .await
            .insert(new_session_id.to_string(), new_thread.thread_id.clone());
        Ok(new_thread.thread_id)
    }
}

/// 目标生命周期操作（goal_lifecycle 参数化）。
pub enum GoalLifecycleOp {
    Cancel,
    Pause,
    Resume,
}

fn goal_op_clone(op: &GoalLifecycleOp, goal_id: &str) -> Op {
    match op {
        GoalLifecycleOp::Cancel => Op::Goal(super::protocol::GoalOp::Cancel {
            goal_id: goal_id.to_string(),
        }),
        GoalLifecycleOp::Pause => Op::Goal(super::protocol::GoalOp::Pause {
            goal_id: goal_id.to_string(),
        }),
        GoalLifecycleOp::Resume => Op::Goal(super::protocol::GoalOp::Resume {
            goal_id: goal_id.to_string(),
        }),
    }
}

/// 线程是否持有目标（active + paused 栈都算——暂停目标同样可 resume/cancel）。
/// 缺陷 G 残余（realtest4）：接受 ≥4 位短前缀（AI 常拿日志里的 8 位短 id）；
/// 跨线程唯一性由调用方（find_goal_thread）统计命中数保证，这里只判断「像不像」。
async fn session_holds_goal(thread: &Arc<Thread>, goal_id: &str) -> bool {
    let prefix_eligible = goal_id.len() >= 4;
    let id_like = |full: &str| full == goal_id || (prefix_eligible && full.starts_with(goal_id));
    let ge = thread.session().goal_engine.lock().await;
    let active = ge
        .active
        .as_ref()
        .map(|a| id_like(&a.goal_id))
        .unwrap_or(false);
    let paused = ge.paused_goals.iter().any(|p| id_like(&p.snapshot.goal_id));
    active || paused
}

/// 短 id 解析结果（缺陷 G 残余，realtest4）。
#[derive(Debug)]
pub(crate) enum GoalIdResolution {
    /// 输入本身是完整 id（候选里精确命中）
    Exact,
    /// 前缀唯一命中 → 解析出的完整 id
    Unique(String),
    /// 多个候选以此前缀开头 → 拒绝并让调用方报歧义
    Ambiguous(Vec<String>),
    /// 无命中
    NotFound,
}

/// 目标 id 短前缀解析（纯函数）：完整 id 优先，≥4 位前缀唯一命中次之，
/// 歧义拒绝（绝不猜）。goal_control 的寻址口径与 todo 工具的短 id 惯例对齐。
pub(crate) fn resolve_short_goal_id(candidates: &[String], input: &str) -> GoalIdResolution {
    if candidates.iter().any(|c| c == input) {
        return GoalIdResolution::Exact;
    }
    if input.len() < 4 {
        return GoalIdResolution::NotFound; // 过短前缀不参与解析（防误命中）
    }
    let hits: Vec<String> = candidates
        .iter()
        .filter(|c| c.starts_with(input))
        .cloned()
        .collect();
    match hits.len() {
        0 => GoalIdResolution::NotFound,
        1 => GoalIdResolution::Unique(hits[0].clone()),
        _ => GoalIdResolution::Ambiguous(hits),
    }
}

#[cfg(test)]
mod goal_id_tests {
    use super::*;

    /// 真机场景复现（realtest4）：desktop_task 返回完整 uuid，AI 从日志/事件里
    /// 拿到 8 位短 id（如 43671967）来 resume——前缀唯一命中必须解析回完整 id，
    /// 否则误报「目标不存在」逼上层重建（单轮堆 8 个新目标）。
    #[test]
    fn short_goal_id_resolves_to_unique_full_uuid() {
        let full = "43671967-31cf-4b0e-9132-a741a90a72e8".to_string();
        let candidates = vec![full.clone(), "abcd1234-...-other".to_string()];
        match resolve_short_goal_id(&candidates, "43671967") {
            GoalIdResolution::Unique(resolved) => assert_eq!(resolved, full),
            other => panic!("8 位短 id 应唯一解析，实际 {other:?}"),
        }
    }

    /// 完整 id 优先：输入即完整 uuid → Exact（不与前缀歧义纠缠）。
    #[test]
    fn full_goal_id_is_exact() {
        let full = "43671967-31cf-4b0e-9132-a741a90a72e8".to_string();
        let candidates = vec![full.clone()];
        assert!(matches!(
            resolve_short_goal_id(&candidates, &full),
            GoalIdResolution::Exact
        ));
    }

    /// 歧义拒绝：两个目标同前缀 → Ambiguous（绝不猜，让 AI 用完整 id 重试）。
    #[test]
    fn ambiguous_prefix_is_rejected_not_guessed() {
        let candidates = vec![
            "43671967-aaaa-....".to_string(),
            "43671967-bbbb-....".to_string(),
        ];
        assert!(matches!(
            resolve_short_goal_id(&candidates, "43671967"),
            GoalIdResolution::Ambiguous(_)
        ));
    }

    /// 过短前缀（<4 位）不参与解析——防两个字符误命中十个目标。
    #[test]
    fn too_short_prefix_is_not_resolved() {
        let candidates = vec!["43671967-...".to_string()];
        assert!(matches!(
            resolve_short_goal_id(&candidates, "43"),
            GoalIdResolution::NotFound
        ));
    }

    /// 无命中 → NotFound（照旧走「目标不存在」指引报错）。
    #[test]
    fn no_hit_is_not_found() {
        let candidates = vec!["43671967-...".to_string()];
        assert!(matches!(
            resolve_short_goal_id(&candidates, "ffffffff"),
            GoalIdResolution::NotFound
        ));
    }
}
