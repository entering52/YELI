//! L3 Agent 核心层 — Anima 核心数据模型
//! 职责: Memory/Mood/RecalledMemory 等类型定义
//! 规则: R3.4.1, R3.4.2, R8.6.4

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// situation（进行中的近况）记忆的存活时长：48 小时。
/// 写入、重复表达续期、迁移回填共用这一个常量。
pub const SITUATION_TTL_SECS: i64 = 48 * 3600;

/// 通用写入规则：tags 含 `situation` 的记忆必须带 TTL。
/// 调用方已显式给出 `expires_at` 时尊重显式值；否则按 `created_at + 48h` 补上。
/// 不含 situation 标签（fact / preference / 梦境等）保持 `None` = 永不过期。
/// 放在仓库层 `insert` 里统一应用，这样 `anima_remember`、memory 工具等任何写入入口都不会漏。
pub fn effective_expires_at(
    tags: &[String],
    created_at: i64,
    explicit: Option<i64>,
) -> Option<i64> {
    if explicit.is_some() {
        return explicit;
    }
    if tags.iter().any(|t| t == "situation") {
        Some(created_at + SITUATION_TTL_SECS)
    } else {
        None
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct Memory {
    pub id: String,
    pub content: String,
    #[ts(type = "string")]
    pub memory_type: MemoryType,
    #[serde(skip)]
    #[ts(skip)]
    pub embedding: Vec<f32>,
    /// 嵌入维度（按行声明：256 hash / 512 语义模型共存）
    #[serde(skip)]
    #[ts(skip)]
    pub embedding_dim: usize,
    /// 嵌入模型名（如 "hash" / "bge-small-zh"），跨模型比较视为未定义行为
    #[serde(skip)]
    #[ts(skip)]
    pub embedding_model: String,
    pub valence: f32,
    pub arousal: f32,
    pub stability: f32,
    pub importance: f32,
    #[ts(type = "number")]
    pub access_count: i64,
    #[ts(type = "number")]
    pub created_at: i64,
    #[ts(type = "number")]
    pub last_accessed: i64,
    pub source: String,
    pub tags: Vec<String>,
    /// v1.5: 永不折扣的基础 stability（疲劳折扣只作用于 stability，不作用于 base_stability）
    #[serde(default)]
    pub base_stability: Option<f32>,
    /// v1.5: 写入时的疲劳度
    #[serde(default)]
    pub fatigue_at_write: f32,
    /// v1.6: experienced / inferred / reported
    #[serde(default)]
    pub fact_kind: String,
    /// v1.6: 置信度 [0.05, 0.95]
    #[serde(default)]
    pub confidence: f32,
    /// v1.6: JSON 溯源数组
    #[serde(default)]
    pub provenance: String,
    /// v1.6: 被哪个 id 修订（None = 当前版本）
    #[serde(default)]
    pub supersedes_id: Option<String>,
    /// v1.6: 版本号
    #[serde(default)]
    pub revision: i64,
    /// v1.6: 软撤销标记（被遗忘权）
    #[serde(default)]
    pub is_revoked: bool,
    /// v2.0: 主体标识
    #[serde(default)]
    pub subject: String,
    /// v2.0: 关系外键
    #[serde(default)]
    pub relation_id: Option<String>,
    /// v1.7: 过期时刻（epoch 秒）。None = 永不过期（fact/preference）；
    /// Some(ts) = situation 等瞬时状态，到期后退出 world_state 旁路与 retrieval 主召回。
    #[serde(default)]
    pub expires_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, TS)]
#[ts(export)]
pub enum MemoryType {
    Episodic,
    Semantic,
    Procedural,
    Dream,
}

impl MemoryType {
    /// 全部变体（schema 枚举/错误文案共用；新增变体时同步此处）。
    pub const ALL: [Self; 4] = [
        Self::Episodic,
        Self::Semantic,
        Self::Procedural,
        Self::Dream,
    ];

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Episodic => "episodic",
            Self::Semantic => "semantic",
            Self::Procedural => "procedural",
            Self::Dream => "dream",
        }
    }

    /// DB 字符串解析（带兜底；命名避开 std FromStr —— clippy::should_implement_trait）。
    pub fn parse_kind(s: &str) -> Self {
        match s {
            "semantic" => Self::Semantic,
            "procedural" => Self::Procedural,
            "dream" => Self::Dream,
            _ => Self::Episodic,
        }
    }
}

