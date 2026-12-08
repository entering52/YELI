// L3 Agent 核心层 — 关怀流水线（唯一通路：事件 → LLM → 记忆 → 裁决 → 投递/入池）
//
// 职责：把「本地评分认定值得打扰的事件」走完设计定稿 §4.1 的下半段——
//       批窗聚合 → `llm_gate`（省钱）→ LLM 关怀分析 → **不变量 I-1 写记忆**
//       → NEVA/Timing（该不该此刻说）→ `gate`（允不允许）→ 投递或入 DeferredCare。
//
// 为什么必须是**独立于回合队列**的一条通路（不变量 I-4）：
//   `runtime::app_server::submit_perception` 有三道丢弃闸（无本地会话 / 线程冷 /
//   有运行回合），那是"观察回合"的正确语义（观察绝不拉起线程）。但**关怀决策不能
//   因为"用户没开对话窗"就消失**——恰恰相反，"用户一整天没理我"正是最需要她的时刻。
//   故本流水线自带接收端与任务，不依赖任何会话存在。
//
// 为什么要有批窗（`batch_window_secs`）：
//   一次 LLM 调用能分析一批事件，成本按次计。没有批窗时"两分钟内连切六次应用"
//   会产生六次调用（六份钱、六条记忆、六个可能的气泡）；有批窗则合成一次
//   "她刚才在应用间来回切换"。批窗的代价是最多 60s 的延迟——对"该休息了"这类
//   分钟级语义完全可以接受。
//
// 与 `llm_gate.rs` / `gate.rs` 的关系（两道不同的闸，顺序不能反）：
//   先过 `llm_gate`（值不值得花钱）→ 再调 LLM → 再落记忆 → 再过 `gate`（此刻允不允许）。
//   反过来会"先花钱再被拦"，而被拦下的调用照样计费。
//
// 规则：R7（LLM 出站只在 Rust 侧）、R12（无 unwrap/expect/panic）、R16（可取消）、
//       R26（DB 在 spawn_blocking / 专用任务里，不在主线程）、R63（记忆走 anima 单真相源）、
//       R73（文件头注释）、R2（零新增依赖）

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use rusqlite::Connection;
use tauri::Manager;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

use crate::ai_chat::types::{AgentMode, ChatMessage, ChatRequest, TurnKind};
use crate::anima::commands::AnimaState;
use crate::session_loop::perception::activity::ContextState;
use crate::session_loop::perception::blockers::HardState;
use crate::session_loop::perception::candidates::{
    self, CandidateInput, CandidateKind, MemoryVerdict,
};
use crate::session_loop::perception::care::{self, DeferInput, DeferredEligibility, TimingInput};
use crate::session_loop::perception::care_window;
use crate::session_loop::perception::delivery;
use crate::session_loop::perception::gate::{self, DenyReason, GateInput, GateVerdict, Purpose};
use crate::session_loop::perception::llm_gate::{LlmGate, LlmGateConfig, LlmGateOutcome};
use crate::session_loop::perception::scores::{self, Route, ScoreInput};
use crate::session_loop::perception::store;
use crate::session_loop::perception::types::{
    CompletedActivity, ContextKind, MemoryTarget, TimingHint,
};

/// 关怀分析的最大输出 token。决策 JSON 很短（六个字段），200 足够；
/// 给大了只会让模型啰嗦，而啰嗦的部分会被解析器丢弃（严格内核）。
const CARE_MAX_TOKENS: u32 = 260;

/// 批窗上限（条）：再多就分批——一次 prompt 塞太多事件会让模型抓不住重点，
/// 而且批窗本就该是"同一小段时间内的几件事"。
const CARE_BATCH_MAX_EVENTS: usize = 8;

/// 一条待评估的关怀事件（由采样线程在本地评分 ≥ 阈值时投递）。
///
/// 所有字段都是**那一刻的事实快照**：流水线可能在 60s 后才处理它，
/// 若那时再去读"当前状态"，分析的就是另一个时刻了。
///
/// 加 serde 是为了**落持久化队列**（`anima_care_queue`）：事件在进入内存队列之前
/// 先写库，于是崩溃/关机只丢"处理中"的那一批，不会丢"已发生但还没分析"的事件。
/// 这也是"事实快照"这个设计在此处的回报——恢复时读到的是事件当时的客观状态，
/// 而不是恢复时刻的（后者会让一次崩溃意外改变判定结果）。
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct CareEvent {
    pub now: i64,
    /// 触发规则 id（`long_session_end` / `late_night` / …）
    pub rule: String,
    /// 本地评分（五维 + 饱和度 + 最终分）
    pub scores: scores::Scores,
    /// 事件摘要（自然语言；**不含窗口标题**，由上游保证）
    pub summary: String,
    /// 事件时刻的上下文（含转移信息，供 `eci_effective` 用转移感知成本）
    pub context: ContextState,
    /// 事件时刻的硬否决态
    pub hard: HardState,
    /// 事件时刻的最近活动（给 LLM 的语境）
    pub recent: Vec<CompletedActivity>,
    /// 疲劳度（0..1，来自节律）
    pub fatigue: f32,
    /// 是否深夜
    pub night: bool,
    /// 空闲秒数 / 是否电池供电（给 LLM 的用户状态）
    pub idle_secs: Option<u64>,
    pub on_battery: Option<bool>,
    /// 该事件是否"越晚越没用"（如"该休息了"）
    pub expires_fast: bool,
    /// 事件发生时的**勿扰**判定（用户自己配的勿扰窗 ∨ 节律 Night ∨ 系统专注助手）。
    ///
    /// ★ 由 worker 传入而不是由本模块自己算：勿扰的判据（`perception.proactive.quiet_hours`
    ///   + `quiet_hours_start/end` + 节律相位）全在 `snapshot` 侧，且 worker 每轮已经算过一次
    ///   （`muted`）。让本模块再算一遍 = 两份判据必然漂移，而漂移的后果是
    ///   **用户在设置里关掉的勿扰窗对关怀通道失效**——静默且无从发现。
    pub quiet_hours: bool,
}

/// 用户此刻是否正在与 AI 会话中（有本地会话且**有运行中的回合**）。
///
/// ★ 由**投递前实时查询**，而不是由事件携带：批窗最长 60s，事件时刻的"她没在说话"
///   到投递时可能早已不成立。用陈旧值会让"用户正在对话中禁止独立 UI"这条约束
///   在最需要它的时刻失效（她刚开口，气泡却弹出来）。
async fn user_chatting_now<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> bool {
    match app.try_state::<crate::runtime::app_server::RuntimeState>() {
        Some(state) => state.local_session_busy().await,
        None => false,
    }
}

/// 流水线句柄（采样线程持有）。
///
/// 它持有 DB 连接：**事件先落库再唤醒**（事务性发件箱，见 `submit`）。
#[derive(Clone)]
pub struct CareHandle {
    /// 唤醒信号，载荷 = 事件的**规则名**（批窗等待据此判强时效，见 `care_window`）
    tx: UnboundedSender<String>,
    conn: Arc<parking_lot::Mutex<Connection>>,
}

impl CareHandle {
    /// 投递一条事件：**先落库，再唤醒**。
    ///
    /// ★ 顺序不可反：先唤醒再落库的话，消费者可能在行还没写进去时就去读队列，
    ///   读到空 → 回去阻塞 → 那条事件要等下一次唤醒才被处理（或被遗忘）。
    ///
    /// 返回 `false` = **没有落库**（序列化失败 / 队列满 / 写库失败）——事件已丢，
    /// 调用方不需要重试（重试也救不回来），但日志必须有痕迹。
    /// 注意唤醒**失败不算 `false`**：行已在库里，下次唤醒或下次启动会捞起来。
    pub fn submit(&self, event: CareEvent) -> bool {
        let payload = match serde_json::to_string(&event) {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!(target = "Perception", "关怀事件序列化失败（丢弃）: {e}");
                return false;
            }
        };
        let id = uuid::Uuid::new_v4().to_string();
        {
            let guard = self.conn.lock();
            match store::care_queue_len(&guard) {
                Ok(n) if n >= store::CARE_QUEUE_MAX_DEPTH => {
                    tracing::warn!(
                        target = "Perception",
                        "关怀队列已达上限（{n}/{}），丢弃本次事件",
                        store::CARE_QUEUE_MAX_DEPTH
                    );
                    return false;
                }
                Err(e) => {
                    tracing::warn!(target = "Perception", "关怀队列深度查询失败（丢弃）: {e}");
                    return false;
                }
                _ => {}
            }
            if let Err(e) = store::enqueue_care_event(&guard, &id, event.now, &payload) {
                tracing::warn!(target = "Perception", "关怀事件入队失败（丢弃）: {e}");
                return false;
            }
        }
        // 唤醒：**失败也无所谓**——行已在库里。这正是"DB 是队列、通道只是信号"的好处：
        // 内存通道可以丢、可以满、可以断，队列的完整性不受影响。
        let _ = self.tx.send(event.rule);
        true
    }

    /// 当前待处理深度（诊断/统计面板用）。
    pub fn depth(&self) -> i64 {
        store::care_queue_len(&self.conn.lock()).unwrap_or(0)
    }
}

