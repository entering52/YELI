//! L3 Agent 核心层 — 自发想念守护进程（泊松过程 + 贝叶斯推断 + 信息论冗余闸门）
//! 职责: 非齐次泊松过程（NHPP）驱动「突然想你了」的随机触发——强度 λ(t) 由
//!       节律相位/亲密度/距上次交互衰减/心境共同调制；Gamma-Poisson 共轭后验
//!       从 owner 的回应（回没回、回得快不快）在线学习基础速率「她逐渐学会
//!       什么时候该想你」；候选消息经 embedding 余弦冗余闸门（信息论层：
//!       与最近对话足够不同才值得发）后按感知路由分发。
//! 触发后管线（便宜→贵，任一闸门失败即静默放弃，不消耗日限/不应期）:
//!   ①勿扰窗（用户配置，默认 23:00–07:00）λ=0 ②不应期 4h ③日限频 ④泊松抽样
//!   ⑤拉最近会话 ⑥LLM 生成（persona + 感知关联，空工具集——A2A 同款安全边界）
//!   ⑦冗余闸门 ⑧路由分发 ⑨落库 + 贝叶斯反馈登记。
//! 路由（消费 env_perception 的 EnvSnapshot——感知闭环的决策侧）:
//!   锁屏/离开≥10min → IM 直发（复用 execute_im_send_tool 全部校验：
//!   渠道白名单/owner 白名单/限流；确认门在 tool_loop 的 ask 族——内部直调
//!   不经过，自发消息已在 Rust 侧过泊松+冗余+勿扰多重闸门且收件人锁死 owner）
//!   在电脑前且 hub 聚焦 → 落库进当前会话（EVENT_HISTORY_UPDATED 驱动前端刷新）
//!   在电脑前但未聚焦 → show_float 轻气泡 + 落库（都进聊天记录）。
//! 隐私: 感知关联（spontaneous.perceiveGrounding，默认 true）仅注入
//!   build_environment_block 的脱敏摘要（blocklist 遮蔽已在上游完成）。
//! 规则: R2.2.1（线程/任务失败不 panic，best-effort 日志）；错发代价远大于
//!       漏发——所有阈值向「不发」偏置。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use parking_lot::Mutex;
use rand::Rng;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};

use crate::anima::clock::{self, DayPhase};
use crate::anima::commands::AnimaState;
use crate::anima::embedder::{self, Embedder};
use crate::runtime::history::now_secs;

mod store;
pub(crate) use store::ensure_schema;
use store::{load_state, read_clear_epoch, reset_state_after_clear, save_state_if_current};

/// 调度 tick：60s（NHPP thinning 精度足够——λ≤3/天时 p 每 tick ≤ 2e-5）
const TICK_SECS: u64 = 60;
/// 不应期：两条自发消息最小间隔（泊松无记忆，必须人为压制连发）
const REFRACTORY_SECS: i64 = 4 * 3600;
/// 回应观察窗：发出后这么久内、**同一会话**里 owner 说了话 → 积极（α+1）；过窗没有 → 消极（β+1）。
/// 必须短于不应期：否则下一条发出时上一条还没结算，pending 被覆盖、那次证据丢失（编译期断言）。
/// 2026-11-26 从 48h 收到 3h：48h ≥ 不应期 4h 时，消极证据只在「整整两天没再发」时才记得上。
const RESPONSE_WINDOW_SECS: i64 = 3 * 3600;
const _: () = assert!(RESPONSE_WINDOW_SECS < REFRACTORY_SECS);
/// owner 的 IM 统一会话（与 `im::router::OWNER_SESSION_ID` 保持一致，2026-11-02 收敛；前端 `sessionNamespace.ts` 已随阶段四删除）
const IM_OWNER_SESSION: &str = "im-owner";
/// λ 后验均值钳制（条/天）：下限防「再也不发」，上限防正反馈失控刷屏
const LAMBDA_MIN_PER_DAY: f64 = 0.2;
const LAMBDA_MAX_PER_DAY: f64 = 3.0;
/// Gamma 先验：α=β=1.5 → 先验均值 1 条/天（冷启动保守偏中性）
const PRIOR_ALPHA: f64 = 1.5;
const PRIOR_BETA: f64 = 1.5;
/// 冗余闸门对照集大小：最近 N 条对话参与余弦比对
const REDUNDANCY_WINDOW: usize = 8;
/// 生成上下文携带的最近对话条数
const CONTEXT_ROWS: usize = 10;
/// 生成 token 上限（一句话任务）
const GEN_MAX_TOKENS: u32 = 160;
/// 消息长度上限（字符）——LLM 偶发啰嗦兜底
const MSG_MAX_CHARS: usize = 120;
/// 路由判定：离开阈值（与 ProactiveEngine::AWAY_MIN_IDLE_SECS 对齐）
const AWAY_ROUTE_SECS: u64 = 600;

