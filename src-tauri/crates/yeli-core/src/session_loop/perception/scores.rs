// L3 Agent 核心层 — 本地事件价值评分（WPM，方案 §五.1）
//
// 职责：把「一条本地事件（规则命中）」折算成一个 [0,1] 的关心分 `CareScore`，
//       再按阈值分档路由到「忽略 / 短期记忆 / 记忆候选 / 送 LLM 关怀队列」。
//       本层是**纯本地、纯函数、零 LLM、零 Win32、零 I/O、零全局状态**的判定：
//       所有外部状态（计数、时钟、疲劳度）一律由调用方填进 `ScoreInput`。
//       因此它可被穷举测试，也不存在"还没喂给 LLM 就已经被 LLM 影响"的回路。
//
// 为什么是加权积（WPM）而不是加权和：
//   加权和里高维度能补偿低维度——novelty 拉满可以把 `duration=ε`（刚切过来就
//   结束）的事件"抬"过阈值，而现实中"第一次见到但只持续了 3 秒"根本不值得开口。
//   乘积模型下每一维都是**必要条件**：任一项趋近 ε，连乘积就被拉塌，无论其它维
//   多高。这正是「silent 是常态」要的数学形态——只有所有维度都不低时才发声。
//
// 为什么时长是指数饱和而不是线性裁剪：
//   线性 `min(1, t/T)` 会让所有 ≥T 的时长并列在满分（3h 与 10h 不可区分），
//   `long_session_end` 的语义被抹平。`1 − e^(−t/τ)` 单调严格递增且有界：
//   10min≈0.283 / 1h≈0.865 / 3h≈0.9975 / 10h≈1.0，永远给"更久"留可分辨的余量。
//
// 为什么每维都要 ε（0.05）下限：
//   没有下限时任一维取 0 会让连乘积恒为 0，于是「为什么是 0」不可归因——分不清是
//   "时长 0"还是"类别不匹配"，统计里也看不出趋势。ε 保证 `CareScore > 0` 恒成立，
//   分档结果始终可解释（代价：极端事件仍会落到 Ignore 档——由 `route` 而非 0 分
//   来表达"不值得"，语义更清楚）。
//
// 饱和度（§五.1 末段）：`CareScore ×= 1 − 0.8·Satiety`。**用得越多越难再触发**，
//   这是"silent 是常态"的第二重保证：即便五维都高，当日额度用尽后也会被压到
//   阈值之下，不可能出现"越说越想说"的正反馈。
//
// 边界契约：本层不读配置、不读时钟、不判深夜（`night`/`fatigue`/`delivered_today`
//   全由调用方给）。分工理由同 `gate.rs`：职责是判定，不是采集；采集各处的
//   fail-closed 判据（配置降级等）由调用方在其入口处理。
//
// 规则：R12（无 unwrap/expect/panic）、R2（零新增依赖）、R21/R72（类型成对）、
//       R73（文件头注释）、R20（禁裸 serde_json::Value）

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::session_loop::perception::types::{AppCategory, ContextKind};

// ── 编译期常量（改权重/阈值需改代码 + code review，与 gate 的 HARD_BLOCK 同风格）──

/// 维度下限 ε。**防塌陷**：见模块头「为什么每维都要 ε 下限」。
pub const EPS: f32 = 0.05;

/// 时长饱和时间常数 τ（秒）。1800s = 30min：半小时的陪伴已能拿到约 0.63 的
/// 时长分，之后进入长尾——"陪得越久越相关"要继续成立，但边际递减。
pub const DURATION_TAU_SECS: f32 = 1800.0;

/// 惊奇度下限概率 p_floor。分母 `log₂(1/p_floor) = log₂(100) ≈ 6.6439` 的含义：
/// 命中率低到 1% 时 N 恰好满（1.0）；比 1% 更罕见也只是满分，不再加分——
/// 否则"7 日内只发生过一次"会因样本基数不同而拿到不同上限，跨规则不可比。
pub const NOVELTY_P_FLOOR: f32 = 0.01;

/// 饱和度惩罚系数：S=1（额度用尽）时只剩 20% 的分。
/// 不取 1.0 是因为"今天已经说过 8 次"不等于"这条完全不该记"——留 20% 让它仍可能
/// 落到 MemoryCandidate 档被记住，只是不再打扰。
pub const SATIETY_PENALTY: f32 = 0.8;

/// 四档分流阈值（可传，内置默认）：`[Ignore|ShortTerm, ShortTerm|MemoryCandidate,
/// MemoryCandidate|CareLlmQueue]`。0.70 这一档才意味着要花 LLM 的钱。
pub const DEFAULT_THRESHOLDS: [f32; 3] = [0.15, 0.35, 0.70];