/// 启动关怀流水线（`spawn_sampler` 调用一次）。
///
/// ★ **不在这里判 `perception.care.enabled`**。总开关是运行时可变的（用户在设置页一开
///   就该生效），若启动时关着就不建任务，用户开了还得重启才生效——而"改了开关没反应"
///   是最容易被当成"功能坏了"的那类症状（且没有任何报错）。
///   关着时任务只是阻塞在 `recv` 上（零开销），而**入队前**由调用方判开关
///   （`snapshot::score_and_submit` 里那一处），所以关着时既不会有 DB 写也不会有 LLM 调用。
pub fn spawn<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> Option<CareHandle> {
    // 无 AnimaState = 记忆库没起来。关怀流水线的**唯一产物**是记忆与投递，
    // 没有记忆库就没有意义 → 不启动，并留下明确日志。
    let Some(anima) = app.try_state::<AnimaState>() else {
        crate::emit_log(
            app,
            "warn",
            "Perception",
            "关怀流水线未启动：AnimaState 不可用（记忆库未就绪）",
        );
        return None;
    };
    let conn = anima.conn.clone();
    let anima_running = anima.anima_running.clone();
    let (tx, rx) = unbounded_channel();
    let handle = CareHandle {
        tx,
        conn: conn.clone(),
    };
    let app_for_task = app.clone();
    tauri::async_runtime::spawn(async move {
        run_loop(app_for_task, rx, anima_running).await;
    });
    Some(handle)
}

/// 关怀总开关（`perception.care.enabled`，**默认 true**，2026-10-14 用户决策；键缺失→true，用户显式存过的 false 原样尊重；生产者仍在 perception.enabled ∧ proactive.enabled 之内）。
/// `ConfigManager` 不可用时返回 **false**（fail-closed：读不到配置就不启动 LLM 通路；默认开的前提是用户关得掉）。
pub fn care_enabled<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> bool {
    match app.try_state::<crate::config::ConfigManager<R>>() {
        Some(cm) => cm.get::<bool>("perception.care.enabled").unwrap_or(true),
        None => false,
    }
}

/// 一条已从库里取出、待处理的事件。
struct PendingCare {
    id: String,
    event: CareEvent,
}

/// 从库里取待处理事件（**队列的唯一真相源**）。
///
/// 顺带做三件事，都在这里收口：
///   ① 记一次尝试（毒丸保护，见 `store::CARE_QUEUE_MAX_ATTEMPTS`）；
///   ② 超限的行**删除**并告警（否则每次启动都卡在同一处）；
///   ③ 反序列化失败的行**删除**并告警（留着就是每次启动重试同一份坏数据）。
fn load_pending<R: tauri::Runtime>(app: &tauri::AppHandle<R>, limit: i64) -> Vec<PendingCare> {
    let Some(anima) = app.try_state::<AnimaState>() else {
        return Vec::new();
    };
    let conn = anima.conn.clone();
    let rows = {
        let guard = conn.lock();
        store::list_pending_care_events(&guard, limit).unwrap_or_default()
    };
    let mut out = Vec::new();
    for r in rows {
        let event: CareEvent = match serde_json::from_str(&r.payload) {
            Ok(e) => e,
            Err(e) => {
                let guard = conn.lock();
                if let Err(e) = store::delete_care_event(&guard, &r.id) {
                    tracing::warn!("delete_care_event 没删掉（坏事件会反复重投）：{e}");
                }
                tracing::warn!(
                    target = "Perception",
                    "关怀事件反序列化失败，已丢弃（id={}）: {e}",
                    r.id
                );
                continue;
            }
        };
        let attempts = {
            let guard = conn.lock();
            store::bump_care_event_attempts(&guard, &r.id).unwrap_or(0)
        };
        if attempts > store::CARE_QUEUE_MAX_ATTEMPTS {
            let guard = conn.lock();
            if let Err(e) = store::delete_care_event(&guard, &r.id) {
                tracing::warn!("delete_care_event 没删掉（超上限的事件仍在队列里）：{e}");
            }
            tracing::warn!(
                target = "Perception",
                "关怀事件尝试 {attempts} 次仍未处理成功，丢弃（id={}，规则={}）",
                r.id,
                event.rule
            );
            continue;
        }
        out.push(PendingCare { id: r.id, event });
    }
    out
}

/// 标记一批已处理完（删除行）。
fn finish_pending<R: tauri::Runtime>(app: &tauri::AppHandle<R>, ids: &[String]) {
    let Some(anima) = app.try_state::<AnimaState>() else {
        return;
    };
    let conn = anima.conn.clone();
    let guard = conn.lock();
    for id in ids {
        if let Err(e) = store::delete_care_event(&guard, id) {
            tracing::warn!(target = "Perception", "关怀队列行删除失败（id={id}）: {e}");
        }
    }
}

/// 丢弃一批（功能被关掉时不处理，但**必须把行清掉**——否则重新开启时会
/// 处理一批几小时前的旧事件，投递出早已过时的关怀）。
fn drop_pending<R: tauri::Runtime>(app: &tauri::AppHandle<R>, pending: &[PendingCare]) {
    let ids: Vec<String> = pending.iter().map(|p| p.id.clone()).collect();
    finish_pending(app, &ids);
    crate::emit_log(
        app,
        "debug",
        "Perception",
        &format!("关怀总开关已关闭，丢弃 {} 条待处理事件", ids.len()),
    );
}

async fn run_loop<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    mut rx: UnboundedReceiver<String>,
    anima_running: Arc<AtomicBool>,
) {
    let mut gate = LlmGate::new(read_gate_config(&app));
    crate::emit_log(&app, "info", "Perception", "关怀流水线已启动");
    loop {
        if !anima_running.load(Ordering::Relaxed) {
            break;
        }
        // ① 先看队列有没有活。**队列是真相源**，通道只是唤醒信号——所以这里能
        //    顺带覆盖三种情况：上次没处理完的、崩溃恢复的、唤醒丢了但行还在的。
        let mut pending = load_pending(&app, CARE_BATCH_MAX_EVENTS as i64);
        if pending.is_empty() {
            // 真没活了 → 等唤醒（无事件时零开销阻塞）
            let Some(first_rule) = rx.recv().await else {
                break; // 发送端全部 drop = 进程在关机
            };
            // 批窗：给同伴一点时间攒进来。它同时是"最迟多久必须处理"的上界；
            // 强时效事件 / 队列攒满则提前结束，停机则立即退出（见 `care_window`）。
            let window =
                std::time::Duration::from_secs(gate.config().batch_window_secs.max(1) as u64);
            let queue_len = || {
                app.try_state::<AnimaState>()
                    .map(|a| {
                        let g = a.conn.lock();
                        store::care_queue_len(&g).unwrap_or(0)
                    })
                    .unwrap_or(0)
            };
            let end = care_window::wait_batch_window(
                &mut rx,
                &first_rule,
                window,
                CARE_BATCH_MAX_EVENTS as i64,
                &anima_running,
                queue_len,
            )
            .await;
            if end.should_exit() {
                break; // 没处理的行还在持久化队列里，下次启动会被捞起
            }
            pending = load_pending(&app, CARE_BATCH_MAX_EVENTS as i64);
        }
        if pending.is_empty() {
            continue;
        }
        if !care_enabled(&app) {
            // 处理中途被关掉 → 整批丢弃（不做"关掉后还投递"的事）
            drop_pending(&app, &pending);
            continue;
        }
        // 配置热读：预算与开关是旋钮，改了就该立刻生效
        gate.set_config(read_gate_config(&app));
        let ids: Vec<String> = pending.iter().map(|p| p.id.clone()).collect();
        let events: Vec<CareEvent> = pending.into_iter().map(|p| p.event).collect();
        process_batch(&app, &mut gate, events).await;
        finish_pending(&app, &ids);
    }
    crate::emit_log(&app, "info", "Perception", "关怀流水线已退出");
}

fn read_gate_config<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> LlmGateConfig {
    match app.try_state::<crate::config::ConfigManager<R>>() {
        Some(cm) => LlmGateConfig::from_config(&cm),
        None => LlmGateConfig::default(),
    }
}