// ── 状态模型（持久化 yeli.db.spontaneous_state，todo_state 快照同款）──────

/// 自发想念运行时状态（单行 JSON 快照；跨重启存活）
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpontState {
    /// Gamma 后验 α（「值得想念」证据累计）
    pub alpha: f64,
    /// Gamma 后验 β（基准时间证据累计）
    pub beta: f64,
    /// 上次触发时刻（epoch 秒；不应期起点）
    pub last_fired_at: i64,
    /// 上次自发消息内容（冗余闸门对照集成员之一）
    pub last_message: String,
    /// 日限频：epoch 天 + 当日已发条数
    pub day: i64,
    pub day_count: u32,
    /// 待回应观察：自发消息的 chat_history 行 id + 落入的会话 + 发出时刻（判据见
    /// `has_user_response`）。`pending_session_id` 旧状态里没有 ⇒ None = 不限会话。
    pub pending_history_id: Option<i64>,
    #[serde(default)]
    pub pending_session_id: Option<String>,
    pub pending_fired_at: Option<i64>,
}

impl Default for SpontState {
    fn default() -> Self {
        Self {
            alpha: PRIOR_ALPHA,
            beta: PRIOR_BETA,
            last_fired_at: 0,
            last_message: String::new(),
            day: 0,
            day_count: 0,
            pending_history_id: None,
            pending_session_id: None,
            pending_fired_at: None,
        }
    }
}

impl SpontState {
    /// 后验均值（条/天），使用点钳制
    pub fn lambda_base(&self) -> f64 {
        (self.alpha / self.beta.max(1e-6)).clamp(LAMBDA_MIN_PER_DAY, LAMBDA_MAX_PER_DAY)
    }

    /// 日限频计数推进（跨天重置——与 ProactiveEngine::gate 同语义）
    pub fn bump_daily(&mut self, now: i64) {
        // M8 修复：本地自然日（UTC 天对 UTC+8 用户在本地 08:00 翻转，配额错位）
        let day = crate::runtime::history::local_day(now);
        if self.day != day {
            self.day = day;
            self.day_count = 0;
        }
        self.day_count += 1;
    }

    /// 贝叶斯反馈（共轭式启发更新：积极 α+1 / 消极 β+1）
    pub fn apply_feedback(&mut self, positive: bool) {
        if positive {
            self.alpha += 1.0;
        } else {
            self.beta += 1.0;
        }
    }

    /// 结算待回应观察：入账一条证据，并把 pending 三项一起清掉
    pub fn settle_pending(&mut self, positive: bool) {
        self.apply_feedback(positive);
        self.pending_history_id = None;
        self.pending_session_id = None;
        self.pending_fired_at = None;
    }
}

// ── λ(t) 强度因子（纯函数，可测）──────────────────────────────────────────

/// 昼夜相位因子：清晨/傍晚略高（真实「突然想起」的高发时段）；深夜只降权不归零——
/// 勿扰硬抑制由用户配置的勿扰窗负责（`clock::is_quiet_now`），不交给概率。
fn phase_factor(phase: DayPhase) -> f64 {
    match phase {
        DayPhase::Night => 0.3,
        DayPhase::Morning => 1.2,
        DayPhase::Day => 0.9,
        DayPhase::Evening => 1.3,
    }
}

/// 亲密度因子：0.6 + 0.8×intimacy（0.5 中性 → 1.0；1.0 → 1.4）
///（亲密度低也允许想念，只是更克制——阈值向「不发」偏置的软实现）
fn intimacy_factor(intimacy: f32) -> f64 {
    0.6 + 0.8 * intimacy.clamp(0.0, 1.0) as f64
}

/// 距上次交互衰减（双向）：刚聊完 0.1（不需要「想你」）→ 半小时至 6 小时
/// 爬升到 1.0（想念高峰）→ 一天后逐日衰减（最低 0.2——不追问沉默的人）。
/// `secs_since` None = 无任何会话历史（返回 0——素未谋面不「想你」）
fn recency_factor(secs_since: Option<i64>) -> f64 {
    match secs_since {
        None => 0.0,
        Some(s) if s < 1800 => 0.1,
        Some(s) if s < 21600 => {
            let t = (s - 1800) as f64 / (21600.0 - 1800.0);
            0.1 + 0.9 * t
        }
        Some(s) if s <= 86400 => 1.0,
        Some(s) => (1.0 * (-((s - 86400) as f64 / 86400.0)).exp()).max(0.2),
    }
}