/// 规则基权表（方案 §五.1 的内置八条，按值降序——降序即"关心度降序"，便于人读）。
///
/// 这张表是**唯一真相源**：`rule_base_weight` 查它而不另写一份 `match`，
/// 避免两处数值各自漂移（表改了函数没改 = 静默错分）。
pub const RULE_BASE_WEIGHTS: &[(&str, f32)] = &[
    ("long_session_end", 0.85), // 长时间投入后结束——最值得一句问候
    ("late_night", 0.80),       // 深夜仍在用机
    // 连续专注：0.60 → 0.75（2026-12-08 感知重构 Step 3 校准）。仍低于 long_session_end / late_night；
    // 与 `RULE_HIT_RELEVANCE` 配套——旧值 + 稳态关联度结构性够不到 0.70（上界≈0.68），见 `scores_calibration_tests.rs`
    ("focus_streak", 0.75),
    ("away_return", 0.55),     // 离开后回来
    ("app_distraction", 0.50), // 注意力被拉走
    ("app_closed", 0.45),      // 应用关闭
    ("screen_unlock", 0.40),   // 解锁
    ("battery_unplug", 0.35),  // 拔电源（几乎总是噪声，给最低档）
];

/// 表外规则基权：**中性偏低，不猜**。0.40 低于除 battery_unplug 外的全部内置项，
/// 但高于 ε——新规则在没进表前不会被彻底静音（否则"忘了登记"= 永不生效，无从发现）。
const RULE_BASE_WEIGHT_FALLBACK: f32 = 0.40;

/// 规则命中（`ProactiveEngine` 的 `RuleHit`）喂给评分的关联度：**一律 `SessionBoundary`**。
///
/// 规则命中都是**边沿事件**（跨过阈值 / 状态翻转的那一刻），本身就发生在「上下文变了」的边界上，
/// 同时也是最好的开口时机。`focus_streak` 此前被特判成 `SteadySameContext`(0.3)——把「刚跨过 45 分钟」
/// 误当成「稳态」，在 `WEIGHTS.r = 0.15` 的指数下压掉约 17% 的分，叠加白天 `U = 0.30` 后连深夜、
/// 时长饱和的上界都只有 ≈0.68，**结构性**进不了 `CareLlmQueue`。`snapshot` 与测试共用这个常量，
/// 避免映射在两处各写一份而漂移。`RepeatSameCause`（冷却窗内同因）由冷却机制承担，不在这里表达。
pub const RULE_HIT_RELEVANCE: Relevance = Relevance::SessionBoundary;

/// 五维权重。★ 权重是**指数**不是系数（WPM）——`x^w` 而非 `w·x`。
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Weights {
    /// Importance：规则基权 × 类别调制
    pub i: f32,
    /// Novelty：近 7 日惊奇度
    pub n: f32,
    /// Duration：指数饱和时长
    pub d: f32,
    /// Relevance：与当前上下文的关联度
    pub r: f32,
    /// UserStateImpact：疲劳 + 深夜
    pub u: f32,
}

impl Weights {
    /// 权重和。WPM 要求恒为 1（凸组合）：否则 `Πxᵢ^wᵢ` 的上界不再是 1，
    /// `Scores::care` 的 [0,1] 契约即被破坏（`test_weights_form_convex_combination` 守护）。
    pub fn sum(self) -> f32 {
        self.i + self.n + self.d + self.r + self.u
    }
}

/// 内置权重（Σ = 1.0）。I 最高（0.30）因为它最直接表达"这事本身重不重要"；
/// N 最低（0.15）因为惊奇度最容易被误判成价值（"第一次见"≠"值得关心"）。
pub const WEIGHTS: Weights = Weights {
    i: 0.30,
    n: 0.15,
    d: 0.20,
    r: 0.15,
    u: 0.20,
};

// ── 单维打分（各自独立、可单测；`score` 只是把它们乘起来）────────────────

/// 规则基权。查 `RULE_BASE_WEIGHTS`；表外回退 0.40。
///
/// 大小写敏感、不做模糊匹配：规则 id 是代码里的常量，模糊匹配只会制造
/// "看着像就命中"的隐性耦合（写错拼写反而得高分时更难查）。
pub fn rule_base_weight(rule_id: &str) -> f32 {
    RULE_BASE_WEIGHTS
        .iter()
        .find(|(id, _)| *id == rule_id)
        .map(|(_, w)| *w)
        .unwrap_or(RULE_BASE_WEIGHT_FALLBACK)
}

/// Importance = clamp(基权 × 类别调制, ε, 1)。
/// 类别调制来自 `AppCategory::importance_modifier()`：同样的规则命中，
/// 发生在编程现场比发生在影音现场更值得关心（人是否"在事上"）。
pub fn importance(rule_id: &str, category: AppCategory) -> f32 {
    (rule_base_weight(rule_id) * category.importance_modifier()).clamp(EPS, 1.0)
}

/// Novelty（惊奇度）= clamp(−log₂ p̂ / log₂(1/p_floor), ε, 1)，
/// `p̂ = 该 (category, rule) 近 7 日命中数 ÷ 近 7 日全部事件数`。
///
/// 直接用计数而不是概率：调用方手里本来就只有计数，先除再传会引入一次
/// 无谓的精度损失，且"总数为 0"这个边界会在调用方被提前抹平。
///
/// 边界语义（三条都在下面显式返回）：
///   - `total == 0`（没有历史）→ 1.0：**没什么历史 = 罕见**，这是冷启动期的
///     刻意选择——宁可开头多给分（让首次使用就能看到反馈），也不要因分母缺失
///     把一切压成 ε 导致功能"看起来是坏的"。
///   - `p̂ <= 0`（7 日内从未发生）→ 1.0。
///   - `p̂ >= 1`（每次都发生）→ ε：天天发生的常态才是真正"不值得开口"的那类。
pub fn novelty(hit_count: u64, total_count: u64) -> f32 {
    if total_count == 0 {
        return 1.0;
    }
    let p = hit_count as f32 / total_count as f32;
    if p <= 0.0 {
        return 1.0;
    }
    if p >= 1.0 {
        return EPS;
    }
    (-p.log2() / NOVELTY_P_FLOOR.recip().log2()).clamp(EPS, 1.0)
}

