//! L3 Agent 核心层 — Anima 灵魂引擎
//! 职责: 遗忘曲线 / 情感估计 / 心境 EMA / 回忆感受描述
//! 规则: R3.4.1, R3.5.2, R8.6.4

use parking_lot::RwLock;

use crate::anima::model::{Memory, Mood, MoodLogEntry};

/// ⭐ **保留度公式内核（全库唯一实现）** —— 有效稳定度 S_eff。
///
/// `S_eff = base × (1 + arousal×1.5 + |valence|×0.5) × (0.5 + importance)`
/// - `base_stability` **永不折扣**（疲劳折扣只写 `stability`，原疲劳折扣已随节律模块下线）；
///   为 `None`（v1.5 之前的行）时回退 `stability`。
/// - 情感护盾 `1 + arousal×1.5 + |valence|×0.5`：情绪越强烈，衰减越慢（可达 ×3.0）。
///
/// **任何第二份实现都会与召回排序漂移**。2026-09-23 前 `graph::retention_of` 就曾是那样一份
/// （缺情感护盾 + 用折扣后的 `stability`）⇒ 星图 tooltip 的"鲜活度"与召回打分的"鲜活度"
/// 系统性不一致，情绪强烈 / 疲劳写入的记忆偏差最大。收敛后星图改调本函数
/// （`graph::retention_of` → `retention_from_parts`），两侧数值逐位相等。
pub fn effective_stability(
    base_stability: Option<f32>,
    stability: f32,
    valence: f32,
    arousal: f32,
    importance: f32,
) -> f32 {
    let emotional_shield = 1.0 + arousal * 1.5 + valence.abs() * 0.5;
    let base = base_stability.unwrap_or(stability);
    base * emotional_shield * (0.5 + importance)
}

/// 艾宾浩斯保持率内核：R = e^(-Δt / S_eff)，标量入参版本。
///
/// 供**不持有完整 `Memory`** 的消费方复用（星图按需重算节点保留度时只有列值）；
/// `soul::retention` 是本内核的 `Memory` 包装。**两条路径共用唯一公式**。
pub fn retention_from_parts(
    base_stability: Option<f32>,
    stability: f32,
    valence: f32,
    arousal: f32,
    importance: f32,
    last_accessed: i64,
    now: i64,
) -> f32 {
    let dt_days = (now - last_accessed).max(0) as f32 / 86_400.0;
    let effective_s = effective_stability(base_stability, stability, valence, arousal, importance);
    (-dt_days / effective_s.max(0.05)).exp()
}

/// 艾宾浩斯保持率：R = e^(-Δt / S)
/// S 以 base_stability 为基准（疲劳折扣只作用于 stability；回忆衰减用永不折扣的 base_stability）。
///
/// 本函数是 `retention_from_parts` 的 `Memory` 包装——**数值语义逐位不变**（召回打分真相源）。
pub fn retention(mem: &Memory, now: i64) -> f32 {
    retention_from_parts(
        mem.base_stability,
        mem.stability,
        mem.valence,
        mem.arousal,
        mem.importance,
        mem.last_accessed,
        now,
    )
}

/// 成功回忆后稳定度增长（间隔重复效应）。兼容入口：growth_scale 取默认 1.0（等同旧行为）。
pub fn reinforce(mem: &mut Memory, now: i64) {
    reinforce_scaled(mem, now, 1.0);
}

/// 成功回忆后稳定度增长，支持外部调制 growth_scale（如 persona conscientiousness）。
/// growth = 1 + (1-r) * 2.5 * growth_scale；以 base_stability 为增长基准并同步写回。
/// ★ 规格 `docs/记忆系统.md:2159` 的**边④**就落在这里：调用点（`retrieval.rs`）把
/// `growth_scale` 传成 `persona::conscientiousness_reinforce_multiplier(c)` = `clamp(1+0.1c, 0.8, 1.2)`；
/// 关闸（`conscientiousness=0`）⇒ 乘子恰为 `1.0` ⇒ 与旧 `reinforce`（内部固定 1.0）逐位相同。
pub fn reinforce_scaled(mem: &mut Memory, now: i64, growth_scale: f32) {
    let r = retention(mem, now);
    let growth = 1.0 + (1.0 - r) * 2.5 * growth_scale;
    let base = mem.base_stability.unwrap_or(mem.stability);
    let new_s = (base * growth).min(3650.0);
    mem.base_stability = Some(new_s);
    mem.stability = new_s;
    mem.access_count += 1;
    mem.last_accessed = now;
}

/// 判定是否坠入潜意识（归档阈值）。兼容入口：optimism 取默认 0.0（归档阈值退化为 0.05）。
pub fn should_archive(mem: &Memory, now: i64) -> bool {
    should_archive_opt(mem, now, 0.0)
}