/// 心境因子：valence 越高越想分享（[0.6, 1.2] 钳制；低落时也可能想念但更少见）
fn mood_factor(valence: f32) -> f64 {
    (0.8 + 0.4 * valence.clamp(-1.0, 1.0) as f64).clamp(0.6, 1.2)
}

/// 单 tick 触发概率（NHPP thinning 的精确离散化：p = 1 - e^(-λΔt)）
fn tick_probability(lambda_per_day: f64, tick_secs: u64) -> f64 {
    -(-(lambda_per_day * tick_secs as f64 / 86400.0)).exp_m1()
}

// ── 路由（纯函数，可测）────────────────────────────────────────────────────

/// 分发目标
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpontRoute {
    /// IM 远程直发（不在电脑前）
    Im,
    /// hub 会话落库（在电脑前且聚焦——历史刷新即时可见）
    HubInject,
    /// 轻气泡 + 落库（在电脑前但未聚焦）
    Float,
}

/// 路由判定：锁屏/离开 ≥10min → IM；hub 聚焦 → 会话注入；其余 → 气泡。
/// `idle` None（感知关闭/采样失败）按「在电脑前」处理——本地路径错发代价最低。
fn decide_route(locked: Option<bool>, idle: Option<u64>, hub_focused: bool) -> SpontRoute {
    if locked == Some(true) || idle.is_some_and(|s| s >= AWAY_ROUTE_SECS) {
        return SpontRoute::Im;
    }
    if hub_focused {
        SpontRoute::HubInject
    } else {
        SpontRoute::Float
    }
}

/// hub 窗口聚焦判定：前台应用即本进程（进程名比较，大小写不敏感）
fn is_hub_focused(fg_app: Option<&str>, own_exe: &str) -> bool {
    fg_app.is_some_and(|a| a.eq_ignore_ascii_case(own_exe))
}

/// 从 IM 会话名提取渠道（`im-qq-xxx` → qq；非 IM 会话 → None）。`im-owner` 不带渠道 ⇒ None，
/// 调用方回退到已绑定渠道——此前会取出 `"owner"`，im_send 报「未知渠道」，离开时的自发消息整条丢弃。
fn channel_from_session(session_id: &str) -> Option<&str> {
    session_id
        .strip_prefix("im-")
        .and_then(|rest| rest.split('-').next())
        .filter(|ch| *ch != "owner")
}

/// owner 绑定的配置键——L12 修复：复用 im_send.rs 单一真相源（原双源漂移风险）。
fn owner_key(channel: &str) -> String {
    crate::ai_chat::tools::im_send::owner_key(channel)
}

// ── 配置 ───────────────────────────────────────────────────────────────────

pub(crate) struct SpontConfig {
    pub(crate) enabled: bool,
    /// 感知关联：生成上下文是否携带 <environment> 摘要（「她知道你在干什么」
    /// 与「想你」的关联；默认 true，用户可关——纯随机想念不带环境指涉）
    perceive_grounding: bool,
    pub(crate) max_per_day: u32,
}

pub(crate) fn read_config<R: tauri::Runtime>(app: &AppHandle<R>) -> SpontConfig {
    let Some(cm) = app.try_state::<crate::config::ConfigManager<R>>() else {
        return SpontConfig {
            enabled: false,
            perceive_grounding: true,
            max_per_day: 3,
        };
    };
    SpontConfig {
        enabled: cm.get::<bool>("spontaneous.enabled").unwrap_or(true),
        perceive_grounding: cm
            .get::<bool>("spontaneous.perceiveGrounding")
            .unwrap_or(true),
        max_per_day: cm
            .get::<u64>("spontaneous.maxPerDay")
            .unwrap_or(3)
            .clamp(1, 6) as u32,
    }
}

// ── 最近会话读取（yeli.db.chat_history 只读快查询）────────────────────────

/// 最近对话行（生成上下文 + 渠道判定 + 交互时刻）
struct RecentChat {
    rows: Vec<(i64, String, String)>, // (id, role, content) 旧→新
    last_epoch: Option<i64>,          // 最后一行时刻（strftime('%s', created_at)）
}

fn load_recent_chat(conn: &Connection) -> RecentChat {
    let rows = conn
        .prepare(
            "SELECT id, role, content FROM chat_history
             ORDER BY id DESC LIMIT ?1",
        )
        .and_then(|mut stmt| {
            stmt.query_map(rusqlite::params![CONTEXT_ROWS as i64], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })
            .map(|rows| rows.filter_map(|r| r.ok()).collect::<Vec<_>>())
        })
        .unwrap_or_default();
    let last_epoch = conn
        .query_row(
            "SELECT CAST(strftime('%s', created_at) AS INTEGER) FROM chat_history
             ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get::<_, Option<i64>>(0),
        )
        .ok()
        .flatten();
    RecentChat {
        rows: rows.into_iter().rev().collect(),
        last_epoch,
    }
}