/// Duration（指数饱和）= clamp(1 − e^(−t/τ), ε, 1)，τ = `DURATION_TAU_SECS`。
/// `t <= 0` 与 NaN → ε：调用方的时长字段脏掉时归到地板，而不是把整条链路
/// 变成 NaN（NaN 会一路污染 `care` 与分档，且 `care >= 阈值` 恒假 → 静默出错）。
#[allow(clippy::neg_cmp_op_on_partial_ord)] // 负号是语义：化简成 `secs <= 0.0` 后 NaN 会漏到下游（`duration(NaN) == ε` 那条测试即红）
pub fn duration(secs: f64) -> f32 {
    // `!(secs > 0.0)` 一并覆盖 t<=0 与 NaN（NaN 与任何值比较都为假）
    if !(secs > 0.0) {
        return EPS;
    }
    (duration_raw(secs) as f32).clamp(EPS, 1.0)
}

/// 未截断的饱和原函数（f64）。独立出来只为一件事：**让回归锚能断言"严格 < 1"**。
/// `1 − e^(−20)`（10h）= 0.9999999979，而 f32 在 1.0 附近的间距 ≈ 1.19e-7，
/// 舍入后 f32 侧只剩 1.0——「3h 与 10h 不相等」在 f32 上仍成立（0.9975 vs 1.0），
/// 但严格上界只能在原始精度上验（见 `test_duration_is_monotonic_and_bounded`）。
fn duration_raw(secs: f64) -> f64 {
    1.0 - (-secs / DURATION_TAU_SECS as f64).exp()
}

/// Relevance 的三种情形（方案 §五.1 第 4 维）。
///
/// **判定在调用方**（它才知道"是不是切换点""上次决策是不是同因"），本层只做
/// 数值映射。三值封闭而不是传一个 0..1 的浮点：这样"关联度"永远只有三种可解释的
/// 取值，审计时看得出"为什么给这个分"，也杜绝了调用方随手拍一个 0.7 进来。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Relevance {
    /// 切换点 / 会话刚结束：事件本身就发生在"上下文变了"的时刻。乘法模型里
    /// 它不制造虚假价值，但它是最好的**开口时机**——变化中的事件更可能被注意到。
    SessionBoundary,
    /// 与当前 `ContextKind` 一致的**稳态**：事出常态，关联度低（0.3）。
    SteadySameContext,
    /// 与冷却窗内上一次决策**同因**（刚因为同一件事说过话）：几乎必然重复（0.1）。
    RepeatSameCause,
}

impl Relevance {
    /// 该情形的关联度取值。
    pub const fn score(self) -> f32 {
        match self {
            Relevance::SessionBoundary => 1.0,
            Relevance::SteadySameContext => 0.3,
            Relevance::RepeatSameCause => 0.1,
        }
    }
}

/// UserStateImpact = clamp(0.30 + 0.50·fatigue + 0.20·night, ε, 1)。
///
/// 底线 0.30 而非 0：这维回答的是"此刻这个人经不经得起一次打扰"。若取 0，
/// 白天不疲劳时整维归零 → 连乘积被拉到 ε 附近，"白天偶尔说句话"就永远不可能——
/// 那不是设计的意图（意图是"深夜更该关心"，不是"白天一律闭嘴"）。0.30 是
/// 中性的"可以听一句"，night 那 0.20 才是"深夜更需要人"的加成。
///
/// `fatigue` 由调用方传（0..1）；NaN/负数按 0 处理——脏输入归到**低分**侧
/// （低分 = 少打扰），与"宁可漏发"的全局取向一致。
pub fn user_state_impact(fatigue: f32, night: bool) -> f32 {
    let f = if fatigue > 0.0 { fatigue.min(1.0) } else { 0.0 };
    let n = if night { 0.20 } else { 0.0 };
    (0.30 + 0.50 * f + n).clamp(EPS, 1.0)
}

/// 饱和度 S = min(1, delivered_today / max_proactive_per_day)。
///
/// `max == 0`（未配置 / 配置降级 / 上限被设为 0）→ **S = 1.0（保守取满）**：
/// 分不出余量时宁可少说。这与 gate 的 fail-closed 同取安全侧——"读不到额度"
/// 绝不能等价于"额度无限"。
pub fn satiety(delivered_today: u32, max_proactive_per_day: u32) -> f32 {
    if max_proactive_per_day == 0 {
        return 1.0;
    }
    (delivered_today as f32 / max_proactive_per_day as f32).min(1.0)
}

// ── 评分输入 / 输出 ──────────────────────────────────────────────────────