/// 归档阈值：非负面记忆固定 0.05；负面记忆随 optimism 在 [0.03, 0.07] 内浮动。
/// （原在 persona 模块；性格调制下线后 optimism 恒为 0.0，此处只保留公式。）
fn archive_threshold(valence: f32, optimism: f32) -> f32 {
    if valence >= 0.0 {
        0.05
    } else {
        (0.05 + 0.02 * optimism).clamp(0.03, 0.07)
    }
}

/// 判定是否坠入潜意识，归档阈值见 [`archive_threshold`]。
pub fn should_archive_opt(mem: &Memory, now: i64, optimism: f32) -> bool {
    let threshold = archive_threshold(mem.valence, optimism);
    retention(mem, now) < threshold && mem.importance < 0.8
}

/// Phase 10: 归档策略（细粒度 + 可配置）。
/// - Semantic 记忆（事实性）用更低的 importance 上限——事实比情节更难坠入潜意识
/// - 高频回忆豁免：access_count 达到阈值的记忆不再归档（间隔重复强化的记忆宽限）
#[derive(Debug, Clone, Copy)]
pub struct ArchivePolicy {
    pub enabled: bool,
    /// Semantic 记忆的 importance 归档上限（低于该值才可归档；默认 0.6）
    pub semantic_importance_threshold: f32,
    /// 其他类型记忆的 importance 归档上限（默认 0.8，旧行为）
    pub base_importance_threshold: f32,
    /// 高频回忆豁免阈值：access_count ≥ 此值不归档（默认 3；0 = 关闭）
    pub access_exemption_count: u32,
}

impl Default for ArchivePolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            semantic_importance_threshold: 0.6,
            base_importance_threshold: 0.8,
            access_exemption_count: 3,
        }
    }
}

/// Phase 10: 策略化归档判定（dreamer Phase 1 调用）。
pub fn should_archive_policy(
    mem: &Memory,
    now: i64,
    optimism: f32,
    policy: &ArchivePolicy,
) -> bool {
    if !policy.enabled {
        return false;
    }
    if policy.access_exemption_count > 0 && mem.access_count >= policy.access_exemption_count as i64
    {
        return false;
    }
    let importance_threshold = match mem.memory_type {
        crate::anima::model::MemoryType::Semantic => policy.semantic_importance_threshold,
        _ => policy.base_importance_threshold,
    };
    let threshold = archive_threshold(mem.valence, optimism);
    retention(mem, now) < threshold && mem.importance < importance_threshold
}

/// 情感词典粗估 valence/arousal。
/// 2026-08-16 修反讽/否定误判：正词带否定前缀（不喜欢/没成功/别兴奋）反转为负贡献；
/// 补充「呵呵/无语/服了/烦死」等反讽冷词为负词——此前「呵呵真是太好笑了」被计为
/// 强正面，亲密度被错误推高（evolve_local_relation 用此估值演化关系）。
pub fn estimate_emotion(text: &str) -> (f32, f32) {
    let positive = [
        "开心", "喜欢", "成功", "爱", "棒", "感谢", "美好", "兴奋", "满意", "温暖", "赢", "happy",
        "love", "great", "win",
    ];
    let negative = [
        "难过", "失败", "讨厌", "痛苦", "焦虑", "害怕", "生气", "崩溃", "失望", "累", "sad",
        "fail", "angry", "fear", "呵呵", "无语", "服了", "烦死",
    ];
    let high_arousal = [
        "！", "!!", "非常", "极其", "崩溃", "兴奋", "震惊", "疯狂", "紧急", "重大",
    ];

    let lower = text.to_lowercase();
    let mut valence = 0.0f32;
    for w in &positive {
        if let Some(idx) = lower.find(w) {
            // 否定前缀检查：正词前一个字符是否为否定词（不/没/别/非/无/莫/未/欠）
            let negated = lower[..idx]
                .chars()
                .last()
                .map(|c| matches!(c, '不' | '没' | '别' | '非' | '无' | '莫' | '未' | '欠'))
                .unwrap_or(false);
            valence += if negated { -0.25 } else { 0.3 };
        }
    }
    for w in &negative {
        if lower.contains(w) {
            valence -= 0.3;
        }
    }
    let mut arousal = 0.3f32;
    for w in &high_arousal {
        if lower.contains(w) {
            arousal += 0.2;
        }
    }
    (valence.clamp(-1.0, 1.0), arousal.clamp(0.0, 1.0))
}

/// 全局心境 — 指数移动平均，快涨慢落
pub struct MoodState {
    inner: RwLock<Mood>,
}

impl Default for MoodState {
    fn default() -> Self {
        Self::new()
    }
}