/// IM 渠道选择（conn 锁内部分）：最近一条 IM 会话的渠道（他最近在哪聊，就发哪）。
/// L9 修复（code review 2026-08-31）：ConfigManager 读取移出 conn 锁临界区——
/// 原实现临界区内 conn→config 锁序，未来反向路径（config→conn）会死锁。
fn recent_im_channel(conn: &Connection) -> Option<String> {
    let recent = conn
        .query_row(
            "SELECT session_id FROM chat_history WHERE source = 'im'
             ORDER BY id DESC LIMIT 1",
            [],
            |r| r.get::<_, String>(0),
        )
        .ok();
    recent
        .as_deref()
        .and_then(channel_from_session)
        .map(|ch| ch.to_string())
}

/// IM 渠道选择（配置回退部分，不持 conn 锁）：无 IM 历史时回退到首个绑定了
/// owner 的渠道（qq → wechat 优先序）。
fn fallback_bound_channel<R: tauri::Runtime>(app: &AppHandle<R>) -> Option<String> {
    let cm = app.try_state::<crate::config::ConfigManager<R>>()?;
    for ch in ["qq", "wechat"] {
        let bound = cm
            .get::<Option<String>>(&owner_key(ch))
            .flatten()
            .is_some_and(|s| !s.trim().is_empty());
        if bound {
            return Some(ch.to_string());
        }
    }
    None
}

/// 贝叶斯反馈观察：owner 是否**回了这一条**——pending 行之后、同一会话（`None` = 不限）、且落在
/// 观察窗内的 user 行。2026-11-26 收紧：原判据是「之后任意会话、任意时刻」⇒ 每两天用一次就把
/// 每条都记成积极。时间上界防「应用关着时窗口过期，重开后读到窗外的话」被记成积极。
fn has_user_response(
    conn: &Connection,
    after_id: i64,
    session_id: Option<&str>,
    fired_at: i64,
) -> bool {
    conn.query_row(
        "SELECT COUNT(*) FROM chat_history
         WHERE role = 'user' AND id > ?1 AND (?2 IS NULL OR session_id = ?2)
           AND CAST(strftime('%s', created_at) AS INTEGER) <= ?3",
        rusqlite::params![after_id, session_id, fired_at + RESPONSE_WINDOW_SECS],
        |r| r.get::<_, i64>(0),
    )
    .is_ok_and(|n| n > 0)
}

// ── 生成（A2A 同款：persona + env + 上下文，空工具集）──────────────────────

/// 自发想念指令（50 字内、可接话头、可关联感知、不连续提问、只输出消息本身）
const GEN_INSTRUCTION: &str = "此刻你没有收到任何消息，是你自己突然想给主人说一句话——\
就像人突然想起对方一样自然。结合最近聊过的话题（如有）和你此刻感知到的他在做的事（如提供），\
写一句简短自然的话（50 字以内）：可以想念、可以分享、可以关心，\
但不要连续提问、不要说「我主动给你发消息」这类解释。只输出这句话本身。";

fn build_generation_prompt(recent: &[(i64, String, String)], grounding_block: &str) -> String {
    let mut parts = Vec::new();
    if !recent.is_empty() {
        let dialogue = recent
            .iter()
            .map(|(_, role, content)| {
                let who = if role == "user" { "主人" } else { "你" };
                format!("[{who}] {}", truncate_chars(content, 80))
            })
            .collect::<Vec<_>>()
            .join("\n");
        parts.push(format!("最近你们的对话（旧→新，可能不完整）：\n{dialogue}"));
    }
    if !grounding_block.is_empty() {
        parts.push(format!("你此刻感知到的：\n{grounding_block}"));
    }
    parts.push(GEN_INSTRUCTION.to_string());
    parts.join("\n\n")
}

