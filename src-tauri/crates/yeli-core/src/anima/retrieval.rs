//! L3 Agent 核心层 — Anima 召回统一入口（单一召回升堂）
//! 职责: 三条召回路径（anima_recall 命令 / 回合自动召回 / memory 工具）共用的
//!       候选集生成 → 硬过滤 → 五维打分 → 副作用 的唯一实现。
//! 规则: R2.7（锁序 conn → ann，绝不反向）、R8.6.4
//!
//! 设计背景（docs/记忆召回路径统一设计.md）：
//! 修复前 `recall::recall` 的五维+MMR 是三路共享的，但它的**上下游被抄了三份**——
//! 每处各自拼候选集、各自做硬过滤、各自补副作用，导致同一句 query 走不同入口
//! 得到不同结果、且留下不同的副作用痕迹。
//!
//! 本模块把这段收敛为唯一入口（不变式 R-1 / R-2 / R-3）：
//! - **R-1** 调用方只能传参数，不得自行拼候选集或补副作用；
//! - **R-2** 顺序固定：候选（求覆盖）→ 硬过滤 → 类型收窄 → 打分+MMR，不随调用方变化；
//! - **R-3** 副作用由入口统一执行，需差异时必须是**显式参数**（如 `include_archived`）。
//!
//! 批次进度（详见 docs/记忆召回路径统一设计.md §0.1）：
//! - **批 1（已完成）结构重构**：三条调用方的候选集/硬过滤/副作用全部收敛到本模块，
//!   参数化后行为与修复前逐位等价。
//! - **批 2（已完成）候选来源统一**：三路都走 `AnnIndex` 的四路并集
//!   （余弦 / 重要性 / 近因 / 新近），删除"按 `last_accessed` 窗口取候选"的过渡策略——
//!   修复冷记忆沉底（rich-get-richer）。同时让 ann 索引覆盖归档行。
//! - **批 3（已完成）归档语义统一**：三路 `include_archived = true`——归档（潜意识）记忆
//!   对所有入口可见，唯一差异是打分阶段的**降权**（stability ×0.3 / importance ×0.5）
//!   与**不产生副作用**（不强化持久化、不回写索引、不建联想边、不记 mood）。

use std::sync::Arc;

use parking_lot::{Mutex, RwLock};
use rusqlite::Connection;
use tauri::{AppHandle, Manager};

use crate::anima::embedder::{Embedder, ResolvedEmbedder};
use crate::anima::model::{Memory, MoodLogEntry, RecalledMemory};
use crate::anima::soul::MoodState;
use crate::anima::{ann, graph, recall, repository};
use crate::runtime::history::now_secs;

/// 调用来源。**仅用于日志/指标归属，不参与任何算法分支**——
/// 一旦有人拿它做 if，R-1 即被破坏。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecallSource {
    /// `anima_recall` 命令（界面主动查询）
    UiCommand,
    /// 回合启动自动召回（每轮对话，最高频）
    TurnAuto,
    /// `memory` 工具（LLM 主动回忆）
    AgentTool,
}

impl RecallSource {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::UiCommand => "ui_command",
            Self::TurnAuto => "turn_auto",
            Self::AgentTool => "agent_tool",
        }
    }
}

/// 候选集真实来源（诊断用：索引可用 / 回退全表）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CandidateSource {
    /// ann 内存向量缓存
    AnnIndex,
    /// 回退：直接加载当前 embedding_model 的活跃行
    FullScanFallback,
}

/// 召回请求 —— 三条调用方的**全部**差异只能体现在这里。
pub struct RecallQuery {
    /// 查询文本（用户消息 / 工具 query）。内部统一走 `embed_query`（查询侧入口）。
    pub text: String,
    /// 记忆主体作用域。空串按 `"owner"`（本地 UI 缺省）。
    pub subject: String,
    pub top_k: usize,
    /// 归档（潜意识）记忆是否参与召回；参与时施加降权惩罚（见 `apply_archive_penalty`）。
    pub include_archived: bool,
    /// 可选类型收窄（"episodic"/"semantic"/"procedural"/"dream"）；`None`/空串 = 不过滤。
    pub memory_type: Option<String>,
    pub source: RecallSource,
}

/// 回合自动召回的 top_k（对话注入预算紧，刻意少于界面）
pub const TURN_AUTO_TOP_K: usize = 3;
/// `anima_recall` 命令的 top_k 缺省值
pub const UI_DEFAULT_TOP_K: usize = 5;
/// `memory` 工具的 limit 缺省值
pub const TOOL_DEFAULT_TOP_K: usize = 5;
/// `memory` 工具的 limit 上限（防 LLM 传超大值把整库灌进 context）。
///
/// 2026-09-23 D-A11 起**同时是 UI / 回合自动两路的上限**（三路统一）——
/// 三条路的 top_k 都是外部输入（IPC 参数 / LLM 参数 / 配置文件），
/// 上限只能有一处，否则就是 A-11 的重演（三条路里只有一条夹了）。
pub const TOOL_MAX_TOP_K: usize = 50;
/// **不可配置**的硬上限：`anima.recall.toolMaxTopK` 自身的值域天花板（2026-09-23 第二轮
/// 登记项 ②「`toolMaxTopK` 自身无值域校验」）。
///
/// 为什么需要它：`TOOL_MAX_TOP_K = 50` 是**缺省值**，不是上限。而
/// `anima.recall.toolMaxTopK` 是外部输入 + `config.rs::get` 零值域校验 ⇒ 把它写成
/// 极大值时，三路的"统一上限"随即失效：
/// ① `ann::candidate_ids` 按 `top_k × CANDIDATE_MULTIPLIER(16)` 预分配候选槽
///    （`1e6` → 1600 万槽；乘法本身在 debug 下还会溢出 panic）；
/// ② 候选 id 全量进 `load_memories_by_ids` 的 `IN (?…)`，越过 SQLite 变量上限后
///    整体**退化为「回退全表加载」**（只留一条 warn）——即"防灌库的闸门"反而变成
///    "把整库读进内存"的开关。
///
/// **为什么 200 够用**：
/// - 三路的真实缺省是 5 / 3 / 5，上限缺省 `TOOL_MAX_TOP_K = 50` 已是缺省的 10 倍；
/// - 200 与 `immune::MAX_CONFLICT_CANDIDATES` 同量级，是"一次有界批处理"的项目既有
///   尺度（10^5 条库上 ≤200 次余弦仍是毫秒级）；
/// - "一次召回返回 200 条记忆"在任何对话预算下都已荒谬（200 × 平均 100 字 ≈ 2 万字，
///   已超过任何模型的注入预算）——再往上只可能是配置手滑；
/// - 200 × 16 = 3200 个候选槽，远低于 SQLite 默认 `SQLITE_MAX_VARIABLE_NUMBER`
///   （32766，3.32+ 起）⇒ 不会触发 `IN (?…)` 的退化路径。
///
/// ⇒ 它只封"明显是手滑/恶意"的极端值，**不动任何合理配置**。
pub const TOOL_MAX_TOP_K_HARD_LIMIT: usize = 200;
/// 回合自动召回的时间预算（毫秒）——超时即跳过本轮记忆注入
pub const TURN_AUTO_TIMEOUT_MS: u64 = 3000;