/// 处理一批事件。**一次 LLM 调用**，之后按决策逐条落库与投递。
async fn process_batch<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    gate: &mut LlmGate,
    batch: Vec<CareEvent>,
) {
    let Some(last) = batch.last().cloned() else {
        return;
    };
    let now = store::now_epoch();
    let Some(anima) = app.try_state::<AnimaState>() else {
        return;
    };
    let conn = anima.conn.clone();

    // ① 成本闸（用批次最后一条的状态代表"此刻"）
    let outcome = {
        let guard = conn.lock();
        gate.check(&guard, now, &last.hard, last.context.kind)
    };
    match outcome {
        Ok(LlmGateOutcome::Allow) => {}
        Ok(LlmGateOutcome::Deny(reason)) => {
            // 被成本闸拦下：**照样落统计**（否则标定数据里看不到"本该调用多少次"）
            record_stats(&conn, &batch, Route::CareLlmQueue, Some(reason.code()));
            crate::emit_log(
                app,
                "debug",
                "Perception",
                &format!("关怀分析被成本闸拦下：{}", reason.code()),
            );
            return;
        }
        Err(e) => {
            crate::emit_log(app, "warn", "Perception", &format!("预算查询失败: {e}"));
            return;
        }
    }

    // ② 组 prompt（压缩后的上下文；绝不含原始事件流与窗口标题）
    let prompt = build_care_prompt(&batch);
    let request = match build_request(app, prompt).await {
        Some(r) => r,
        None => return,
    };

    // ③ 调用（放行即记账——**成败都记**：失败的调用同样消耗时间与配额，
    //    不记会让"预算用尽"永不触发，于是失败时反复重试直到把额度吃光）
    gate.record_call(now);
    let text =
        match crate::ai_chat::provider::send_non_stream_completion(app, &request, CARE_MAX_TOKENS)
            .await
        {
            Ok(t) => t,
            Err(e) => {
                {
                    let guard = conn.lock();
                    if let Err(e) = store::bump_llm_budget(
                        &guard,
                        store::LLM_BUDGET_SCOPE_CARE,
                        &store::day_key(now),
                        0,
                        now,
                    ) {
                        tracing::warn!("bump_llm_budget 没记上（LLM 已花钱而预算少记）：{e}");
                    }
                }
                crate::emit_log(
                    app,
                    "warn",
                    "Perception",
                    &format!(
                        "关怀分析调用失败（不写记忆，避免用不可靠输出污染）: {}",
                        e.message
                    ),
                );
                record_stats(&conn, &batch, Route::CareLlmQueue, Some("llm_error"));
                return;
            }
        };

    // ④ 记账（token）。**解析之前就记**：一次返回了垃圾的调用同样花了钱，
    //    把它按 0 记会让预算低估真实消耗（而预算是唯一的经济边界）。
    {
        let guard = conn.lock();
        if let Err(e) = store::bump_llm_budget(
            &guard,
            store::LLM_BUDGET_SCOPE_CARE,
            &store::day_key(now),
            estimate_tokens(&request, &text),
            now,
        ) {
            tracing::warn!("bump_llm_budget 没记上（token 记账丢失 ⇒ 预算低估）：{e}");
        }
    }

    // ⑤ 裁决链（**纯逻辑**，见 `decide_after_llm`）：档位判定（I-1）→ NEVA →
    //    时机 → 门的九步 → 最终意图。抽出后整条链可被确定性测试。
    //    `user_chatting` 在加锁**之前**取（`user_chatting_now` 是 async，
    //    持 parking_lot 锁跨 await 会违反 R15）。
    let user_chatting = user_chatting_now(app).await;
    let gate_ctx = {
        let guard = conn.lock();
        CareGateContext {
            channel_enabled: read_proactive_enabled(app),
            user_chatting,
            cooldown_secs: care_cooldown_secs(app),
            last_delivery_at: last_delivery_at(&guard),
            delivered_today: store::delivered_today(&guard, now).unwrap_or(0).max(0) as u32,
            daily_limit: care_daily_limit(app),
            global_daily_limit: care_global_budget(app),
        }
    };
    let Some(outcome) = decide_after_llm(&text, &batch, &gate_ctx, now) else {
        crate::emit_log(
            app,
            "warn",
            "Perception",
            &format!("关怀决策解析失败（回退本地规则，不写记忆）: {text:.120}"),
        );
        record_stats(&conn, &batch, Route::CareLlmQueue, Some("llm_parse_error"));
        return;
    };

    // ⑥ **不变量 I-1**：成功返回 ⇒ 必写 anima（无论 interaction 是 none/later/now、
    //    无论门是否放行）。这是本流水线**唯一无条件执行**的一步。
    write_care_memory(app, &outcome).await;

    // ⑦ 决策审计（落库先于投递：即便随后投递失败，也留下"当时判了什么"）
    let decision_id = uuid::Uuid::new_v4().to_string();
    {
        let guard = conn.lock();
        if let Err(e) = store::insert_decision(
            &guard,
            &store::DecisionRow {
                id: decision_id.clone(),
                reason: outcome.decision.reason.clone(),
                care_level: outcome.decision.care_level,
                memory: format!("{:?}", outcome.decision.memory).to_lowercase(),
                interaction: format!("{:?}", outcome.decision.interaction).to_lowercase(),
                timing: format!("{:?}", outcome.timing.hint).to_lowercase(),
                confidence: outcome.decision.confidence,
                scores_json: serde_json::json!({
                    "care": outcome.decision.care_level,
                    "neva": outcome.neva,
                    "eca": outcome.eca,
                    "batch": batch.iter().map(|e| e.scores.care).collect::<Vec<_>>(),
                })
                .to_string(),
                gate: None,
                created_at: now,
            },
        ) {
            tracing::warn!("insert_decision 没落库（决策审计链断一环）：{e}");
        }
    }

    // ⑧ 执行意图（投递 / 入池 / 只留记忆）
    execute_action(app, &conn, &outcome, &batch, &decision_id, now).await;
    record_stats(&conn, &batch, Route::CareLlmQueue, None);
}

/// 门的运行时状态。由调用方**查一次**后传入，使 `decide_after_llm` 保持
/// "不碰 DB、不 await" 的纯函数形态（这是它能被确定性测试的前提）。
#[derive(Clone, Copy, Debug)]
pub struct CareGateContext {
    /// 通道总开关（= `perception.proactive.enabled`）
    pub channel_enabled: bool,
    /// 用户此刻是否正在与 AI 会话中（投递前实时查得）
    pub user_chatting: bool,
    pub cooldown_secs: i64,
    pub last_delivery_at: Option<i64>,
    pub delivered_today: u32,
    pub daily_limit: u32,
    pub global_daily_limit: u32,
}

/// 最终意图。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CareAction {
    /// 投递气泡
    Deliver,
    /// 时机未到（NEVA/时机引擎）→ 入延迟池等合适时机
    Defer(care::DeferredKind),
    /// 被门拦下、或用户正在对话中 → 入延迟池（**不丢关怀**）
    DeferAfterDeny {
        kind: care::DeferredKind,
        reason: DenyReason,
    },
    /// 只留记忆（"越晚越没用"的事件不入池——三小时后说"该休息了"没有意义）
    MemoryOnly,
}

/// 「LLM 已返回」之后的完整裁决结果。
#[derive(Clone, Debug)]
pub struct CareOutcome {
    pub decision: care::CareDecision,
    /// 档位判定（不变量 I-1 的落点：`Keep` 才落库，`injectable` 决定能否进注入）
    pub filtered: candidates::CandidateDecision,
    pub memory_content: String,
    pub eca: f32,
    pub neva: f32,
    pub timing: care::TimingDecision,
    /// 门的裁决；`None` = 时机未到、根本没走到门（审计据此区分"没说"的两类原因）
    pub gate: Option<GateVerdict>,
    /// 门的输入快照（多通道投递时每个通道据此各过一次门）；未走到门 = None
    pub gate_input: Option<GateInput>,
    pub action: CareAction,
}

/// 规则 id → 延迟素材种类（**唯一映射点**：决定与执行两侧共用，
/// 两处各写一份 match 会让"入池的 kind"与"判定时的 kind"漂移）。
pub fn deferred_kind_for(rule: &str) -> care::DeferredKind {
    match rule {
        "late_night" => care::DeferredKind::LateNight,
        "away_return" => care::DeferredKind::AwayReturn,
        _ => care::DeferredKind::LongWorkSession,
    }
}