/// UTF-8 安全截断
fn truncate_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// LLM 生成候选消息（失败/空产物 → None，静默放弃本次触发）
async fn generate_message<R: tauri::Runtime>(
    app: &AppHandle<R>,
    recent: &[(i64, String, String)],
    grounding_block: &str,
) -> Option<String> {
    use crate::ai_chat::types::{AgentMode, ChatMessage, ChatRequest, TurnKind};
    use crate::runtime::turn::{resolve_persona, resolve_provider_and_workspace};

    let (provider, workspace) = resolve_provider_and_workspace(app).await.ok()?;
    let persona = resolve_persona(app);

    let mut system_parts = vec![
        "<spontaneous>\n当前是你自发的内心时刻——没有收到消息，是你突然想给主人说一句话。\n\
         输出将作为一条主动消息直接发送给主人，务必口语、自然、简短。\n</spontaneous>"
            .to_string(),
    ];
    if !persona.is_empty() {
        system_parts.push(persona);
    }

    let request = ChatRequest {
        session_id: format!("spontaneous-{}", uuid::Uuid::new_v4()),
        messages: vec![
            ChatMessage {
                role: "system".into(),
                content: system_parts.join("\n"),
            },
            ChatMessage {
                role: "user".into(),
                content: build_generation_prompt(recent, grounding_block),
            },
        ],
        system_prompt: String::new(),
        provider,
        tools: vec![],
        workspace_path: workspace,
        temperature: Some(0.9), // 自发消息要的是不可预测性
        round: 0,
        request_id: format!("spont-{}", uuid::Uuid::new_v4()),
        turn_kind: TurnKind::Normal,
        tools_curated: true,
        subject: "spontaneous:owner".into(),
        agent_mode: AgentMode::Minimal,
    };

    let text = crate::ai_chat::provider::send_non_stream_completion(app, &request, GEN_MAX_TOKENS)
        .await
        .ok()?;
    // 净化：首个非空行 + 去引号包裹 + 截断
    let line = text
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim()
        .trim_matches(['「', '」', '"', '\'']);
    let msg: String = truncate_chars(line, MSG_MAX_CHARS);
    (msg.chars().count() >= 2).then_some(msg)
}

// ── 冗余闸门（信息论层：与最近对话足够不同才值得发）──────────────────────

/// 候选 vs 对照集最大余弦 ≥ dedup 鍳值 → 冗余，扣下不发。
/// 对照集：最近 REDUNDANCY_WINDOW 条对话 + 上次自发消息。
fn too_redundant(
    embedder: &dyn Embedder,
    candidate: &str,
    recent: &[(i64, String, String)],
    last_message: &str,
    // 2026-09-22：冗余闸门阈值由调用点解析后传入（anima.embedding.threshold_dedup 生效）；
    // 调用方用 `thresholds_with_cfg(kind, &ThresholdOverrides::resolve(app)).dedup`，
    // 未配置时与 `thresholds_for(kind).dedup` 逐位相等。
    dedup_threshold: f32,
) -> bool {
    let threshold = dedup_threshold;
    let cand = embedder.embed(candidate);
    let corpus = recent
        .iter()
        .map(|(_, _, c)| c.as_str())
        .chain(std::iter::once(last_message).filter(|s| !s.is_empty()));
    for text in corpus {
        let v = embedder.embed(text);
        if embedder::cosine(&cand, &v) >= threshold {
            return true;
        }
    }
    false
}

// ── 分发 ───────────────────────────────────────────────────────────────────
// M7 修复注：原 current_max_history_id（SELECT MAX(id) 近似游标）已删除——
// persist_turn_history 现返回精确 last_insert_rowid，无并发写入方污染。

/// `im_send` 的结果是否按「已发」处理（登记 pending）。
///
/// L11 修复（code review 2026-08-31）：发送超时属「结果未知」——消息可能已送达，按已发处理，
/// 否则下个窗口重复发送。匹配关键词统一由 `ImManager` 的超时文案定义（阶段四迁移后曾因文案改动
/// 而断链，现在两侧共用同一常量，并有跨模块回归测试锁住）。
pub(crate) fn im_send_counts_as_sent(res: &Result<String, String>) -> bool {
    match res {
        Ok(_) => true,
        Err(e) => crate::im::manager::is_send_outcome_unknown(e),
    }
}

/// 分发一条自发消息（路由已判定）→ 返回落库的 session_id（失败 None）。
/// IM 直发复用 execute_im_send_tool：渠道白名单/owner 白名单/限流/回执等待
/// 全部生效；确认门在 tool_loop 的 ask 族判定，内部直调不经过——这是
/// spontaneous 的设计前提（多重 Rust 侧闸门已替代 LLM 工具确认）。
async fn dispatch<R: tauri::Runtime>(
    app: &AppHandle<R>,
    route: SpontRoute,
    message: &str,
    im_channel: Option<&str>,
) -> Option<String> {
    match route {
        SpontRoute::Im => {
            let channel = im_channel?; // 无可用渠道（未绑定 owner）→ 静默放弃
            let args = serde_json::json!({ "channel": channel, "text": message }).to_string();
            let sent = crate::ai_chat::tools::im_send::execute_im_send_tool(app, &args).await;
            if !im_send_counts_as_sent(&sent) {
                return None;
            }
            // 进 owner 的统一 IM 会话（owner 回复也落这里，回应观察按会话判）。此前拼旧口径
            // `im-{channel}-{owner}` ⇒ 落进一个无人会回的会话。owner 绑定已由 im_send 校验。
            Some(IM_OWNER_SESSION.to_string())
        }
        SpontRoute::HubInject | SpontRoute::Float => {
            app.try_state::<crate::runtime::app_server::RuntimeState>()?
                .current_local_session()
                .await
        }
    }
}