impl MoodState {
    pub fn new() -> Self {
        Self {
            inner: RwLock::new(Mood {
                valence: 0.1,
                arousal: 0.3,
            }),
        }
    }

    pub fn current(&self) -> Mood {
        *self.inner.read()
    }

    pub fn perturb(&self, valence: f32, arousal: f32) -> MoodLogEntry {
        // 毫秒时间戳：mood_log 以 ts 为主键，秒级在同一次 recall 连续 perturb 时
        // 会撞 PK 冲突导致记录被静默丢弃（2026-08-02 修复）
        let ts = crate::runtime::history::now_ms();
        let mut m = self.inner.write();
        let alpha = if valence < 0.0 { 0.25 } else { 0.15 };
        m.valence = m.valence * (1.0 - alpha) + valence * alpha;
        m.arousal = m.arousal * 0.8 + arousal * 0.2;
        MoodLogEntry {
            ts,
            valence: m.valence,
            arousal: m.arousal,
            trigger: None,
        }
    }

    /// 清库后重置为初始基线心境（与 MoodState::new 一致）
    pub fn reset(&self) {
        let mut m = self.inner.write();
        m.valence = 0.1;
        m.arousal = 0.3;
    }

    pub fn decay_toward_baseline(&self) {
        self.decay_toward_baseline_to(0.1);
    }

    /// 向基线心境衰减。baseline 为 valence 回归目标（默认 0.1，等同旧行为）。
    pub fn decay_toward_baseline_to(&self, baseline: f32) {
        let mut m = self.inner.write();
        m.valence = m.valence * 0.95 + baseline * 0.05;
        m.arousal = m.arousal * 0.9 + 0.3 * 0.1;
    }
}