/// **裁决链（纯函数）**：LLM 文本 → 最终意图。
///
/// 返回 `None` = 解析失败（调用方回退本地规则决策，且**不写记忆**——
/// 不用不可靠的输出污染记忆）。
///
/// 顺序**不可调换**：
///   ① 档位判定（I-1）先做——它不依赖门，且"必写记忆"是无条件的；
///   ② NEVA → 时机：回答"此刻说划不划算"（用户感知层）；
///   ③ 门：回答"此刻允不允许"（安全层），**只在时机说"现在就说得出口"时才问**。
/// 若把门提到时机之前，会得到"门允许但时机不对"这种既没投递也没入池的悬空结论。
pub fn decide_after_llm(
    llm_text: &str,
    batch: &[CareEvent],
    gate_ctx: &CareGateContext,
    now: i64,
) -> Option<CareOutcome> {
    let decision = care::parse_decision(llm_text).ok()?;
    let last = batch.last()?;

    // ① 档位判定（不变量 I-1：LLM 参与 ⇒ 永不 Drop）
    let memory_content = build_memory_content(batch, &decision);
    let filtered = candidates::filter(&CandidateInput {
        kind: CandidateKind::CareDecision,
        content: memory_content.clone(),
        care_score: batch.iter().map(|e| e.scores.care).fold(0.0_f32, f32::max),
        confidence: decision.confidence,
        llm_target: Some(decision.memory),
        rule: batch.first().map(|e| e.rule.clone()),
    });

    // ② NEVA：成本取**转移感知**值（刚离开心流时按心流的成本算，见 `eci_effective`）
    let eca = care::eci_effective(
        last.context.kind,
        last.context.previous,
        last.context.last_changed_at,
        now,
        gate_ctx.user_chatting,
    );
    let neva = care::neva(decision.care_level, care::c_time(last.night), eca);
    let timing = care::decide_timing(&TimingInput {
        now,
        hint: decision.timing,
        kind: last.context.kind,
        neva_value: neva,
        lambda: care::DEFAULT_NEVA_LAMBDA,
        care_score: decision.care_level,
        expires_fast: last.expires_fast,
    });

    let kind = deferred_kind_for(&last.rule);
    // "越晚越没用"的事件**任何**延迟路径都不入池——统一收在一处，
    // 免得"时机未到"这条不入池、"被门拦下"那条却入了池（自相矛盾）
    let defer_or_memory = |k: care::DeferredKind| {
        if last.expires_fast {
            CareAction::MemoryOnly
        } else {
            CareAction::Defer(k)
        }
    };

    // ③ 时机未到 → 不入池的就是只留记忆
    if timing.hint != TimingHint::Now {
        return Some(CareOutcome {
            decision,
            filtered,
            memory_content,
            eca,
            neva,
            timing,
            gate: None,
            gate_input: None,
            action: defer_or_memory(kind),
        });
    }

    // ④ 门的九步裁决
    let gate_input = GateInput {
        purpose: Purpose::ProactiveBubble,
        now,
        fail_closed: false,
        channel_enabled: gate_ctx.channel_enabled,
        context_kind: last.context.kind,
        blockers: last.hard.blockers,
        user_chatting: gate_ctx.user_chatting,
        // 勿扰：**既看系统级专注助手，也看用户自己配的勿扰窗**（由 worker 在事件里带上）
        quiet_hours: last.quiet_hours || last.hard.os_quiet_time,
        // 深夜加班是勿扰的例外：那恰是最该关心的时刻
        quiet_hours_exempt: last.rule == "late_night",
        last_delivery_at: gate_ctx.last_delivery_at,
        cooldown_secs: gate_ctx.cooldown_secs,
        delivered_today: gate_ctx.delivered_today,
        daily_limit: gate_ctx.daily_limit,
        delivered_today_total: gate_ctx.delivered_today,
        global_daily_limit: gate_ctx.global_daily_limit,
    };
    let verdict = gate::evaluate(&gate_input);
    let action = match verdict {
        // 门放行且不在对话中 → 投递
        GateVerdict::Allow if !gate_ctx.user_chatting => CareAction::Deliver,
        // 门放行但用户正在对话中 → 禁止任何独立 UI（§六.5），转素材
        GateVerdict::Allow => CareAction::DeferAfterDeny {
            kind,
            reason: DenyReason::UserChatting,
        },
        // 被门拦下**不丢关怀**：这不是删掉，是推到合适的时机
        GateVerdict::Deny(reason) => {
            if last.expires_fast {
                CareAction::MemoryOnly
            } else {
                CareAction::DeferAfterDeny { kind, reason }
            }
        }
    };
    Some(CareOutcome {
        decision,
        filtered,
        memory_content,
        eca,
        neva,
        timing,
        gate: Some(verdict),
        gate_input: Some(gate_input),
        action,
    })
}

/// 不变量 I-1 的落库（**无条件执行**：只要 LLM 成功返回就走这里）。
async fn write_care_memory<R: tauri::Runtime>(app: &tauri::AppHandle<R>, outcome: &CareOutcome) {
    if outcome.filtered.verdict != MemoryVerdict::Keep {
        // LLM 参与时 `filter` 永不 Drop（其单测穷举锚定），故这条分支理论上不可达。
        // 保留并在日志里显式暴露，是为了让"不可达"一旦发生立刻可见——
        // 这条日志出现就意味着 I-1 被破坏了。
        crate::emit_log(
            app,
            "warn",
            "Perception",
            &format!("I-1 异常：LLM 参与却未落库（{}）", outcome.filtered.reason),
        );
        return;
    }
    let decision = &outcome.decision;
    let input = crate::anima::model::RememberInput {
        content: candidates::normalize_content(&outcome.memory_content),
        memory_type: Some(match decision.memory {
            MemoryTarget::LongTerm => crate::anima::model::MemoryType::Semantic,
            _ => crate::anima::model::MemoryType::Episodic,
        }),
        importance: Some(outcome.filtered.importance),
        tags: Some(outcome.filtered.tags.clone()),
        source: Some("care".into()),
        // ★ 痕量档落 `inferred`：它是**推断**（"她可能在忙"），不是用户的陈述。
        //   这一列（配合低置信度）是"不进 prompt 注入"的数据库侧依据。
        fact_kind: Some(if outcome.filtered.injectable {
            "experienced".into()
        } else {
            "inferred".into()
        }),
        confidence: Some(decision.confidence),
        ..Default::default()
    };
    if let Err(e) = crate::anima::commands::anima_remember(app.clone(), input).await {
        crate::emit_log(
            app,
            "error",
            "Perception",
            &format!("关怀记忆写入失败（I-1 不变量受损）: {}", e.message),
        );
    }
}

/// 执行裁决意图。
async fn execute_action<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    conn: &Arc<parking_lot::Mutex<Connection>>,
    outcome: &CareOutcome,
    batch: &[CareEvent],
    decision_id: &str,
    now: i64,
) {
    let last = match batch.last() {
        Some(l) => l,
        None => return,
    };
    match outcome.action {
        CareAction::Deliver => {
            // 允许也记：审计要能回答"这条为什么发出去了"（只记拒绝会让通过的那半
            // 沉默，而"发出去了"恰恰是最需要解释的那一半）
            record_gate(conn, decision_id, "allow");
            if let Some(input) = &outcome.gate_input {
                deliver_care(app, input, &outcome.decision, batch).await;
            }
            let guard = conn.lock();
            if let Err(e) = store::mark_decision_consumed(&guard, decision_id, now) {
                tracing::warn!("mark_decision_consumed 没写（同一决策会被重复消费）：{e}");
            }
        }
        CareAction::Defer(kind) => {
            maybe_defer(app, conn, last, &outcome, kind, now);
        }
        CareAction::DeferAfterDeny { kind, reason } => {
            record_gate(conn, decision_id, reason.code());
            crate::emit_log(
                app,
                "debug",
                "Perception",
                &format!("关怀未投递（{}）→ 转延迟素材", reason.detail()),
            );
            maybe_defer(app, conn, last, &outcome, kind, now);
        }
        CareAction::MemoryOnly => {
            // 只留记忆：**不记 gate**（没走到门，用 deny 码会让审计误以为被拦过）
            crate::emit_log(
                app,
                "debug",
                "Perception",
                &format!("关怀只留记忆（{} 越晚越没用，不入池）", last.rule),
            );
        }
    }
}

/// 投递：内容取 LLM 的 reason（兜底事件摘要），通道集合与逐通道过门见 `delivery`。
async fn deliver_care<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    input: &GateInput,
    decision: &care::CareDecision,
    batch: &[CareEvent],
) {
    let content = match (decision.reason.trim(), batch.last()) {
        ("", Some(e)) => e.summary.clone(),
        ("", None) => "……".to_string(),
        _ => decision.reason.clone(),
    };
    delivery::deliver(
        app,
        input,
        &content,
        batch.last().and_then(|e| care_emotion_for_rule(&e.rule)),
    )
    .await;
}