#[derive(Debug, Deserialize, Default)]
pub struct RememberInput {
    pub content: String,
    pub memory_type: Option<MemoryType>,
    pub valence: Option<f32>,
    pub arousal: Option<f32>,
    pub importance: Option<f32>,
    pub tags: Option<Vec<String>>,
    /// 记忆来源。`None` = 沿用既有语义 `"user"`（既有调用方零改动）。
    ///
    /// 为什么需要它：感知关怀系统写进来的记忆必须能与用户自己说的话区分开——
    /// 不是为了分级展示，而是为了让 `memory_erase` 与统计能按来源切开
    /// （"她自作主张记的内容"与"我说的话"是两类东西，用户对前者的容忍度低得多）。
    /// 既有取值：`"user"`（用户/工具写入）、`"extracted"`（回合后事实抽取）、
    /// `"dream"`（梦境感悟）、`"care"`（感知关怀）。
    #[serde(default)]
    pub source: Option<String>,
    /// 事实种类（`immune::FactKind` 的线格式：`experienced` / `inferred` / `reported`）。
    /// `None` = `"experienced"`。
    ///
    /// ★ 这一列决定记忆**能不能进 prompt 注入**：`inferred` 且置信度低的记忆是
    /// "她推断出来的"而非"她经历过的"，把它当事实注入会让幻觉固化成认知。
    #[serde(default)]
    pub fact_kind: Option<String>,
    /// 置信度（0..1）。`None` = 0.5（既有默认）。
    #[serde(default)]
    pub confidence: Option<f32>,
    /// 置顶进「核心画像」常驻块（`anima::core_profile`）。**只有显式 `Some(true)` 才置顶**：
    /// 用户显式触发，或 `memory_write` 工具传 `pinned: true`；`turn_persist` 自动抽取直接走 `repository::insert`
    /// （不写 `is_pinned` 列，恒为 0），永远不置顶（常驻块在稳定前缀里，自动抽取频繁改动会破坏 KV 缓存）。
    #[serde(default)]
    pub pinned: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct RecalledMemory {
    #[serde(flatten)]
    #[ts(flatten)]
    pub memory: Memory,
    pub retention: f32,
    pub relevance: f32,
    #[ts(type = "number")]
    pub final_score: f32,
    pub feeling: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct Mood {
    pub valence: f32,
    pub arousal: f32,
}

impl Mood {
    pub fn describe(&self) -> &'static str {
        match (self.valence, self.arousal) {
            (v, a) if v > 0.3 && a > 0.5 => "兴奋而喜悦",
            (v, a) if v > 0.3 && a <= 0.5 => "平和而满足",
            (v, a) if v < -0.3 && a > 0.5 => "焦躁不安",
            (v, a) if v < -0.3 && a <= 0.5 => "低落而沉静",
            (_, a) if a > 0.6 => "警觉",
            _ => "宁静",
        }
    }
}

#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct MoodResponse {
    pub valence: f32,
    pub arousal: f32,
    pub description: String,
}

/// 心境变化日志条目 — 每次 perturb 写入 anima_mood_log
#[derive(Debug, Clone)]
pub struct MoodLogEntry {
    pub ts: i64,
    pub valence: f32,
    pub arousal: f32,
    pub trigger: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct AnimaStats {
    #[ts(type = "number")]
    pub active_count: usize,
    #[ts(type = "number")]
    pub dream_insights: usize,
    pub avg_retention: f32,
    pub mood: Mood,
}

/// 嵌入器状态机 — 内部枚举（单单词变体，大小写歧义为零）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbedderStatusKind {
    Hash,
    Ready,
    Reembedding,
    Degraded,
    Error,
}

impl EmbedderStatusKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Hash => "hash",
            Self::Ready => "ready",
            Self::Reembedding => "reembedding",
            Self::Degraded => "degraded",
            Self::Error => "error",
        }
    }
}

/// 嵌入器状态真相源 — 存于 AnimaState.embed_status（非 config key）
#[derive(Debug, Clone)]
pub struct EmbeddingStatus {
    pub kind: String,
    pub dim: usize,
    pub status: EmbedderStatusKind,
    pub degraded: bool,
    pub reason: Option<String>,
    pub pending: usize,
    pub processed: usize,
}

impl EmbeddingStatus {
    pub fn to_response(&self, model_dir: &std::path::Path) -> EmbeddingStatusResponse {
        EmbeddingStatusResponse {
            model_dir: model_dir.to_string_lossy().into_owned(),
            missing_files: super::embedder::MODEL_FILES
                .iter()
                .filter(|name| !model_dir.join(name).is_file())
                .map(|name| (*name).to_string())
                .collect(),
            kind: self.kind.clone(),
            dim: self.dim,
            status: self.status.as_str().to_string(),
            degraded: self.degraded,
            pending: self.pending,
            processed: self.processed,
            reason: self.reason.clone(),
        }
    }

    pub fn to_payload(&self) -> EmbedderStatusPayload {
        EmbedderStatusPayload {
            kind: self.kind.clone(),
            dim: self.dim,
            status: self.status.as_str().to_string(),
            degraded: self.degraded,
            reason: self.reason.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct EmbeddingStatusResponse {
    pub model_dir: String,
    pub missing_files: Vec<String>,
    pub kind: String,
    #[ts(type = "number")]
    pub dim: usize,
    pub status: String,
    pub degraded: bool,
    #[ts(type = "number")]
    pub pending: usize,
    #[ts(type = "number")]
    pub processed: usize,
    pub reason: Option<String>,
}

/// 重嵌入进度事件 payload（每批完成后 emit）
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct ReembedProgressPayload {
    #[ts(type = "number")]
    pub processed: usize,
    #[ts(type = "number")]
    pub total: usize,
    pub percent: f32,
}

/// 嵌入器状态广播 payload（降级/切模型/任务完成时 emit）
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct EmbedderStatusPayload {
    pub kind: String,
    #[ts(type = "number")]
    pub dim: usize,
    pub status: String,
    pub degraded: bool,
    pub reason: Option<String>,
}

/// 切换嵌入器输入 — 仅 Rust 侧反序列化，不导出 TS
#[derive(Debug, Deserialize)]
pub struct SetEmbedderInput {
    pub model: String,
    pub sha256: String,
}