/// 召回配置 —— 读取 `anima.recall.*` 键（缺失时用下方默认值，与 `RhythmConfig` 同模式）。
///
/// **只覆盖「调用方参数」**：top_k / 归档开关 / 时间预算。
/// 召回算法常量（五维权重、MMR λ、候选池倍数、`relevance > 0.05` 门槛）**刻意不进配置**——
/// 它们是排序语义的一部分，改它们等于改算法，应走设计评审而不是运行时配置。
///
/// ⚠️ 新增任何字段都必须满足 `docs/anima-design/配置键对照审计_20260922.md` 的「生效」三条件：
/// ① `from_config` 有键→字段映射；② 有**生产**消费点（不是只在测试里被断言）；
/// ③ 由 `resolve(&app)` 在调用点解析后**穿透**进纯函数（不是内部 `Default()`）。
#[derive(Debug, Clone)]
pub struct RecallConfig {
    /// `anima.recall.uiTopK` —— 界面主动查询的缺省 top_k
    pub ui_top_k: usize,
    /// `anima.recall.turnTopK` —— 回合自动召回 top_k（对话注入预算紧）
    pub turn_top_k: usize,
    /// `anima.recall.toolMaxTopK` —— **三路统一**的单次召回条数上限
    /// （UI / 回合自动 / `memory` 工具；A-11 起不再只作用于工具路）
    pub tool_max_top_k: usize,
    /// `anima.recall.includeArchived` —— 归档（潜意识）记忆是否参与召回
    pub include_archived: bool,
    /// `anima.recall.turnTimeoutMs` —— 回合自动召回的时间预算（毫秒）
    pub turn_timeout_ms: u64,
}

impl Default for RecallConfig {
    fn default() -> Self {
        Self {
            ui_top_k: UI_DEFAULT_TOP_K,
            turn_top_k: TURN_AUTO_TOP_K,
            tool_max_top_k: TOOL_MAX_TOP_K,
            // 2026-09-23 批 3 拍板：归档三路统一参与（潜意识可被打捞）
            include_archived: true,
            turn_timeout_ms: TURN_AUTO_TIMEOUT_MS,
        }
    }
}

impl RecallConfig {
    /// 从 ConfigManager 读取（单处真相源：配置键→字段映射只在这里）
    pub fn from_config<R: tauri::Runtime>(cm: &crate::config::ConfigManager<R>) -> Self {
        let d = Self::default();
        // ★ 硬上限夹取（2026-09-23 第二轮 · 登记项 ②）：`anima.recall.toolMaxTopK` 是
        // **配置文件这个外部输入**，而 `config.rs::get` 是纯字符串哈希查表、**零值域校验**
        // ⇒ 不夹的话"三路统一上限"可被一行配置作废（写成 `1e6` 即回到 A-11 之前的状态）。
        // 夹的是「上限自身」，**不碰 `TOOL_MAX_TOP_K = 50` 这个缺省值**（缺省值不是上限）。
        // 下界取 1：`0` 会让三路都召回 0 条（静默变哑），比"按缺省值"更不透明。
        // 越界留痕由 `resolve` 负责 —— `from_config` 不持有 AppHandle，无法 `emit_log`。
        let raw_tool_max_top_k = cm
            .get::<usize>("anima.recall.toolMaxTopK")
            .unwrap_or(d.tool_max_top_k);
        Self {
            ui_top_k: cm.get::<usize>("anima.recall.uiTopK").unwrap_or(d.ui_top_k),
            turn_top_k: cm
                .get::<usize>("anima.recall.turnTopK")
                .unwrap_or(d.turn_top_k),
            tool_max_top_k: raw_tool_max_top_k.clamp(1, TOOL_MAX_TOP_K_HARD_LIMIT),
            include_archived: cm
                .get::<bool>("anima.recall.includeArchived")
                .unwrap_or(d.include_archived),
            turn_timeout_ms: cm
                .get::<u64>("anima.recall.turnTimeoutMs")
                .unwrap_or(d.turn_timeout_ms),
        }
    }

    /// 从 AppHandle 解析（无 ConfigManager 时兜底默认值）
    pub fn resolve<R: tauri::Runtime>(app: &AppHandle<R>) -> Self {
        match app.try_state::<crate::config::ConfigManager<R>>() {
            Some(cm) => {
                let cfg = Self::from_config(&cm);
                // ★ 越界留痕（2026-09-23 第二轮 · 登记项 ②）：raw 值被硬上限改写时必须
                // 有一条日志。本项目"配置零归一化"的既有坑就是**照配却静默失效**——
                // 这里若静默截断，用户看到的就是"我明明配了 1000，怎么只返回 200 条"。
                if let Some(raw) = cm.get::<usize>("anima.recall.toolMaxTopK") {
                    if raw != cfg.tool_max_top_k {
                        crate::emit_log(
                            app,
                            "warn",
                            "Anima",
                            &format!(
                                "anima.recall.toolMaxTopK={raw} 越界，已夹到 {} \
                                 （硬上限 TOOL_MAX_TOP_K_HARD_LIMIT={TOOL_MAX_TOP_K_HARD_LIMIT} \
                                 不可配置：该值会传给 ann 候选的 `top_k×16` 预分配与 \
                                 load_memories_by_ids 的 `IN (?…)` 占位符，过大会耗尽 SQLite \
                                 变量上限并退化为全表加载）",
                                cfg.tool_max_top_k
                            ),
                        );
                    }
                }
                cfg
            }
            None => Self::default(),
        }
    }

