//! L3 Agent 核心层 — Anima 记忆免疫
//! 职责: 矛盾检测(L1) / 置信度合并 / 版本链(supersedes) / 被遗忘权(erase/restore) / 注入标注
//! 规则: R3.4.1, R8.6.4
//! 设计规格: docs/anima-design/v1.6-v2.0.md

use std::sync::Arc;

use parking_lot::RwLock;
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use tauri::AppHandle;
use ts_rs::TS;

use crate::anima::ann::AnnIndex;
use crate::chat_index::escape_like;

// ── 类型定义 ──

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub enum FactKind {
    Experienced,
    Inferred,
    Reported,
}

impl FactKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Experienced => "experienced",
            Self::Inferred => "inferred",
            Self::Reported => "reported",
        }
    }
    pub fn zh(&self) -> &'static str {
        match self {
            Self::Experienced => "经历",
            Self::Inferred => "推断",
            Self::Reported => "转述",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct EraseFilter {
    pub subject: Option<String>,
    #[ts(type = "number")]
    pub before: Option<i64>,
    #[ts(type = "number")]
    pub after: Option<i64>,
    pub tags: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct MemoryVersion {
    pub id: String,
    pub content: String,
    pub fact_kind: String,
    pub confidence: f32,
    pub revision: i64,
    pub supersedes_id: Option<String>,
    pub is_revoked: bool,
    pub is_latest: bool,
    pub effective_weight: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ConflictTier {
    None,
    Candidate,
    Conflict,
}

/// L2 判定结果（`docs/记忆系统.md` §16.2 核心机制的 `{conflict, confidence}`）。
///
/// ⚠️ 反模式自查：`#[ts(export, rename_all="camelCase")]` **不影响 serde**，
/// 必须与 `#[serde(rename_all="camelCase")]` 成对——否则前端 IPC 反序列化会**整体失败**
/// （CLAUDE.md「反模式」已记该事故形态）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct ConflictVerdict {
    pub conflict: bool,
    pub confidence: f32,
}

/// L1 候选 —— L1（同步阻塞段）与 L2（异步段）之间的**唯一**数据通道。
///
/// 为什么把新侧内容/效价也带上：L2 的 `judge_conflict` 需要**两侧**文本才能判定，
/// 而 L1 已经在同一把连接锁内取到了新行信息；若不带，L2 就得再回查一次 DB。
/// 本结构**不出 IPC**（纯 core 内部值），故不加 serde/ts 派生。
#[derive(Debug, Clone, PartialEq)]
pub struct ConflictCandidate {
    pub new_id: String,
    pub new_content: String,
    pub new_valence: f32,
    pub old_id: String,
    pub old_revision: i64,
    pub old_content: String,
    pub old_valence: f32,
    /// 新旧 embedding 的余弦（L2 判定与日志都要用；也是"为什么选它"的证据）
    pub cosine: f32,
}

// ── 参数默认值 ──
const CONFIRM_WEIGHT: f32 = 0.3;
const DISCONFIRM_WEIGHT: f32 = 0.5;
const SUPERSEDED_DECAY: f32 = 0.3;
/// 单簇活跃版本上限（超出则归档最旧版）。
///
/// ⚠️ `docs/记忆系统.md` §16.6 把它写进了参数行（`MAX_ACTIVE_VERSIONS=3`），
/// 但**附录 C「配置键全表」里没有 `anima.confidence.maxActiveVersions`** —— 文档内部不一致
/// （§16.6 散文列 10 项，附录 C 只列 9 项）。本轮（2026-09-22）按「不凭散文发明配置键」
/// 的口径**保持常量、不配置化**；缺口已登记进 `docs/anima-design/配置键对照审计_20260922.md`。
const MAX_ACTIVE_VERSIONS: i32 = 3;
/// L2 矛盾判定候选上限 —— 一次写入最多比对这么多条近期活跃记忆。
///
/// `扩展规格` 的 perf_budget 第 4 条：「矛盾检测不能全扫：候选上限 200（复用
/// `load_recent_active` 谓词 + 模型过滤），L2 判定异步化，remember 先落库后校验」。
/// 10^5 条库上这是一次**有界** SELECT + ≤200 次余弦，与既有去重路径同量级。
/// ⚠️ 这个数字是**规格常量**（不是配置键），改它等于改性能预算，请同步审计文件。
pub const MAX_CONFLICT_CANDIDATES: usize = 200;
/// L2 判定的输出上限（规格：只输出一个二元组，64 token 绰绰有余）。
pub const JUDGE_MAX_TOKENS: u64 = 64;
/// L2 判定温度：判定任务要可复现，**不能**有创作自由度。
pub const JUDGE_TEMPERATURE: f32 = 0.0;
/// L2 判定专用 system 提示词。
///
/// **为什么必须与梦境提示词分开**：`HttpLlmCaller` 原先把梦境整理者的 system 写死在
/// `complete()` 里。若矛盾判定复用它，模型会按梦境 schema 回 `{"insight": ...}`，
/// `parse_conflict_verdict` 必然失败 → L2 **每次都降级**，表现为「她从没判出过矛盾」——
/// 一个静默失效的功能，比报错更难查。故 W2-d 把 system 提为字段，两条路径各用各的。
pub const CONFLICT_JUDGE_SYSTEM: &str =
    "你是记忆一致性判定器。只输出 JSON，不要输出任何其他文字：\n\
{\"conflict\": true, \"confidence\": 0.0}\n\
\n\
规则：\n\
- conflict：两条记忆是否对**同一件事**给出不相容的断言。\n\
- **不算**矛盾：措辞/语气差异、时间推进带来的正常补充、主题相关但不冲突、一条是另一条的子集。\n\
- **算**矛盾：同一属性的取值互斥（喜欢/不喜欢）、同一事实的真假相反（在/不在）。\n\
- confidence：你对判断的把握 0~1。拿不准就给低置信度，不要猜。";
const NEGATION_WORDS: &[&str] = &["不", "没", "别", "拒绝", "再", "停止", "never", "no", "not"];
const VALENCE_FLIP: f32 = 0.6;
const MIN_CONFIDENCE: f32 = 0.05;
const MAX_CONFIDENCE: f32 = 0.95;
const INFERRED_MIN_CONF: f32 = 0.6;
/// L2 判定置信度门槛默认值（`anima.conflict.llmConfidence`，规格 `LLM_CONFIRM_CONF=0.8`）
const LLM_CONFIRM_CONF: f32 = 0.8;

/// 置信度 / 矛盾检测 / 注入筛选的可配参数（2026-09-22 接线，依据《记忆系统.md》
/// 附录 C「配置键全表」）。**默认值 == 改造前的硬编码常量**（行为零变化）：
/// - `anima.confidence.confirmWeight` 0.3 · `disconfirmWeight` 0.5 · `supersededDecay` 0.3
/// - `anima.conflict.valenceFlip` 0.6 · `anima.conflict.negationWords`（JSON 词表，可扩展）
/// - `anima.inject.inferredMinConf` 0.6
/// 由调用方解析一次后按 `&ConfidenceConfig` 穿透纯函数（避免在每个纯函数里取 ConfigManager，
/// 也避免 recall 等热路径重复反序列化）；无 ConfigManager 时走 `Default`。
#[derive(Debug, Clone, PartialEq)]
pub struct ConfidenceConfig {
    pub confirm_weight: f32,
    pub disconfirm_weight: f32,
    pub superseded_decay: f32,
    pub valence_flip: f32,
    pub negation_words: Vec<String>,
    pub inferred_min_conf: f32,
    /// `anima.conflict.llmJudge` —— L2（LLM 判定）总开关。
    ///
    /// ⚠️ **默认 `false`，这是对文档字面值（`记忆系统.md` §16.6 / `扩展规格` 的 v1.6/v2.0「config_keys」节写 `true`）
    /// 的显式偏离，2026-09-22 经项目所有者授权的裁决确认**。三条理由：
    /// ① 写入路径上多一条**不可取消的 LLM 出站**会违反规则 4 的「后台任务可取消」与关机 3s join 承诺；
    /// ② 一次误判就让"错的那条"成为 latest（满权 1.0）、正确旧版降到 0.3 —— 错误信念胜出；
    /// ③ 项目既有灰度先例（SessionLoop L1/L2 以 `sessionLoop.enabled` 默认休眠上线）。
    /// 文档 §16.9 / 规格 pitfalls **自己写明「`llmJudge` 可关」**，默认关在该设计的语义信封之内。
    /// 关闭时 L1 候选**只记日志、不动数据**（§16.2 明文）。
    pub llm_judge: bool,
    /// `anima.conflict.llmConfidence` —— L2 判定置信度门槛（`conflict && conf >= 此值` 才修订）。
    pub llm_confidence: f32,
    /// `anima.conflict.minCosine` —— L1 候选的余弦下限。
    ///
    /// `None` = **未配置**，由调用点按当前 embedding 模型查表
    /// （`resolve_min_cosine` → `embedder::thresholds_with_cfg(model, ov).dedup`）。
    /// **不取文档字面 0.85**：`扩展规格` 的「跨版本冲突（conflicts）」第 1 条是明文禁令
    /// 「所有余弦阈值入 config（按当前模型查表），v1.2/v1.6 读同一来源；语义模型 0.92 /
    /// hash 0.85 统一单值（v1.1 与 v1.6 规格曾给两个值，**禁止各自写死**）」。
    /// 默认模型是 hash（查表恰为 0.85，与文档字面值逐位相等）；切到 bge-small-zh 才变 0.92，
    /// 而这正是"统一单值"要求的。范式抄自 `DreamConfig.novelty_threshold: Option<f32>`。
    pub min_cosine: Option<f32>,
}

impl Default for ConfidenceConfig {
    fn default() -> Self {
        Self {
            confirm_weight: CONFIRM_WEIGHT,
            disconfirm_weight: DISCONFIRM_WEIGHT,
            superseded_decay: SUPERSEDED_DECAY,
            valence_flip: VALENCE_FLIP,
            negation_words: NEGATION_WORDS.iter().map(|s| s.to_string()).collect(),
            inferred_min_conf: INFERRED_MIN_CONF,
            llm_judge: false,
            llm_confidence: LLM_CONFIRM_CONF,
            min_cosine: None,
        }
    }
}

impl ConfidenceConfig {
    /// 单处真相源：配置键 → 字段映射只在这里。浮点键按 `f64` 读取再收窄
    /// （与已下线的梦境配置 `get_f64` 同口径——store 里数值统一是 f64）。
    pub fn from_config<R: tauri::Runtime>(cm: &crate::config::ConfigManager<R>) -> Self {
        let d = Self::default();
        let gf = |key: &str, dv: f32| cm.get::<f64>(key).map(|v| v as f32).unwrap_or(dv);
        Self {
            confirm_weight: gf("anima.confidence.confirmWeight", d.confirm_weight),
            disconfirm_weight: gf("anima.confidence.disconfirmWeight", d.disconfirm_weight),
            superseded_decay: gf("anima.confidence.supersededDecay", d.superseded_decay),
            valence_flip: gf("anima.conflict.valenceFlip", d.valence_flip),
            // 键值形如 JSON 数组（["不","没",...]）；形态不符时回落内置词表
            negation_words: cm
                .get::<Vec<String>>("anima.conflict.negationWords")
                .unwrap_or(d.negation_words),
            inferred_min_conf: gf("anima.inject.inferredMinConf", d.inferred_min_conf),
            // L2 灰度开关：**缺失即 false**（未配置 = 不启用，见字段文档）
            llm_judge: cm.get::<bool>("anima.conflict.llmJudge").unwrap_or(false),
            llm_confidence: gf("anima.conflict.llmConfidence", d.llm_confidence),
            // `None` = 未配置 → 调用点按当前模型查表（**不写死 0.85**，见字段文档）
            min_cosine: cm.get::<f64>("anima.conflict.minCosine").map(|v| v as f32),
        }
    }

    /// 从 AppHandle 解析（无 ConfigManager 时兜底默认值，不 panic、不报错）。
    pub fn resolve<R: tauri::Runtime>(app: &AppHandle<R>) -> Self {
        use tauri::Manager;
        app.try_state::<crate::config::ConfigManager<R>>()
            .map(|cm| Self::from_config(&cm))
            .unwrap_or_default()
    }
}

/// 解析 L1 候选的余弦下限：`anima.conflict.minCosine` 未配置时**按当前 embedding 模型查表**。
///
/// 单处真相源在 `embedder::thresholds_with_cfg`（v1.2 新颖度闸门也读它）——
/// 这里只做 `Option` 的落地，不改写任何数值。抽成函数是为了让"未配置 → 查表"
/// 这条口径可被单测钉住（`test_min_cosine_default_follows_embedding_table`）。
pub fn resolve_min_cosine(
    cfg: &ConfidenceConfig,
    model: &str,
    ov: &crate::anima::embedder::ThresholdOverrides,
) -> f32 {
    cfg.min_cosine
        .unwrap_or_else(|| crate::anima::embedder::thresholds_with_cfg(model, ov).dedup)
}

/// 否定极性归一化：否定词计数为奇数 → 否定断言，偶数 → 肯定断言。
fn polarity(text: &str, negation_words: &[String]) -> bool {
    let lower = text.to_lowercase();
    let count: usize = negation_words
        .iter()
        .map(|w| lower.matches(&w.to_lowercase()).count())
        .sum();
    count % 2 == 1
}

/// L1 本地矛盾检测：只标记，不落库。
/// new.embedding 和 old.embedding 已计算 cosine；cosine < min_cosine → 不相关。
/// 单边极性相反 + |valence 差| ≥ valence_flip → Candidate。
pub fn detect_conflict(
    new_content: &str,
    old_content: &str,
    new_valence: f32,
    old_valence: f32,
    cosine: f32,
    min_cosine: f32,
    cfg: &ConfidenceConfig,
) -> ConflictTier {
    if cosine < min_cosine {
        return ConflictTier::None;
    }
    let new_pol = polarity(new_content, &cfg.negation_words);
    let old_pol = polarity(old_content, &cfg.negation_words);
    if new_pol != old_pol && (new_valence - old_valence).abs() >= cfg.valence_flip {
        ConflictTier::Candidate
    } else {
        ConflictTier::None
    }
}

/// L2 LLM 判定：把两条"谈同一件事但断言相反"的记忆交给模型裁决。
///
/// **签名偏离文档**（`记忆系统.md` §16.4 写 `judge_conflict(app, new, old)`）：
/// 改为**注入 `&dyn LlmCaller`** 而非 `AppHandle`。理由是这直接决定了两件事能不能做到：
/// ① 可测 —— `MockLlmCaller`（`llm_caller.rs`）能注进来，否则 L2 只能靠真实 provider 冒烟；
/// ② 可取消 —— 调用点先 `tokio::spawn` 再在检查点比对 `CancelToken`，`AppHandle` 由调用点解析一次即可。
/// （`扩展规格` 的「规则违背（rule_violations）」第 6 条要求「L2 判定挂统一 cancellation token」。）
///
/// `temperature = 0.0` / `max_tokens = 64`（[`JUDGE_TEMPERATURE`] / [`JUDGE_MAX_TOKENS`]）写死在本函数里：
/// 判定是**可复现性优先**的任务，不能让调用方顺手传个创作参数进来。
///
/// 返回 `Err(LlmCallError)` 表示「本轮判定不可用」——调用点必须**降级为不动数据**
/// （对齐 `扩展规格` 的「规则违背（rule_violations）」第 5 条「降级全部 emit_log + 状态事件双写」），绝不当作「判为无矛盾」。
pub async fn judge_conflict(
    caller: &dyn crate::anima::llm_caller::LlmCaller,
    new_content: &str,
    old_content: &str,
    new_valence: f32,
    old_valence: f32,
    cfg: &ConfidenceConfig,
) -> Result<ConflictVerdict, crate::anima::llm_caller::LlmCallError> {
    let prompt = build_judge_prompt(new_content, old_content, new_valence, old_valence, cfg);
    let resp = caller
        .complete(&prompt, JUDGE_MAX_TOKENS, JUDGE_TEMPERATURE)
        .await?;
    parse_conflict_verdict(&resp.text).ok_or_else(|| crate::anima::llm_caller::LlmCallError {
        timed_out: false,
        message: format!(
            "矛盾判定响应不是合法 JSON: {}",
            resp.text.chars().take(200).collect::<String>()
        ),
    })
}

/// L2 用户提示词。效价只作为**弱信号**给出（词表/LLM 标注都可能错），并显式声明"以语义为准"，
/// 避免模型被一个错误效价带偏。
fn build_judge_prompt(
    new_content: &str,
    old_content: &str,
    new_valence: f32,
    old_valence: f32,
    cfg: &ConfidenceConfig,
) -> String {
    format!(
        "旧记忆：{old_content}\n新记忆：{new_content}\n\
         （本地弱信号：新效价 {new_valence:+.2}，旧效价 {old_valence:+.2}，\
         触发阈值差 {}。信号仅供参考，**以语义判断为准**。）\n\
         只输出 JSON：{{\"conflict\": true|false, \"confidence\": 0.0~1.0}}",
        cfg.valence_flip
    )
}

/// 解析 L2 响应 —— 容忍 ```json 围栏（模型习惯），**不接受**任何非 JSON 文本。
/// 单独抽出来是为了能不开 LLM 就钉住"围栏/非法输入"两个边界。
pub fn parse_conflict_verdict(raw: &str) -> Option<ConflictVerdict> {
    let mut s = raw.trim().to_string();
    if let Some(rest) = s
        .strip_prefix("```json\n")
        .or_else(|| s.strip_prefix("```json"))
    {
        s = rest.to_string();
    } else if let Some(rest) = s.strip_prefix("```\n").or_else(|| s.strip_prefix("```")) {
        s = rest.to_string();
    }
    if let Some(rest) = s.strip_suffix("\n```").or_else(|| s.strip_suffix("```")) {
        s = rest.to_string();
    }
    let v: serde_json::Value = serde_json::from_str(s.trim()).ok()?;
    let conflict = v.get("conflict")?.as_bool()?;
    let confidence = v.get("confidence")?.as_f64()? as f32;
    Some(ConflictVerdict {
        conflict,
        confidence: confidence.clamp(0.0, 1.0),
    })
}

/// L1 候选挑选（同步、零 LLM）：取近期活跃记忆 → 逐条算余弦 → 命中 L1 者按余弦降序 → **只取 top-1**。
///
/// 三条设计约束（都能在规格里找到出处）：
/// - **上限 [`MAX_CONFLICT_CANDIDATES`]（200）**：`扩展规格` perf_budget 第 4 条禁止全表扫描；
///   走 [`crate::anima::repository::load_recent_active_model`]（`is_archived=0 AND is_revoked=0
///   AND embedding_model=? ORDER BY last_accessed DESC LIMIT ?`），与既有去重同族谓词。
/// - **`min_cosine` 由调用点解析**（[`resolve_min_cosine`]）——本函数**不读 ConfigManager**，
///   与 `ConfidenceConfig` 的既有约定一致（`immune.rs` 全是纯函数 + 显式配置入参）。
/// - **只取 top-1**：L2 每次写入最多判定 1 条，是最保守的选择（`Q2`/`Q4`）。
///   多候选会带来"一次写入修订多条"的连锁后果，而 L2 误判的代价是把错误信念抬成 latest。
pub fn pick_conflict_candidates(
    conn: &Connection,
    new_id: &str,
    new_embedding: &[f32],
    new_content: &str,
    new_valence: f32,
    model: &str,
    min_cosine: f32,
    cfg: &ConfidenceConfig,
) -> Result<Vec<ConflictCandidate>, rusqlite::Error> {
    let recent =
        crate::anima::repository::load_recent_active_model(conn, model, MAX_CONFLICT_CANDIDATES)?;
    let mut hits: Vec<ConflictCandidate> = recent
        .into_iter()
        // 自己不能当自己的旧版（同批次先插的 fact 也在候选池里）
        .filter(|m| m.id != new_id)
        .filter_map(|m| {
            let cosine = crate::anima::embedder::cosine(new_embedding, &m.embedding);
            if cosine < min_cosine {
                return None;
            }
            if detect_conflict(
                new_content,
                &m.content,
                new_valence,
                m.valence,
                cosine,
                min_cosine,
                cfg,
            ) != ConflictTier::Candidate
            {
                return None;
            }
            Some(ConflictCandidate {
                new_id: new_id.to_string(),
                new_content: new_content.to_string(),
                new_valence,
                old_id: m.id,
                old_revision: m.revision,
                old_content: m.content,
                old_valence: m.valence,
                cosine,
            })
        })
        .collect();
    // 余弦降序：最像的那条优先（`f32` 不实现 Ord，用 total_cmp）
    hits.sort_by(|a, b| b.cosine.total_cmp(&a.cosine));
    hits.truncate(1);
    Ok(hits)
}

/// ⭐ 置信度合并：确认加得慢，证伪减得快（波普尔）
pub fn merge_confidence(c: f32, confirm: bool, cfg: &ConfidenceConfig) -> f32 {
    let delta = if confirm {
        cfg.confirm_weight * (1.0 - c)
    } else {
        -cfg.disconfirm_weight * c
    };
    (c + delta).clamp(MIN_CONFIDENCE, MAX_CONFIDENCE)
}

/// ⭐ 幻觉隔离：低置信推断不进 prompt。
/// 标注格式：`（{memory_type}·{fact_kind.zh()}·置信度{c:.1}）`。
pub fn inject_mark(
    memory_type: &str,
    fact_kind: FactKind,
    confidence: f32,
    cfg: &ConfidenceConfig,
) -> Option<String> {
    if fact_kind == FactKind::Inferred && confidence < cfg.inferred_min_conf {
        return None;
    }
    Some(format!(
        "（{}·{}·置信度{:.1}）",
        memory_type,
        fact_kind.zh(),
        confidence
    ))
}

/// 这条记忆能否作为**背景知识注入 prompt**。
///
/// ★ **这是"记忆不是操作日志"与"被唤醒必留痕"之间那道闸的实际落点。**
///   此前 `inject_mark` 虽然表达了同样的意图，却是**死代码**（全库零生产调用点），
///   而真实注入路径（`ai_chat/stream.rs` 拼 `- {content}（{feeling}）`）**没有任何过滤**
///   ——于是"记下来了但不该被当成背景知识"这件事在代码里并不存在。本函数把它接上，
///   并且**返回 bool 而不是格式化字符串**：调用方要的是"筛掉"，不是"加个标注"
///   （加了标注仍会把痕迹喂进上下文，等于没做）。
///
/// 两条判据，方向都取"宁可少注入"：
///   ① `tags` 含 `trace` —— 感知关怀的**痕量**档（她判断"不必特别记"的那些）。
///      落库是为了让"被唤醒过"可审计、可被 `memory_erase(tags=["care"])` 一键清，
///      但它属于**操作日志**性质，不是她的人格记忆。
///   ② `fact_kind == inferred` 且 `confidence < INFERRED_MIN_CONF(0.6)` —— 她**推断**
///      出来且自己也不确定的东西。把它当事实注入，会让一次猜测在下一轮变成
///      "她记得的事实"，再下一轮变成前提——幻觉就是这样固化的。
///
/// 与 `inject_mark` 的关系：判据 ② 完全一致（同一常量、同一取向）；本函数多了判据 ①。
/// `inject_mark` 保留未删（它表达的是"给已通过筛选的记忆加标注"，
/// 与"筛选"是两件事，将来若要在 prompt 里标注置信度会用到）。
pub fn is_prompt_injectable(
    fact_kind: &str,
    confidence: f32,
    tags: &[String],
    cfg: &ConfidenceConfig,
) -> bool {
    if tags.iter().any(|t| t == "trace") {
        return false;
    }
    !(fact_kind == FactKind::Inferred.as_str() && confidence < cfg.inferred_min_conf)
}

/// 判据同 [`is_prompt_injectable`]；配置由调用点解析后传入
/// （`ConfidenceConfig::resolve(app)`）。
///
/// 2026-09-22：此前本函数内部写死 `&ConfidenceConfig::default()`，于是
/// `anima.inject.inferredMinConf` 虽可读却永远拿不到用户值（"结构体建好、调用点读 Default"
/// 的隐性空转）。现由唯一生产调用方 `ai_chat/stream.rs::prepare_turn_context` 解析后传入。
pub fn memory_injectable(m: &crate::anima::model::Memory, cfg: &ConfidenceConfig) -> bool {
    is_prompt_injectable(&m.fact_kind, m.confidence, &m.tags, cfg)
}

/// 有效得分：被 superseded → ×superseded_decay；is_revoked → 0。
pub fn effective_score(is_revoked: bool, is_latest: bool, cfg: &ConfidenceConfig) -> f32 {
    if is_revoked {
        0.0
    } else if is_latest {
        1.0
    } else {
        cfg.superseded_decay
    }
}

/// 判断是否最新版（无活跃行 supersede 它）。
pub fn is_latest(conn: &Connection, id: &str) -> Result<bool, rusqlite::Error> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM anima_memories
         WHERE supersedes_id = ?1 AND is_revoked = 0",
        rusqlite::params![id],
        |r| r.get(0),
    )?;
    Ok(n == 0)
}