/// 评分输入（纯数据）。**所有外部状态由调用方填**——本层不读配置、不读时钟、
/// 不查库、不碰 Win32（模块头「边界契约」）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScoreInput<'a> {
    /// 命中的规则 id（如 `"long_session_end"`）。查 `RULE_BASE_WEIGHTS`，
    /// 表外回退 0.40。
    pub rule_id: &'a str,
    /// 命中时前台应用的类别（提供 `importance_modifier()`）
    pub category: AppCategory,
    /// 命中时的上下文态。本层**不重复推断** `relevance`（那是调用方的判定，
    /// 它才知道切换点/冷却窗同因）；保留该字段是为了让 stats/审计能记录
    /// "当时在干什么"，也让将来给上下文加专属基权时无需改签名。
    pub context: ContextKind,
    /// 事件时长（秒）。与 `CompletedActivity::duration_secs`（u64）同源，
    /// 由调用方按需转换。
    pub duration_secs: f64,
    /// 关联度情形（三值，见 `Relevance`）
    pub relevance: Relevance,
    /// 近 7 日该 **(category, rule)** 命中数
    pub novelty_hit_count: u64,
    /// 近 7 日**全部**事件数（惊奇度的分母）
    pub novelty_total_count: u64,
    /// 疲劳度 0..1（调用方按近期活动统计给）
    pub fatigue: f32,
    /// 本地时间是否落在 [23:00, 05:00)
    pub night: bool,
    /// 当日已投递的主动交互次数（饱和度分子）
    pub delivered_today: u32,
    /// 当日主动交互上限（饱和度分母；0 = 未知 → 按满饱和处理）
    pub max_proactive_per_day: u32,
}

/// 五维分 + 饱和度 + 最终分（方案 §九 的 Scores）。
///
/// 每一维都**原样保留**（不是只留 care）：一个分数若能解释，就必须能回答
/// "是哪一维把它抬起来/压下去的"。这也是 `neva` 与 `care` 并列暴露的理由——
/// 审计视图要能看到"本地评分说该说，但决策论层算下来不值得"。
///
/// 线格式 camelCase（跨 IPC 给前端统计/审计用）；`serde` 与 `ts` 属性成对
/// （R21/R72，见 CLAUDE.md 反模式：ts rename_all 不影响 serde）。
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct Scores {
    /// 最终关心分（已乘饱和度惩罚，恒在 [0,1]）
    pub care: f32,
    /// 规则基权 × 类别调制
    pub importance: f32,
    /// 近 7 日惊奇度
    pub novelty: f32,
    /// 时长（指数饱和）
    pub duration: f32,
    /// 关联度
    pub relevance: f32,
    /// 用户此刻状态（疲劳 + 深夜）
    pub user_state: f32,
    /// 当日投递饱和度 [0,1]（0 = 还没说过，1 = 额度用尽）
    pub satiety: f32,
    /// NEVA 由决策论层（PR-8）填；本层不算，故 Option（`null` = 尚未计算）
    pub neva: Option<f32>,
}

/// 四档分流结果。前三档全本地（不花 LLM 的钱），只有 `CareLlmQueue` 会进 LLM。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Route {
    /// 不值得留痕
    Ignore,
    /// 当日短期层（痕量，不进长期记忆）
    ShortTerm,
    /// 长期记忆候选（可被 recall 命中）
    MemoryCandidate,
    /// 送 LLM 关怀队列（**唯一花 LLM 预算的档**）
    CareLlmQueue,
}

impl Route {
    /// 稳定短码（落 stats / 日志 / 审计；不随中文文案变动）。
    pub const fn as_str(self) -> &'static str {
        match self {
            Route::Ignore => "ignore",
            Route::ShortTerm => "short_term",
            Route::MemoryCandidate => "memory_candidate",
            Route::CareLlmQueue => "care_llm_queue",
        }
    }
}

// ── 评分与分流 ───────────────────────────────────────────────────────────

/// 单维的 WPM 项：`x^w`。**先 clamp 再取幂**——顺序不可颠倒：
/// 取幂之后再 clamp 会让 ε 保护不到值域（`0^0.2 = 0`，乘积已被打成 0 才去夹，
/// 归因信息已经丢了）；先 clamp 则每次取幂的底数都在 [ε,1] 内，`care > 0` 有保证。
fn wpm_term(x: f32, weight: f32) -> f32 {
    x.clamp(EPS, 1.0).powf(weight)
}

/// 唯一评分入口（纯函数）。详见模块头与各维度函数。
pub fn score(input: &ScoreInput<'_>) -> Scores {
    let imp = importance(input.rule_id, input.category);
    let nov = novelty(input.novelty_hit_count, input.novelty_total_count);
    let dur = duration(input.duration_secs);
    let rel = input.relevance.score();
    let usr = user_state_impact(input.fatigue, input.night);
    let sat = satiety(input.delivered_today, input.max_proactive_per_day);

    // 加权积：逐维取幂再连乘（不是加权和——见模块头）
    let product = wpm_term(imp, WEIGHTS.i)
        * wpm_term(nov, WEIGHTS.n)
        * wpm_term(dur, WEIGHTS.d)
        * wpm_term(rel, WEIGHTS.r)
        * wpm_term(usr, WEIGHTS.u);

    // 饱和度惩罚：用得越多越难再触发（S=1 时只剩 20%）
    let care = (product * (1.0 - SATIETY_PENALTY * sat)).clamp(0.0, 1.0);

    Scores {
        care,
        importance: imp,
        novelty: nov,
        duration: dur,
        relevance: rel,
        user_state: usr,
        satiety: sat,
        neva: None,
    }
}