/// 回忆感受描述
pub fn feeling_of(mem: &Memory, r: f32) -> String {
    let age_days = (crate::runtime::history::now_secs() - mem.created_at) as f32 / 86_400.0;
    let clarity = if r > 0.8 {
        "清晰如昨"
    } else if r > 0.5 {
        "还算清楚"
    } else if r > 0.2 {
        "有些模糊了"
    } else {
        "只剩一个朦胧的影子"
    };
    let tone = if mem.valence > 0.4 {
        "想起来仍觉得温暖"
    } else if mem.valence < -0.4 {
        "回想起来心里仍有些沉"
    } else {
        ""
    };
    if tone.is_empty() {
        format!("这段{:.0}天前的记忆{}。", age_days.max(0.0), clarity)
    } else {
        format!(
            "这段{:.0}天前的记忆{}，{}。",
            age_days.max(0.0),
            clarity,
            tone
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anima::model::Memory;

    fn make_mem(
        valence: f32,
        arousal: f32,
        stability: f32,
        importance: f32,
        age_secs: i64,
    ) -> Memory {
        let now = crate::runtime::history::now_secs();
        Memory {
            id: "test".into(),
            content: "test".into(),
            memory_type: crate::anima::model::MemoryType::Episodic,
            embedding: vec![],
            embedding_dim: 256,
            embedding_model: "hash".into(),
            valence,
            arousal,
            stability,
            importance,
            access_count: 0,
            created_at: now - age_secs,
            last_accessed: now - age_secs,
            source: "test".into(),
            tags: vec![],
            is_archived: false,
            base_stability: Some(stability),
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
        }
    }

    #[test]
    fn test_fresh_memory_retention_near_one() {
        let mem = make_mem(0.0, 0.3, 1.0, 0.5, 0);
        let now = crate::runtime::history::now_secs();
        let r = retention(&mem, now);
        assert!((r - 1.0).abs() < 0.01);
    }

    #[test]
    fn test_old_low_arousal_memory_decays() {
        let mem = make_mem(0.0, 0.3, 1.0, 0.5, 30 * 86400);
        let now = crate::runtime::history::now_secs();
        let r = retention(&mem, now);
        assert!(r < 0.1);
    }

    #[test]
    fn test_high_arousal_decays_slower() {
        let low_arousal = make_mem(0.0, 0.3, 1.0, 0.5, 30 * 86400);
        let high_arousal = make_mem(0.0, 0.9, 1.0, 0.5, 30 * 86400);
        let now = crate::runtime::history::now_secs();
        assert!(retention(&high_arousal, now) > retention(&low_arousal, now));
    }

    #[test]
    fn test_reinforce_increases_stability() {
        let mut mem = make_mem(0.0, 0.3, 1.0, 0.5, 86400);
        let old_s = mem.stability;
        let now = crate::runtime::history::now_secs();
        reinforce(&mut mem, now);
        assert!(mem.stability > old_s);
        assert_eq!(mem.access_count, 1);
    }

    #[test]
    fn test_estimate_emotion_positive() {
        let (v, a) = estimate_emotion("今天很开心！");
        assert!(v > 0.0);
        assert!(a > 0.3);
    }

    #[test]
    fn test_estimate_emotion_negative() {
        let (v, _a) = estimate_emotion("很难过，失败了");
        assert!(v < 0.0);
    }

    #[test]
    fn test_mood_perturb_negative_stronger() {
        let mood = MoodState::new();
        let before = mood.current().valence;
        mood.perturb(-0.8, 0.5);
        let after_neg = mood.current().valence;
        assert!((after_neg - before).abs() > 0.0);
    }

    #[test]
    fn test_mood_decay() {
        let mood = MoodState::new();
        mood.perturb(0.8, 0.5);
        let after_perturb = mood.current().valence;
        mood.decay_toward_baseline();
        let after_decay = mood.current().valence;
        assert!(after_decay < after_perturb);
    }

    #[test]
    fn test_perturb_returns_mood_log_entry() {
        let mood = MoodState::new();
        let entry = mood.perturb(-0.5, 0.6);
        assert!(entry.valence < mood.current().valence + 0.1);
        assert!(entry.ts > 0);
    }

    /// 反讽回归：「呵呵真是太好笑了」此前「好笑」不在词典但「太…了」结构 + 误判，
    /// 核心断言「呵呵」必须计负——亲密度不得被反讽推高。
    #[test]
    fn test_estimate_emotion_sarcasm_counts_negative() {
        let (v, _) = estimate_emotion("呵呵，真是绝了，我服了");
        assert!(v < 0.0, "反讽文本应为负 valence: {v}");
    }

    /// 否定前缀回归：「我不喜欢你这样」不得因「喜欢」计正。
    #[test]
    fn test_estimate_emotion_negation_flips_positive() {
        let (v, _) = estimate_emotion("我不喜欢这样");
        assert!(v < 0.0, "否定的正词应反转为负: {v}");
        // 对照：无否定时仍为正
        let (v2, _) = estimate_emotion("我喜欢这样");
        assert!(v2 > 0.0, "正常正词仍为正: {v2}");
    }

    /// Phase 10: 策略化归档——Semantic 记忆更难归档（阈值 0.6 < 0.8）。
    #[test]
    fn test_archive_policy_semantic_stricter() {
        let now = crate::runtime::history::now_secs();
        let policy = ArchivePolicy::default();
        // importance 0.7 衰减记忆: Episodic 可归档（< 0.8），Semantic 不可（≥ 0.6）
        let mut episodic = make_mem(0.0, 0.3, 1.0, 0.7, 30 * 86400);
        episodic.memory_type = crate::anima::model::MemoryType::Episodic;
        assert!(should_archive_policy(&episodic, now, 0.0, &policy));
        let mut semantic = make_mem(0.0, 0.3, 1.0, 0.7, 30 * 86400);
        semantic.memory_type = crate::anima::model::MemoryType::Semantic;
        assert!(!should_archive_policy(&semantic, now, 0.0, &policy));
        // importance 0.5 的 Semantic 仍可归档
        let mut low_semantic = make_mem(0.0, 0.3, 1.0, 0.5, 30 * 86400);
        low_semantic.memory_type = crate::anima::model::MemoryType::Semantic;
        assert!(should_archive_policy(&low_semantic, now, 0.0, &policy));
    }

    /// Phase 10: 高频回忆豁免——access_count 达阈值的记忆不归档。
    #[test]
    fn test_archive_policy_access_exemption() {
        let now = crate::runtime::history::now_secs();
        let policy = ArchivePolicy::default();
        let mut mem = make_mem(0.0, 0.3, 1.0, 0.5, 30 * 86400);
        mem.access_count = 3;
        assert!(
            !should_archive_policy(&mem, now, 0.0, &policy),
            "高频回忆豁免"
        );
        mem.access_count = 2;
        assert!(
            should_archive_policy(&mem, now, 0.0, &policy),
            "未达豁免阈值照常归档"
        );
        // access_exemption_count = 0 → 关闭豁免（旧行为）
        let off = ArchivePolicy {
            access_exemption_count: 0,
            ..Default::default()
        };
        mem.access_count = 10;
        assert!(should_archive_policy(&mem, now, 0.0, &off));
    }

    /// Phase 10: 策略总开关关闭 → 永不归档。
    #[test]
    fn test_archive_policy_disabled() {
        let now = crate::runtime::history::now_secs();
        let policy = ArchivePolicy {
            enabled: false,
            ..Default::default()
        };
        let mem = make_mem(0.0, 0.3, 1.0, 0.1, 30 * 86400);
        assert!(!should_archive_policy(&mem, now, 0.0, &policy));
    }
}