/// 修订落地：新记忆 supersedes_id = 旧 id；revision = 旧 revision + 1。
///
/// **"先落库后校验"的落点**（W2-f/Q4）：新记忆以 `supersedes_id=NULL / revision=1`
/// 由现有 `insert` 正常写入，校验通过后由本函数把**这一行自己**改掉。
/// 这样 LLM 往返失败最多是"没修订"，**绝不会让记忆丢失**（若改成"先判定再 insert"，
/// 写入延迟从 ms 级变成秒级，且判定失败即丢记忆——违反数据完整性优先级）。
/// 旧行**完全不碰**（不删、不 revoke），只在 [`effective_score`] 里按 `superseded_decay=0.3` 降权。
///
/// ⚠️ 限定（2026-09-23 补，原文只说"降权"容易读成"召回里也降权"）：[`effective_score`]
/// **只被 UI 列表侧消费**（`list_revoked_memories` / 版本链查询），语义召回链
/// （`recall.rs` / `retrieval.rs`）**不消费它** ⇒ 旧版记忆在召回打分里仍是**满权**，
/// 与新版同权竞争。该不该在召回侧降权无法证明（设计文档原始验收条款未要求），
/// 裁决判 ③ 证据不足、不动实现（§10-11）。
///
/// **事务化（2026-09-22）**：此前 3 条语句裸露在自动提交模式下。修订是"审计必须与写入
/// 同时成立"的操作（文档把 `anima_audit_log` 当作用户主权凭证），半途失败会留下
/// "改了版本链却没审计"的行——查不到是谁、何时改的，与"可回溯"的设计前提相反。
/// 故包进 `BEGIN IMMEDIATE … COMMIT`；失败由 `Transaction` 的 Drop 回滚并**上抛原始错误**。
/// 用 `IMMEDIATE` 而非默认 `DEFERRED`：修订紧跟一次写入，立刻要写锁，DEFERRED 的
/// "读→升级写锁"两步在并发下会撞 `SQLITE_BUSY` 而回滚整个修订。
///
/// **本函数不发事件**（同步 `&Connection` 上下文无法可靠 `emit`）：事件由 async 调用点
/// 在 `Ok` 之后发 `EVENT_ANIMA_MEMORY_REVISED`。这是刻意与文档 `:2557` 的
/// `insert + audit + emit` 描述**不同**的落地方式（见 §16.4 代码段），已在审计文件登记。
///
/// `ann`：归档发生时需要同步的向量索引（见下方 2026-12-02 修复说明）。调用点若没有
/// `AnimaState.ann`（测试 / mock 场景）传 `None` 即可——DB 侧归档照常生效，只是索引侧
/// 的候选生成粗过滤会暂时陈旧；权威判定始终在调用侧回查后的 hard filter，不会泄漏。
pub fn apply_revision(
    conn: &Connection,
    new_id: &str,
    old_id: &str,
    old_revision: i64,
    now: i64,
    ann: Option<&Arc<RwLock<AnnIndex>>>,
) -> Result<(), rusqlite::Error> {
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    // old_revision 乐观并发：旧版本须仍存在且 revision 未变，否则失败回滚（不是「假成功」）。
    let changed = tx.execute(
        "UPDATE anima_memories SET supersedes_id = ?1, revision = ?2 WHERE id = ?3
           AND EXISTS (SELECT 1 FROM anima_memories WHERE id = ?1 AND revision = ?4)",
        rusqlite::params![old_id, old_revision + 1, new_id, old_revision],
    )?;
    (changed == 1)
        .then_some(())
        .ok_or(rusqlite::Error::StatementChangedRows(changed))?;
    // audit
    tx.execute(
        "INSERT INTO anima_audit_log (op, memory_id, detail, ts) VALUES ('revise', ?1, ?2, ?3)",
        rusqlite::params![new_id, format!("supersedes {}", old_id), now],
    )?;
    // 超出活跃版本上限→归档最旧（⚠️ COUNT 的 `?1` 须复用同一实参，传三个会 `InvalidParameterCount`）
    // ✅ 2026-12-02 修复「单簇活跃版本上限不可达」（2026-09-22 登记的缺口）：
    // 旧谓词只覆盖「自己 + 直接父节点 + 与父节点同父的兄弟」，线性版本链上恒等于 2，
    // `active > 3` 永假。本次把"一簇"的语义定为**整条修订链**——从 `new_id` 顺着
    // `supersedes_id` 回溯到根（递归 CTE），统计链上仍活跃（未撤销、未归档）的版本数。
    // 选这个语义而不是"同 subject + 同语义簇"：`supersedes_id` 本身就是一条显式的
    // 线性链，是数据模型里唯一无歧义的"簇"边界；语义簇需要额外的相似度阈值判定，
    // 属另一个决策，不在本次修复范围内。
    let active: i64 = tx.query_row(
        "WITH RECURSIVE chain(id) AS (
            SELECT ?1
            UNION
            SELECT m.supersedes_id FROM anima_memories m
            JOIN chain c ON m.id = c.id
            WHERE m.supersedes_id IS NOT NULL
         )
         SELECT COUNT(*) FROM anima_memories
         WHERE id IN (SELECT id FROM chain) AND is_revoked = 0 AND is_archived = 0",
        rusqlite::params![new_id],
        |r| r.get(0),
    )?;
    let mut archived_id: Option<String> = None;
    if active > MAX_ACTIVE_VERSIONS as i64 {
        // 归档候选同样**限定在同一条链内**（原 SELECT 没有 chain 过滤，是在全表范围
        // 按 revision 升序找最旧的"任意链上的任意版本"——会误伤与本次修订完全无关的
        // 其它记忆簇，是与上面"恒为 2"同一处代码里的第二个语义坑，一并修）。
        let candidate: Option<String> = tx
            .query_row(
                "WITH RECURSIVE chain(id) AS (
                    SELECT ?1
                    UNION
                    SELECT m.supersedes_id FROM anima_memories m
                    JOIN chain c ON m.id = c.id
                    WHERE m.supersedes_id IS NOT NULL
                 )
                 SELECT id FROM anima_memories
                 WHERE id IN (SELECT id FROM chain) AND is_revoked = 0 AND is_archived = 0
                 ORDER BY revision ASC LIMIT 1",
                rusqlite::params![new_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(id) = candidate {
            tx.execute(
                "UPDATE anima_memories SET is_archived = 1 WHERE id = ?1",
                rusqlite::params![id],
            )?;
            archived_id = Some(id);
        }
    }
    tx.commit()?;
    // ann 索引同步必须在 commit **之后**：commit 前若 audit 写入失败，整笔事务（含
    // 上面的归档 UPDATE）都会回滚，提前同步 ann 会导致索引说"已归档"而 DB 说"没有"。
    // 参照 dreamer 归档路径：DB 已落地后再 `ann.set_archived(id, true)`。
    if let Some(id) = &archived_id {
        if let Some(a) = ann {
            a.write().set_archived(id, true);
        }
    }
    Ok(())
}