/// 分档。阈值可从外部传（方案：默认 `DEFAULT_THRESHOLDS`），便于按用户偏好调松紧。
///
/// 边界归属：全部用 `>=`（左闭右开）——阈值点归**更高**一档，使"刚好达标"不被
/// 静默降级（用户调低阈值时期望的是"更容易达到"，不是"要超过一点才行"）。
/// NaN 会一路落到 `Ignore`：脏输入不打扰，取保守侧。
pub fn route(care: f32, thresholds: [f32; 3]) -> Route {
    let [t_ignore, t_memory, t_care] = thresholds;
    if care >= t_care {
        Route::CareLlmQueue
    } else if care >= t_memory {
        Route::MemoryCandidate
    } else if care >= t_ignore {
        Route::ShortTerm
    } else {
        Route::Ignore
    }
}

// ── 测试 ─────────────────────────────────────────────────────────────────

#[cfg(test)]
#[path = "scores_calibration_tests.rs"]
mod calibration_tests;

#[cfg(test)]
mod tests {
    use super::*;

    /// 中性基线输入（各用例只覆盖自己关心的一两个字段，`..base()` 补其余）：
    /// `app_distraction` × `Programming`（I = 0.50×1.0）、稳态关联、
    /// 无历史（N = 1.0）、零时长（D = ε）、不疲劳的白天（U = 0.30）、未饱和。
    fn base() -> ScoreInput<'static> {
        ScoreInput {
            rule_id: "app_distraction",
            category: AppCategory::Programming,
            context: ContextKind::Programming,
            duration_secs: 0.0,
            relevance: Relevance::SteadySameContext,
            novelty_hit_count: 0,
            novelty_total_count: 100,
            fatigue: 0.0,
            night: false,
            delivered_today: 0,
            max_proactive_per_day: 8,
        }
    }

    /// 权重必须是凸组合（Σ=1）。否则 `Scores::care` 的 [0,1] 契约被破坏：
    /// Σw>1 时满分事件会 >1（下游阈值语义全乱），Σw<1 时永远够不到高阈值。
    #[test]
    fn test_weights_form_convex_combination() {
        assert!(
            (WEIGHTS.sum() - 1.0).abs() < 1e-6,
            "Σw 必须为 1：{}",
            WEIGHTS.sum()
        );
        for (name, w) in [
            ("i", WEIGHTS.i),
            ("n", WEIGHTS.n),
            ("d", WEIGHTS.d),
            ("r", WEIGHTS.r),
            ("u", WEIGHTS.u),
        ] {
            assert!(w > 0.0 && w < 1.0, "权重 {name} 应在 (0,1)：{w}");
        }
        // I 最高、N 最低（方案 §五.1 的取值意图：规则重要性 > 惊奇度）
        assert!(
            WEIGHTS.i > WEIGHTS.n && WEIGHTS.i > WEIGHTS.d && WEIGHTS.i > WEIGHTS.r,
            "I 必须是最大权重"
        );
        assert!(
            WEIGHTS.n <= WEIGHTS.d && WEIGHTS.n <= WEIGHTS.r,
            "N 必须是（并列）最小权重"
        );
    }

    /// 时长维：指数饱和，**严格单调且有界**。
    /// 回归锚：线性裁剪会让 3h 与 10h 并列在满分（"陪一整天"与"陪三小时"不可区分）。
    #[test]
    fn test_duration_is_monotonic_and_bounded() {
        let d_10min = duration(600.0);
        let d_1h = duration(3600.0);
        let d_3h = duration(10_800.0);
        let d_10h = duration(36_000.0);

        // 量级锚（τ = 1800s：1 − e^(−t/τ)）
        assert!(
            (d_10min - 0.283).abs() < 1e-3,
            "10min ≈ 0.283，实际 {d_10min}"
        );
        assert!((d_1h - 0.865).abs() < 1e-3, "1h ≈ 0.865，实际 {d_1h}");
        assert!((d_3h - 0.9975).abs() < 1e-3, "3h ≈ 0.9975，实际 {d_3h}");

        // 严格单调（含长尾：3h → 10h 仍在上升，只是幅度极小）
        assert!(
            d_10min < d_1h && d_1h < d_3h && d_3h < d_10h,
            "必须严格单调：{d_10min} / {d_1h} / {d_3h} / {d_10h}"
        );
        // 有界
        assert!(d_3h < 1.0, "3h 必须严格小于 1：{d_3h}");
        assert!(d_10h <= 1.0, "10h 不得越过 1：{d_10h}");
        // 3h 与 10h **不相等**——线性裁剪在此必并列（两者都会被 min(1,·) 打平到 1.0）
        assert!(
            (d_3h - d_10h).abs() > 1e-3,
            "3h 与 10h 不得并列：{d_3h} vs {d_10h}"
        );
        // f32 侧 10h 已舍入到恰好 1.0（1 − e^(−20) ≈ 2.06e-9 < 1.0 处的间距 1.19e-7），
        // 故「严格 < 1」在原始精度（f64）上断言——饱和函数本身永远到不了 1：
        assert!(
            duration_raw(10_800.0) < duration_raw(36_000.0),
            "f64 原函数也必须严格递增"
        );
        assert!(
            duration_raw(36_000.0) < 1.0,
            "指数饱和严格小于 1（f32 舍入前）"
        );

        // 非正时长 / NaN → ε（不是 0，也不是 NaN）
        assert!((duration(0.0) - EPS).abs() < 1e-6);
        assert!((duration(-5.0) - EPS).abs() < 1e-6);
        assert!((duration(f64::NAN) - EPS).abs() < 1e-6, "NaN 输入归到 ε");
    }

    /// 惊奇度：罕见 ≈ 1，天天发生显著更低；三条边界（无历史 / 从未发生 / 次次发生）。
    #[test]
    fn test_novelty_rare_beats_daily() {
        let rare = novelty(1, 1000); // p̂=0.001 → 1.5 → 截到 1.0
        let daily = novelty(500, 1000); // p̂=0.5 → 1.0/6.6439 ≈ 0.151
        assert!((rare - 1.0).abs() < 1e-6, "极罕见应为满分：{rare}");
        assert!((daily - 0.151).abs() < 5e-3, "常见事件 ≈ 0.151：{daily}");
        assert!(daily < 0.5, "天天发生的事件必须显著低于罕见事件");

        // 单调：命中率越低，分越高
        assert!(novelty(1, 100) > novelty(10, 100));
        assert!(novelty(10, 100) > novelty(50, 100));
        // p_floor 边界：命中率恰为 1% → 满分（分母 log₂(100) 的设计含义）
        assert!((novelty(1, 100) - 1.0).abs() < 1e-6);

        // 边界三态
        assert!(
            (novelty(0, 0) - 1.0).abs() < 1e-6,
            "无历史 → 满分（冷启动不静音）"
        );
        assert!(
            (novelty(0, 12_345) - 1.0).abs() < 1e-6,
            "7 日内从未发生 → 满分"
        );
        assert!((novelty(10, 10) - EPS).abs() < 1e-6, "次次发生 → ε");
    }

    /// 同规则、同类别、同探索度、同关联度，只差用户状态：深夜+高疲劳必须高于白天+低疲劳。
    /// 这条锚把 U 维钉在分数上（否则"深夜更该关心"只是方案里的一句话）。
    #[test]
    fn test_late_night_long_session_beats_daytime_same_session() {
        let mk = |night: bool, fatigue: f32| ScoreInput {
            rule_id: "long_session_end",
            duration_secs: 5400.0,
            relevance: Relevance::SessionBoundary,
            night,
            fatigue,
            ..base()
        };
        let night = score(&mk(true, 1.0));
        let day = score(&mk(false, 0.1));

        // 除 U 外一切相同 → 差异只能来自 U
        assert_eq!(night.importance, day.importance);
        assert_eq!(night.novelty, day.novelty);
        assert_eq!(night.duration, day.duration);
        assert_eq!(night.relevance, day.relevance);
        assert_eq!(night.satiety, day.satiety);
        assert!((night.user_state - 1.0).abs() < 1e-6, "深夜+满疲劳 = 1.0");
        assert!((day.user_state - 0.35).abs() < 1e-6, "白天+低疲劳 = 0.35");

        // 深夜必须更高（U 的比值 1/0.35 经 0.20 次幂后仍显著）
        assert!(
            night.care > day.care,
            "深夜长会话必须高于白天同会话：{} vs {}",
            night.care,
            day.care
        );
        assert!(
            night.care > day.care * 1.2,
            "差距应显著（≈1.23×）：{} vs {}",
            night.care,
            day.care
        );
        // 且深夜这一侧确实够到了"要开口"的档位
        assert_eq!(route(night.care, DEFAULT_THRESHOLDS), Route::CareLlmQueue);
    }

    /// WPM 的核心性质：**不可补偿**。novelty 拉满也救不回 duration=ε；
    /// 而同样五个维度交给等权算术平均会得到明显更高的分——这正是选乘法模型的理由。
    #[test]
    fn test_wpm_is_non_compensatory() {
        let mk = |duration_secs: f64| ScoreInput {
            rule_id: "late_night",
            duration_secs,
            relevance: Relevance::RepeatSameCause,
            ..base()
        };
        let collapsed = score(&mk(0.0));
        assert!((collapsed.novelty - 1.0).abs() < 1e-6, "novelty 已拉满");
        assert!(
            (collapsed.duration - EPS).abs() < 1e-6,
            "duration 已贴地板 ε"
        );

        // ① 单维塌陷就把总分压到 MemoryCandidate 阈值之下，novelty 多高都没用
        assert!(
            collapsed.care < DEFAULT_THRESHOLDS[1],
            "ε 时长必须把总分压到 0.35 之下：{}",
            collapsed.care
        );

        // ② 等权算术平均会给出明显更高的分（≈0.45 vs ≈0.29）——1.0 的 novelty
        //    在算术平均里"补偿"了 0.05 的 duration，在 WPM 里则完全做不到
        let arith = (collapsed.importance
            + collapsed.novelty
            + collapsed.duration
            + collapsed.relevance
            + collapsed.user_state)
            / 5.0;
        assert!(
            arith > collapsed.care + 0.1,
            "算术平均 {arith} 应显著高于 WPM {}——这正是选 WPM 的意义",
            collapsed.care
        );

        // ③ 反证"不是所有情况都低"：只把 duration 换成 1h，其余维不动 → 分数必须显著上升
        //    （说明乘积里每一维都真实参与，塌陷是"这一维不可替代"，不是整体缩水）
        let with_duration = score(&mk(3600.0));
        assert_eq!(with_duration.novelty, collapsed.novelty);
        assert!(
            with_duration.care > collapsed.care * 1.5,
            "补回时长维应显著抬分：{} vs {}",
            with_duration.care,
            collapsed.care
        );
    }

    /// ε 下限的价值：所有维度贴地板时 `care` 仍严格大于 0——分档结果因此永远可归因
    /// （不塌成 0，也就不会出现"为什么是 0"答不出来的情况）。
    #[test]
    fn test_epsilon_floor_prevents_zero_collapse() {
        // 每个维度都能取到地板，但取不到 0
        assert!((duration(0.0) - EPS).abs() < 1e-6, "0 时长 → ε 而非 0");
        assert!((novelty(10, 10) - EPS).abs() < 1e-6, "次次发生 → ε 而非 0");

        // 极端输入：表外规则 × 最不相关类别 + 除 relevance 外全部贴地板 + 饱和度拉满
        let worst = score(&ScoreInput {
            rule_id: "no_such_rule_at_all",
            category: AppCategory::Media, // importance_modifier = 0.5
            duration_secs: 0.0,
            relevance: Relevance::RepeatSameCause, // 0.1（三值里最低）
            novelty_hit_count: 10,
            novelty_total_count: 10,
            fatigue: 0.0,
            night: false,
            delivered_today: 8,
            max_proactive_per_day: 8,
            ..base()
        });

        assert!((worst.importance - 0.20).abs() < 1e-6, "0.40 × 0.5 = 0.20");
        assert!(worst.care > 0.0, "ε 下限保证不塌成 0：{}", worst.care);
        assert!(
            worst.care > 0.01,
            "地板值仍可测量（≈0.024）：{}",
            worst.care
        );
        // 五个维度分量各自的合法区间（`care` 不在此列——它是乘积×惩罚，
        // 数学上可以低于 ε，见下面 > 0 的断言）
        for (name, v) in [
            ("importance", worst.importance),
            ("novelty", worst.novelty),
            ("duration", worst.duration),
            ("relevance", worst.relevance),
            ("user_state", worst.user_state),
        ] {
            assert!(v >= EPS, "{name} 不得低于 ε：{v}");
            assert!(v <= 1.0, "{name} 不得超过 1：{v}");
        }
        assert!(worst.care <= 1.0, "最终分不得超过 1：{}", worst.care);
        // 归因仍然成立：不是"0 分无法解释"，而是明确落到 Ignore
        assert_eq!(route(worst.care, DEFAULT_THRESHOLDS), Route::Ignore);
    }

    /// 饱和度：当日额度用尽的第 9 次投递必须被压到默认阈值之下——"silent 是常态"。
    #[test]
    fn test_satiety_suppresses_repeat_deliveries() {
        let mk = |delivered: u32, max: u32| ScoreInput {
            rule_id: "long_session_end",
            duration_secs: 3600.0,
            relevance: Relevance::SessionBoundary,
            fatigue: 1.0,
            night: true,
            delivered_today: delivered,
            max_proactive_per_day: max,
            ..base()
        };

        let fresh = score(&mk(0, 8));
        assert!(
            fresh.care >= DEFAULT_THRESHOLDS[2],
            "未饱和时这组输入应达 0.70 以上：{}",
            fresh.care
        );
        assert_eq!(route(fresh.care, DEFAULT_THRESHOLDS), Route::CareLlmQueue);
        assert!((fresh.satiety - 0.0).abs() < 1e-6);

        // 第 9 次（delivered_today = 8 已达上限）→ 压到阈值之下
        let exhausted = score(&mk(8, 8));
        assert!((exhausted.satiety - 1.0).abs() < 1e-6);
        assert!(
            exhausted.care < DEFAULT_THRESHOLDS[2],
            "额度用尽必须压到 0.70 之下：{}",
            exhausted.care
        );
        assert_ne!(
            route(exhausted.care, DEFAULT_THRESHOLDS),
            Route::CareLlmQueue,
            "饱和后不得再进 LLM 队列"
        );
        // 只压分、不改维度：五维原样保留（归因仍答得出"为什么这次没说"）
        assert_eq!(exhausted.importance, fresh.importance);
        assert_eq!(exhausted.novelty, fresh.novelty);
        assert_eq!(exhausted.duration, fresh.duration);
        assert_eq!(exhausted.relevance, fresh.relevance);
        assert_eq!(exhausted.user_state, fresh.user_state);

        // 分母未知（0 / 配置降级）→ 保守取满饱和：读不到额度 ≠ 额度无限
        assert!((score(&mk(0, 0)).satiety - 1.0).abs() < 1e-6);
        assert!((score(&mk(0, 0)).care - exhausted.care).abs() < 1e-6);
        // 超额也封顶在 1
        assert!((satiety(99, 8) - 1.0).abs() < 1e-6);
        // 中间态是连续衰减而非跳变（半额度 → 0.6 倍分）
        let half = score(&mk(4, 8));
        assert!((half.satiety - 0.5).abs() < 1e-6);
        assert!((half.care - fresh.care * 0.6).abs() < 1e-4);
    }

    /// 四档边界：阈值点归**更高**一档（左闭右开）。
    #[test]
    fn test_route_threshold_boundaries() {
        let t = DEFAULT_THRESHOLDS;
        assert_eq!(route(0.1499, t), Route::Ignore);
        assert_eq!(
            route(0.15, t),
            Route::ShortTerm,
            "0.15 归 ShortTerm（左闭）"
        );
        assert_eq!(route(0.3499, t), Route::ShortTerm);
        assert_eq!(
            route(0.35, t),
            Route::MemoryCandidate,
            "0.35 归 MemoryCandidate"
        );
        assert_eq!(route(0.6999, t), Route::MemoryCandidate);
        assert_eq!(route(0.70, t), Route::CareLlmQueue, "0.70 归 CareLlmQueue");
        // 两端兜底
        assert_eq!(route(0.0, t), Route::Ignore);
        assert_eq!(route(1.0, t), Route::CareLlmQueue);
        // 阈值可传（按用户偏好调松紧）
        assert_eq!(route(0.5, [0.55, 0.80, 0.90]), Route::Ignore);
        assert_eq!(route(0.5, [0.10, 0.20, 0.30]), Route::CareLlmQueue);
        // NaN → Ignore（脏输入不打扰，取保守侧）
        assert_eq!(route(f32::NAN, t), Route::Ignore);
        // 短码稳定（落 stats 后不得再变）
        assert_eq!(Route::Ignore.as_str(), "ignore");
        assert_eq!(Route::ShortTerm.as_str(), "short_term");
        assert_eq!(Route::MemoryCandidate.as_str(), "memory_candidate");
        assert_eq!(Route::CareLlmQueue.as_str(), "care_llm_queue");
    }

    /// 规则基权表：八条内置值 + 表外回退 0.40（中性偏低，不猜）。
    #[test]
    fn test_rule_base_weight_table_and_fallback() {
        assert!((rule_base_weight("long_session_end") - 0.85).abs() < 1e-6);
        assert!((rule_base_weight("late_night") - 0.80).abs() < 1e-6);
        assert!((rule_base_weight("focus_streak") - 0.75).abs() < 1e-6);
        assert!((rule_base_weight("away_return") - 0.55).abs() < 1e-6);
        assert!((rule_base_weight("app_distraction") - 0.50).abs() < 1e-6);
        assert!((rule_base_weight("app_closed") - 0.45).abs() < 1e-6);
        assert!((rule_base_weight("screen_unlock") - 0.40).abs() < 1e-6);
        assert!((rule_base_weight("battery_unplug") - 0.35).abs() < 1e-6);

        // 表外（含空串与大小写不符）→ 0.40
        assert!((rule_base_weight("unknown_rule") - 0.40).abs() < 1e-6);
        assert!((rule_base_weight("") - 0.40).abs() < 1e-6);
        assert!(
            (rule_base_weight("Long_Session_End") - 0.40).abs() < 1e-6,
            "大小写敏感：不做模糊匹配，避免拼错反而命中"
        );

        // 表自身与函数一致（防两处数值漂移）+ 值域合法
        assert_eq!(RULE_BASE_WEIGHTS.len(), 8, "内置规则应为 8 条");
        for &(id, w) in RULE_BASE_WEIGHTS {
            assert!(
                (rule_base_weight(id) - w).abs() < 1e-6,
                "表与函数必须一致：{id}"
            );
            assert!(w >= EPS && w <= 1.0, "{id} 的基权越界：{w}");
        }

        // 类别调制后 I 仍在 [ε,1]（调制系数 ≤1，故只会更低，不会越界）
        for c in [
            AppCategory::Working,
            AppCategory::Programming,
            AppCategory::Creating,
            AppCategory::Communicating,
            AppCategory::Browsing,
            AppCategory::Media,
            AppCategory::Gaming,
            AppCategory::Other,
        ] {
            let i = importance("long_session_end", c);
            assert!((EPS..=1.0).contains(&i), "{c:?} 的 I 越界：{i}");
        }
        // 同样的规则，编程现场高于影音现场（类别调制真的在起作用）
        assert!(
            importance("long_session_end", AppCategory::Programming)
                > importance("long_session_end", AppCategory::Media)
        );
    }

    /// 线格式：camelCase + `neva` 可为 null（跨 IPC 的统计/审计契约）。
    #[test]
    fn test_scores_serde_wire_is_camel_case_and_neva_nullable() {
        let s = score(&base());
        assert!(s.neva.is_none(), "本层不算 NEVA");

        let json = serde_json::to_string(&s).expect("serialize");
        assert!(json.contains("\"userState\""), "字段必须 camelCase：{json}");
        assert!(
            json.contains("\"neva\":null"),
            "未计算时必须为 null：{json}"
        );
        assert!(!json.contains("user_state"), "不得漏出 snake_case：{json}");

        let back: Scores = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, s, "往返必须等值（含 f32 位级）");

        // PR-8 回填 NEVA 后仍可往返
        let with_neva = Scores {
            neva: Some(0.42),
            ..s
        };
        let json = serde_json::to_string(&with_neva).expect("serialize");
        assert!(json.contains("\"neva\":0.42"), "{json}");
        assert_eq!(
            serde_json::from_str::<Scores>(&json).expect("deserialize"),
            with_neva
        );
    }
}