/// 入 DeferredCare 池（**过期优先于投递**：到点即静默淘汰）。返回是否真的入池。
///
/// 不入池的两类：① 分数不够（`< DEFER_MIN_CARE_SCORE`）；② **"越晚越没用"**——
/// 后者是对参考提示词的收紧：三小时后说"该休息了"没有意义，与其入池不如只留记忆。
fn maybe_defer<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    conn: &Arc<parking_lot::Mutex<Connection>>,
    event: &CareEvent,
    outcome: &CareOutcome,
    kind: care::DeferredKind,
    now: i64,
) -> bool {
    let DeferredEligibility { eligible, reason } = care::defer_eligibility(&DeferInput {
        kind,
        care_score: outcome.decision.care_level,
        neva_value: outcome.neva,
        lambda: care::DEFAULT_NEVA_LAMBDA,
        expires_fast: event.expires_fast,
    });
    if !eligible {
        crate::emit_log(
            app,
            "debug",
            "Perception",
            &format!("不入延迟池（{reason}）——该事件只留记忆"),
        );
        return false;
    }
    let row = store::DeferredRow {
        id: uuid::Uuid::new_v4().to_string(),
        kind: kind.as_str().to_string(),
        payload: outcome.decision.reason.clone(),
        importance: outcome.decision.care_level,
        created_at: now,
        expires_at: care::expires_at(kind, now),
        preferred: "[]".into(),
    };
    let guard = conn.lock();
    if let Err(e) = store::insert_deferred(&guard, &row) {
        tracing::warn!(target = "Perception", "延迟关怀入池失败: {e}");
        return false;
    }
    true
}

/// 把门的裁决写进决策审计（**允许也写**：`"allow"` 让"这条为什么发出去了"可查）。
fn record_gate(conn: &Arc<parking_lot::Mutex<Connection>>, id: &str, code: &str) {
    let guard = conn.lock();
    if let Err(e) = guard.execute(
        "UPDATE anima_care_decisions SET gate = ?1 WHERE id = ?2",
        rusqlite::params![code, id],
    ) {
        tracing::warn!(target = "Perception", "决策审计写 gate 失败: {e}");
    }
}

fn record_stats(
    conn: &std::sync::Arc<parking_lot::Mutex<rusqlite::Connection>>,
    batch: &[CareEvent],
    route: Route,
    deny_reason: Option<&str>,
) {
    let rows: Vec<store::StatRow> = batch
        .iter()
        .map(|e| store::StatRow {
            ts: e.now,
            kind: "rule_hit".into(),
            rule: Some(e.rule.clone()),
            category: None,
            scores: Some(e.scores),
            route: route.as_str().to_string(),
            deny_reason: deny_reason.map(|s| s.to_string()),
        })
        .collect();
    let guard = conn.lock();
    if let Err(e) = store::insert_stats_batch(&guard, &rows) {
        tracing::warn!(target = "Perception", "感知统计写入失败: {e}");
    }
}

/// 记忆内容：事件摘要 + 她的理由。**只由摘要与 reason 组成**——
/// 两者都不含窗口标题（上游保证），故这里不可能把内容带进记忆。
fn build_memory_content(batch: &[CareEvent], decision: &care::CareDecision) -> String {
    let mut parts: Vec<String> = batch.iter().map(|e| e.summary.clone()).collect();
    if !decision.reason.trim().is_empty() {
        parts.push(format!("（她的判断：{}）", decision.reason.trim()));
    }
    parts.join("；")
}

/// 压缩后的关怀分析输入（设计定稿 §六.2 的字段集）。
fn build_care_prompt(batch: &[CareEvent]) -> String {
    let last = match batch.last() {
        Some(l) => l,
        None => return String::new(),
    };
    let activities: Vec<serde_json::Value> = last
        .recent
        .iter()
        .take(3)
        .map(|a| {
            serde_json::json!({
                "category": format!("{:?}", a.category).to_lowercase(),
                "app": a.app,
                "duration_minutes": a.duration_secs / 60,
                "end_reason": format!("{:?}", a.end_reason).to_lowercase(),
            })
        })
        .collect();
    let rules: Vec<String> = batch.iter().map(|e| e.rule.clone()).collect();
    let payload = serde_json::json!({
        "current_state": {
            "kind": format!("{:?}", last.context.kind).to_lowercase(),
            "confidence": last.context.confidence,
        },
        "recent_activities": activities,
        "user_state": {
            "fatigue": last.fatigue,
            "night": last.night,
            "idle_secs": last.idle_secs,
            "on_battery": last.on_battery,
        },
        "scores": {
            "care_score": last.scores.care,
            "importance": last.scores.importance,
            "novelty": last.scores.novelty,
            "duration": last.scores.duration,
            "relevance": last.scores.relevance,
            "user_state": last.scores.user_state,
        },
        "events": batch.iter().map(|e| e.summary.clone()).collect::<Vec<_>>(),
        "rules_hit": rules,
    });
    format!("{CARE_PROMPT}\n{}", payload)
}

/// 关怀分析的 prompt。要求**严格 JSON**、字段固定、理由 ≤80 字且不含窗口标题。
///
/// 为什么把契约写得这么硬：`care::parse_decision` 是严格内核（未知枚举值即 Err），
/// 所以 prompt 里必须把三个枚举的**允许取值**逐字列出——否则模型自创一个词，
/// 整条决策就废了（而那是我们自己的契约没说清，不是模型的问题）。
const CARE_PROMPT: &str = r#"你是一个观察用户桌面状态的陪伴者。下面是你观察到的 JSON 上下文。
请判断：这件事值不值得你关心、值不值得记住、要不要现在说话。

只输出一个 JSON 对象，不要任何其它文字，字段与取值严格如下：
{"care_level": 0.0~1.0 的数值（你有多在意这件事）,
 "memory": "none" | "short_term" | "long_term",
 "interaction": "none" | "now" | "later",
 "timing": "now" | "later" | "next_conversation" | "never",
 "confidence": 0.0~1.0 的数值（你对上述判断有多确定）,
 "reason": "给你的理由，不超过80字，不要写窗口标题或具体文件名"}

判断原则（很重要）：
- 你**可以知道**，不代表你要**说出来**。绝大多数情况下 interaction 应当是 "none"。
- 你**可以关心**，不代表要**打扰**。用户在专注工作时不要说任何话。
- 你**可以记住**，不代表现在就该用这些记忆。
- 用户的注意力永远优先于你的表达欲。
- "下午还在写代码"这类观察是**素材**，不是警报：它更适合 timing="next_conversation"。
- 只有真正时效性强的事（比如深夜还在工作、连续工作过久）才考虑 interaction="now"。
"#;

async fn build_request<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    prompt: String,
) -> Option<ChatRequest> {
    let (provider, workspace) = crate::runtime::turn::resolve_provider_and_workspace(app)
        .await
        .ok()?;
    Some(ChatRequest {
        session_id: format!("care-{}", uuid::Uuid::new_v4()),
        messages: vec![ChatMessage {
            role: "user".into(),
            content: prompt,
        }],
        system_prompt: String::new(),
        provider,
        tools: vec![],
        workspace_path: workspace,
        temperature: Some(0.3),
        round: 0,
        request_id: format!("care-{}", uuid::Uuid::new_v4()),
        turn_kind: TurnKind::Normal,
        tools_curated: true,
        subject: "perception:care".into(),
        agent_mode: AgentMode::Minimal,
    })
}

/// token 估算（**best-effort**）：非流式接口不返回 usage，故按字符数估。
/// 中文字符约 1~1.5 token，这里用 `/2` 的粗估——它只用于"预算用量"的可观测性，
/// 不作为计费依据（真正的钱边界是**调用次数**）。
fn estimate_tokens(request: &ChatRequest, output: &str) -> i64 {
    let input_chars: usize = request
        .messages
        .iter()
        .map(|m| m.content.chars().count())
        .sum();
    ((input_chars + output.chars().count()) / 2) as i64
}

// ── 配置读取（关怀通道的四个旋钮）─────────────────────────────────────────

fn read_proactive_enabled<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> bool {
    app.try_state::<crate::config::ConfigManager<R>>()
        .map(|cm| {
            cm.get::<bool>("perception.proactive.enabled")
                .unwrap_or(true)
        })
        .unwrap_or(false)
}

fn care_cooldown_secs<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> i64 {
    app.try_state::<crate::config::ConfigManager<R>>()
        .and_then(|cm| cm.get::<i64>("perception.care.channel_cooldown_secs"))
        .unwrap_or(600)
        .clamp(60, 86_400)
}

fn care_daily_limit<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> u32 {
    app.try_state::<crate::config::ConfigManager<R>>()
        .and_then(|cm| cm.get::<i64>("perception.care.max_proactive_per_day"))
        .unwrap_or(8)
        .clamp(0, 100) as u32
}

fn care_global_budget<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> u32 {
    // 全局投递预算与通道日限同源（`max_proactive_per_day`）——设计定稿 §七.1 的
    // 第 10 步（全局 ≤8/日）与 §五.1 的 satiety 分母是同一个数：
    // "今天最多打扰几次"只有一个答案，两处各留一个旋钮必然漂移。
    care_daily_limit(app)
}