    /// 三路实际生效的「单次召回条数上限」= 配置值夹进 `[1, TOOL_MAX_TOP_K_HARD_LIMIT]`。
    ///
    /// `from_config` 已夹过一次；本方法**再夹一次是刻意的第二道兜底**——`RecallConfig`
    /// 字段是 `pub`，任何人都能直接写字面量绕过配置入口（三路构造器因此统一经此取值，
    /// 而不是各自 `.min(cfg.tool_max_top_k)`）。两个夹取点用同一对常量，幂等、不叠加。
    fn top_k_ceiling(&self) -> usize {
        self.tool_max_top_k.clamp(1, TOOL_MAX_TOP_K_HARD_LIMIT)
    }
}

impl RecallQuery {
    // ── 三条调用方的参数表（不变式 R-1 的唯一体现处）──
    // 把构造集中在此，是为了让"某条路径偷偷加差异"变得**可测**：
    // `test_query_constructors_keep_differences_explicit` 会拦住任何未声明的偏差。

    /// 界面主动查询（`anima_recall` 命令）。
    ///
    /// ⚠️ 消费方提示（2026-09-23 批 3 起 `include_archived = true`）：本命令被三处前端调用——
    /// `SettingsView` 记忆搜索、`useAnima`、以及 `core/character/drift.ts` 的「近义经历」
    /// 检索（性格漂移种子）。归档参与意味着**潜意识记忆可能出现在搜索结果与漂移种子里**，
    /// 这是"归档可被打捞"语义的自然延伸（潜意识本就该影响人格），但属显式行为变化。
    pub fn for_ui_command(
        text: String,
        subject: String,
        top_k: Option<usize>,
        memory_type: Option<String>,
        cfg: &RecallConfig,
    ) -> Self {
        Self {
            text,
            subject,
            // 未显式传参 → 用 `anima.recall.uiTopK`（默认 5）。
            //
            // ★ 统一上限夹取（2026-09-23 D-A11）：`top_k`（IPC 参数）与 `cfg.ui_top_k`
            // （配置文件）**都是外部输入**，而 `config.rs::get` 是纯字符串哈希查表、
            // **零值域校验** ⇒ 修复前这一行是没有上限的裸取值，一个超大值会一路传到
            // `ann::candidate_ids`：按 `top_k × CANDIDATE_MULTIPLIER(16)` 预分配候选槽
            // （`top_k = 1e6` → 1600 万槽）、并把候选 id 全塞进 `load_memories_by_ids`
            // 的 `IN (?…)`（超 SQLite 变量上限后退化为「回退全表加载」）。
            //
            // 上限**复用 `anima.recall.toolMaxTopK`**（默认 `TOOL_MAX_TOP_K = 50`）而不是
            // 新增常量/字段：裁决 §10-2 只允许改注释、不许接线新配置键；且该键本就是
            // 「一次召回最多返回多少条」这唯一的旋钮。`UI_DEFAULT_TOP_K(5) ≤ 50`
            // ⇒ **默认值下行为逐位不变**（回归锚 `test_ui_command_top_k_is_capped`）。
            //
            // 2026-09-23 第二轮 · 登记项 ②：`.min(cfg.tool_max_top_k)` 改为
            // `.min(cfg.top_k_ceiling())` —— 配置值本身再被**不可配置的硬上限**
            // （`TOOL_MAX_TOP_K_HARD_LIMIT`）截断，否则把该键写成极大值即可让统一上限失效。
            top_k: top_k.unwrap_or(cfg.ui_top_k).min(cfg.top_k_ceiling()),
            include_archived: cfg.include_archived,
            memory_type,
            source: RecallSource::UiCommand,
        }
    }

    /// 回合启动自动召回：top_k=3、含归档（潜意识可被打捞）。
    ///
    /// `cfg.turn_top_k`（`anima.recall.turnTopK`）同样来自配置文件 ⇒ 同样夹取。
    /// 三路共用同一上限是刻意的：有了统一上限后，「某条路径能返回多少条」不再
    /// 取决于谁忘了夹（A-11 的教训是三条路里只有一条夹了）。
    /// 上限经 `top_k_ceiling()` 取值 ⇒ 配置值同时受**不可配置的硬上限**约束。
    pub fn for_turn_auto(text: String, subject: String, cfg: &RecallConfig) -> Self {
        Self {
            text,
            subject,
            top_k: cfg.turn_top_k.min(cfg.top_k_ceiling()),
            include_archived: cfg.include_archived,
            memory_type: None,
            source: RecallSource::TurnAuto,
        }
    }

    /// `memory` 工具（LLM 主动回忆）：归档语义与 UI / 回合路径一致（三路均参与）。
    pub fn for_agent_tool(
        text: String,
        subject: String,
        limit: Option<usize>,
        cfg: &RecallConfig,
    ) -> Self {
        Self {
            text,
            subject,
            // LLM 传的 limit 先落到缺省值，再夹到 `anima.recall.toolMaxTopK` 上限内
            // （同一条上限自 2026-09-23 D-A11 起也作用于 UI / 回合自动两路——见
            // `for_ui_command` 的注释；这是本模块**唯一**的条数上限，刻意不新增键）
            top_k: limit.unwrap_or(TOOL_DEFAULT_TOP_K).min(cfg.top_k_ceiling()),
            include_archived: cfg.include_archived,
            memory_type: None,
            source: RecallSource::AgentTool,
        }
    }
}

/// 召回结果 + 诊断。
///
/// 硬失败（DB 错误、scope 过滤失败）走 `Err`，不伪装成空结果——
/// scope 是安全边界（fail-closed），静默降级为「无记忆」会掩盖安全问题。
pub struct RecallOutcome {
    pub items: Vec<RecalledMemory>,
    /// 候选集真实来源（`AnnIndex` / 全表回退）——**诊断字段**，随 `retrieve` 的收尾
    /// 降级告警一并落日志（见函数末尾）。
    ///
    /// ⚠️ 与 `degraded` 语义**重叠**：`FullScanFallback` 恒伴随 `degraded.is_some()`
    /// （两个回退分支各自写了原因）。三个生产调用方当前都只读 `.items`，
    /// 故本字段实际只有这一处消费点。接指标/上报是登记未做项（裁决 A-7 后半，②）。
    ///
    /// （2026-09-23 D12/A-7：此前本字段**写而不读**，同处注释却称"供调用方打日志/
    /// 上报指标"——调用方一处都没消费。）
    pub candidate_source: CandidateSource,
    /// 可降级的原因（如向量索引重建失败 → 回退全表）。**由 `retrieve` 自己**在收尾处
    /// 记 warn（修复前这类信息随调用点散落 3 份，且 B 的 3s 超时后完全无痕迹）；
    /// 调用方无需消费，可继续只读 `.items`。
    pub degraded: Option<String>,
}