/// 构建 erase filter 的 WHERE 子句与参数（与 erase_memories 共用，避免重复）。
fn build_erase_where(filter: &EraseFilter) -> (String, Vec<Box<dyn rusqlite::types::ToSql>>) {
    let mut sql = String::from("WHERE is_revoked = 0");
    let mut params: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
    if let Some(ref subject) = filter.subject {
        sql.push_str(" AND subject = ?");
        params.push(Box::new(subject.clone()));
    }
    if let Some(before) = filter.before {
        sql.push_str(" AND created_at < ?");
        params.push(Box::new(before));
    }
    if let Some(after) = filter.after {
        sql.push_str(" AND created_at > ?");
        params.push(Box::new(after));
    }
    if let Some(ref tags) = filter.tags {
        for tag in tags {
            sql.push_str(" AND tags LIKE '%' || ? || '%' ESCAPE '\\'");
            params.push(Box::new(escape_like(tag)));
        }
    }
    (sql, params)
}

/// 查询将被擦除的记忆 id+content（在 UPDATE 之前调用，供事件推送）。
pub fn query_revoked_candidates(
    conn: &Connection,
    filter: &EraseFilter,
) -> Result<Vec<(String, String)>, rusqlite::Error> {
    let (where_clause, params) = build_erase_where(filter);
    let sql = format!("SELECT id, content FROM anima_memories {}", where_clause);
    let mut stmt = conn.prepare(&sql)?;
    let rows: Vec<(String, String)> = stmt
        .query_map(
            rusqlite::params_from_iter(params.iter().map(|p| p.as_ref())),
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?
        .filter_map(|r| r.ok())
        .collect();
    Ok(rows)
}

/// 被遗忘权：软撤销（is_revoked=1）+ audit。
pub fn erase_memories(
    conn: &Connection,
    filter: &EraseFilter,
    erased_by: &str,
    now: i64,
) -> Result<usize, rusqlite::Error> {
    let (where_clause, params) = build_erase_where(filter);
    let sql = format!("UPDATE anima_memories SET is_revoked = 1 {}", where_clause);

    let affected = conn.execute(
        &sql,
        rusqlite::params_from_iter(params.iter().map(|p| p.as_ref())),
    )?;

    // audit
    conn.execute(
        "INSERT INTO anima_audit_log (op, detail, ts) VALUES ('erase', ?1, ?2)",
        rusqlite::params![format!("{} rows by {}", affected, erased_by), now],
    )?;

    Ok(affected)
}

/// 查询已撤销记忆列表（v1.6 — 供前端 refresh 跨会话恢复列表）。
pub fn list_revoked_memories(
    conn: &Connection,
    // 2026-09-22：配置由调用点解析传入（此前写死 Default ⇒ supersededDecay 在此路径不生效）
    cfg: &ConfidenceConfig,
) -> Result<Vec<MemoryVersion>, rusqlite::Error> {
    let mut stmt = conn.prepare(
        "SELECT id, content, fact_kind, confidence, revision, supersedes_id, is_revoked
         FROM anima_memories WHERE is_revoked = 1
         ORDER BY created_at DESC LIMIT 200",
    )?;
    let rows: Vec<MemoryVersion> = stmt
        .query_map([], |r| {
            let mem_id: String = r.get(0)?;
            let is_latest_v = is_latest(conn, &mem_id).unwrap_or(true);
            let is_revoked_v: bool = r.get(6)?;
            Ok(MemoryVersion {
                id: mem_id,
                content: r.get(1)?,
                fact_kind: r.get(2)?,
                confidence: r.get(3)?,
                revision: r.get(4)?,
                supersedes_id: r.get(5)?,
                is_revoked: is_revoked_v,
                is_latest: is_latest_v,
                effective_weight: effective_score(is_revoked_v, is_latest_v, cfg),
            })
        })?
        .filter_map(|r| r.ok())
        .collect();
    Ok(rows)
}

/// 恢复被撤销的记忆。
pub fn restore_memory(conn: &Connection, id: &str, now: i64) -> Result<(), rusqlite::Error> {
    conn.execute(
        "UPDATE anima_memories SET is_revoked = 0 WHERE id = ?1",
        rusqlite::params![id],
    )?;
    conn.execute(
        "INSERT INTO anima_audit_log (op, memory_id, detail, ts) VALUES ('restore', ?1, 'restored', ?2)",
        rusqlite::params![id, now],
    )?;
    Ok(())
}

/// 版本链查询（沿 supersedes_id 双向展开）。2026-12-04：原递归 CTE 在 SQLite 里报 `circular reference`
/// （从没有测试），改用 `memory_book::chain_ids`（Rust 侧 BFS）取链上 id。配置由调用点解析传入。
pub fn memory_history(
    conn: &Connection,
    id: &str,
    cfg: &ConfidenceConfig,
) -> Result<Vec<MemoryVersion>, rusqlite::Error> {
    let mut rows = Vec::new();
    for mem_id in crate::anima::memory_book::chain_ids(conn, id)? {
        let row = conn
            .query_row(
                "SELECT content, fact_kind, confidence, revision, supersedes_id, is_revoked
                 FROM anima_memories WHERE id = ?1",
                rusqlite::params![mem_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .optional()?;
        let Some((content, fact_kind, confidence, revision, supersedes_id, is_revoked)) = row
        else {
            continue;
        };
        let is_latest_v = is_latest(conn, &mem_id).unwrap_or(true);
        rows.push(MemoryVersion {
            id: mem_id,
            content,
            fact_kind,
            confidence,
            revision,
            supersedes_id,
            is_revoked,
            is_latest: is_latest_v,
            effective_weight: effective_score(is_revoked, is_latest_v, cfg),
        });
    }
    rows.sort_by_key(|v| v.revision);
    Ok(rows)
}

/// 审计日志清理（情绪心跳经 `lifecycle::retention_sweep` 每 30 分钟调用）。
pub fn audit_cleanup(
    conn: &Connection,
    keep_days: i64,
    now: i64,
) -> Result<usize, rusqlite::Error> {
    let cutoff = now - keep_days * 86400;
    conn.execute(
        "DELETE FROM anima_audit_log WHERE ts < ?1",
        rusqlite::params![cutoff],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_polarity_single_negation() {
        let cfg = ConfidenceConfig::default();
        assert!(polarity("我不喜欢猫", &cfg.negation_words));
        assert!(!polarity("我喜欢猫", &cfg.negation_words));
    }

    #[test]
    fn test_polarity_double_negation() {
        let cfg = ConfidenceConfig::default();
        // "不是不喜欢" → 2个否定词 → 偶数 → 肯定
        assert!(!polarity("不是不喜欢猫", &cfg.negation_words));
    }

    #[test]
    fn test_merge_confidence_confirm_chain() {
        let cfg = ConfidenceConfig::default();
        let c1 = merge_confidence(0.5, true, &cfg);
        assert!(c1 > 0.5 && c1 < 0.7);
        let c2 = merge_confidence(c1, true, &cfg);
        let c3 = merge_confidence(c2, true, &cfg);
        assert!(c3 >= 0.8, "3次确认应 ≥ 0.8, got {}", c3);
        assert!(c3 <= MAX_CONFIDENCE);
    }

    #[test]
    fn test_merge_confidence_disconfirm() {
        let cfg = ConfidenceConfig::default();
        let c = merge_confidence(0.5, false, &cfg);
        assert!(c < 0.3, "1次证伪应 < 0.3, got {}", c);
        assert!(c >= MIN_CONFIDENCE);
    }

    #[test]
    fn test_merge_confidence_clamped() {
        let cfg = ConfidenceConfig::default();
        // 极低值 confirm 仍受 clamp 保护
        let c = merge_confidence(0.02, true, &cfg);
        assert!((MIN_CONFIDENCE..=MAX_CONFIDENCE).contains(&c));
        // 0.96 disconfirm → 0.96 - 0.5*0.96 = 0.48
        assert!(merge_confidence(0.96, false, &cfg) < 0.5);
        // 极低值 disconfirm 被 clamp 到 MIN
        assert!(merge_confidence(0.05, false, &cfg) >= MIN_CONFIDENCE);
    }

    #[test]
    fn test_detect_conflict_no_relation() {
        let cfg = ConfidenceConfig::default();
        let tier = detect_conflict("我喜欢猫", "今天天气不错", 0.8, 0.0, 0.3, 0.75, &cfg);
        assert_eq!(tier, ConflictTier::None);
    }

    #[test]
    fn test_detect_conflict_valence_flip() {
        let cfg = ConfidenceConfig::default();
        // "不喜欢猫" has negation "不" → polarity=true
        // "我喜欢猫" no negation → polarity=false
        // polarities differ + |(-0.8) - 0.8| = 1.6 >= 0.6 → Candidate
        let tier = detect_conflict("我不喜欢猫", "我喜欢猫", -0.8, 0.8, 0.9, 0.75, &cfg);
        assert_eq!(tier, ConflictTier::Candidate);
    }

    #[test]
    fn test_detect_conflict_no_polarity_flip() {
        let cfg = ConfidenceConfig::default();
        // 同向极性 + 高 valence 差 → 不是矛盾（可能是语气差异）
        let tier = detect_conflict("我有点喜欢猫", "我很喜欢猫", 0.3, 0.9, 0.9, 0.75, &cfg);
        assert_eq!(tier, ConflictTier::None);
    }

    #[test]
    fn test_effective_score() {
        let cfg = ConfidenceConfig::default();
        assert!((effective_score(false, true, &cfg) - 1.0).abs() < 1e-6);
        assert!((effective_score(false, false, &cfg) - SUPERSEDED_DECAY).abs() < 1e-6);
        assert!((effective_score(true, true, &cfg) - 0.0).abs() < 1e-6);
    }

    /// **「记忆不是操作日志」的锚（PR-10）**：带 `trace` tag 的记忆一律不可注入。
    /// 这些是感知关怀的痕量档——落库可审计、可一键清，但不得当人格背景喂给模型。
    #[test]
    fn test_trace_tag_is_never_injectable() {
        let cfg = ConfidenceConfig::default();
        let tags = vec![
            "care".to_string(),
            "trace".to_string(),
            "late_night".to_string(),
        ];
        // 即便它是"经历"且高置信，也必须被 trace 判据拦下
        assert!(!is_prompt_injectable("experienced", 0.9, &tags, &cfg));
        // 去掉 trace 后同一字段立刻可注入（证明拦下的是 trace 而不是别的）
        let without: Vec<String> = tags.iter().filter(|t| *t != "trace").cloned().collect();
        assert!(is_prompt_injectable("experienced", 0.9, &without, &cfg));
    }

    /// 低置信的**推断**不进注入（与 `inject_mark` 同一常量、同一取向）：
    /// 把猜测当事实注入，会让它在下一轮变成"她记得的事"——幻觉就是这样固化的。
    #[test]
    fn test_low_confidence_inferred_is_not_injectable() {
        let cfg = ConfidenceConfig::default();
        let no_tags: Vec<String> = Vec::new();
        assert!(!is_prompt_injectable("inferred", 0.59, &no_tags, &cfg));
        // 边界含等于：confidence == INFERRED_MIN_CONF(0.6) 应当**可以**注入
        assert!(is_prompt_injectable("inferred", 0.6, &no_tags, &cfg));
        assert!(is_prompt_injectable("inferred", 0.95, &no_tags, &cfg));
        // "经历"与"转述"不受置信度影响（它们不是她的推断）
        assert!(is_prompt_injectable("experienced", 0.1, &no_tags, &cfg));
        assert!(is_prompt_injectable("reported", 0.1, &no_tags, &cfg));
    }

    /// 与 `inject_mark` 的一致性：同一输入下"加标注"与"可注入"必须同真同假
    /// （两者判据不同会让"标注说不可信、注入却照做"这种自相矛盾出现）
    #[test]
    fn test_injectable_agrees_with_inject_mark_on_inferred() {
        let cfg = ConfidenceConfig::default();
        let no_tags: Vec<String> = Vec::new();
        for c in [0.0_f32, 0.3, 0.59, 0.6, 0.8, 1.0] {
            let marked = inject_mark("semantic", FactKind::Inferred, c, &cfg).is_some();
            let injectable = is_prompt_injectable("inferred", c, &no_tags, &cfg);
            assert_eq!(marked, injectable, "confidence={c} 时两者必须一致");
        }
    }

    #[test]
    fn test_inject_mark_filters_low_confidence() {
        let cfg = ConfidenceConfig::default();
        assert!(inject_mark("semantic", FactKind::Inferred, 0.5, &cfg).is_none());
        assert!(inject_mark("semantic", FactKind::Inferred, 0.7, &cfg).is_some());
        assert!(inject_mark("episodic", FactKind::Experienced, 0.1, &cfg).is_some());
    }

    #[test]
    fn test_inject_mark_format() {
        let cfg = ConfidenceConfig::default();
        // 输出格式：`（{memory_type}·{fact_kind.zh()}·置信度{c:.1}）`
        let mark = inject_mark("semantic", FactKind::Inferred, 0.7, &cfg).unwrap();
        assert_eq!(mark, "（semantic·推断·置信度0.7）");
        let mark = inject_mark("episodic", FactKind::Experienced, 0.4, &cfg).unwrap();
        assert_eq!(mark, "（episodic·经历·置信度0.4）");
        let mark = inject_mark("dream", FactKind::Reported, 0.65, &cfg).unwrap();
        assert_eq!(mark, "（dream·转述·置信度0.6）");
    }

    /// 回归锚：ConfidenceConfig 默认值必须 == 改造前的硬编码常量（行为零变化）。
    #[test]
    fn test_confidence_config_default_equals_hardcoded() {
        let cfg = ConfidenceConfig::default();
        assert!((cfg.confirm_weight - CONFIRM_WEIGHT).abs() < 1e-6);
        assert!((cfg.disconfirm_weight - DISCONFIRM_WEIGHT).abs() < 1e-6);
        assert!((cfg.superseded_decay - SUPERSEDED_DECAY).abs() < 1e-6);
        assert!((cfg.valence_flip - VALENCE_FLIP).abs() < 1e-6);
        assert_eq!(
            cfg.negation_words,
            NEGATION_WORDS
                .iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>()
        );
        assert!((cfg.inferred_min_conf - INFERRED_MIN_CONF).abs() < 1e-6);
    }

    #[test]
    fn test_escape_like_wildcards() {
        assert_eq!(escape_like("plain"), "plain");
        assert_eq!(escape_like("100%"), "100\\%");
        assert_eq!(escape_like("a_b"), "a\\_b");
        assert_eq!(escape_like("a\\b"), "a\\\\b");
        assert_eq!(escape_like("%_\\"), "\\%\\_\\\\");
    }

    // ── erase / restore 数据驱动（v1.6 记忆免疫 v8 schema）──

    fn setup_erase_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS anima_memories (
                id TEXT PRIMARY KEY, content TEXT NOT NULL, memory_type TEXT NOT NULL DEFAULT 'episodic',
                embedding BLOB NOT NULL, valence REAL NOT NULL DEFAULT 0.0, arousal REAL NOT NULL DEFAULT 0.3,
                stability REAL NOT NULL DEFAULT 1.0, importance REAL NOT NULL DEFAULT 0.5,
                access_count INTEGER NOT NULL DEFAULT 0, created_at INTEGER NOT NULL,
                last_accessed INTEGER NOT NULL, source TEXT NOT NULL DEFAULT 'user',
                tags TEXT NOT NULL DEFAULT '[]', is_archived INTEGER NOT NULL DEFAULT 0,
                embedding_dim INTEGER NOT NULL DEFAULT 256, embedding_model TEXT NOT NULL DEFAULT 'hash',
                base_stability REAL, fatigue_at_write REAL NOT NULL DEFAULT 0.0,
                fact_kind TEXT NOT NULL DEFAULT 'experienced', confidence REAL NOT NULL DEFAULT 0.5,
                provenance TEXT NOT NULL DEFAULT '[]', supersedes_id TEXT,
                revision INTEGER NOT NULL DEFAULT 1, is_revoked INTEGER NOT NULL DEFAULT 0,
                subject TEXT NOT NULL DEFAULT 'owner', relation_id TEXT
            );
            CREATE TABLE IF NOT EXISTS anima_audit_log (
                id INTEGER PRIMARY KEY AUTOINCREMENT, op TEXT NOT NULL, memory_id TEXT,
                subject TEXT, detail TEXT NOT NULL, ts INTEGER NOT NULL
            );
            ",
        )
        .unwrap();
        // 5 条不同 subject / created_at / tags 的记忆
        let rows: [(&str, &str, i64, &str); 5] = [
            ("m1", "qq:A", 100, r#"["日常"]"#),
            ("m2", "qq:A", 200, r#"["敏感"]"#),
            ("m3", "qq:B", 300, r#"["敏感","重要"]"#),
            ("m4", "owner", 400, r#"["日常"]"#),
            ("m5", "qq:B", 500, r#"["工作"]"#),
        ];
        for (id, subject, created_at, tags) in rows {
            conn.execute(
                "INSERT INTO anima_memories
                    (id, content, memory_type, embedding, valence, arousal, stability, importance,
                     access_count, created_at, last_accessed, source, tags, is_archived, subject)
                 VALUES (?1, 'content', 'episodic', x'0000', 0.1, 0.3, 1.0, 0.5, 0, ?2, ?2, 'user', ?3, 0, ?4)",
                rusqlite::params![id, created_at, tags, subject],
            )
            .unwrap();
        }
        conn
    }

    fn revoked_count(conn: &Connection) -> i32 {
        conn.query_row(
            "SELECT COUNT(*) FROM anima_memories WHERE is_revoked = 1",
            [],
            |r| r.get(0),
        )
        .unwrap()
    }

    #[test]
    fn test_erase_empty_filter_erases_all() {
        let conn = setup_erase_db();
        let filter = EraseFilter {
            subject: None,
            before: None,
            after: None,
            tags: None,
        };
        let n = erase_memories(&conn, &filter, "tester", 1000).unwrap();
        assert_eq!(n, 5);
        assert_eq!(revoked_count(&conn), 5);
    }

    #[test]
    fn test_erase_by_subject() {
        let conn = setup_erase_db();
        let filter = EraseFilter {
            subject: Some("qq:A".to_string()),
            before: None,
            after: None,
            tags: None,
        };
        let n = erase_memories(&conn, &filter, "tester", 1000).unwrap();
        assert_eq!(n, 2, "subject='qq:A' 应只擦那 2 条");
        assert_eq!(revoked_count(&conn), 2);
        let m1: i32 = conn
            .query_row(
                "SELECT is_revoked FROM anima_memories WHERE id='m1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(m1, 1);
        let m3: i32 = conn
            .query_row(
                "SELECT is_revoked FROM anima_memories WHERE id='m3'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(m3, 0, "subject='qq:B' 的记忆不应被擦除");
    }

    #[test]
    fn test_erase_by_time_window() {
        let conn = setup_erase_db();
        let filter = EraseFilter {
            subject: None,
            before: Some(450),
            after: Some(150),
            tags: None,
        };
        let n = erase_memories(&conn, &filter, "tester", 1000).unwrap();
        // created_at > 150 AND < 450 → m2(200), m3(300), m4(400)
        assert_eq!(n, 3, "时间窗内应擦 3 条");
        assert_eq!(revoked_count(&conn), 3);
        let m1: i32 = conn
            .query_row(
                "SELECT is_revoked FROM anima_memories WHERE id='m1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(m1, 0, "created_at=100 在窗口外（before=150 之前）");
        let m5: i32 = conn
            .query_row(
                "SELECT is_revoked FROM anima_memories WHERE id='m5'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(m5, 0, "created_at=500 在窗口外（after=450 之后）");
    }

    #[test]
    fn test_erase_by_tags() {
        let conn = setup_erase_db();
        let filter = EraseFilter {
            subject: None,
            before: None,
            after: None,
            tags: Some(vec!["敏感".to_string()]),
        };
        let n = erase_memories(&conn, &filter, "tester", 1000).unwrap();
        // tags LIKE '%敏感%' → m2, m3
        assert_eq!(n, 2, "tags 含「敏感」应擦 2 条");
        assert_eq!(revoked_count(&conn), 2);
        let m2: i32 = conn
            .query_row(
                "SELECT is_revoked FROM anima_memories WHERE id='m2'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(m2, 1);
        let m4: i32 = conn
            .query_row(
                "SELECT is_revoked FROM anima_memories WHERE id='m4'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(m4, 0, "tags 不含「敏感」的记忆不应被擦除");
    }

    #[test]
    fn test_restore_memory() {
        let conn = setup_erase_db();
        let filter = EraseFilter {
            subject: Some("qq:A".to_string()),
            before: None,
            after: None,
            tags: None,
        };
        erase_memories(&conn, &filter, "tester", 1000).unwrap();
        assert_eq!(revoked_count(&conn), 2);
        restore_memory(&conn, "m1", 1001).unwrap();
        let m1: i32 = conn
            .query_row(
                "SELECT is_revoked FROM anima_memories WHERE id='m1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(m1, 0, "restore 后 m1 应恢复 is_revoked=0");
        let m2: i32 = conn
            .query_row(
                "SELECT is_revoked FROM anima_memories WHERE id='m2'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(m2, 1, "未 restore 的 m2 应保持 is_revoked=1");
        assert_eq!(revoked_count(&conn), 1);
    }

    // ── v1.6 矛盾→修订链路（2026-09-22 L1+L2 灰度落地）──

    use crate::anima::embedder::ThresholdOverrides;
    use crate::anima::model::Memory;

    /// 真实 schema + 真实 embedding 的测试库（`setup_erase_db` 的 `x'0000'` 占位向量
    /// 与 `embedding_dim=256` 不符，`from_blob_len` 会返回零向量——那样余弦恒 0，
    /// 测不出候选挑选，故这里走 `db::init_tables` + `repository::insert` 的正规路径）。
    fn setup_conflict_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        crate::anima::db::init_tables(&conn).unwrap();
        conn
    }

    fn conflict_mem(id: &str, content: &str, valence: f32, last_accessed: i64) -> Memory {
        use crate::anima::embedder::{Embedder, HashEmbedder};
        let embedding = HashEmbedder.embed(content);
        Memory {
            id: id.into(),
            content: content.into(),
            memory_type: crate::anima::model::MemoryType::Episodic,
            embedding,
            embedding_dim: 256,
            embedding_model: "hash".into(),
            valence,
            arousal: 0.3,
            stability: 1.0,
            importance: 0.5,
            access_count: 0,
            created_at: last_accessed,
            last_accessed,
            source: "test".into(),
            tags: vec![],
            is_archived: false,
            base_stability: Some(1.0),
            fatigue_at_write: 0.0,
            fact_kind: "inferred".into(),
            confidence: 0.5,
            provenance: "[]".into(),
            supersedes_id: None,
            revision: 1,
            is_revoked: false,
            subject: "owner".into(),
            relation_id: None,
            expires_at: None,
        }
    }

    /// 一条"几乎相同但断言相反"的记忆对：余弦远高于 0.85，极性相反，|效价差| = 1.4。
    /// 用长句而不是「我喜欢猫」/「我讨厌猫」——hash 空间是 char 2/3-gram 随机符号哈希，
    /// 短句换个词就没有共同 gram（余弦≈0），**测出来的会是"余弦门把它拦了"而不是 L1 判据**。
    const CONFLICT_OLD: &str = "用户喜欢猫，家里养了两只英短，已经三年了，很粘人";
    const CONFLICT_NEW: &str = "用户不喜欢猫，家里养了两只英短，已经三年了，很粘人";

    /// **灰度默认值锚**：`llmJudge` 默认必须是 `false`。
    /// 变异验证：把它改回 `true` → 本用例与 `test_llm_judge_off_*` 一起变红。
    #[test]
    fn test_confidence_config_default_llm_judge_off() {
        let cfg = ConfidenceConfig::default();
        assert!(
            !cfg.llm_judge,
            "anima.conflict.llmJudge 默认必须为 false（灰度；文档字面 true 的显式偏离）"
        );
        assert!((cfg.llm_confidence - LLM_CONFIRM_CONF).abs() < 1e-6);
        assert!((cfg.llm_confidence - 0.8).abs() < 1e-6);
        assert!(
            cfg.min_cosine.is_none(),
            "min_cosine 未配置必须是 None（跟随 embedding 查表），不得写死 0.85"
        );
    }

    /// **Q3 回归锚**：`minCosine` 未配置 → 跟随 `anima.embedding.threshold_dedup` 按模型查表。
    /// ⚠️ 键名是**扁平 snake**（`embedder.rs::ThresholdOverrides::from_config`）；
    /// 曾经写作 `anima.embedding.thresholds.dedup`（嵌套）属注释说谎——`config.rs` 的键查找
    /// **零归一化**，照那个名字配置 = 静默失效（无日志无报错）。2026-09-23 D10/A-5 更正。
    /// hash 0.85（与文档字面值逐位相等）· bge-small-zh 0.92。
    /// 变异验证：把 `resolve_min_cosine` 的 `unwrap_or_else(查表)` 换成 `unwrap_or(0.85)`
    /// → bge 分支必须变红（这正是 `扩展规格` 的「跨版本冲突（conflicts）」第 1 条禁止的"各自写死"）。
    #[test]
    fn test_min_cosine_default_follows_embedding_table() {
        let cfg = ConfidenceConfig::default();
        let ov = ThresholdOverrides::default();
        assert!((resolve_min_cosine(&cfg, "hash", &ov) - 0.85).abs() < 1e-6);
        assert!((resolve_min_cosine(&cfg, "bge-small-zh", &ov) - 0.92).abs() < 1e-6);
        // 显式配置优先于查表（两个模型下都生效）
        let configured = ConfidenceConfig {
            min_cosine: Some(0.5),
            ..ConfidenceConfig::default()
        };
        assert!((resolve_min_cosine(&configured, "hash", &ov) - 0.5).abs() < 1e-6);
        assert!((resolve_min_cosine(&configured, "bge-small-zh", &ov) - 0.5).abs() < 1e-6);
        // 用户显式覆盖 `anima.embedding.threshold_dedup` 时，未配置的 minCosine 也跟随
        let ov2 = ThresholdOverrides {
            dedup: Some(0.77),
            ..ThresholdOverrides::default()
        };
        assert!((resolve_min_cosine(&cfg, "hash", &ov2) - 0.77).abs() < 1e-6);
    }

    #[test]
    fn test_parse_conflict_verdict_variants() {
        // 裸 JSON
        let v = parse_conflict_verdict(r#"{"conflict":true,"confidence":0.9}"#).unwrap();
        assert!(v.conflict);
        assert!((v.confidence - 0.9).abs() < 1e-6);
        // ```json 围栏（模型习惯）
        let v = parse_conflict_verdict("```json\n{\"conflict\":false,\"confidence\":0.1}\n```")
            .unwrap();
        assert!(!v.conflict);
        // 越界置信度被 clamp
        let v = parse_conflict_verdict(r#"{"conflict":true,"confidence":9.0}"#).unwrap();
        assert!((v.confidence - 1.0).abs() < 1e-6);
        // 缺字段 / 非 JSON / 类型不符 → None（调用点据此降级为不动数据）
        assert!(parse_conflict_verdict(r#"{"confidence":0.9}"#).is_none());
        assert!(parse_conflict_verdict(r#"{"conflict":"yes","confidence":0.9}"#).is_none());
        assert!(parse_conflict_verdict("我觉得不冲突").is_none());
    }

    /// `judge_conflict` 必须把 0.0 / 64 传给调用器（判定任务不允许有创作自由度）。
    #[tokio::test]
    async fn test_judge_conflict_passes_deterministic_params() {
        use crate::anima::llm_caller::{LlmResponse, MockLlmCaller};
        let mock = MockLlmCaller::new(vec![Ok(LlmResponse {
            text: r#"{"conflict":true,"confidence":0.9}"#.into(),
            tokens_in: 1,
            tokens_out: 1,
        })]);
        let cfg = ConfidenceConfig::default();
        let v = judge_conflict(&mock, CONFLICT_NEW, CONFLICT_OLD, -0.5, 0.9, &cfg)
            .await
            .unwrap();
        assert!(v.conflict);
        assert_eq!(mock.call_count(), 1);
        assert_eq!(JUDGE_MAX_TOKENS, 64);
        assert!((JUDGE_TEMPERATURE - 0.0).abs() < 1e-6);
        // 非法 JSON → Err（不是"判为无矛盾"）
        let bad = MockLlmCaller::new(vec![Ok(LlmResponse {
            text: "不是 JSON".into(),
            tokens_in: 1,
            tokens_out: 1,
        })]);
        assert!(
            judge_conflict(&bad, CONFLICT_NEW, CONFLICT_OLD, -0.5, 0.9, &cfg)
                .await
                .is_err()
        );
    }

    /// **候选上限 200 + top-1（验收 #5）**。
    ///
    /// 两阶段证明"LIMIT 200 真的在起作用"，而不是"反正没找到"：
    /// 阶段 A —— 矛盾行 `last_accessed` 最新 → 在窗口内 → 恰好 1 个候选（同时钉住 top-1 截断）；
    /// 阶段 B —— 把它改成最旧 → 落到 200 之外 → **0 个候选**（证明它在窗口外，不是判据不成立）。
    /// 变异验证：把 `MAX_CONFLICT_CANDIDATES` 改成 1000 → 阶段 B 变红。
    #[test]
    fn test_pick_conflict_candidates_limit_200_and_top1() {
        let conn = setup_conflict_db();
        let cfg = ConfidenceConfig::default();
        let min_cosine = resolve_min_cosine(&cfg, "hash", &ThresholdOverrides::default());
        let now = 1_000_000i64;

        // 目标矛盾行：last_accessed 最新（阶段 A 在窗口内）
        let old = conflict_mem("old-target", CONFLICT_OLD, 0.9, now + 10_000);
        crate::anima::repository::insert(&conn, &old).unwrap();
        // 299 条无关行：content 与新旧都无关；valence 取成与新侧相同 → 效价差 0，
        // 即便余弦门被人为放开也不会被判成 Candidate（把测试钉在"窗口大小"这一件事上）
        for i in 0..299 {
            let m = conflict_mem(
                &format!("noise-{i}"),
                &format!("数据库索引性能优化与查询计划缓存第{i}版"),
                -0.5,
                now - i as i64,
            );
            crate::anima::repository::insert(&conn, &m).unwrap();
        }
        // 新行（本批刚写入的那条）
        let new = conflict_mem("new-1", CONFLICT_NEW, -0.5, now + 20_000);
        crate::anima::repository::insert(&conn, &new).unwrap();

        // 先确认这对文本在 hash 空间真的过得了余弦门（否则下面的断言毫无意义）
        let cos = crate::anima::embedder::cosine(&new.embedding, &old.embedding);
        assert!(
            cos >= min_cosine,
            "前置条件：L2 候选对必须过余弦门（cos={cos:.4} min={min_cosine:.4}）"
        );

        let hits = pick_conflict_candidates(
            &conn,
            &new.id,
            &new.embedding,
            &new.content,
            new.valence,
            "hash",
            min_cosine,
            &cfg,
        )
        .unwrap();
        assert_eq!(hits.len(), 1, "top-1：一次写入最多产出 1 个 L2 候选");
        assert_eq!(hits[0].old_id, "old-target");
        assert_eq!(hits[0].old_revision, 1);
        assert!(hits[0].new_id == "new-1");
        assert!((hits[0].cosine - cos).abs() < 1e-6);

        // 阶段 B：把矛盾行压到最旧 → 落在 LIMIT 200 之外
        conn.execute(
            "UPDATE anima_memories SET last_accessed = ?1 WHERE id = 'old-target'",
            rusqlite::params![now - 1_000_000],
        )
        .unwrap();
        let hits = pick_conflict_candidates(
            &conn,
            &new.id,
            &new.embedding,
            &new.content,
            new.valence,
            "hash",
            min_cosine,
            &cfg,
        )
        .unwrap();
        assert!(
            hits.is_empty(),
            "LIMIT 200 之外的矛盾行不得进入候选池（拿到 {} 个）",
            hits.len()
        );
    }

    /// **独立复核（2026-09-22，验证 agent 新增）**：候选池必须按 `embedding_model` 收口。
    ///
    /// 为什么加这条：既有 `test_pick_conflict_candidates_limit_200_and_top1` 只钉住
    /// 「LIMIT 200 + top-1」，**从未证明 `WHERE embedding_model = ?1` 谓词在起作用**——
    /// 它的候选池里只有一种模型的行，把该谓词整个删掉它照样全绿。而跨模型的向量不在同一
    /// 语义空间里，余弦**没有意义**（会是纯噪声，且**恰好**更近时会把无关记忆判成矛盾候选）。
    ///
    /// 构造：同一条「强相似 + 极性相反」的记忆以两个模型各落一行（content/embedding 完全相同，
    /// 只有 `embedding_model` 不同）→ 断言只有请求模型那一行进候选池。
    /// 变异验证：删掉 `load_recent_active_model` 的 `AND embedding_model = ?1` →
    /// `hits[0].old_id` 会变成 `old-foreign`（它 `last_accessed` 更新，是降序首条）→ 本用例变红。
    #[test]
    fn test_pick_conflict_candidates_scoped_to_requested_embedding_model() {
        let conn = setup_conflict_db();
        let cfg = ConfidenceConfig::default();
        let min_cosine = resolve_min_cosine(&cfg, "hash", &ThresholdOverrides::default());
        let now = 2_000_000i64;

        let mut foreign = conflict_mem("old-foreign", CONFLICT_OLD, 0.9, now + 10_000);
        foreign.embedding_model = "bge-small-zh".into();
        crate::anima::repository::insert(&conn, &foreign).unwrap();
        let native = conflict_mem("old-native", CONFLICT_OLD, 0.9, now + 5_000);
        crate::anima::repository::insert(&conn, &native).unwrap();
        let new = conflict_mem("new-1", CONFLICT_NEW, -0.5, now + 20_000);
        // 前置条件：这一对文本在 hash 空间确实过得了余弦门（否则"0 候选"是余弦门造成的假象）
        assert!(
            crate::anima::embedder::cosine(&new.embedding, &native.embedding) >= min_cosine,
            "前置条件不成立：CONFLICT_NEW/CONFLICT_OLD 在 hash 空间没过余弦门"
        );
        crate::anima::repository::insert(&conn, &new).unwrap();

        let hits = pick_conflict_candidates(
            &conn,
            &new.id,
            &new.embedding,
            &new.content,
            new.valence,
            "hash",
            min_cosine,
            &cfg,
        )
        .unwrap();
        assert_eq!(
            hits.len(),
            1,
            "跨模型行必须被排除（候选池只含本次查询的模型）"
        );
        assert_eq!(
            hits[0].old_id, "old-native",
            "只剩 hash 模型那条——拿到 old-foreign 说明 embedding_model 谓词已失效"
        );
    }

    /// **长版本链上 `apply_revision` 不得出错，且必须正确归档最旧版**（覆盖第 3/4 条语句的执行面）。
    ///
    /// 为什么加这条：`apply_revision` 的第 3 条语句（COUNT）此前**从未被执行过**
    /// （零调用方零测试），而它恰恰藏着一个真 bug：`?1` 出现三次、实参传了三个，
    /// rusqlite 直接报 `InvalidParameterCount(2, 1)`（详见该处注释）。也就是说
    /// "从未执行的代码"里躺着"一跑就炸"。本用例把 5 代链走通，保证这两条语句
    /// 在后续改动中仍处于**有测试覆盖**的执行面上。
    ///
    /// 2026-12-02 按"一簇=整条修订链"定义语义并修好归档不可达的缺陷后，本用例从
    /// "只断言不出错"升级为**断言归档结果**：5 代链超过 `MAX_ACTIVE_VERSIONS(3)`，
    /// 应归档链上 revision 最低的 v1，v2–v5 仍用活跃（不把缺陷重新钉成契约）。
    #[test]
    fn test_apply_revision_long_chain_does_not_error() {
        let conn = setup_conflict_db();
        // 造一条 5 代版本链：v1 ← v2 ← v3 ← v4 ← v5（revision 1..5）
        for i in 1..=5i64 {
            let id = format!("v{i}");
            let mut m = conflict_mem(
                &id,
                &format!("用户喜欢猫，家里养了两只英短，已经三年了，很粘人（第{i}版）"),
                0.9,
                100 + i,
            );
            m.revision = i;
            m.supersedes_id = if i == 1 {
                None
            } else {
                Some(format!("v{}", i - 1))
            };
            crate::anima::repository::insert(&conn, &m).unwrap();
        }

        apply_revision(&conn, "v5", "v4", 4, 999, None).expect("长链上的 apply_revision 不得出错");

        let (supersedes, revision): (Option<String>, i64) = conn
            .query_row(
                "SELECT supersedes_id, revision FROM anima_memories WHERE id = 'v5'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(supersedes.as_deref(), Some("v4"));
        assert_eq!(revision, 5);
        let audit: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM anima_audit_log WHERE op = 'revise' AND memory_id = 'v5'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(audit, 1);
        // 链上 5 代 > MAX_ACTIVE_VERSIONS(3)：v1（revision 最低）必须被归档，其余四代仍活跃。
        for i in 1..=5i64 {
            let archived: i64 = conn
                .query_row(
                    "SELECT is_archived FROM anima_memories WHERE id = ?1",
                    rusqlite::params![format!("v{i}")],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(
                archived,
                if i == 1 { 1 } else { 0 },
                "v{i} 的 is_archived 与预期不符"
            );
        }
    }

    /// **边界：链长正好等于 `MAX_ACTIVE_VERSIONS` 时不归档**（`active > cap`，不是 `>=`）。
    #[test]
    fn test_apply_revision_chain_at_cap_does_not_archive() {
        let conn = setup_conflict_db();
        // v1 ← v2 ← v3（revision 1..3，正好等于 MAX_ACTIVE_VERSIONS）
        for i in 1..=3i64 {
            let id = format!("v{i}");
            let mut m = conflict_mem(
                &id,
                &format!("用户喜欢猫，家里养了两只英短，已经三年了，很粘人（第{i}版）"),
                0.9,
                100 + i,
            );
            m.revision = i;
            m.supersedes_id = if i == 1 {
                None
            } else {
                Some(format!("v{}", i - 1))
            };
            crate::anima::repository::insert(&conn, &m).unwrap();
        }

        apply_revision(&conn, "v3", "v2", 2, 999, None).unwrap();

        for i in 1..=3i64 {
            let archived: i64 = conn
                .query_row(
                    "SELECT is_archived FROM anima_memories WHERE id = ?1",
                    rusqlite::params![format!("v{i}")],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(
                archived, 0,
                "链长={MAX_ACTIVE_VERSIONS} 时不该归档任何版本，v{i} 却被归档了"
            );
        }
    }

    /// **归档候选必须限定在同一条修订链内，不得波及其它记忆的版本链**。
    ///
    /// 修复前的 SELECT 没有 chain 过滤，是在全表范围按 revision 升序挑"最旧的任意一行"——
    /// 本用例特意让无关链 B 的首个版本 revision 比链 A 还低，钩住"全表最旧"这条旧语义：
    /// 若归档仍按全表选，会把 b1 錯 archived 而不是链 A 自己该归档的 a1。
    #[test]
    fn test_apply_revision_archive_scoped_to_own_chain() {
        let conn = setup_conflict_db();
        // 链 A：a1(rev=1) ← a2(rev=2) ← a3(rev=3) ← a4(rev=4)，共 4 代 > cap(3)
        for i in 1..=4i64 {
            let id = format!("a{i}");
            let mut m = conflict_mem(
                &id,
                &format!("用户喜欢猫，家里养了两只英短，已经三年了，很粘人（A{i}版）"),
                0.9,
                200 + i,
            );
            m.revision = i;
            m.supersedes_id = if i == 1 {
                None
            } else {
                Some(format!("a{}", i - 1))
            };
            crate::anima::repository::insert(&conn, &m).unwrap();
        }
        // 链 B：与链 A 完全无关，b1 的 revision 故意设得比 a1 还低（全表最旧）
        let mut b1 = conflict_mem("b1", "用户讨厌下雨，每次下雨都不想出门", 0.2, 50);
        b1.revision = 0;
        b1.supersedes_id = None;
        crate::anima::repository::insert(&conn, &b1).unwrap();
        let mut b2 = conflict_mem("b2", "用户还是讨厌下雨，每次下雨都不想出门", 0.2, 51);
        b2.revision = 1;
        b2.supersedes_id = Some("b1".into());
        crate::anima::repository::insert(&conn, &b2).unwrap();

        apply_revision(&conn, "a4", "a3", 3, 999, None).unwrap();

        let archived = |id: &str| -> i64 {
            conn.query_row(
                "SELECT is_archived FROM anima_memories WHERE id = ?1",
                rusqlite::params![id],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert_eq!(
            archived("a1"),
            1,
            "链 A 四代超过上限，revision 最低的 a1 必须被归档"
        );
        assert_eq!(archived("a2"), 0);
        assert_eq!(archived("a3"), 0);
        assert_eq!(archived("a4"), 0);
        assert_eq!(
            archived("b1"),
            0,
            "b1 revision 全表最低，但不在链 A 内，绝不能被链 A 的修订误归档"
        );
        assert_eq!(archived("b2"), 0);
    }

    /// **链内已撤销（`is_revoked=1`）的版本不计入活跃数，也不会被重复选中归档**。
    #[test]
    fn test_apply_revision_excludes_revoked_from_active_count() {
        let conn = setup_conflict_db();
        // v1 ← v2 ← v3 ← v4，但 v1 已被用户遗忘权撤销
        for i in 1..=4i64 {
            let id = format!("v{i}");
            let mut m = conflict_mem(
                &id,
                &format!("用户喜欢猫，家里养了两只英短，已经三年了，很粘人（第{i}版）"),
                0.9,
                300 + i,
            );
            m.revision = i;
            m.supersedes_id = if i == 1 {
                None
            } else {
                Some(format!("v{}", i - 1))
            };
            m.is_revoked = i == 1;
            crate::anima::repository::insert(&conn, &m).unwrap();
        }

        apply_revision(&conn, "v4", "v3", 3, 999, None).unwrap();

        // 活跃只有 v2/v3/v4 三条（v1 已撤销不算），未超过 cap(3)，不触发归档。
        for i in 1..=4i64 {
            let archived: i64 = conn
                .query_row(
                    "SELECT is_archived FROM anima_memories WHERE id = ?1",
                    rusqlite::params![format!("v{i}")],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(
                archived, 0,
                "已撤销的 v1 不应被计入活跃数，不该触发对 v{i} 的归档"
            );
        }
    }

    /// **归档发生时必须同步 ann 索引**：DB 侧 `is_archived=1` 的同一条，
    /// ann 候选生成（`include_archived=false`）必须跟着排除；未归档的其余版本不受影响。
    #[test]
    fn test_apply_revision_syncs_ann_index_on_archive() {
        let conn = setup_conflict_db();
        let mut mems = Vec::new();
        for i in 1..=4i64 {
            let id = format!("v{i}");
            let mut m = conflict_mem(
                &id,
                &format!("用户喜欢猫，家里养了两只英短，已经三年了，很粘人（第{i}版）"),
                0.9,
                400 + i,
            );
            m.revision = i;
            m.supersedes_id = if i == 1 {
                None
            } else {
                Some(format!("v{}", i - 1))
            };
            crate::anima::repository::insert(&conn, &m).unwrap();
            mems.push(m);
        }

        let mut idx = crate::anima::ann::AnnIndex::new("hash", 256);
        for m in &mems {
            idx.add(
                &m.id,
                &m.embedding,
                m.importance,
                m.created_at,
                m.last_accessed,
                false,
            );
        }
        let ann: Arc<RwLock<crate::anima::ann::AnnIndex>> = Arc::new(RwLock::new(idx));

        apply_revision(&conn, "v4", "v3", 3, 999, Some(&ann)).unwrap();

        // DB 侧：v1 被归档。
        let db_archived: i64 = conn
            .query_row(
                "SELECT is_archived FROM anima_memories WHERE id = 'v1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(db_archived, 1);

        // ann 侧：用 v1 自己的 embedding 查（cosine=1.0，若未被过滤必排第一）。
        let v1_emb = &mems[0].embedding;
        let guard = ann.read();
        let without_archived = guard.candidate_ids(v1_emb, 4, false);
        assert!(
            !without_archived.contains(&"v1".to_string()),
            "v1 已被 DB 归档，ann 的 include_archived=false 候选里不该再出现它：{without_archived:?}"
        );
        let with_archived = guard.candidate_ids(v1_emb, 4, true);
        assert!(
            with_archived.contains(&"v1".to_string()),
            "ann 索引本身仍保留 v1 这一行（归档不移出索引），include_archived=true 应能看到：{with_archived:?}"
        );
        // 未归档的 v2 不受影响：两种模式下都能查到。
        let v2_emb = &mems[1].embedding;
        assert!(guard
            .candidate_ids(v2_emb, 4, false)
            .contains(&"v2".to_string()));
    }

    /// **事务原子性（验收 #7）**：audit 写入失败 → `supersedes_id`/`revision` 必须**未被修改**。
    /// 变异验证：去掉 `apply_revision` 的 `Transaction::new_unchecked(IMMEDIATE)`（改回裸 `conn.execute`）
    /// → UPDATE 会留下，本用例变红。
    #[test]
    fn test_apply_revision_rolls_back_on_audit_failure() {
        let conn = setup_conflict_db();
        let old = conflict_mem("old-1", CONFLICT_OLD, 0.9, 100);
        let new = conflict_mem("new-1", CONFLICT_NEW, -0.5, 200);
        crate::anima::repository::insert(&conn, &old).unwrap();
        crate::anima::repository::insert(&conn, &new).unwrap();
        // 让 audit 插入必失败：表改名（比"注入一个错误参数"更贴近真实磁盘/迁移故障）
        conn.execute_batch("ALTER TABLE anima_audit_log RENAME TO anima_audit_log_bak")
            .unwrap();

        let err = apply_revision(&conn, "new-1", "old-1", 1, 999, None).unwrap_err();
        assert!(
            err.to_string().contains("anima_audit_log"),
            "失败原因应是 audit 写入失败，实际: {err}"
        );

        let (supersedes, revision): (Option<String>, i64) = conn
            .query_row(
                "SELECT supersedes_id, revision FROM anima_memories WHERE id = 'new-1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert!(
            supersedes.is_none(),
            "audit 失败必须整笔回滚：supersedes_id 仍是 NULL，实际 {supersedes:?}"
        );
        assert_eq!(revision, 1, "audit 失败必须整笔回滚：revision 仍是 1");

        // 对照组：表恢复后同一调用必须成功（证明上面的 NULL 是回滚，不是"本来就写不进去"）
        conn.execute_batch("ALTER TABLE anima_audit_log_bak RENAME TO anima_audit_log")
            .unwrap();
        apply_revision(&conn, "new-1", "old-1", 1, 999, None).unwrap();
        let (supersedes, revision): (Option<String>, i64) = conn
            .query_row(
                "SELECT supersedes_id, revision FROM anima_memories WHERE id = 'new-1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(supersedes.as_deref(), Some("old-1"));
        assert_eq!(revision, 2);
        let audit: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM anima_audit_log WHERE op = 'revise' AND memory_id = 'new-1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(audit, 1, "修订必须留一条 audit（用户主权凭证）");
    }
}