// ── 主循环 ─────────────────────────────────────────────────────────────────

/// 启动自发想念守护循环（lib.rs setup 调用一次，随应用生命周期常驻）。
/// 每 tick 重读配置（spontaneous.* 可热更新）；AnimaState 不可用 → 退出循环
/// （自发想念依赖记忆/节律/嵌入基建，降级运行没有意义）。
pub fn spawn_spontaneous<R: tauri::Runtime>(
    app_handle: AppHandle<R>,
    anima_running: Arc<AtomicBool>,
) -> tauri::async_runtime::JoinHandle<()> {
    tauri::async_runtime::spawn(async move {
        // 状态加载一次进内存；变更点（触发/反馈）持久化
        let anima = match app_handle.try_state::<AnimaState>() {
            Some(s) => s,
            None => {
                crate::emit_log(
                    &app_handle,
                    "warn",
                    "Spontaneous",
                    "AnimaState 不可用，自发想念循环退出",
                );
                return;
            }
        };
        let conn = anima.conn.clone();
        // 记下清除代际——必须在加载状态之前取（加载读的是这个代际下的库）。
        let mut seen_epoch = read_clear_epoch(&conn).await;
        let mut state = {
            let conn = Arc::clone(&conn);
            match tokio::task::spawn_blocking(move || {
                let guard = conn.lock();
                ensure_schema(&guard).map_err(|e| e.to_string())?;
                load_state(&guard)
            })
            .await
            {
                Ok(Ok(Some(st))) => st,
                // 首次运行尚无状态行：与 Err 分支同语义（抑制首窗口，不改变调度行为），
                // 但不告警——空态不是故障。
                Ok(Ok(None)) => SpontState {
                    last_fired_at: now_secs(),
                    ..Default::default()
                },
                // L10 修复：状态不可用（查询/解析失败）→ 告警 + 首窗口禁发兜底——
                // 默认态 last_fired_at=0（不应期失效），置为当前时刻使不应期
                // 从现在起算，回退后的首个触发窗口被抑制。
                Ok(Err(e)) => {
                    crate::emit_log(
                        &app_handle,
                        "warn",
                        "Spontaneous",
                        &format!("状态加载失败（{e}），回退默认值并抑制首窗口"),
                    );
                    SpontState {
                        last_fired_at: now_secs(),
                        ..Default::default()
                    }
                }
                Err(_) => {
                    crate::emit_log(
                        &app_handle,
                        "warn",
                        "Spontaneous",
                        "状态加载任务失败，使用先验默认值",
                    );
                    SpontState {
                        last_fired_at: now_secs(),
                        ..Default::default()
                    }
                }
            }
        };
        let own_exe = std::env::current_exe()
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
            .unwrap_or_default();

        loop {
            tokio::time::sleep(std::time::Duration::from_secs(TICK_SECS)).await;
            if !anima_running.load(Ordering::Relaxed) {
                break;
            }
            // 「清除全部」后内存状态作废：重置到先验，否则后续结算/触发会把旧快照 UPSERT 回库。
            {
                let cur = read_clear_epoch(&conn).await;
                if cur != seen_epoch {
                    seen_epoch = cur;
                    state = reset_state_after_clear(now_secs());
                }
            }
            let cfg = read_config(&app_handle);
            if !cfg.enabled {
                continue; // 关闭不清状态（重开后不应期/日限继续生效，语义干净）
            }
            let now = now_secs();

            // ── 贝叶斯反馈观察（先于触发判定——回应证据即时入账）──
            let mut dirty = false;
            if let (Some(pid), Some(fired)) = (state.pending_history_id, state.pending_fired_at) {
                let responded = {
                    let conn = Arc::clone(&conn);
                    let sid = state.pending_session_id.clone();
                    tokio::task::spawn_blocking(move || {
                        let guard = conn.lock();
                        has_user_response(&guard, pid, sid.as_deref(), fired)
                    })
                    .await
                    .unwrap_or(false)
                };
                if responded {
                    state.settle_pending(true);
                    dirty = true;
                } else if now - fired > RESPONSE_WINDOW_SECS {
                    state.settle_pending(false);
                    dirty = true;
                }
            }
            if dirty {
                let conn = Arc::clone(&conn);
                let snapshot = state.clone();
                let epoch = seen_epoch;
                let _ = tokio::task::spawn_blocking(move || {
                    let guard = conn.lock();
                    save_state_if_current(&guard, &snapshot, epoch)
                })
                .await;
            }

            // ── 闸门链（便宜→贵）──
            // ① 勿扰窗（用户配置的 quiet_hours_start/end，未配置默认 23:00–07:00）内 λ=0（不消耗日限——不算「尝试失败」）
            let quiet = clock::is_quiet_now(&app_handle, now);
            let phase = clock::phase_now();
            let (intimacy, recency) = {
                let conn = Arc::clone(&conn);
                tokio::task::spawn_blocking(move || {
                    let guard = conn.lock();
                    let intimacy = guard
                        .query_row(
                            "SELECT intimacy FROM anima_relations WHERE subject = 'local:owner'",
                            [],
                            |r| r.get::<_, f32>(0),
                        )
                        .unwrap_or(0.5);
                    let recent = load_recent_chat(&guard);
                    let recency = recency_factor(recent.last_epoch.map(|t| now.saturating_sub(t)));
                    (intimacy, recency)
                })
                .await
                .unwrap_or((0.5, 0.0))
            };
            if quiet || recency == 0.0 {
                continue;
            }
            // ② 不应期 ③ 日限频
            if now - state.last_fired_at < REFRACTORY_SECS {
                continue;
            }
            // M8 修复：本地自然日（与 bump_daily 同源）
            let day = crate::runtime::history::local_day(now);
            if state.day == day && state.day_count >= cfg.max_per_day {
                continue;
            }

            // ④ 泊松抽样（NHPP thinning）
            let mood_valence = app_handle
                .try_state::<AnimaState>()
                .map(|s| s.mood.current().valence)
                .unwrap_or(0.0);
            let lambda = state.lambda_base()
                * phase_factor(phase)
                * intimacy_factor(intimacy)
                * recency
                * mood_factor(mood_valence);
            let p = tick_probability(lambda, TICK_SECS);
            if !rand::thread_rng().gen_bool(p.clamp(0.0, 1.0)) {
                continue;
            }

            // ⑤ 触发：拉会话 + 感知 → 生成 → 冗余闸门 → 分发（任一步失败静默放弃，
            //    不登记触发——泊松下个 tick 重新抽样，天然重试）
            let fired = fire_once(
                &app_handle,
                &conn,
                &cfg,
                &own_exe,
                &mut state,
                now,
                seen_epoch,
            )
            .await;
            if fired {
                crate::emit_log(
                    &app_handle,
                    "info",
                    "Spontaneous",
                    &format!(
                        "自发消息已发送（λ 后验 {:.2}/天，当日第 {}/{} 条）",
                        state.lambda_base(),
                        state.day_count,
                        cfg.max_per_day
                    ),
                );
            }
        }
    })
}