/// 上次主动投递时刻（供通道冷却）。用最近的 `consumed_at` 代表。
///
/// 收 `&Connection` 而不是 `&Arc<Mutex<_>>`：调用方通常**已经持有锁**
/// （同一次加锁里要取多个值），再要一次锁会死锁。
fn last_delivery_at(conn: &Connection) -> Option<i64> {
    conn.query_row(
        "SELECT MAX(consumed_at) FROM anima_care_decisions WHERE consumed_at IS NOT NULL",
        [],
        |row| row.get::<_, Option<i64>>(0),
    )
    .ok()
    .flatten()
}

/// 事件是否"越晚越没用"。
///
/// `late_night`（劝睡）与 `focus_streak`（休息提醒）都是**时效性**的：
/// 三小时后再说"该休息了"毫无意义。而 `long_session_end`/`away_return` 是**回顾性**的，
/// 晚一点说仍然成立（"刚才是不是一直在写代码呀"）。
pub fn expires_fast_rule(rule: &str) -> bool {
    matches!(rule, "late_night" | "focus_streak")
}

/// 触发规则 → 关怀的语境情绪（canonical）。`None` = 回落 `delivery::DEFAULT_CARE_EMOTION`（happy）。
///
/// 深夜劝睡（`late_night`）用 `sleepy`：“该睡了”的语境里开心脸不对劲。其余规则不单独定制。
/// 规则 id 以评分权重表为准：原实现的 `late_night_work` 已统一改名 `late_night`，不再存在。
/// 返回值再经 `delivery::resolve_care_emotion` 归一，所以这里写错只会回落、不会报错。
pub fn care_emotion_for_rule(rule: &str) -> Option<&'static str> {
    match rule {
        "late_night" => Some("sleepy"),
        _ => None,
    }
}

/// 由评分结果判定该事件是否值得进入关怀通路（`Route::CareLlmQueue`）。
///
/// 单独抽出成函数而不是内联在采样线程里：采样线程的循环已经很长，
/// 而这条判据（阈值 + 一致性）是**流水线的入口契约**，值得有名字与单测。
pub fn should_route_to_llm(route: Route) -> bool {
    route == Route::CareLlmQueue
}

/// 供采样线程使用的评分入口：把规则命中 + 环境事实折成 `Scores` 与分流。
///
/// 传 `conn` 是因为惊奇度需要近 7 日的频次统计——**这是评分唯一的 I/O**，
/// 而它换来的是"天天发生的事就不值得开口"这条性质。
pub fn score_rule_hit(
    conn: &Connection,
    rule: &str,
    category: crate::session_loop::perception::types::AppCategory,
    context: ContextKind,
    duration_secs: f64,
    relevance: scores::Relevance,
    fatigue: f32,
    night: bool,
    max_proactive_per_day: u32,
    now: i64,
) -> Option<(scores::Scores, Route)> {
    let since = store::novelty_since_day(now);
    let (hits, total) = store::novelty_counts(conn, &since, None, Some(rule)).ok()?;
    let delivered = store::delivered_today(conn, now).unwrap_or(0).max(0) as u32;
    let input = ScoreInput {
        rule_id: rule,
        category,
        context,
        duration_secs,
        relevance,
        novelty_hit_count: hits,
        novelty_total_count: total,
        fatigue,
        night,
        delivered_today: delivered,
        max_proactive_per_day,
    };
    let s = scores::score(&input);
    let route = scores::route(s.care, scores::DEFAULT_THRESHOLDS);
    Some((s, route))
}