/// 召回所需的运行时句柄集合。
///
/// 独立成结构体（而非直接收 `&AnimaState`）是为了让调用方能把各 `Arc` clone 进
/// `spawn_blocking` 闭包——`State<'_, AnimaState>` 的生命周期无法跨越闭包边界。
#[derive(Clone)]
pub struct RecallCtx {
    pub conn: Arc<Mutex<Connection>>,
    pub embedder: Arc<RwLock<ResolvedEmbedder>>,
    pub mood: Arc<MoodState>,
    pub ann: Arc<RwLock<ann::AnnIndex>>,
}

/// 归档（潜意识）记忆的内存降权。
///
/// ⚠️ 必须同时压低 `base_stability`：`soul::retention` 以 `base_stability` 为基准计算
/// （`unwrap_or(stability)`），只改 `stability` 对排序**不生效**——`stream.rs` 曾踩过这个坑。
fn apply_archive_penalty(m: &mut Memory) {
    let base = m.base_stability.unwrap_or(m.stability);
    m.stability *= 0.3;
    m.base_stability = Some(base * 0.3);
    m.importance *= 0.5;
}

/// ann 不可用时的回退装载（重建失败 / 候选回查失败）。
///
/// 加载当前模型的**全部未撤销行（含归档）**——与 ann 索引的范围保持一致，
/// 归档是否放行交给紧随其后的 hard filter（`q.include_archived`）决定。
/// 若此处只加载活跃行，`include_archived = true` 的调用方会在降级时静默丢失归档召回。
fn load_fallback(conn: &Connection, model: &str) -> Result<Vec<Memory>, String> {
    repository::load_all_model_unrevoked(conn, model).map_err(|e| e.to_string())
}