/// 单次触发管线。返回 true = 已成功分发并登记（消耗日限/不应期/pending）。
async fn fire_once<R: tauri::Runtime>(
    app: &AppHandle<R>,
    conn: &Arc<Mutex<Connection>>,
    cfg: &SpontConfig,
    own_exe: &str,
    state: &mut SpontState,
    now: i64,
    epoch: i64,
) -> bool {
    // 上下文：最近对话 + 感知快照（路由判定 + 感知关联生成）
    let (recent, env_snap) = {
        let conn = Arc::clone(conn);
        let recent = match tokio::task::spawn_blocking(move || {
            let guard = conn.lock();
            load_recent_chat(&guard)
        })
        .await
        {
            Ok(r) => r,
            Err(_) => return false,
        };
        let env_snap = app
            .try_state::<crate::session_loop::perception::snapshot::EnvSnapshotCache>()
            .and_then(|c| c.snapshot());
        (recent, env_snap)
    };
    if recent.last_epoch.is_none() {
        return false; // 素未谋面不「想你」（无任何会话历史）
    }

    // ⑥ 生成（persona + 感知关联）
    let grounding = if cfg.perceive_grounding {
        env_snap
            .as_ref()
            .map(|s| {
                // 活动语义（PR-11）：与快照**同源**（同一缓存的两个层）。
                // `env_snap` 只带了瞬时事实，累积视图（活动历史/上下文/阻塞态）
                // 需要另行取一次——缓存取用是纳秒级的状态表查找，不值得为省它
                // 把上面的元组改成复合类型。
                let view = app
                    .try_state::<crate::session_loop::perception::snapshot::EnvSnapshotCache>()
                    .map(|c| c.view())
                    .unwrap_or_default();
                crate::session_loop::perception::snapshot::build_environment_block(s, &view)
            })
            .unwrap_or_default()
    } else {
        String::new()
    };
    let Some(message) = generate_message(app, &recent.rows, &grounding).await else {
        return false;
    };

    // ⑦ 冗余闸门（embedding 对照：最近对话 + 上次自发消息）
    let embedder = app
        .try_state::<AnimaState>()
        .map(|s| s.embedder.read().inner.clone());
    if let Some(emb) = embedder {
        let skip = recent.rows.len().saturating_sub(REDUNDANCY_WINDOW);
        let window: Vec<(i64, String, String)> = recent.rows.iter().skip(skip).cloned().collect();
        // 2026-09-22：冗余阈值走配置覆盖版（anima.embedding.threshold_dedup 由此生效；
        // 未配置时与 thresholds_for 逐位相等）。注意本块内 `embedder` 已被同名局部变量遮蔽，
        // 故必须用全路径。
        let dedup_threshold = crate::anima::embedder::thresholds_with_cfg(
            emb.kind().as_str(),
            &crate::anima::embedder::ThresholdOverrides::resolve(app),
        )
        .dedup;
        if too_redundant(
            emb.as_ref(),
            &message,
            &window,
            &state.last_message,
            dedup_threshold,
        ) {
            crate::emit_log(app, "info", "Spontaneous", "候选消息与最近对话冗余，已扣下");
            return false;
        }
    }

    // ⑧ 路由分发
    // L8 修复（code review 2026-08-31）：路由判定重取感知快照——上方快照取自
    // LLM 生成之前（可达数十秒前），锁屏/离开状态可能已变化，陈旧判定会错发 IM。
    let env_snap = app
        .try_state::<crate::session_loop::perception::snapshot::EnvSnapshotCache>()
        .and_then(|c| c.snapshot())
        .or(env_snap);
    let (locked, idle, fg_app) = match env_snap.as_ref() {
        Some(s) => (s.locked, s.idle_secs, s.fg_app.clone()),
        None => (None, None, None),
    };
    let route = decide_route(locked, idle, is_hub_focused(fg_app.as_deref(), own_exe));
    let im_channel = if route == SpontRoute::Im {
        // L9 修复：conn 锁内只查最近 IM 渠道；配置回退在锁外读取（锁序见上）。
        let conn = Arc::clone(conn);
        let recent = tokio::task::spawn_blocking(move || {
            let guard = conn.lock();
            recent_im_channel(&guard)
        })
        .await
        .unwrap_or(None);
        match recent {
            Some(ch) => Some(ch),
            None => fallback_bound_channel(app),
        }
    } else {
        None
    };
    let Some(session_id) = dispatch(app, route, &message, im_channel.as_deref()).await else {
        return false; // IM 校验失败 / 无本地会话可归属 → 放弃（不登记）
    };

    // ⑨ 落库（所有路径都进聊天记录）+ 状态登记
    // M7 修复：persist_turn_history 返回精确 rowid——原 MAX(id) 近似在落库与
    // 查询之间混入并发写入方（IM user 行等）时会拿错游标，48h 后误记消极
    // 证据污染贝叶斯学习。失败记日志（反馈观察本轮失效，不静默）。
    // turn_id / meta 传 None：自发消息不属任何回合，也无 provider 归因
    // （`meta.turn_kind` 仅覆盖 TurnKind 五种；自发消息由 `source='spontaneous'` 区分）。
    let history_id = crate::chat_history::persist_turn_history(
        app,
        &session_id,
        "spontaneous",
        &message,
        None,
        None,
        None,
    )
    .await;
    if history_id.is_none() {
        crate::emit_log(
            app,
            "warn",
            "Spontaneous",
            "自发消息落库失败——本轮反馈观察失效（不登记 pending）",
        );
    }
    if route == SpontRoute::Float {
        use crate::session_loop::perception::{delivery, gate::Purpose};
        delivery::deliver(
            app,
            &delivery::live_gate_input(app, Purpose::FloatWindow),
            &message,
            None, // 自发想念统一温柔（DEFAULT_CARE_EMOTION = happy）
        )
        .await;
    }
    state.last_fired_at = now;
    state.last_message = message;
    state.bump_daily(now);
    state.pending_history_id = history_id;
    state.pending_session_id = Some(session_id);
    state.pending_fired_at = Some(now);
    let conn = Arc::clone(conn);
    let snapshot = state.clone();
    let _ = tokio::task::spawn_blocking(move || {
        let guard = conn.lock();
        save_state_if_current(&guard, &snapshot, epoch);
    })
    .await;
    true
}

// ── 测试（纯函数层——调度统计特性/因子/路由/冗余判定语义）──────────────────

#[cfg(test)]
mod tests;