// ── 测试：编排判定链（LLM 返回之后的全链路）─────────────────────────────
//
// 为什么这些测试值得写：`process_batch` 的**前半段**（批窗、成本闸、HTTP 调用）
// 需要真实网络才能测，但它之后的每一步——档位判定（不变量 I-1）、NEVA（含转移感知
// 成本）、时机引擎、门的九步、最终意图——都在 `decide_after_llm` 里，且是纯计算。
// 这些地方恰恰是"关心但不打扰"全部落地的地方：此前它们只有零散单测，
// **没有一条断言把 LLM 的输出和最终结果串起来**。这一组补的就是这个缺口。
#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_loop::perception::types::{Blocker, Blockers};

    fn scores(care: f32) -> scores::Scores {
        scores::Scores {
            care,
            importance: 0.85,
            novelty: 0.4,
            duration: 0.99,
            relevance: 1.0,
            user_state: 0.65,
            satiety: 0.0,
            neva: None,
        }
    }

    fn ctx(kind: ContextKind, previous: Option<ContextKind>, changed_at: i64) -> ContextState {
        ContextState {
            kind,
            since: changed_at,
            previous,
            last_changed_at: changed_at,
            confidence: 0.9,
        }
    }

    fn event(rule: &str, care: f32, context: ContextState, now: i64) -> CareEvent {
        CareEvent {
            now,
            rule: rule.into(),
            scores: scores(care),
            summary: format!("事件摘要（{rule}）"),
            context,
            hard: HardState::default(),
            recent: Vec::new(),
            fatigue: 0.6,
            night: false,
            idle_secs: Some(0),
            on_battery: Some(false),
            expires_fast: expires_fast_rule(rule),
            quiet_hours: false,
        }
    }

    fn gate_ok() -> CareGateContext {
        CareGateContext {
            channel_enabled: true,
            user_chatting: false,
            cooldown_secs: 600,
            last_delivery_at: None,
            delivered_today: 0,
            daily_limit: 8,
            global_daily_limit: 8,
        }
    }

    fn llm(memory: &str, interaction: &str, timing: &str, care: f32) -> String {
        format!(
            "{{\"care_level\":{care},\"memory\":\"{memory}\",\"interaction\":\"{interaction}\",\"timing\":\"{timing}\",\"confidence\":0.9,\"reason\":\"写了很久代码，歇会儿吧\"}}"
        )
    }

    /// 解析失败 → `None`。调用方据此回退本地规则且**不写记忆**
    /// （用不可靠输出污染记忆比不说更糟）。
    #[test]
    fn test_parse_failure_returns_none() {
        let now = 1_700_000_000;
        let b = vec![event(
            "focus_streak",
            0.8,
            ctx(ContextKind::Programming, None, now),
            now,
        )];
        let bad_cases = [
            "",
            "{}",
            "not json",
            "{\"care_level\":0.5}",
            "{\"care_level\":0.5,\"memory\":\"forever\",\"interaction\":\"none\",\"timing\":\"never\",\"confidence\":1,\"reason\":\"x\"}",
        ];
        for bad in bad_cases {
            assert!(
                decide_after_llm(bad, &b, &gate_ok(), now).is_none(),
                "非法输出必须返回 None：{bad}"
            );
        }
    }

    /// **不变量 I-1**：只要解析成功，档位判定就必须是 `Keep`
    /// （三档 `memory` 无一例外——`none` 也要留痕）。这是"被唤醒过就是事实"的锚。
    #[test]
    fn test_invariant_i1_success_always_keeps_memory() {
        let now = 1_700_000_000;
        let b = vec![event(
            "focus_streak",
            0.8,
            ctx(ContextKind::Programming, None, now),
            now,
        )];
        for memory in ["none", "short_term", "long_term"] {
            let out = decide_after_llm(&llm(memory, "none", "never", 0.8), &b, &gate_ok(), now)
                .expect("解析成功");
            assert_eq!(
                out.filtered.verdict,
                MemoryVerdict::Keep,
                "memory={memory} 时也必须落库（I-1）"
            );
            assert!(!out.memory_content.is_empty(), "记忆内容不得为空");
        }
        // 痕量与短期档**不得**进 prompt 注入（"记忆不是操作日志"的锚）
        let trace =
            decide_after_llm(&llm("none", "none", "never", 0.8), &b, &gate_ok(), now).unwrap();
        assert!(!trace.filtered.injectable, "痕量档不得可注入");
        let short = decide_after_llm(
            &llm("short_term", "none", "never", 0.8),
            &b,
            &gate_ok(),
            now,
        )
        .unwrap();
        assert!(!short.filtered.injectable, "短期档不得可注入");
        let long =
            decide_after_llm(&llm("long_term", "none", "never", 0.8), &b, &gate_ok(), now).unwrap();
        assert!(long.filtered.injectable, "长期档应当可注入");
    }

    /// ★ PR-10 验收项 `test_llm_success_always_persists_memory` 的**落库层**落点。
    ///
    /// 决策层早已覆盖（`test_invariant_i1_success_always_keeps_memory` 断三种
    /// `memory` 档全 `Keep`、`:1249` 断门 Deny 时仍 `Keep`），但那只证明
    /// "裁决说要写"。规格要的是"**真的写进 anima 了**"——包括门拒绝这条最容易漏的
    /// 分支（被拦下的关怀若顺手不写记忆，I-1 就破在静默处）。
    /// 所以这里跑真 SQLite + 真 `anima_remember`，用行数而不是断言链来判。
    #[tokio::test]
    async fn test_llm_success_always_persists_memory() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let app = build_test_app(&dir);
        let now = 1_700_000_000;

        // 三条 memory 档 + 一条"门被硬否决"的分支：四种情况都必须各落一行。
        // 注意第 2 个元素才是喂给 LLM 的 `memory` 档位（"blocked" 不是合法档位，
        // 它只是本用例的标签 —— 放在第 1 列会静默变成"解析失败"）。
        let plain = vec![event(
            "focus_streak",
            0.8,
            ctx(ContextKind::Programming, None, now),
            now,
        )];
        let cases: [(&str, &str, Vec<CareEvent>); 4] = {
            let mut blocked = event(
                "long_session_end",
                0.9,
                ctx(ContextKind::Browsing, None, now - 10),
                now,
            );
            blocked.hard = HardState {
                blockers: Blockers::NONE.with(Blocker::Gaming),
                ..Default::default()
            };
            [
                ("none", "none", plain.clone()),
                ("short_term", "short_term", plain.clone()),
                ("long_term", "long_term", plain.clone()),
                ("门被硬否决", "long_term", vec![blocked]),
            ]
        };

        for (label, memory, batch) in cases {
            let before = count_memories(&app);
            let outcome =
                decide_after_llm(&llm(memory, "now", "now", 0.9), &batch, &gate_ok(), now)
                    .unwrap_or_else(|| panic!("{label}（memory={memory}）的 LLM 输出应可解析"));
            // 被拦下那条确实走了非投递分支（否则本用例退化成与前三条重复）
            if label == "门被硬否决" {
                assert!(
                    !matches!(outcome.action, CareAction::Deliver),
                    "该用例前提是被拦下，实得 {:?}",
                    outcome.action
                );
            }
            write_care_memory(&app, &outcome).await;
            let after = count_memories(&app);
            assert_eq!(
                after - before,
                1,
                "{label}（memory={memory}，action={:?}）必须恰好落一行；I-1 受损",
                outcome.action
            );
        }

        // 解析失败 ⇒ **不写**（不用不可靠的输出污染记忆，与 I-1 不冲突：
        // I-1 的前提是"LLM 成功返回"）
        let before = count_memories(&app);
        assert!(
            decide_after_llm("这不是 JSON", &plain, &gate_ok(), now).is_none(),
            "非法输出必须判为解析失败"
        );
        assert_eq!(count_memories(&app), before, "解析失败不该产生任何记忆");
    }

    /// 真实 SQLite + 手构 `AnimaState` 的 mock app（形态照 `anima/e2e.rs:50-93`；
    /// 那里的是私有函数，跨模块复用要改动 12 个既有 e2e 测试，故本地重建一份）
    fn build_test_app(dir: &tempfile::TempDir) -> tauri::AppHandle<tauri::test::MockRuntime> {
        use std::sync::atomic::AtomicBool;
        use std::sync::Arc;

        let conn = rusqlite::Connection::open(dir.path().join("yeli.db")).expect("open db");
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;")
            .expect("pragma");
        crate::anima::db::init_tables(&conn).expect("init_tables");
        let resolved = crate::anima::embedder::ResolvedEmbedder {
            kind: crate::anima::embedder::EmbedderKind::Hash,
            inner: Arc::new(crate::anima::embedder::HashEmbedder),
            degraded: false,
            reason: None,
        };
        let state = crate::anima::commands::AnimaState {
            conn: Arc::new(parking_lot::Mutex::new(conn)),
            embedder: Arc::new(parking_lot::RwLock::new(resolved.clone())),
            mood: Arc::new(crate::anima::soul::MoodState::new()),
            anima_running: Arc::new(AtomicBool::new(false)),
            mood_loop_active: Arc::new(AtomicBool::new(false)),
            reembed_running: Arc::new(AtomicBool::new(false)),
            reembed_cancel: Arc::new(AtomicBool::new(false)),
            embed_status: Arc::new(parking_lot::RwLock::new(
                crate::anima::model::EmbeddingStatus {
                    kind: "hash".into(),
                    dim: 256,
                    status: crate::anima::model::EmbedderStatusKind::Hash,
                    degraded: false,
                    reason: None,
                    pending: 0,
                    processed: 0,
                },
            )),
            ann: Arc::new(parking_lot::RwLock::new(crate::anima::ann::AnnIndex::new(
                "hash", 256,
            ))),
        };
        let app = tauri::test::mock_builder()
            .build(crate::test_support::isolated_mock_context())
            .expect("mock app build");
        app.handle().manage(state);
        app.handle().clone()
    }

    fn count_memories(app: &tauri::AppHandle<tauri::test::MockRuntime>) -> i64 {
        use tauri::Manager;
        // 先把 Arc 取出再查：`State<'_>` 借用的生命周期比函数体短，直接在表达式里
        // 串 `state.conn.lock().query_row(..)` 会撞上 E0597
        let conn = app
            .state::<crate::anima::commands::AnimaState>()
            .conn
            .clone();
        // 先绑定再返回：尾表达式里 `conn.lock()` 的 guard 临时值会在 `conn` 之后才
        // 析构，直接 return 会撞 E0597
        let n = conn
            .lock()
            .query_row("SELECT COUNT(*) FROM anima_memories", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap_or(-1);
        n
    }

    /// 全屏游戏 → 门 Deny(`hard_block`)，但**关怀不丢**：转成延迟素材。
    /// 这是约束③与"被拦下不丢关怀"的同一条测试。
    ///
    /// 规则用 `long_session_end` 而不是 `focus_streak`：后者属"越晚越没用"，
    /// 被拦下时按设计只留记忆（那条规则由 `test_expires_fast_never_enters_pool` 覆盖）。
    /// 两条规则在"被拦下"这一步走**不同**的路径，所以两种都要有测试。
    #[test]
    fn test_hard_block_denies_but_does_not_lose_care() {
        let now = 1_700_000_000;
        let mut e = event(
            "long_session_end",
            0.9,
            ctx(ContextKind::Browsing, None, now - 10),
            now,
        );
        e.hard = HardState {
            blockers: Blockers::NONE.with(Blocker::Gaming),
            ..Default::default()
        };
        let out =
            decide_after_llm(&llm("long_term", "now", "now", 0.9), &[e], &gate_ok(), now).unwrap();
        match out.gate {
            Some(GateVerdict::Deny(DenyReason::HardBlock(Blocker::Gaming))) => {}
            other => panic!("全屏游戏必须被硬否决：{other:?}"),
        }
        assert!(
            matches!(
                out.action,
                CareAction::DeferAfterDeny {
                    reason: DenyReason::HardBlock(_),
                    ..
                }
            ),
            "被拦下的关怀必须转素材而不是丢弃：{:?}",
            out.action
        );
        // 但记忆照样落库（I-1 与门无关）
        assert_eq!(out.filtered.verdict, MemoryVerdict::Keep);
    }

    /// 用户正在对话中 → **绝不投递**（禁止独立 UI），转素材。
    #[test]
    fn test_user_chatting_never_delivers() {
        let now = 1_700_000_000;
        let e = event(
            "long_session_end",
            0.9,
            ctx(ContextKind::Browsing, None, now - 10),
            now,
        );
        let gate_ctx = CareGateContext {
            user_chatting: true,
            ..gate_ok()
        };
        let out =
            decide_after_llm(&llm("long_term", "now", "now", 0.9), &[e], &gate_ctx, now).unwrap();
        assert_ne!(out.action, CareAction::Deliver, "对话中不得弹独立 UI");
        assert!(
            matches!(out.action, CareAction::DeferAfterDeny { .. }),
            "{:?}",
            out.action
        );
    }

    /// "越晚越没用"的事件（深夜劝睡/休息提醒）：**任何**延迟路径都不入池，只留记忆。
    #[test]
    fn test_expires_fast_never_enters_pool() {
        let now = 1_700_000_000;
        // 情形 A：LLM 说 never（时机未到）
        let e = event(
            "late_night",
            0.9,
            ctx(ContextKind::Programming, None, now),
            now,
        );
        assert!(e.expires_fast, "late_night 必须被判为时效性事件");
        let out = decide_after_llm(
            &llm("long_term", "later", "never", 0.9),
            &[e.clone()],
            &gate_ok(),
            now,
        )
        .unwrap();
        assert_eq!(out.action, CareAction::MemoryOnly, "越晚越没用 → 只留记忆");

        // 情形 B：被门拦下（同一条规则）
        let mut blocked = e;
        blocked.hard = HardState {
            blockers: Blockers::NONE.with(Blocker::Fullscreen),
            ..Default::default()
        };
        let out = decide_after_llm(
            &llm("long_term", "now", "now", 0.9),
            &[blocked],
            &gate_ok(),
            now,
        )
        .unwrap();
        assert_eq!(
            out.action,
            CareAction::MemoryOnly,
            "被拦下也不入池（同一条规则）"
        );

        // 对照：非时效性事件在同样情形下**会**入池
        let e2 = event(
            "long_session_end",
            0.9,
            ctx(ContextKind::Browsing, None, now),
            now,
        );
        assert!(!e2.expires_fast);
        let out = decide_after_llm(
            &llm("long_term", "later", "later", 0.9),
            &[e2],
            &gate_ok(),
            now,
        )
        .unwrap();
        assert!(
            matches!(out.action, CareAction::Defer(_)),
            "{:?}",
            out.action
        );
    }

    /// 正常路径：非沉浸 + 高价值 + 时机到 → 投递。
    #[test]
    fn test_normal_path_delivers() {
        let now = 1_700_000_000;
        let e = event(
            "long_session_end",
            0.85,
            ctx(ContextKind::Browsing, None, now - 10),
            now,
        );
        let out =
            decide_after_llm(&llm("long_term", "now", "now", 0.85), &[e], &gate_ok(), now).unwrap();
        assert_eq!(out.action, CareAction::Deliver);
        assert!(matches!(out.gate, Some(GateVerdict::Allow)));
        assert!(
            out.neva > care::DEFAULT_NEVA_LAMBDA,
            "NEVA 应过线：{}",
            out.neva
        );
    }

    /// 通道冷却 / 日限 / 全局预算 / 通道关闭：四种都拦下并转素材。
    #[test]
    fn test_cooldown_daily_and_budget_deny() {
        let now = 1_700_000_000;
        let e = || {
            event(
                "long_session_end",
                0.9,
                ctx(ContextKind::Browsing, None, now - 10),
                now,
            )
        };
        let text = llm("long_term", "now", "now", 0.9);

        let cooling = CareGateContext {
            last_delivery_at: Some(now - 1),
            ..gate_ok()
        };
        assert!(matches!(
            decide_after_llm(&text, &[e()], &cooling, now)
                .unwrap()
                .action,
            CareAction::DeferAfterDeny {
                reason: DenyReason::Cooldown,
                ..
            }
        ));

        let capped = CareGateContext {
            delivered_today: 8,
            ..gate_ok()
        };
        assert!(matches!(
            decide_after_llm(&text, &[e()], &capped, now)
                .unwrap()
                .action,
            CareAction::DeferAfterDeny {
                reason: DenyReason::DailyLimit,
                ..
            }
        ));

        let exhausted = CareGateContext {
            delivered_today: 8,
            daily_limit: 99,
            ..gate_ok()
        };
        assert!(matches!(
            decide_after_llm(&text, &[e()], &exhausted, now)
                .unwrap()
                .action,
            CareAction::DeferAfterDeny {
                reason: DenyReason::Budget,
                ..
            }
        ));

        let off = CareGateContext {
            channel_enabled: false,
            ..gate_ok()
        };
        assert!(matches!(
            decide_after_llm(&text, &[e()], &off, now).unwrap().action,
            CareAction::DeferAfterDeny {
                reason: DenyReason::Disabled,
                ..
            }
        ));
    }

    /// 勿扰窗：用户自己配的勿扰对关怀通道**同样生效**（此前只看了系统级专注助手）。
    /// 深夜（late_night）是例外——那恰是最该关心的时刻。
    #[test]
    fn test_quiet_hours_applies_to_care_channel_with_late_night_exception() {
        let now = 1_700_000_000;
        let base = ctx(ContextKind::Browsing, None, now - 10);
        let text = llm("long_term", "now", "now", 0.9);

        let mut quiet = event("long_session_end", 0.9, base, now);
        quiet.quiet_hours = true;
        assert!(
            matches!(
                decide_after_llm(&text, &[quiet], &gate_ok(), now)
                    .unwrap()
                    .action,
                CareAction::DeferAfterDeny {
                    reason: DenyReason::QuietHours,
                    ..
                }
            ),
            "用户配的勿扰窗必须拦住关怀投递"
        );

        // 对照：深夜劝睡在勿扰下**照常说**（设计的例外）
        let mut late = event("late_night", 0.9, base, now);
        late.quiet_hours = true;
        assert_eq!(
            decide_after_llm(&text, &[late], &gate_ok(), now)
                .unwrap()
                .action,
            CareAction::Deliver,
            "深夜劝睡是勿扰的例外"
        );
    }

    /// **转移感知成本**：刚离开心流（Browsing，但 1 秒前还是 Programming）时，
    /// 成本仍按 Programming 的 0.90 算 → 同一事件更难越线。
    ///
    /// 这条是"连续写代码 4 小时刚结束不要立刻问"的实际保证：
    /// 若只按当前状态算成本，NEVA 会立刻过线（见对照断言）。
    #[test]
    fn test_transition_aware_cost_makes_ending_harder_to_interrupt() {
        let now = 1_700_000_000;
        let text = llm("long_term", "now", "now", 0.80);
        // 刚切走（previous = Programming，1 秒前）
        let just_switched = event(
            "long_session_end",
            0.80,
            ctx(
                ContextKind::Browsing,
                Some(ContextKind::Programming),
                now - 1,
            ),
            now,
        );
        // 已在 Browsing 呆久了（转移窗口之外）
        let settled = event(
            "long_session_end",
            0.80,
            ctx(
                ContextKind::Browsing,
                Some(ContextKind::Programming),
                now - 600,
            ),
            now,
        );

        let out_switched = decide_after_llm(&text, &[just_switched], &gate_ok(), now).unwrap();
        let out_settled = decide_after_llm(&text, &[settled], &gate_ok(), now).unwrap();

        assert!(
            out_switched.eca > out_settled.eca,
            "刚切走时成本应更高（{} vs {}）",
            out_switched.eca,
            out_settled.eca
        );
        assert!(
            out_switched.neva < out_settled.neva,
            "刚切走时净收益应更低（{} vs {}）",
            out_switched.neva,
            out_settled.neva
        );
        // 转移窗口内：成本取旧上下文的 0.90 → 门槛 1.0 → 不可能 Now
        assert_eq!(out_switched.eca, care::eci(ContextKind::Programming, false));
        assert!(
            !out_switched.timing.is_now(),
            "刚结束心流的窗口内不得立刻打扰"
        );
        // 窗口外：正常评价（这条证明压制来自"窗口"而不是"永久禁止"）
        assert!(out_settled.timing.is_now(), "过了窗口就该正常评价");
    }

    /// 规则 → 延迟素材种类的映射（唯一映射点）
    #[test]
    fn test_deferred_kind_mapping() {
        assert_eq!(
            deferred_kind_for("late_night"),
            care::DeferredKind::LateNight
        );
        assert_eq!(
            deferred_kind_for("away_return"),
            care::DeferredKind::AwayReturn
        );
        for other in [
            "focus_streak",
            "long_session_end",
            "app_distraction",
            "unknown",
        ] {
            assert_eq!(
                deferred_kind_for(other),
                care::DeferredKind::LongWorkSession,
                "{other} 应落到默认种类"
            );
        }
    }

    /// 时效性判定的归属（避免"该休息了"被延迟三小时说出口）
    #[test]
    fn test_expires_fast_rule_membership() {
        assert!(expires_fast_rule("late_night"));
        assert!(expires_fast_rule("focus_streak"));
        for durable in [
            "long_session_end",
            "away_return",
            "screen_unlock",
            "battery_unplug",
        ] {
            assert!(
                !expires_fast_rule(durable),
                "{durable} 是回顾性事件，可以晚点说"
            );
        }
    }

    /// 规则 → 情绪：只有深夜劝睡定制 sleepy，其余回落默认（happy）；映射结果必须是 canonical，
    /// 且经 `resolve_care_emotion` 后不被改写。
    #[test]
    fn test_care_emotion_for_rule() {
        assert_eq!(care_emotion_for_rule("late_night"), Some("sleepy"));
        for other in [
            "long_session_end",
            "focus_streak",
            "away_return",
            "screen_unlock",
            "battery_unplug",
            "late_night_work", // 旧名已删，不再是规则 id
            "",
        ] {
            assert_eq!(care_emotion_for_rule(other), None, "{other}");
        }
        assert_eq!(delivery::resolve_care_emotion(Some("sleepy")), "sleepy");
        assert_eq!(
            delivery::resolve_care_emotion(care_emotion_for_rule("long_session_end")),
            delivery::DEFAULT_CARE_EMOTION
        );
    }
}