/// **唯一召回升堂**。调用方负责并发包装（`spawn_blocking` / 超时），本函数是同步的。
///
/// 内部顺序（R-2，固定）：
/// 1. 查询侧嵌入（`embed_query`，BGE 指令前缀由 trait 默认方法注入）
/// 2. 候选集生成（按 `candidate_policy`）
/// 3. 硬过滤：revoked / 模型 / 维度 / 归档
/// 4. 归档降权（`include_archived` 时）
/// 5. 主体分区 scope（fail-closed）
/// 6. 类型收窄
/// 7. 五维打分 + MMR（`recall::recall`，算法不动）
/// 8. 副作用：reinforce 持久化 → ann 回写 → mood 批量落一条 → 联想边
pub fn retrieve<R: tauri::Runtime>(
    app: &AppHandle<R>,
    ctx: RecallCtx,
    q: RecallQuery,
) -> Result<RecallOutcome, String> {
    let now = now_secs();
    let subject = if q.subject.is_empty() {
        "owner".to_string()
    } else {
        q.subject.clone()
    };

    // ── 1. 查询侧嵌入 ──
    let emb_guard = ctx.embedder.read();
    // ★ 统一走 embed_query：修复前 stream/agent_loop 直接调 embed，漏掉 BGE 查询指令前缀
    //   （embedder.rs:70 明载「语义模型必须走此入口」）。Hash 下前缀只影响 n-gram、差异不可见，
    //   故此前无测试能拦住；BGE 下这是语义排序质量的系统性损失。
    let q_emb = emb_guard.embed_query(&q.text);
    let model = emb_guard.kind().as_str().to_string();
    let dim = emb_guard.dimension();
    let current_mood = ctx.mood.current();

    let guard = ctx.conn.lock();

    // ── 2. 候选集生成（批 2 起三路统一走 ann 四路并集）──
    // 修的缺陷（设计文档 §2 P1）：此前回合自动召回按 `last_accessed DESC LIMIT 200` 取候选，
    // 而 `last_accessed` 只被"被召回"这件事更新 → 未被召回过的冷记忆一旦跌出窗口即永久沉底
    // （rich-get-richer）。四路并集让语义相关的老记忆始终有机会进入候选。
    let mut degraded: Option<String> = None;
    let (mut memories, candidate_source) = {
        let mut ann_guard = ctx.ann.write();
        match ann_guard.ensure_ready(&guard, &model, dim) {
            Ok(_) => {
                // include_archived 传入：归档行现在也在索引内，是否放行由本次查询决定
                let candidates = ann_guard.candidate_ids(&q_emb, q.top_k, q.include_archived);
                drop(ann_guard);
                match repository::load_memories_by_ids(&guard, &candidates) {
                    Ok(rows) => (rows, CandidateSource::AnnIndex),
                    Err(e) => {
                        degraded = Some(format!("候选回查失败，回退全量加载: {e}"));
                        (
                            load_fallback(&guard, &model)?,
                            CandidateSource::FullScanFallback,
                        )
                    }
                }
            }
            Err(e) => {
                drop(ann_guard);
                degraded = Some(format!("向量索引重建失败，回退全量加载: {e}"));
                (
                    load_fallback(&guard, &model)?,
                    CandidateSource::FullScanFallback,
                )
            }
        }
    };

    // ── 3. 硬过滤（权限/状态是过滤条件，不是排序偏好）──
    memories.retain(|m| {
        !m.is_revoked
            && m.embedding_model == model
            && m.embedding_dim == dim
            && (q.include_archived || !m.is_archived)
            // v1.7 时间语义：过期的 situation 等瞬时记忆不再进入主召回，
            // 与 world_state 旁路的过期过滤二道共同堆绝「十天前的现在」
            && m.expires_at.map_or(true, |exp| exp > now)
    });

    // ── 4. 归档降权（只作用于归档行，且只在本次允许归档参与时）──
    // 批 2 起候选集只有一条来源（ann 四路并集，范围含归档），惩罚在此处**单次**施加，
    // 不再需要按候选策略分支隔离重复降权（0.3²）。
    if q.include_archived {
        for m in memories.iter_mut().filter(|m| m.is_archived) {
            apply_archive_penalty(m);
        }
    }

    // ── 5. 主体分区 scope（纯内存精确匹配，无 DB 访问、无失败路径）──
    recall::scope_to_subject(&mut memories, &subject);

    // ── 6. 类型收窄（只收窄候选集，不改打分与排序语义）──
    if let Some(ref want) = q.memory_type {
        let want = want.trim();
        if !want.is_empty() {
            memories.retain(|m| m.memory_type.as_str() == want);
        }
    }

    // ── 7. 五维打分 + MMR（算法不动）──
    //
    // ★ `superseded_decay`（2026-09-23 第二轮 · 登记项 ③）：被 supersede 的旧版在
    // **排序与 MMR 之前**按 `anima.confidence.supersededDecay`（默认 0.3）降权——
    // 修复前该键只被 `immune::effective_score` 的两个 **UI 列表**消费，
    // `recall.rs`/`retrieval.rs` 零引用 ⇒ 旧版以满权与新版同权竞争，"修订而非覆盖"
    // 这套设计在 AI 实际召回面上等于不存在。
    //
    // 参数在**调用点解析一次**后按值穿透纯函数（`ConfidenceConfig` 既有约定，同 `stream.rs:2465`）
    // ⇒ `recall.rs` 保持零配置依赖；权重/MMR 参数/`relevance > 0.05` 门槛一律不动（裁决 §10-7）。
    let superseded_decay = crate::anima::immune::ConfidenceConfig::resolve(app).superseded_decay;
    let items = recall::recall(
        &mut memories,
        &q_emb,
        current_mood,
        q.top_k,
        &subject,
        superseded_decay,
        // 强化乘子恒 1.0（性格调制边④随 persona 模块下线）
        1.0,
    );

    // ── 8. 副作用（统一执行；差异只能来自显式参数）──
    // 批次式心境日志（2026-09-21 修复）：逐条 perturb 立即生效，整批只落**一条**末态记录。
    // 毫秒墙钟是 anima_mood_log 主键（INSERT OR REPLACE），逐条 INSERT 会在同一毫秒内
    // 互撞 → 静默丢弃（实测 09-18 丢 16.7%）。详见 docs/mood_log主键冲突排查_20260921.md。
    let mut mood_log_entry: Option<MoodLogEntry> = None;
    for r in &items {
        // 归档（潜意识）记忆仅参与排序，惩罚只作用于内存副本：不持久化强化，
        // 避免降稳后的 stability 被写回 DB。
        if r.memory.is_archived {
            continue;
        }
        if let Err(e) = repository::update_after_recall(&guard, &r.memory) {
            crate::emit_log(app, "warn", "Anima", &format!("回忆强化持久化失败: {e}"));
        }
        // ann 索引同步：last_accessed 已更新 → 同步近因兜底分支（修复前 B 不做，索引漂移）
        ctx.ann.write().add(
            &r.memory.id,
            &r.memory.embedding,
            r.memory.importance,
            r.memory.created_at,
            r.memory.last_accessed,
            r.memory.is_archived,
        );
        mood_log_entry = Some(
            ctx.mood
                .perturb(r.memory.valence * 0.5, r.memory.arousal * 0.3),
        );
    }
    if let Some(entry) = &mood_log_entry {
        if let Err(e) = repository::insert_mood_log(&guard, entry) {
            crate::emit_log(app, "warn", "Anima", &format!("mood log 写入失败: {e}"));
        }
    }
    // Hebbian 联想边：排序后相邻结果两两建边（幅度固定 0.1；社交候选调制边⑤随 persona 模块下线）
    //
    // ⚠️ 只在**这一处**用此增量：`commands.rs` 写入时的 top-k 建边权重是 `sim*0.5`
    //   （相似度，不是"被想起"），语义不同。
    let assoc_delta = 0.1;
    //
    // ★ 归档跳过（2026-09-23 修复 D1/A-2）：**任一** pair 命中归档即整对跳过。
    // 这是本文件头部「批 3」契约（「唯一差异是打分阶段的降权与**不产生副作用**：
    // 不强化持久化、不回写索引、**不建联想边**、不记 mood」）与上方副作用循环里逐条
    // `is_archived { continue }` 的同一条契约——修复前本循环是唯一漏掉它的一处，
    // 后果是归档（潜意识）记忆**因被想起而积累联想边**，等于"不因被想起而变强"
    // 只兑现了三项。锚：`e2e::test_archived_recall_is_downweighted_and_side_effect_free`。
    for pair in items.windows(2) {
        if pair[0].memory.is_archived || pair[1].memory.is_archived {
            continue;
        }
        if let Err(e) = repository::upsert_association(
            &guard,
            &pair[0].memory.id,
            &pair[1].memory.id,
            assoc_delta,
        ) {
            crate::emit_log(app, "warn", "Anima", &format!("联想边写入失败: {e}"));
        }
    }

    // 星图激活扩散（三路一致：召回命中 → 高亮节点）
    graph::emit_graph_activation(
        app,
        items.iter().map(|r| r.memory.id.clone()).collect(),
        graph::GraphActivationKind::Recall,
    );

    // 收尾诊断日志（2026-09-23 D12/A-7）：**带上 `candidate_source`**，让该字段
    // 不再"写而不读"。只在降级时记——正常路径（`AnnIndex`）每次召回都打会把日志淹没
    // （回合自动召回每轮一条），且此时它与 `degraded` 互为印证（见 `RecallOutcome` 注释）。
    if let Some(ref d) = degraded {
        crate::emit_log(
            app,
            "warn",
            &format!("Anima|recall={}", q.source.as_str()),
            &format!("candidate_source={candidate_source:?} · {d}"),
        );
    }

    Ok(RecallOutcome {
        items,
        candidate_source,
        degraded,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 归档降权必须同时作用于 base_stability —— 只改 stability 时
    /// `soul::retention`（以 base 为基准）对排序不生效，是既有踩坑点。
    #[test]
    fn test_archive_penalty_touches_base_stability() {
        let mut m = crate::anima::model::Memory {
            id: "m1".into(),
            content: "潜意识".into(),
            memory_type: crate::anima::model::MemoryType::Episodic,
            embedding: vec![0.5f32; 256],
            embedding_dim: 256,
            embedding_model: "hash".into(),
            valence: 0.0,
            arousal: 0.3,
            stability: 2.0,
            importance: 0.8,
            access_count: 0,
            created_at: 0,
            last_accessed: 0,
            source: "test".into(),
            tags: vec![],
            is_archived: true,
            base_stability: Some(2.0),
            fatigue_at_write: 0.0,
            fact_kind: "experienced".into(),
            confidence: 0.5,
            provenance: "[]".into(),
            supersedes_id: None,
            revision: 1,
            is_revoked: false,
            subject: "owner".into(),
            relation_id: None,
            expires_at: None,
        };
        apply_archive_penalty(&mut m);
        assert!((m.stability - 0.6).abs() < 1e-6, "stability ×0.3");
        assert!(
            (m.base_stability.unwrap() - 0.6).abs() < 1e-6,
            "base_stability 必须同步降权，否则 retention 不受影响"
        );
        assert!((m.importance - 0.4).abs() < 1e-6, "importance ×0.5");
    }

    /// RecallSource 只用于日志归属；其字符串表示是日志契约，改动需同步文档。
    #[test]
    fn test_recall_source_labels() {
        assert_eq!(RecallSource::UiCommand.as_str(), "ui_command");
        assert_eq!(RecallSource::TurnAuto.as_str(), "turn_auto");
        assert_eq!(RecallSource::AgentTool.as_str(), "agent_tool");
    }

    /// ★ 参数表契约（防再次分叉）：三条调用方的差异必须是**显式且有限**的。
    /// 任何人给某条路径悄悄加差异（例如让回合自动召回悄悄改 `include_archived`），此测试即红。
    #[test]
    fn test_query_constructors_keep_differences_explicit() {
        let cfg = RecallConfig::default();
        let ui = RecallQuery::for_ui_command(
            "q".into(),
            "owner".into(),
            Some(UI_DEFAULT_TOP_K),
            None,
            &cfg,
        );
        let tool =
            RecallQuery::for_agent_tool("q".into(), "owner".into(), Some(UI_DEFAULT_TOP_K), &cfg);
        let auto = RecallQuery::for_turn_auto("q".into(), "owner".into(), &cfg);

        // 归档语义：三路统一为"参与"（2026-09-23 批 3，用户拍板）——
        // 归档（潜意识）记忆对所有召回入口可见，差异只体现在**打分阶段的降权**。
        assert!(ui.include_archived, "界面查询须含归档");
        assert!(auto.include_archived, "回合自动召回须含归档");
        assert!(tool.include_archived, "memory 工具须含归档");

        // top_k：回合最少（对话注入预算紧）
        assert_eq!(auto.top_k, TURN_AUTO_TOP_K);
        assert!(auto.top_k < UI_DEFAULT_TOP_K);

        // 类型过滤只有 UI 命令支持
        assert!(ui.memory_type.is_none() && auto.memory_type.is_none());

        // 来源标签两两不同（日志/指标可区分）
        assert_ne!(ui.source, auto.source);
        assert_ne!(auto.source, tool.source);
        assert_ne!(ui.source, tool.source);
    }

    /// 批 2 契约：候选来源已统一（`CandidatePolicy` 类型本身已被删除）。
    /// UI 与工具在全部参数上等价 ⇒ 走同一份候选生成 + 打分逻辑 ⇒ 必然给出相同 id 序列。
    /// 若有人给某条路径重新引入"窗口式候选"或别的分叉，必须同时改这里与
    /// `test_query_constructors_keep_differences_explicit`，改动即显式可见。
    #[test]
    fn test_candidate_retrieval_is_uniform() {
        let cfg = RecallConfig::default();
        let ui = RecallQuery::for_ui_command(
            "q".into(),
            "owner".into(),
            Some(UI_DEFAULT_TOP_K),
            None,
            &cfg,
        );
        let tool =
            RecallQuery::for_agent_tool("q".into(), "owner".into(), Some(UI_DEFAULT_TOP_K), &cfg);
        assert_eq!(ui.top_k, tool.top_k, "同 top_k 下 UI 与工具应完全等价");
        assert_eq!(ui.include_archived, tool.include_archived);
        assert!(ui.memory_type.is_none() && tool.memory_type.is_none());
    }

    /// 批 3 契约：归档语义三路统一为"参与"。
    /// 与上一个测试的分工——那个锚定"三路参数等价"，这个锚定"归档语义不再分叉"。
    #[test]
    fn test_archived_semantics_uniform_across_entry_points() {
        let cfg = RecallConfig::default();
        let ui = RecallQuery::for_ui_command(
            "q".into(),
            "owner".into(),
            Some(UI_DEFAULT_TOP_K),
            None,
            &cfg,
        );
        let auto = RecallQuery::for_turn_auto("q".into(), "owner".into(), &cfg);
        let tool =
            RecallQuery::for_agent_tool("q".into(), "owner".into(), Some(UI_DEFAULT_TOP_K), &cfg);
        assert!(
            ui.include_archived && auto.include_archived && tool.include_archived,
            "三路必须统一参与归档（潜意识可被打捞）"
        );
        // 降权是唯一允许的归档差异——由 retrieve() 内部单次施加，不体现在参数表里
    }

    /// 批 4：`RecallConfig` 默认值必须与常量逐一对应。
    /// 防"改了常量忘了默认值"（或反之）——也是配置键「生效」三条件的第 ① 环
    /// （见 `docs/anima-design/配置键对照审计_20260922.md`）。
    #[test]
    fn test_recall_config_defaults_match_constants() {
        let d = RecallConfig::default();
        assert_eq!(d.ui_top_k, UI_DEFAULT_TOP_K);
        assert_eq!(d.turn_top_k, TURN_AUTO_TOP_K);
        assert_eq!(d.tool_max_top_k, TOOL_MAX_TOP_K);
        assert_eq!(d.turn_timeout_ms, TURN_AUTO_TIMEOUT_MS);
        assert!(d.include_archived, "批 3 拍板：归档默认参与");
        // 工具缺省必须 ≤ 上限，否则构造器的夹取会让缺省值失效
        assert!(
            TOOL_DEFAULT_TOP_K <= d.tool_max_top_k,
            "工具缺省 {TOOL_DEFAULT_TOP_K} 不得超过上限 {}",
            d.tool_max_top_k
        );
    }

    /// 批 4：构造器必须**真正消费** cfg（不是在签名里收下就完事）。
    /// 这是配置键「生效」三条件的第 ②③ 环——「字段有生产消费点」+「由调用点解析后穿透」。
    /// 历史上踩过「补了形参但函数体内部仍用 `Default()`」的坑（见审计文档 §0 判据第 3 条：
    /// `persona::aggregate` 13 个键全空转，测试照样全绿）。
    #[test]
    fn test_constructors_consume_recall_config() {
        // `tool_max_top_k: 50` —— 取一个**高于** ui/turn 的值，让本测试只检「cfg 被消费」；
        // 「超上限被夹」的断言见 `test_ui_command_top_k_is_capped`（三路统一上限）。
        let cfg = RecallConfig {
            ui_top_k: 11,
            turn_top_k: 7,
            tool_max_top_k: 50,
            include_archived: false,
            turn_timeout_ms: 1234,
        };
        let ui = RecallQuery::for_ui_command("q".into(), "o".into(), None, None, &cfg);
        assert_eq!(ui.top_k, 11, "未显式传 top_k → 必须取 cfg.ui_top_k");
        assert!(!ui.include_archived, "归档开关必须来自 cfg");

        let auto = RecallQuery::for_turn_auto("q".into(), "o".into(), &cfg);
        assert_eq!(auto.top_k, 7, "回合 top_k 必须来自 cfg.turn_top_k");

        // 工具：超上限被夹；未传时缺省值同样被夹到上限内
        let tight = RecallConfig {
            ui_top_k: 11,
            turn_top_k: 7,
            tool_max_top_k: 3,
            include_archived: false,
            turn_timeout_ms: 1234,
        };
        let tool_big = RecallQuery::for_agent_tool("q".into(), "o".into(), Some(999), &tight);
        assert_eq!(tool_big.top_k, 3, "limit 必须被夹到 cfg.tool_max_top_k");
        let tool_none = RecallQuery::for_agent_tool("q".into(), "o".into(), None, &tight);
        assert_eq!(tool_none.top_k, 3, "缺省值超上限时同样被夹");

        // UI 显式传参优先于 cfg 缺省
        let ui_explicit = RecallQuery::for_ui_command("q".into(), "o".into(), Some(2), None, &cfg);
        assert_eq!(ui_explicit.top_k, 2, "显式 top_k 优先于 cfg.ui_top_k");
    }

    /// ★ A-11 契约（2026-09-23 补编号）：**三路的 top_k 都必须被统一上限夹取**。
    ///
    /// 拦什么：修复前 `for_ui_command` 是 `top_k.unwrap_or(cfg.ui_top_k)` —— **无上限**
    /// （`for_turn_auto` 同理裸取 `cfg.turn_top_k`）。而三个入参来源全是**外部输入**：
    /// IPC 的 `top_k`、LLM 给 `memory` 的 `limit`、配置文件的 `anima.recall.*TopK`；
    /// `config.rs::get` 是纯字符串哈希查表、**零值域校验**。超大值的后果是二级的：
    /// ① `ann::candidate_ids` 按 `top_k × CANDIDATE_MULTIPLIER(16)` 预分配候选槽
    ///    （`1e6` → 1600 万；乘法本身在 debug 下还会溢出 panic）；
    /// ② 候选 id 全量进 `load_memories_by_ids` 的 `IN (?…)`，超 SQLite 变量上限即
    ///    「回退全表加载」。
    ///
    /// **变异验证**：把任一构造器的 `.min(cfg.tool_max_top_k)` 删掉 → 本测试即红。
    /// **硬约束**：默认值（`UI_DEFAULT_TOP_K=5` / `TURN_AUTO_TOP_K=3` / `TOOL_MAX_TOP_K=50`）
    /// 下行为逐位不变 —— 故这里同时断言「上限以下的值原样保留」。
    #[test]
    fn test_ui_command_top_k_is_capped() {
        let cfg = RecallConfig::default();

        // ① 默认值零变化
        let d = RecallQuery::for_ui_command("q".into(), "o".into(), None, None, &cfg);
        assert_eq!(d.top_k, UI_DEFAULT_TOP_K, "默认 UI top_k 必须仍是 5");
        let d_auto = RecallQuery::for_turn_auto("q".into(), "o".into(), &cfg);
        assert_eq!(d_auto.top_k, TURN_AUTO_TOP_K, "默认回合 top_k 必须仍是 3");

        // ② 上限以下的值原样保留（夹取只能是「截顶」，不能改小正常值）
        let small = RecallQuery::for_ui_command("q".into(), "o".into(), Some(3), None, &cfg);
        assert_eq!(small.top_k, 3, "上限以下的值必须原样保留");

        // ③ ★ 拦错断言：显式传超大值 → 夹到上限
        let big = RecallQuery::for_ui_command("q".into(), "o".into(), Some(1_000_000), None, &cfg);
        assert_eq!(
            big.top_k, TOOL_MAX_TOP_K,
            "UI 路显式 top_k 必须被夹到统一上限（防 top_k×16 预分配 + IN 占位符爆量）"
        );

        // ④ ★ 拦错断言：配置里的超大值同样被夹（配置文件也是外部输入）
        let huge = RecallConfig {
            ui_top_k: 1_000_000,
            turn_top_k: 1_000_000,
            ..RecallConfig::default()
        };
        let from_cfg = RecallQuery::for_ui_command("q".into(), "o".into(), None, None, &huge);
        assert_eq!(
            from_cfg.top_k, TOOL_MAX_TOP_K,
            "cfg.ui_top_k 超大时同样必须被夹"
        );
        let auto_huge = RecallQuery::for_turn_auto("q".into(), "o".into(), &huge);
        assert_eq!(
            auto_huge.top_k, TOOL_MAX_TOP_K,
            "cfg.turn_top_k 超大时同样必须被夹"
        );

        // ⑤ 上限本身必须守法：默认值不得被上限抬上去（否则夹取会变成行为变更）
        assert!(
            UI_DEFAULT_TOP_K <= TOOL_MAX_TOP_K,
            "UI 缺省 {UI_DEFAULT_TOP_K} 不得超过统一上限 {TOOL_MAX_TOP_K}"
        );
        assert!(
            TURN_AUTO_TOP_K <= TOOL_MAX_TOP_K,
            "回合缺省 {TURN_AUTO_TOP_K} 不得超过统一上限 {TOOL_MAX_TOP_K}"
        );
    }

    /// ★ 硬上限锚（2026-09-23 第二轮 · 登记项 ②「`toolMaxTopK` 自身无值域校验」）。
    ///
    /// 拦什么：`TOOL_MAX_TOP_K = 50` **只是缺省值**，而 `anima.recall.toolMaxTopK` 是
    /// **配置文件这个外部输入**（`config.rs::get` 零值域校验）。把它写成极大值时，
    /// 上一轮"三路统一上限"会**整条失效**：`ann::candidate_ids` 按 `top_k×16` 预分配
    /// 候选槽、候选 id 全量进 `load_memories_by_ids` 的 `IN (?…)`，越过 SQLite 变量
    /// 上限后整体退化为「回退全表加载」。本锚要求三路在配置被写坏时仍被**不可配置的
    /// 硬上限**截住。
    ///
    /// **变异验证**：把 `RecallConfig::top_k_ceiling()` 改回 `self.tool_max_top_k`
    /// （或把三个构造器的 `.min(cfg.top_k_ceiling())` 去掉）→ 本测试即红
    /// （`left: 1000000` vs `right: 200`）。
    #[test]
    fn test_tool_max_top_k_has_hard_ceiling() {
        assert!(
            TOOL_MAX_TOP_K <= TOOL_MAX_TOP_K_HARD_LIMIT,
            "缺省上限 {TOOL_MAX_TOP_K} 不得超过硬上限 {TOOL_MAX_TOP_K_HARD_LIMIT}"
        );
        assert!(
            TOOL_MAX_TOP_K_HARD_LIMIT < 1_000_000,
            "硬上限必须真的低于'荒谬值'，否则本锚无意义"
        );

        // ① 构造「配置文件被写成 1e6」的等价形态（`from_config` 产出的就是这些字段字面量）
        let broken = RecallConfig {
            ui_top_k: 1_000_000,
            turn_top_k: 1_000_000,
            tool_max_top_k: 1_000_000,
            ..RecallConfig::default()
        };
        let ui = RecallQuery::for_ui_command("q".into(), "o".into(), None, None, &broken);
        assert_eq!(ui.top_k, TOOL_MAX_TOP_K_HARD_LIMIT, "UI 路必须被硬上限截住");
        assert_ne!(ui.top_k, 1_000_000, "不得把配置里的荒谬值带进候选生成");
        let ui_explicit =
            RecallQuery::for_ui_command("q".into(), "o".into(), Some(usize::MAX), None, &broken);
        assert_eq!(
            ui_explicit.top_k, TOOL_MAX_TOP_K_HARD_LIMIT,
            "IPC 传 usize::MAX 同样必须被截住"
        );
        let auto = RecallQuery::for_turn_auto("q".into(), "o".into(), &broken);
        assert_eq!(
            auto.top_k, TOOL_MAX_TOP_K_HARD_LIMIT,
            "回合自动路必须被硬上限截住"
        );
        let tool = RecallQuery::for_agent_tool("q".into(), "o".into(), Some(usize::MAX), &broken);
        assert_eq!(
            tool.top_k, TOOL_MAX_TOP_K_HARD_LIMIT,
            "memory 工具路必须被硬上限截住"
        );

        // ② 下界：0 会让三路静默变哑（召回 0 条），夹到 1
        let zero = RecallConfig {
            tool_max_top_k: 0,
            ..RecallConfig::default()
        };
        assert_eq!(
            RecallQuery::for_turn_auto("q".into(), "o".into(), &zero).top_k,
            1,
            "上限为 0 必须夹到 1（否则三路静默返回空）"
        );

        // ③ 默认值与合法值**逐位不变**（硬上限只封极端值，不是行为变更）
        let d = RecallConfig::default();
        assert_eq!(d.tool_max_top_k, TOOL_MAX_TOP_K, "缺省值不得被硬上限改写");
        assert_eq!(
            RecallQuery::for_ui_command("q".into(), "o".into(), None, None, &d).top_k,
            UI_DEFAULT_TOP_K
        );
        assert_eq!(
            RecallQuery::for_turn_auto("q".into(), "o".into(), &d).top_k,
            TURN_AUTO_TOP_K
        );
        let generous = RecallConfig {
            tool_max_top_k: 120,
            ..RecallConfig::default()
        };
        assert_eq!(
            RecallQuery::for_ui_command("q".into(), "o".into(), Some(120), None, &generous).top_k,
            120,
            "硬上限以下的合法配置必须原样生效（夹取只能是截顶）"
        );
    }

    /// ★ 配置入口锚：`from_config` **自己**也要夹住越界值。
    ///
    /// 与上一条的分工：上一条走字面量构造，拦的是"构造器忘了经 `top_k_ceiling()`"；
    /// 本测试走真实 `ConfigManager`（`config.rs::get` 零值域校验的那条路），拦的是
    /// "`from_config` 忘了 `.clamp(...)`"。两条缺一，就有一半可以悄悄回归。
    ///
    /// **变异验证**：去掉 `from_config` 里的 `.clamp(1, TOOL_MAX_TOP_K_HARD_LIMIT)`
    /// → `cfg.tool_max_top_k` 变回 `1_000_000` ⇒ 本测试即红。
    /// 末段"合法值原样保留"的对照断言保证它不是"恒等于 200"的假绿。
    #[tokio::test]
    async fn test_tool_max_top_k_from_config_is_clamped() {
        let _store_lock = crate::config::test_store_lock();
        let app = tauri::test::mock_builder()
            .plugin(tauri_plugin_store::Builder::new().build())
            .build(crate::test_support::isolated_mock_context())
            .expect("mock app build failed");
        let handle = app.handle().clone();
        let cm = crate::config::ConfigManager::from_app(&handle).expect("from_app failed");

        // 现场：配置文件里的上限被写成荒谬值（`config.rs::get` 不做任何值域校验）
        cm.set("anima.recall.toolMaxTopK", 1_000_000u64)
            .expect("set toolMaxTopK");
        let cfg = RecallConfig::from_config(&cm);
        assert_eq!(
            cfg.tool_max_top_k, TOOL_MAX_TOP_K_HARD_LIMIT,
            "from_config 必须把越界配置夹进硬上限"
        );
        assert_eq!(
            RecallQuery::for_agent_tool("q".into(), "o".into(), Some(usize::MAX), &cfg).top_k,
            TOOL_MAX_TOP_K_HARD_LIMIT,
            "夹取后的上限必须真的流到三路构造器"
        );

        // 对照：合法值必须原样保留（防本测试变成"恒等于硬上限"的假绿）
        cm.set("anima.recall.toolMaxTopK", 120u64).expect("set 120");
        let cfg_ok = RecallConfig::from_config(&cm);
        assert_eq!(cfg_ok.tool_max_top_k, 120, "合法配置必须原样生效");
        assert_eq!(
            RecallQuery::for_agent_tool("q".into(), "o".into(), Some(usize::MAX), &cfg_ok).top_k,
            120
        );
    }
}
