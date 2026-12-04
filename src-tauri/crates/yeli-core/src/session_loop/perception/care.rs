// L3 Agent 核心层 — 关怀决策的纯逻辑（LLM 输出契约 + Horvitz NEVA + 时机引擎 + 延迟准入）
//
// 层级：L3 Agent 核心（`session_loop/perception/` 子树的**决策段**），宿主无关。
// 定位：设计稿（`docs/superpowers/specs/2026-09-13-windows-context-care-system-design.md`）
//       §六.3（严格 JSON 输出契约）/ §五.2（打扰判定的决策论数学）/ §四.2（TimingEngine）
//       / §五.2 末段 + §十四（DeferredCare 准入）的**纯函数那一半**。
//
// ★ 本文件只做纯函数：**没有** LLM 调用、**没有** `AppHandle`、**没有** async、
//   **没有** I/O、**没有**全局态；不读时钟（`now` 是入参）、不读配置（`lambda` 是入参）、
//   不落库（DeferredCare 的持久化在 `deferred.rs`，PR-9）。
//   所有外部状态由调用方填 —— 分工理由与 `gate.rs` / `scores.rs` 完全一致：
//   本层的职责是**判定**，不是采集；采集与接线（LLM 调用、anima 写入、落库）在
//   调用方，因此本层可被穷举测试，也不存在"还没喂给 LLM 就已经被 LLM 影响"的回路。
//
// 铁律（不变量 I-2）：`LLM → UI` 在类型层面不存在。本文件产出的 `CareDecision`
//   只是**建议**（`Interaction` 的三个变体从头到尾都只是建议，见 types.rs），
//   唯一出口仍是 `gate::evaluate`；`CareDecision` 里没有窗口句柄、没有投递能力、
//   没有 `AppHandle` —— 拿到它的人无法据此弹窗。
//
// 四段职责（自上而下，互不越权）：
//   1. LLM 输出契约：`parse_decision` 把 LLM 文本变成 `CareDecision`（**宽容外壳 +
//      严格内核**：容忍代码围栏与空白，不容忍缺字段/未知枚举/非法类型）。
//      解析失败返回 `Err` —— 回退由调用方做，且回退必须是**本地规则决策**而非"允许"。
//   2. NEVA：`NEVA = EVTA − ECA`（Horvitz 1999）。价值高 ≠ 该打扰。
//   3. 时机引擎：把 LLM 的时机建议与 NEVA 合成为"此刻说 / 稍后说 / 永不"。
//   4. 延迟准入：什么样的"稍后"值得进 DeferredCare 素材池（+ 过期时刻）。
//
// 规则：R12（非测试代码无 unwrap/expect/panic）、R2（零新增依赖）、
//       R21/R72（serde 与 ts-rs 属性成对）、R73（文件头注释）、R20（禁裸 serde_json::Value）

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::session_loop::perception::scores::Scores;
use crate::session_loop::perception::types::{ContextKind, Interaction, MemoryTarget, TimingHint};

// ═══════════════════════════════════════════════════════════════════════════
// 一、LLM 输出契约（设计稿 §六.3）
// ═══════════════════════════════════════════════════════════════════════════

/// `reason` 的字符上限（LLM 面契约：≤80 字）。
///
/// 按 `chars()` 计，**不是字节**：中文在 UTF-8 下一个字占 3 字节，按字节截断
/// 会在字符中间切开（得到半个码点 → 要么 panic、要么替换符），而 LLM 的 reason
/// 恰恰是中文为主。按字截断是唯一正确的口径。
pub const REASON_MAX_CHARS: usize = 80;

/// 交叉校验的警告标记（`CareWarning`）。
///
/// 为什么用**枚举**而不是一个 bool 或字符串：判定结果要进审计（`anima_care_decisions`
/// 与 stats），审计里"为什么这条被降级了"必须可枚举、可统计、可断言。字符串会在
/// 各处漂移（`"now_later"` / `"nowWithoutTiming"` …），bool 无法携带第二类警告
/// （将来若新增交叉校验项，bool 就得改成结构体，是本步就该避免的返工）。
///
/// 线格式 snake_case（与全项目一致，见 types.rs 的线格式说明）。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, rename_all = "snake_case")]
pub enum CareWarning {
    /// `interaction == now` 但 `timing != now`：LLM 自相矛盾，已按**保守侧**
    /// 把 `interaction` 降级为 `later`（`timing` 不动 —— 见 `CareDecision` 注释）。
    InteractionNowWithoutTimingNow,
}

impl CareWarning {
    /// 稳定短码（落 stats / 审计 / 日志；**不随中文文案变动**）。
    /// 与 serde 线格式同源（`test_care_decision_serde_wire` 断言两者一致）。
    pub const fn code(self) -> &'static str {
        match self {
            CareWarning::InteractionNowWithoutTimingNow => "interaction_now_without_timing_now",
        }
    }
}

/// 解析失败的原因。
///
/// **不区分得再细**：`serde_json` 的 message 已经带上了可定位的信息
/// （`missing field \`timing\`` / `unknown variant \`forever\`, expected one of …`），
/// 原样透传比在本地用字符串匹配错误消息去分类（脆弱、会随 serde_json 升级失效）更有用。
/// 唯一值得单独成变体的是 `Empty`：它几乎总是"流被截断/模型没产出内容"，
/// 与"格式不对"是两类完全不同的故障（前者查网络与超时，后者查 prompt）。
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CareParseError {
    /// 空输入（空串 / 纯空白 / 只有围栏）——通常是流被截断或模型没产生内容
    #[error("LLM 关怀决策输出为空（被截断或未产生内容）")]
    Empty,

    /// 结构不合法：缺字段、类型不符、**未知枚举值**、围栏外有多余文字。
    ///
    /// ★ 未知枚举值必须报错而**不是**静默落到默认值：默认值是 `none`/`never`，
    /// 静默降级会让"prompt 里的枚举拼写被改坏"这种真实故障表现为"AI 忽然变安静"
    /// —— 症状与原因完全脱钩，排查方向全错。同理，缺字段也不补默认值。
    #[error("LLM 关怀决策不是合法契约 JSON：{0}")]
    Invalid(String),
}

/// 剥离 LLM 常见的代码围栏包裹（```json … ```）与首尾空白。
///
/// **宽容外壳 + 严格内核**：外壳宽容是真实需求（模型习惯性套围栏，属风格而非错误，
/// 为此丢掉整条决策不划算）；内核严格（见 `RawDecision`）。
/// 但宽容**到此为止**：不剥前后说明文字、不做"从第一个 `{` 截到最后一个 `}`"的
/// 贪心提取 —— 后者会把 `{"a":1} 顺便 {…}` 之类的输出拼成一个看似合法的 JSON，
/// 让真正的格式故障变成静默的错值。宁可 `Err`（调用方回退本地规则决策，安全侧）。
///
/// 支持的形态：```json\n{…}\n``` / ```\n{…}\n``` / （无围栏）{…}；语言标记后的
/// **首个换行**之前的内容一律当作标记丢弃。围栏后没有换行（如 ` ```{…}``` ` 单行）
/// 视为"不是围栏结构"，原样交给 JSON 解析报错 —— 不猜。
fn strip_code_fence(raw: &str) -> &str {
    let trimmed = raw.trim();
    let Some(after_fence) = trimmed.strip_prefix("```") else {
        return trimmed;
    };
    let Some(newline) = after_fence.find('\n') else {
        return trimmed;
    };
    let body = after_fence[newline + 1..].trim();
    match body.strip_suffix("```") {
        Some(inner) => inner.trim_end(),
        // 尾部围栏缺失（输出被截断但 JSON 主体完整）也接受：主体是否合法由 JSON 解析裁决
        None => body,
    }
}

/// LLM 面的原始决策（**只有 LLM 会给的六个字段**）。
///
/// 为什么要和 `CareDecision` 分成两个类型：
///   ① `CareDecision` 有 `scores` / `rules_hit` / `warnings` 三个**本地填写**字段，
///      它们不是 LLM 的输出 —— 若直接反序列化进 `CareDecision`，就必须给这三个字段
///      写 `#[serde(default)]`，于是"缺字段"与"本地未填"在类型上不可区分。
///   ② 两个面的**字段命名口径不同是刻意的**：LLM 面（本文结构体）照设计稿 §六.3
///      的 prompt 字面用 `snake_case`（`care_level`）；IPC / 审计面（`CareDecision`）
///      用项目统一的 `camelCase`（`careLevel`）。分开一个结构体，这个映射只存在一处，
///      且由 `test_parse_rejects_unknown_enum_and_missing_field`（camelCase 键名被拒）
///      与 `test_care_decision_serde_wire`（审计面缺该键即反序列化失败）双向钉住。
///
/// 不写 `deny_unknown_fields`：多余字段（模型自己加的 `"note"` 之类）**容忍**。
/// 理由是对称性 —— 缺字段/错值会让语义不可用，必须 `Err`；而多一个没用的键不影响
/// 任何语义，为此丢掉整条决策（退化成"完全不理会 LLM 的判断"）是更差的失败模式。
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
struct RawDecision {
    care_level: f32,
    memory: MemoryTarget,
    interaction: Interaction,
    timing: TimingHint,
    confidence: f32,
    reason: String,
}

impl RawDecision {
    /// 交叉校验 + 归一化（**LLM 输出的唯一入口**，因此所有防御都在这里收口）。
    fn into_decision(self) -> CareDecision {
        let mut warnings = Vec::new();

        // 交叉校验（设计稿 §六.3 + §一#17）：interaction=now 必须 timing=now。
        // 矛盾时按**保守侧**取：把 interaction 降到 later（"稍后再说"），
        // timing 原样保留。为什么不动 timing：timing 是"什么时候可以说"的客观建议，
        // 而 interaction 是"要不要说"的主观意愿；矛盾时先收住**更强的那个断言**
        // （"现在就说"比"稍后说"强），而不是把客观时机也一起改坏。
        // 反向（timing=now 而 interaction=none）**合法**：她想说但不想弹窗 ——
        // 走对话内素材注入（§六.5），不是矛盾，故不产生警告。
        let mut interaction = self.interaction;
        if interaction == Interaction::Now && self.timing != TimingHint::Now {
            interaction = Interaction::Later;
            warnings.push(CareWarning::InteractionNowWithoutTimingNow);
        }

        CareDecision {
            care_level: clamp01(self.care_level),
            memory: self.memory,
            interaction,
            timing: self.timing,
            confidence: clamp01(self.confidence),
            reason: truncate_chars(&self.reason, REASON_MAX_CHARS),
            scores: scores_not_computed(),
            rules_hit: Vec::new(),
            warnings,
        }
    }
}

/// clamp 到 `[0, 1]`；NaN → `0.0`。
///
/// LLM 会给出 1.5 / -0.2（真实会遇到，规范也点名了），也可能给出溢出成 ±`inf` 的
/// 字面量（如 `1e400`）—— 后者由 `f32::clamp` 自然收进 1.0 / 0.0，只有 NaN 需要
/// 显式挡（`clamp` 对 NaN 返回 NaN）。NaN 归 0 取**保守侧**：这两个字段都是
/// "有多在意 / 有多确定"，脏值不该被读成"非常确定"，否则会抬高后续的投递意愿。
fn clamp01(v: f32) -> f32 {
    if v.is_nan() {
        0.0
    } else {
        v.clamp(0.0, 1.0)
    }
}

/// 按**字符**截断（不是字节）：中文按字节切会切坏 UTF-8。
///
/// 本层**不做**"剥离引号内疑似窗口标题"的启发式：无法可靠识别 —— 中文书名号、
/// 引号里的应用名、用户自己说的词与标题在同一条 reason 里无法区分，任何启发式
/// 都会误删正常内容（而漏删就等于没做），且会给人"已经做了隐私保护"的错觉。
/// 隐私由**上游 prompt 契约**保证（reason 不得含窗口标题，§六.2/§六.3），
/// 本层只做长度截断，边界在此写清（见模块头"四段职责"第 1 条）。
fn truncate_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

/// 反序列化缺省值：`scores` 由本地填（LLM 不产出），审计回放/测试里可能不带该键。
///
/// 全 0 + `neva: None` 表达的是「**尚未计算**」而不是「算出来是 0 分」——
/// 后者的标记是 `neva: Some(值)` 且 `care` 落在 Ignore 档。两者可区分是有意的：
/// 审计视图不该把"本地没算分"误读成"算出来不值得"。
fn scores_not_computed() -> Scores {
    Scores {
        care: 0.0,
        importance: 0.0,
        novelty: 0.0,
        duration: 0.0,
        relevance: 0.0,
        user_state: 0.0,
        satiety: 0.0,
        neva: None,
    }
}

/// 一次关怀决策（**LLM 建议 + 本地证据**的合体，审计与 IPC 的记录单元）。
///
/// 线格式 `camelCase`（跨 IPC 给前端审计视图；`serde` 与 `ts` 属性成对，R21/R72）；
/// 枚举值 snake_case（见 types.rs）。TS 绑定导出到 `src-tauri/bindings/`。
///
/// 字段分两类，**不可混淆**：
///   - LLM 给：`care_level` / `memory` / `interaction` / `timing` / `confidence` / `reason`
///   - 本地填：`scores` / `rules_hit`（+ `warnings` 由交叉校验产生）
/// 分开的理由是审计要能回答"她当时为什么这么说"——只看 LLM 的六个字段，答不出
/// "本地评分当时是多少、命中了哪些规则"，而那正是事后复盘与权重标定（§5.5）的输入。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct CareDecision {
    /// 她认为这条有多值得在意（已 clamp 到 [0,1]）
    pub care_level: f32,
    /// 记忆层级建议（**不是**"要不要记"的开关：`none` 也仍写低重要度痕量，不变量 I-1）
    pub memory: MemoryTarget,
    /// 互动建议（恒为建议，最终裁决在 `gate::evaluate`）
    pub interaction: Interaction,
    /// 时机建议（经 `decide_timing` 与我们自己的 NEVA 合成后才可执行）
    pub timing: TimingHint,
    /// 她对自己这次判断的把握（已 clamp 到 [0,1]）
    pub confidence: f32,
    /// 一句话理由（≤80 字，按字符截断；**内容由 prompt 约束不含窗口标题**）
    pub reason: String,

    /// 本地五维评分 + 饱和度（本层不算分，由调用方贴上来）
    #[serde(default = "scores_not_computed")]
    pub scores: Scores,
    /// 本次唤醒命中的本地规则 id（如 `["long_session_end"]`；同上，本地填）
    #[serde(default)]
    pub rules_hit: Vec<String>,
    /// 解析期的交叉校验警告（本地产生；空 = 无矛盾）
    #[serde(default)]
    pub warnings: Vec<CareWarning>,
}

impl CareDecision {
    /// 贴上本地证据（评分 + 命中规则）。调用方在 `parse_decision` 成功后立刻调用：
    /// 审计记录要么两者齐全，要么明确知道缺哪一半。
    pub fn with_local_context(mut self, scores: Scores, rules_hit: Vec<String>) -> Self {
        self.scores = scores;
        self.rules_hit = rules_hit;
        self
    }

    /// 回填 NEVA 到 `Scores::neva`（该字段的产出方就是本文件的决策论层，
    /// 见 `scores.rs` 对 `neva: Option<f32>` 的注释：`None` = 尚未计算）。
    pub fn with_neva(mut self, neva_value: f32) -> Self {
        self.scores.neva = Some(neva_value);
        self
    }

    /// 是否带某条警告（断言与审计筛选共用；避免各处写 `contains(&…)`）。
    pub fn has_warning(&self, warning: CareWarning) -> bool {
        self.warnings.contains(&warning)
    }
}

/// 严格解析 LLM 的关怀决策输出。
///
/// 契约（设计稿 §六.3）：
/// ```json
/// { "care_level": 0.0, "memory": "none|short_term|long_term",
///   "interaction": "none|now|later", "timing": "now|later|next_conversation|never",
///   "confidence": 0.0, "reason": "≤80字，不含窗口标题" }
/// ```
/// 行为：
///   - 容忍代码围栏与首尾空白（`strip_code_fence`）；其余一切偏差 → `Err`
///   - `care_level` / `confidence` clamp 到 [0,1]（LLM 会给出 1.5 / -0.2）
///   - `reason` 按**字符**截断到 `REASON_MAX_CHARS`
///   - 交叉校验 `interaction=now ⇒ timing=now`，矛盾按保守侧降级并记 `CareWarning`
///
/// ★ 失败**不返回**"允许"，而是返回 `Err`：调用方拿到 `Err` 必须回退到**本地规则
///   决策**（沿用 `scores::score` + `scores::route` 的结论，`interaction = none/later`）。
///   把回退放在调用方而不是这里，是因为"回退成什么"取决于本地评分的上下文
///   （本层不持有 `ScoreInput`，也不该假装持有）。本层的承诺只有一条：
///   **绝不因为解析失败而放行**。
pub fn parse_decision(raw: &str) -> Result<CareDecision, CareParseError> {
    let body = strip_code_fence(raw);
    if body.trim().is_empty() {
        return Err(CareParseError::Empty);
    }
    let raw_decision: RawDecision =
        serde_json::from_str(body).map_err(|err| CareParseError::Invalid(err.to_string()))?;
    Ok(raw_decision.into_decision())
}

// ═══════════════════════════════════════════════════════════════════════════
// 二、打扰判定：净期望收益（Horvitz NEVA，设计稿 §五.2）
// ═══════════════════════════════════════════════════════════════════════════

/// 打扰阈值 λ：`NEVA > λ` 才打扰。
///
/// 0.10 的作用是**防临界抖动**：NEVA 是连续量，λ=0 会让"收益比成本高 0.001"也算打扰，
/// 于是同一场景在相邻两次采样间反复越线（评分里任何一个维度的微小变化都能翻转结论），
/// 表现为"说了又说/说了又不说"。留 0.10 的余量等价于要求"净收益明显为正"。
pub const DEFAULT_NEVA_LAMBDA: f32 = 0.10;

/// 用户**正在与 AI 对话中**时的打扰成本。
///
/// 0.05 **压过任何 ContextKind**（比最便宜的 `Idle` 0.15 还低三倍）：用户已经主动
/// 开口 = 已经把机会窗口给出来了，此刻"说一句"的边际成本只是"在同一段对话里多提一句"
/// （不产生独立 UI），而收益是她真的会看到。这是 `gate.rs` 步骤 4 把"用户会话中"
/// 从"弹独立 UI"降级为"对话内素材注入"（§六.5）在**数学侧的对偶**：
/// 通道被降级，成本也必须同步降到最低，否则同一条关怀会因为"她正在聊天"而被
/// 公式判成"不划算"，与设计意图正好相反。
pub const ECI_USER_CHATTING: f32 = 0.05;

/// ECI 表的兜底值（表漏项时用）。取最贵 = 最不倾向打扰 —— 与全项目的
/// "分不出时取保守侧"一致：`Locked/Away` 也是 1.00，因为"投递无意义"就等于"成本拉满"。
const ECI_UNKNOWN_KIND_FALLBACK: f32 = 1.00;

/// 打扰成本表 `ECA = ECI(ContextKind)`，归一化 `(0, 1]`，越大越贵。
///
/// ★ **本表是唯一真相源**：`eci()` 查这张表，**不另写一份 `match`**。
///   为什么这件事是硬约束：同一份"此刻打扰多贵"的判定被 neva（本文件）、时机引擎、
///   deferred、stats/审计视图共同消费。若各处各写一份 `match`，改一处不改另一处就是
///   **静默的行为分叉** —— 同一个"在写代码"在评分侧算 0.90、在延迟池侧算 0.50，
///   两处各自都"自洽"，没有任何测试会失败，只能靠人去记住"还有第二份表"。
///   表 + 单点查表把"改一处生效于全部"变成结构性事实，并由
///   `test_eci_table_is_authoritative_and_covers_all_kinds` 逐值锚定。
///
/// 取值依据见设计稿 §5.2（Horvitz & Apacible 2003 的"愿意支付"度量）：
/// 中断恢复代价最高的深工作（心流/上下文重建）0.90 > 影音沉浸 0.80 > 窗口化游戏 0.70
/// > 可中断的浏览/沟通 0.50 > 最佳时机（空闲/未知）0.15。
pub const ECI_TABLE: &[(ContextKind, f32)] = &[
    (ContextKind::Idle, 0.15),
    (ContextKind::Unknown, 0.15),
    (ContextKind::Browsing, 0.50),
    (ContextKind::Communicating, 0.50),
    (ContextKind::Gaming, 0.70),
    (ContextKind::Media, 0.80),
    // ★ `Creating`（Word/PPT/Photoshop/剪映/Blender）规范表**未列**，本层补齐：
    //   它与 Programming/Working 同为**深度投入**（"改到一半的排版/构图"同样有
    //   上下文重建代价），故落进表中已有的最高工作档 0.90，而**不新造中间值**
    //   （0.85 之类）——规范只授权照抄已有档位，凭空多一个数字会让表失去可比性。
    //   取向也与"宁可漏发"一致：档位只高不低。
    (ContextKind::Creating, 0.90),
    (ContextKind::Programming, 0.90),
    (ContextKind::Working, 0.90),
    // Locked/Away：无人可扰，投递本身无意义（gate 侧另有 NO_VIEWER 硬拦）
    (ContextKind::Locked, 1.00),
    (ContextKind::Away, 1.00),
];

/// 打扰成本 `ECA = ECI(ContextKind, user_chatting)`。
///
/// `user_chatting` 优先于一切 kind（见 `ECI_USER_CHATTING` 的注释）。
pub fn eci(kind: ContextKind, user_chatting: bool) -> f32 {
    if user_chatting {
        return ECI_USER_CHATTING;
    }
    ECI_TABLE
        .iter()
        .find(|(k, _)| *k == kind)
        .map(|(_, v)| *v)
        .unwrap_or(ECI_UNKNOWN_KIND_FALLBACK)
}

/// `c_time` 下界：1.0 = "现在说并不比稍后更有用"（基准）。
pub const C_TIME_MIN: f32 = 1.0;
/// `c_time` 上界：2.0 = "现在说是明显更好的时机"（时间价值翻倍即封顶）。
pub const C_TIME_MAX: f32 = 2.0;
/// 深夜加成：1.0 → 1.6。
pub const C_TIME_NIGHT_BONUS: f32 = 0.6;

/// 时间价值系数 `c_time ∈ [1.0, 2.0]`：**只在"现在说确实更有用"时才 > 1.0**。
///
/// 目前只有一个场景满足这个条件：
///   - 深夜（`night`）→ **1.6**。深夜"早点休息"是有时效的（过了这个点，说了也白说，
///     她可能已经睡了）；但夜间的不确定性大（可能已睡着、可能在床上看手机），
///     故加成取中等，不取满。
///   - 否则 → **1.0**（基准：早说晚说一样）。
///
/// ★ **为什么这里没有"长时间投入刚结束"的加成**（2026-09-14 更正）：
///   本函数最初还给了 `long_session_ended` 一档 1.8 的加成，理由是"注意力刚释放，
///   此刻说能落到她正在想的事上"。它与本方案**自己的旗舰性质冲突**：
///   设计稿 §5.2 要求"连续写代码 4 小时后结束 → 必然 NEVA ≤ λ"，而
///   `NEVA = care·c_time − ECI`，门槛是 `care > (λ + ECI) / c_time`。
///   在 `Programming`（ECI 0.90）下：`c_time = 1.0` 时门槛是 **1.0**（`care ≤ 1`
///   恒不可能越过 → 性质成立）；`c_time = 1.8` 时门槛降到 **0.556**，而
///   "4 小时编程结束"这条最高权规则（I=0.85、R=1.0）当天未饱和时 care ≈ 0.80
///   → **会 Now**，性质被打破。c_time 是"时间价值"，不该承担"该不该说"的职责。
///   去掉加成后：白天的心流场景由**公式**保证不打扰，深夜场景仍可越过门槛
///   （`care > (0.10+0.90)/1.6 = 0.625`）——正是"深夜劝睡"该有的行为。
///   "刚结束心流"这个信号改由 [`eci_effective`] 以**成本**形式表达，
///   方向与"宁可漏发"一致。
pub fn c_time(night: bool) -> f32 {
    let t = if night {
        C_TIME_MIN + C_TIME_NIGHT_BONUS
    } else {
        C_TIME_MIN
    };
    t.clamp(C_TIME_MIN, C_TIME_MAX)
}

/// 打扰成本的**转移感知**版本：刚离开高成本上下文的一小段窗口内，仍按高成本计。
///
/// 为什么需要它（2026-09-14 补）：ECI 只按**当前**状态取值时，"用户刚结束
/// 4 小时编程、切到浏览器"会让成本从 0.90 瞬间掉到 0.50，那句"写了 4 小时了，
/// 歇会儿?"**立刻**就能越过 NEVA 门槛——而设计稿与参考提示词都明确要求这个时刻
/// **不要立刻问**。
///
/// 依据是认知心理学的**注意力残留**（attention residue，Leroy 2009）：任务切换后的
/// 数分钟内注意力仍在上一件事上，此时插入打断的恢复代价接近未曾离开。因此窗口内取
/// `max(当前, 刚离开的)`——**只在更保守的方向上生效**，绝不会因为转移而让打扰更容易。
///
/// 窗口取 3 分钟：足够覆盖"去查一眼文档就回来"这类短切，又短到不会把已真正离开的
/// 场景永久按高成本计（过了窗口，Browsing 就是 Browsing，该说就说）。
pub const ECI_TRANSITION_GRACE_SECS: i64 = 180;

/// 见 [`ECI_TRANSITION_GRACE_SECS`]。`last_changed_at` 取自 `activity::ContextState`
/// （上下文态**提交**时刻，不是候选时刻——候选期还没真正切过去）。
///
/// 时钟回拨（`now < last_changed_at`）按"不在窗口内"处理：宁可让成本回到当前值，
/// 也不要用一个负间隔把高成本窗口无限延长（那会让关怀永久闭嘴且无从发现）。
pub fn eci_effective(
    current: ContextKind,
    previous: Option<ContextKind>,
    last_changed_at: i64,
    now: i64,
    user_chatting: bool,
) -> f32 {
    if user_chatting {
        return ECI_USER_CHATTING;
    }
    let base = eci(current, false);
    let Some(prev) = previous else {
        return base;
    };
    let since = now.saturating_sub(last_changed_at);
    if since < 0 || since > ECI_TRANSITION_GRACE_SECS {
        return base;
    }
    base.max(eci(prev, false))
}

/// `NEVA = EVTA − ECA`，其中 `EVTA = care_score × c_time`。
///
/// 含义：**期望收益（EVTA）减去打扰成本（ECA）**。价值高不等于该打扰 ——
/// 一条"值得关心"的事件在深度工作现场说出来，成本可能吃掉全部收益。
///
/// 脏输入一律取**保守侧**（不打扰）：`care_score`/`c_time` 的 NaN 归到最低收益、
/// `eca` 的 NaN 归到最高成本。理由：本函数的输出直接决定"要不要打断一个人"，
/// 分不出时闭嘴的代价（漏一次问候）远小于乱说的代价（在心流里插一嘴）。
pub fn neva(care_score: f32, c_time: f32, eca: f32) -> f32 {
    let care = if care_score.is_nan() {
        0.0
    } else {
        care_score.clamp(0.0, 1.0)
    };
    let time_value = if c_time.is_nan() {
        C_TIME_MIN
    } else {
        c_time.clamp(C_TIME_MIN, C_TIME_MAX)
    };
    let cost = if eca.is_nan() {
        ECI_UNKNOWN_KIND_FALLBACK
    } else {
        eca.clamp(0.0, 1.0)
    };
    care * time_value - cost
}

/// 打扰判据：`NEVA > λ`。**严格大于**。
///
/// 恰好等于 λ 归"不打扰"：λ 本身就是"防临界抖动"的余量，等于 λ 意味着净收益只是
/// 刚好把成本吃平，没有余量可依赖 —— 边界归保守侧（宁可漏发）。
/// NaN 天然落到 `false`（NaN 与任何值比较都为假），与全文件的保守取向一致。
pub fn should_interrupt(neva_value: f32, lambda: f32) -> bool {
    neva_value > lambda
}

// ═══════════════════════════════════════════════════════════════════════════
// 三、时机引擎（设计稿 §四.2 TimingEngine）
// ═══════════════════════════════════════════════════════════════════════════

/// 时机裁决结果。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TimingDecision {
    /// 最终时机（可能已被 NEVA 降级，见 `decide_timing`）
    pub hint: TimingHint,
    /// 到点什么时刻才能说（epoch 秒）。
    ///
    /// ★ `None` 有**两种含义**，调用方必须结合 `hint` 读：
    ///   - `hint ∈ {Now, NextConversation, Never}` → **不存在时间等待**
    ///     （现在就能说 / 等用户开口 / 永远不说）
    ///   - `hint == Later` 且 kind ∈ {Programming, Working, Locked, Away} →
    ///     **等待事件而不是等待时刻**（等下一次状态变化 / 等人回来）。
    ///
    /// 为什么不用 `Some(now + 30min)` 这种伪造时刻来表达"等待事件"：那是在
    /// 凭空承诺"到点就能说"，而人可能还在心流里 —— 到点强行投递正是要避免的打扰。
    /// 用 `None` + `hint` 表达，则调用方必须显式处理"事件驱动等待"，
    /// 无法用一个 `now >= ready_at` 的比较把两种情况糊在一起。
    pub ready_at: Option<i64>,
}

impl TimingDecision {
    /// 此刻是否已到点（**只回答时间维度**）。
    ///
    /// `ready_at == None` 恒 `true`。注意这不等于"可以投递"：
    /// `hint == Later && ready_at == None` 是事件驱动等待（见 `ready_at` 的两种含义），
    /// 调用方必须另外判 `hint`。
    pub fn ready_by(self, now: i64) -> bool {
        self.ready_at.map_or(true, |t| now >= t)
    }

    /// 最终时机是否为"现在就投递"。
    pub fn is_now(self) -> bool {
        self.hint == TimingHint::Now
    }
}

/// 时机引擎的输入（纯数据，全部由调用方填）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TimingInput {
    /// 当前时刻（epoch 秒）
    pub now: i64,
    /// LLM 的时机建议（**只是建议**）
    pub hint: TimingHint,
    /// 当前上下文态（决定 `ready_at` 与 NO_VIEWER）
    pub kind: ContextKind,
    /// 决策论净收益（`neva(...)` 的结果；调用方算，因为只有它知道 c_time/ECI 的来源）
    pub neva_value: f32,
    /// 打扰阈值（默认 `DEFAULT_NEVA_LAMBDA`；由调用方传以便按用户偏好调松紧）
    pub lambda: f32,
    /// 本地关心分。
    ///
    /// ★ 本层**有意不读**它：`neva_value` 里已经含了 `care_score × c_time`，
    ///   再读一次就是**同一份证据被计入两次**（两处真相：一处是 `scores::score`
    ///   算出的分，一处是本地再判一次"够不够"），任何一处改动都会让两者漂移。
    ///   字段保留是因为它是决策审计必须落库的一列（`anima_care_decisions`），
    ///   且将来若要加"分数地板"类规则，入口就在此处 —— 但那是显式新增规则，
    ///   不是本层偷偷二次计入。
    pub care_score: f32,
    /// 该事件类型是否"**越晚越没用**"（如"该休息了"）——这类**不准入池**。
    ///
    /// 判据由调用方按事件类型给（规则表现场判定，本层不猜）：攒到明早再说
    /// "你昨晚该早点睡"不但无用，还像在挑刺 —— 延迟投递在这里是负收益，
    /// 故一旦不能此刻说，就只静默记记忆（`Never`）。
    pub expires_fast: bool,
}

/// `Later` 的"最早合适时刻"。
///
/// - `Programming` / `Working`：`None` —— 等**下一次状态变化**，不是等一个时刻
/// - `Locked` / `Away`：`None` —— 等**人回来**（回来是事件，不是时刻）
/// - 其余（`Idle` / `Unknown` / `Browsing` / `Communicating` / `Gaming` / `Media` /
///   `Creating`）：`Some(now)` —— 时间维度上现在就可以说，延迟的理由不在时间
///   （LLM 的 later 建议、或 NEVA 不足），真正能否投递另由 gate 的冷却/预算裁决
fn later_ready_at(kind: ContextKind, now: i64) -> Option<i64> {
    match kind {
        ContextKind::Programming | ContextKind::Working => None,
        ContextKind::Locked | ContextKind::Away => None,
        _ => Some(now),
    }
}

/// 时机裁决（**唯一入口**）。
///
/// 规则（设计稿 §四.2，逐条对应）：
///   1. `Never` → `Never`
///   2. `Now` + `NEVA > λ` + 非 NO_VIEWER → `Now`（`ready_at = None`）
///   3. `Now` + 条件不足 → **降级为 `Later`**（★ 见下）
///   4. `Later` → `Later` + `ready_at`（`later_ready_at`）
///   5. `NextConversation` → `NextConversation`（等用户开口，不是延迟弹窗）
///   6. `expires_fast` 且最终**不是** `Now` → `Never`
///
/// ★ 为什么"听 NEVA 不听 LLM"（第 3 条是这个文件里最重要的一行）：
///   LLM 只看得到"这件事意味着什么"（语义），看不到"此刻打断她值不值"（成本）——
///   它的上下文里没有 `c_time`/ECI，也不知道她刚写完四小时代码还是刚切过来三秒。
///   NEVA 恰恰是把**客观状态**折进决策的那一半。两者冲突时若听 LLM，
///   等于让"语义判断"覆盖"成本判断"，一个 `interaction: "now"` 就能在心流里弹窗 ——
///   而这正是 HARD_BLOCK 之外最需要防的那种打扰。故：LLM 有权说"这事重要"，
///   无权说"现在必须说"。注意这是**单向**的：NEVA 说划算而 LLM 说 `never`，
///   本层照样尊重 `Never`（她认为不该提，就不提）—— 权限只在"收住"方向。
///
/// ★ 为什么"越晚越没用"的事件不准入池（第 6 条）：延迟投递的前提是
///   "晚一点说仍然（接近）有用"。这个前提对"该休息了"不成立 —— 时间越晚，
///   说它越像事后指责（"你昨晚又熬夜了"），收益随时间**递减而非递增**。
///   故这类事件一旦错过此刻，就只静默记记忆（`Never`），不进 DeferredCare 素材池。
///   这是对参考提示词 §八的收紧（设计稿 §一#7）。
pub fn decide_timing(input: &TimingInput) -> TimingDecision {
    let base = match input.hint {
        TimingHint::Never => TimingDecision {
            hint: TimingHint::Never,
            ready_at: None,
        },
        TimingHint::NextConversation => TimingDecision {
            hint: TimingHint::NextConversation,
            ready_at: None,
        },
        TimingHint::Now => {
            // 复用 `should_interrupt` 而不是就地写 `>`：让"什么是划算"只有一个定义
            // （若将来 λ 的语义变成"含余量的复合判据"，这里自动跟随，不会漂移）
            if should_interrupt(input.neva_value, input.lambda) && !input.kind.is_no_viewer() {
                TimingDecision {
                    hint: TimingHint::Now,
                    ready_at: None,
                }
            } else {
                // 降级：LLM 说现在，NEVA/客观状态说不划算 → 听 NEVA（见上方 ★）
                TimingDecision {
                    hint: TimingHint::Later,
                    ready_at: later_ready_at(input.kind, input.now),
                }
            }
        }
        TimingHint::Later => TimingDecision {
            hint: TimingHint::Later,
            ready_at: later_ready_at(input.kind, input.now),
        },
    };

    // 「越晚越没用」的最终收口：**一旦不是 Now 就不给任何延迟投递的机会**。
    // 放在最后判，因为它约束的是"最终结论"而不是某条分支 —— 这样将来加分支时
    // 不会漏掉这条规则（第 3 条的降级结果同样会被它收走）。
    if input.expires_fast && base.hint != TimingHint::Now {
        return TimingDecision {
            hint: TimingHint::Never,
            ready_at: None,
        };
    }
    base
}

// ═══════════════════════════════════════════════════════════════════════════
// 四、延迟关怀准入（设计稿 §五.2 末段 + §十四）
// ═══════════════════════════════════════════════════════════════════════════

/// 延迟关怀的三种来源（落 `anima_deferred_care.kind`，故码值是契约）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DeferredKind {
    /// 长时间工作会话刚结束
    LongWorkSession,
    /// 深夜仍在使用（次日 12:00 前有效）
    LateNight,
    /// 离开后回来
    AwayReturn,
}

impl DeferredKind {
    /// 稳定短码（落库 / 日志 / 审计；**不随文案变动**，与设计稿 §九 的列值一致）。
    pub const fn as_str(self) -> &'static str {
        match self {
            DeferredKind::LongWorkSession => "long_work_session",
            DeferredKind::LateNight => "late_night",
            DeferredKind::AwayReturn => "away_return",
        }
    }
}

/// 准入判定的**稳定码**（落 stats / 日志；不随中文文案变动）。
/// 与 `DenyReason::code()`（gate.rs）同风格：先有码，再有人读的文案。
pub const DEFER_REASON_ELIGIBLE: &str = "eligible";
pub const DEFER_REASON_EXPIRES_FAST: &str = "expires_fast";
pub const DEFER_REASON_CARE_TOO_LOW: &str = "care_score_below_min";
pub const DEFER_REASON_NEVA_TOO_HIGH: &str = "neva_above_lambda";

/// 准入的分数地板（设计稿 §5.2：`CareScore ≥ 0.45`）。
///
/// 0.45 的语义：这条事件本身得**先够得上"值得记住并挑时机说"**。低于它的事件
/// 连进池的资格都没有（它们走 Silent Memory：仍写记忆，但不占素材池）。
/// 注意它**低于** LLM 唤醒阈值 0.70 —— 入池比唤醒便宜（不花钱），
/// 所以地板可以更低；但也不能没有地板，否则池子会被噪声填满（§八.1 的常驻内存预算
/// 只给 DeferredCare 50 条）。
pub const DEFER_MIN_CARE_SCORE: f32 = 0.45;

/// `LongWorkSession` 的保鲜期（+24h，对齐配置键 `perception.care.deferred_ttl_hours`）。
pub const DEFER_TTL_LONG_WORK_SECS: i64 = 24 * 3600;
/// `AwayReturn` 的保鲜期（+6h）：回来后六小时内提"刚才你不在"才自然。
pub const DEFER_TTL_AWAY_RETURN_SECS: i64 = 6 * 3600;
/// `LateNight` 的截止小时（**次日 12:00** 本地时刻）。
///
/// 为什么是次日 12:00 而不是 +24h：深夜关怀的时效锚是"**睡醒之后**"。
/// "昨晚又熬夜了"在第二天上午说还成立，到了第二天深夜就变成又一次深夜唠叨
/// （而且可能又撞上"她正在熬夜"的当下事件）。用本地日历的 12:00 表达，
/// 语义与用户的作息对齐；`+86400` 会在"现在是凌晨 3 点"时把截止推到次日凌晨 3 点
/// （人正在睡觉，等于作废）。
pub const LATE_NIGHT_EXPIRY_HOUR: u32 = 12;

/// 准入判定结果（`reason` 恒有值：可解释性优先于省一个字段）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeferredEligibility {
    /// 是否准入 DeferredCare 素材池
    pub eligible: bool,
    /// 判定码（`DEFER_REASON_*`；**恒有值**，准入与拒绝都可统计）
    pub reason: &'static str,
}

impl DeferredEligibility {
    const fn yes() -> Self {
        Self {
            eligible: true,
            reason: DEFER_REASON_ELIGIBLE,
        }
    }

    const fn no(reason: &'static str) -> Self {
        Self {
            eligible: false,
            reason,
        }
    }
}

/// 延迟准入的输入（纯数据）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DeferInput {
    /// 来源类型（决定 `expires_at`，也决定"越晚越没用"的默认取向）
    pub kind: DeferredKind,
    /// 本地关心分（地板 `DEFER_MIN_CARE_SCORE`）
    pub care_score: f32,
    /// 决策论净收益
    pub neva_value: f32,
    /// 打扰阈值
    pub lambda: f32,
    /// 是否"越晚越没用"（见 `TimingInput::expires_fast`）
    pub expires_fast: bool,
}

/// 延迟准入判据：三条**同时**满足才准入。
///
///   ① `!expires_fast`（越晚越没用的事件不准入池）
///   ② `care_score >= 0.45`（够得上"值得挑时机说"）
///   ③ `neva_value <= λ`（现在说**不**划算 —— 延迟是"此刻不划算"的补偿手段）
///
/// ★ 为什么三条缺一不可、且③不能反：
///   - 少了①：池子里会堆"该休息了"这类**只会随时间贬值**的条目，到点了投递出去
///     比不说更糟（见 `decide_timing` 第 6 条的论证）。
///   - 少了②：池子被低价值噪声填满（内存预算只有 50 条），高价值条目会被挤掉。
///   - 少了③（或在 `NEVA > λ` 时也入池）：延迟变成"想晚点说"的表达渠道 ——
///     而此刻说划算时**现在就该说**，入池等于把一次正当的即时关怀莫名推迟，
///     且会让"池里有货"不再意味着"刚才没机会说"，三处消费方（Idle 迁移 /
///     用户开聊注入 / spontaneous grounding）的语义一起被污染。
///
/// NaN 处理：两条数值判据写成 `!(x >= y)` / `!(x <= y)` —— **这不是风格差异，是 NaN 的分岔**：
/// 守卫式写法里 `if x < y { 拒绝 }` 在 NaN 时求值为假 ⇒ NaN 会被**准入**，正好是不保守的那一侧；
/// 而 `!(x >= y)` 恒把 NaN 送进拒绝分支（脏输入不打扰人）。⇒ clippy 的
/// `neg_cmp_op_on_partial_ord` 在这里是**误报**：按它的建议"化简"会静默改变脏输入下的打扰行为。
/// 已有测试钉住这条不变量（`tests` 里 `care_score` / `neva_value` / `lambda` 三个 NaN 用例）。
#[allow(clippy::neg_cmp_op_on_partial_ord)] // 见下方「NaN 处理」：负号是语义，不是绕弯
pub fn defer_eligibility(input: &DeferInput) -> DeferredEligibility {
    if input.expires_fast {
        return DeferredEligibility::no(DEFER_REASON_EXPIRES_FAST);
    }
    if !(input.care_score >= DEFER_MIN_CARE_SCORE) {
        return DeferredEligibility::no(DEFER_REASON_CARE_TOO_LOW);
    }
    if !(input.neva_value <= input.lambda) {
        return DeferredEligibility::no(DEFER_REASON_NEVA_TOO_HIGH);
    }
    DeferredEligibility::yes()
}

/// `LateNight` 的过期时刻 = **次日 12:00（本地时区）**。
///
/// 实现要点（每条都踩过一次就会知道）：
///   - 用 `chrono::Local` 而非 UTC：用户说的"明天中午"是墙上时钟，不是 UTC 偏移量。
///   - 用**日历加一天**（`checked_add_days`）而不是 `now + 86400`：跨月/跨年
///     （1/31 → 2/1、12/31 → 1/1）与夏令时切换都必须正确；`+86400` 在
///     "现在是 23:30"时会落到次日 23:30（人都睡了一整轮了）。
///   - 本地结果**歧义**（夏令时回拨，同一墙上时刻出现两次）→ 取**更早**的一侧：
///     更早过期 = 更不倾向延迟投递，取保守侧。
///   - 本地结果**不存在**（夏令时前拨跳过 12:00，极罕见，中国无夏令时）→ `None`，
///     由调用方回退并 `warn`（**不 panic**，R12）。
fn next_local_noon(now: i64) -> Option<i64> {
    use chrono::{Local, LocalResult, NaiveTime, TimeZone};

    let datetime = match Local.timestamp_opt(now, 0) {
        LocalResult::Single(d) => d,
        LocalResult::Ambiguous(d, _) => d, // epoch → 本地不会歧义；防御性取更早的一侧
        LocalResult::None => return None,
    };

    let tomorrow = datetime
        .date_naive()
        .checked_add_days(chrono::Days::new(1))?;
    let noon = NaiveTime::from_hms_opt(LATE_NIGHT_EXPIRY_HOUR, 0, 0)?;

    match Local.from_local_datetime(&tomorrow.and_time(noon)) {
        LocalResult::Single(t) => Some(t.timestamp()),
        LocalResult::Ambiguous(earliest, _latest) => Some(earliest.timestamp()),
        LocalResult::None => None,
    }
}

/// 过期时刻（epoch 秒）：到期即静默淘汰（设计稿 §一#7 的硬规则"过期优先于投递"）。
///
/// - `LongWorkSession` → `now + 24h`
/// - `LateNight` → 次日 12:00（本地时区；见 `next_local_noon`）
/// - `AwayReturn` → `now + 6h`
///
/// 本地时间取不到时（时区库异常/历法越界）回退 `now + 24h` 并 `warn`：
/// 用 `tracing::warn!` 而不是 `log::*`/`emit_log` —— core 内非 command 上下文
/// 没有 `AppHandle`，项目惯例就是 `tracing`（见 Cargo.toml 对该依赖的注释）。
/// 回退值取 24h（最长保鲜期）而不是 0（立即过期）：过期时刻算不出来时，
/// 宁可让条目多活一会儿（下次采样会重新判），也不要静默丢掉一条已经准入的关怀。
pub fn expires_at(kind: DeferredKind, now: i64) -> i64 {
    match kind {
        DeferredKind::LongWorkSession => now.saturating_add(DEFER_TTL_LONG_WORK_SECS),
        DeferredKind::AwayReturn => now.saturating_add(DEFER_TTL_AWAY_RETURN_SECS),
        DeferredKind::LateNight => match next_local_noon(now) {
            Some(t) => t,
            None => {
                tracing::warn!(
                    "DeferredCare(LateNight): 本地『次日 12:00』不可得（时区/历法异常），\
                     过期时刻回退 now+24h"
                );
                now.saturating_add(DEFER_TTL_LONG_WORK_SECS)
            }
        },
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// 测试
// ═══════════════════════════════════════════════════════════════════════════

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_loop::perception::scores::{score, Relevance, ScoreInput};
    use crate::session_loop::perception::types::AppCategory;

    /// LLM 面的合法输出（**六个字段齐全**，键名照设计稿 §六.3 的字面：snake_case）
    const VALID_JSON: &str = r#"{
  "care_level": 0.72,
  "memory": "long_term",
  "interaction": "now",
  "timing": "now",
  "confidence": 0.8,
  "reason": "连续写代码四小时了，问一句要不要歇会儿"
}"#;

    /// 合法决策的六个字段（LLM 面口径：键名 snake_case）。
    const BASE_FIELDS: [(&str, &str); 6] = [
        ("care_level", "0.5"),
        ("memory", "\"short_term\""),
        ("interaction", "\"none\""),
        ("timing", "\"later\""),
        ("confidence", "0.5"),
        ("reason", "\"ok\""),
    ];

    fn render(fields: &[(&str, &str)]) -> String {
        let body = fields
            .iter()
            .map(|(k, v)| format!("\"{k}\":{v}"))
            .collect::<Vec<_>>()
            .join(",");
        format!("{{{body}}}")
    }

    /// 六个字段齐全的决策 JSON，可逐字段覆写（未知键追加到末尾）。
    ///
    /// 用**参数化构造**而不是字符串替换：替换式写法在字段顺序/尾逗号变化时会静默
    /// 失配（`replace` 找不到就原样返回，测试于是"测了个没改过的输入"却仍然通过）。
    fn full_json(over: &[(&str, &str)]) -> String {
        let mut fields = BASE_FIELDS.to_vec();
        for (key, value) in over {
            match fields.iter_mut().find(|(name, _)| name == key) {
                Some(slot) => slot.1 = value,
                None => fields.push((key, value)),
            }
        }
        render(&fields)
    }

    /// 与 `full_json` 同一份字段定义，但**故意省掉一个字段**（缺字段用例）。
    fn json_without_field(skip: &str) -> String {
        let fields: Vec<(&str, &str)> = BASE_FIELDS
            .into_iter()
            .filter(|(name, _)| *name != skip)
            .collect();
        render(&fields)
    }

    // ── 一、LLM 输出契约 ────────────────────────────────────────────────────

    #[test]
    fn test_parse_valid_full_json() {
        let d = parse_decision(VALID_JSON).expect("六个字段齐全的 JSON 必须解析成功");

        assert!(
            (d.care_level - 0.72).abs() < 1e-6,
            "care_level: {}",
            d.care_level
        );
        assert_eq!(d.memory, MemoryTarget::LongTerm);
        assert_eq!(d.interaction, Interaction::Now);
        assert_eq!(d.timing, TimingHint::Now);
        assert!(
            (d.confidence - 0.8).abs() < 1e-6,
            "confidence: {}",
            d.confidence
        );
        assert_eq!(d.reason, "连续写代码四小时了，问一句要不要歇会儿");

        // 本地字段**不由 LLM 填**：解析结果里必须是"尚未计算"而不是任何猜测值
        assert_eq!(d.scores, scores_not_computed());
        assert!(
            d.scores.neva.is_none(),
            "NEVA 由决策论层回填，解析期应为 None"
        );
        assert!(d.rules_hit.is_empty(), "规则命中由本地评分层给");
        assert!(d.warnings.is_empty(), "合法的 now+now 组合不该有任何警告");

        // 六个枚举的**每一个变体**都要能解析（表驱动：漏一个变体 = prompt 契约漏一处）
        for (m, want) in [
            ("none", MemoryTarget::None),
            ("short_term", MemoryTarget::ShortTerm),
            ("long_term", MemoryTarget::LongTerm),
        ] {
            let raw = full_json(&[("memory", &format!("\"{m}\""))]);
            assert_eq!(
                parse_decision(&raw).expect("memory 变体").memory,
                want,
                "{m}"
            );
        }
        for (t, want) in [
            ("now", TimingHint::Now),
            ("later", TimingHint::Later),
            ("next_conversation", TimingHint::NextConversation),
            ("never", TimingHint::Never),
        ] {
            let raw = full_json(&[("timing", &format!("\"{t}\""))]);
            assert_eq!(
                parse_decision(&raw).expect("timing 变体").timing,
                want,
                "{t}"
            );
        }
        for (i, want) in [
            ("none", Interaction::None),
            ("now", Interaction::Now),
            ("later", Interaction::Later),
        ] {
            let raw = full_json(&[("interaction", &format!("\"{i}\""))]);
            let got = parse_decision(&raw).expect("interaction 变体");
            if want == Interaction::Now {
                // now + later(timing) 是矛盾组合 → 被交叉校验接住并降级（详见下一个测试）
                assert_eq!(got.warnings.len(), 1, "now+later 必须被交叉校验接住");
                assert_eq!(got.interaction, Interaction::Later);
            } else {
                assert_eq!(got.interaction, want, "{i}");
                assert!(got.warnings.is_empty(), "{i} 不该有警告");
            }
        }
    }

    #[test]
    fn test_parse_tolerates_code_fence_and_whitespace() {
        // ① 围栏 + 首尾空白：真实会遇到（模型习惯），属"宽容外壳"
        for raw in [
            format!("```json\n{VALID_JSON}\n```"),
            format!("```JSON\n{VALID_JSON}\n```"),
            format!("```\n{VALID_JSON}\n```"),
            format!("\n\n\t{VALID_JSON}  \n\r\n"),
            format!("```json\r\n{VALID_JSON}\r\n```"),
            format!("```json\n{VALID_JSON}"), // 尾围栏被截断但主体完整
        ] {
            let d = parse_decision(&raw).unwrap_or_else(|e| panic!("应容忍外壳：{raw:?} → {e}"));
            assert_eq!(d.memory, MemoryTarget::LongTerm, "值必须与裸 JSON 一致");
            assert_eq!(d.timing, TimingHint::Now);
        }

        // ② 宽容**到此为止**：围栏前后的说明文字不容忍（那意味着模型没有遵守
        //    "只输出 JSON"的契约，是 prompt 失效的信号，不该被本地吞掉）
        for raw in [
            format!("这是决策：\n```json\n{VALID_JSON}\n```"),
            format!("```json\n{VALID_JSON}\n```\n希望有帮助！"),
            format!("好的，我来分析一下。{VALID_JSON}"),
            format!("{VALID_JSON}\n（以上）"),
        ] {
            assert!(
                parse_decision(&raw).is_err(),
                "多余文字必须 Err（只容忍围栏与空白）：{raw:?}"
            );
        }

        // ③ 空/纯空白 → Empty（与"格式错误"分开归因：它通常意味着流被截断）
        for raw in ["", "   ", "\n\t", "```json\n```"] {
            assert_eq!(
                parse_decision(raw),
                Err(CareParseError::Empty),
                "raw={raw:?}"
            );
        }
    }

    #[test]
    fn test_parse_clamps_out_of_range_floats() {
        let d = parse_decision(&full_json(&[("care_level", "1.5"), ("confidence", "-0.2")]))
            .expect("越界浮点必须被 clamp 而不是拒绝");
        assert_eq!(d.care_level, 1.0, "1.5 → 1.0");
        assert_eq!(d.confidence, 0.0, "-0.2 → 0.0");

        // 两端与正常值：不越界的一律**原样保留**（clamp 不是"归一化"，不许缩放假数据）
        for (care, conf, want_care, want_conf) in [
            (-99.0_f32, 99.0_f32, 0.0_f32, 1.0_f32),
            (0.0, 0.0, 0.0, 0.0),
            (1.0, 1.0, 1.0, 1.0),
            (0.33, 0.66, 0.33, 0.66),
        ] {
            let raw = full_json(&[
                ("care_level", &care.to_string()),
                ("confidence", &conf.to_string()),
            ]);
            let d = parse_decision(&raw).unwrap_or_else(|e| panic!("{raw} → {e}"));
            assert_eq!(d.care_level, want_care, "care={care}");
            assert_eq!(d.confidence, want_conf, "conf={conf}");
        }
    }

    #[test]
    fn test_parse_reason_truncated_to_80_chars_by_chars_not_bytes() {
        let long = "关".repeat(200);
        assert_eq!(long.chars().count(), 200);
        let d = parse_decision(&full_json(&[("reason", &format!("\"{long}\""))])).expect("parse");

        assert_eq!(
            d.reason.chars().count(),
            REASON_MAX_CHARS,
            "按字符截断到 80"
        );
        assert_eq!(
            d.reason,
            "关".repeat(REASON_MAX_CHARS),
            "截的是前 80 字，不是别的"
        );
        // 合法性锚：80 个中文字 = 240 字节；按字节截 80 会切出半个码点
        assert_eq!(
            d.reason.as_bytes().len(),
            80 * '关'.len_utf8(),
            "必须是 80 个完整字符"
        );
        assert_eq!(d.reason.len(), 240);
        // 截断产物仍是合法 UTF-8（不是从中间切开得到的半个码点）
        assert_eq!(
            std::str::from_utf8(d.reason.as_bytes()).expect("合法 UTF-8"),
            d.reason
        );

        // 恰好 80 字不动；79 字不动；空 reason 允许（长度不是语义约束）
        for n in [0_usize, 79, 80] {
            let s = "字".repeat(n);
            let d = parse_decision(&full_json(&[("reason", &format!("\"{s}\""))])).expect("parse");
            assert_eq!(d.reason.chars().count(), n, "n={n} 不该被改动");
        }
    }

    #[test]
    fn test_parse_rejects_unknown_enum_and_missing_field() {
        // ① 未知枚举值 → Err（**不静默落默认值**：那会把"prompt 失效"伪装成"AI 变安静"）
        for bad in [
            full_json(&[("memory", "\"forever\"")]),
            full_json(&[("timing", "\"soon\"")]),
            full_json(&[("interaction", "\"maybe\"")]),
        ] {
            match parse_decision(&bad) {
                Err(CareParseError::Invalid(msg)) => {
                    assert!(
                        msg.contains("unknown variant"),
                        "错误消息必须能定位到坏值（排查 prompt 失效靠它）：{msg}"
                    );
                }
                other => panic!("未知枚举值必须 Err：{bad} → {other:?}"),
            }
        }

        // ② 缺字段 → Err（**不补默认值**：缺 timing 不能被静默当成 never）
        for field in [
            "care_level",
            "memory",
            "interaction",
            "timing",
            "confidence",
            "reason",
        ] {
            let raw = json_without_field(field);
            assert!(!raw.contains(&format!("\"{field}\":")), "构造错误：{raw}");
            match parse_decision(&raw) {
                Err(CareParseError::Invalid(msg)) => {
                    assert!(
                        msg.contains("missing field"),
                        "缺 {field} 应报 missing field：{msg}"
                    );
                }
                other => panic!("缺 {field} 必须 Err：{raw} → {other:?}"),
            }
        }

        // ③ 类型不符 → Err
        for raw in [
            full_json(&[("care_level", "\"high\"")]),
            full_json(&[("reason", "42")]),
            full_json(&[("memory", "null")]),
            // JSON 本身的语法错误
            "{not json at all}".to_string(),
        ] {
            assert!(parse_decision(&raw).is_err(), "必须 Err：{raw}");
        }

        // ④ LLM 面的键名是 snake_case（照设计稿 §六.3 的 prompt 字面）。
        //    写成 camelCase 说明 prompt 契约被改了 —— 必须 Err 让改动显式化，
        //    而不是"碰巧也能解析"地掩盖两个面（LLM 面 / IPC 审计面）的命名口径差异。
        let camel = r#"{"careLevel":0.5,"memory":"short_term","interaction":"none",
                       "timing":"later","confidence":0.5,"reason":"ok"}"#;
        assert!(
            parse_decision(camel).is_err(),
            "camelCase 键名不得被接受（LLM 面恒 snake_case）：{camel}"
        );

        // ⑤ 多余字段**容忍**（不影响语义；为它丢掉整条决策是更差的失败模式）
        let extra = full_json(&[("note", "\"模型自己加的字段\"")]);
        assert!(
            parse_decision(&extra).is_ok(),
            "未知**字段**应容忍（与未知枚举值不同）：{extra}"
        );
    }

    #[test]
    fn test_interaction_now_requires_timing_now_and_degrades_conservatively() {
        // ① 矛盾组合：interaction=now + timing=later → 保守侧降级 + 警告
        let d = parse_decision(&full_json(&[("interaction", "\"now\"")])).expect("parse");
        assert_eq!(d.interaction, Interaction::Later, "now → later（保守侧）");
        assert_eq!(
            d.timing,
            TimingHint::Later,
            "timing 原样保留（不把客观时机也改坏）"
        );
        assert_eq!(d.warnings.len(), 1, "必须记警告：{:?}", d.warnings);
        assert!(d.has_warning(CareWarning::InteractionNowWithoutTimingNow));
        assert_eq!(
            CareWarning::InteractionNowWithoutTimingNow.code(),
            "interaction_now_without_timing_now"
        );

        // ② timing 是 next_conversation / never 同样构成矛盾（判定口径是"timing != now"）
        for t in ["next_conversation", "never"] {
            let raw = full_json(&[("interaction", "\"now\""), ("timing", &format!("\"{t}\""))]);
            let d = parse_decision(&raw).expect("parse");
            assert_eq!(d.interaction, Interaction::Later, "timing={t}");
            assert!(
                d.has_warning(CareWarning::InteractionNowWithoutTimingNow),
                "timing={t}"
            );
        }

        // ③ 反向**合法且无警告**：timing=now + interaction=none
        //    （她想说但不想弹窗 → 走对话内素材注入，§六.5）
        let injection = full_json(&[("timing", "\"now\"")]);
        let d = parse_decision(&injection).expect("parse");
        assert_eq!(d.interaction, Interaction::None);
        assert_eq!(d.timing, TimingHint::Now);
        assert!(d.warnings.is_empty(), "反向组合是合法的，不得产生任何警告");

        // ④ timing=now + interaction=later 也不矛盾（降级只在 now⇒now 方向）
        let later_ok = full_json(&[("timing", "\"now\""), ("interaction", "\"later\"")]);
        assert!(parse_decision(&later_ok)
            .expect("parse")
            .warnings
            .is_empty());
    }

    // ── 二、NEVA ───────────────────────────────────────────────────────────

    /// 全 `ContextKind` 变体清单（逐项断言 ECI 表用）。
    ///
    /// `exhaustive_kind_gate` 是这条清单的**编译期闸门**：`types.rs` 新增变体后
    /// 该 `match` 不再穷举 → 本测试模块**编译失败** → 作者必须回来补清单与
    /// `ECI_TABLE`。这比"断言数组长度"强：长度检查在漏项时仍然通过。
    const ALL_CONTEXT_KINDS: [ContextKind; 11] = [
        ContextKind::Idle,
        ContextKind::Away,
        ContextKind::Locked,
        ContextKind::Working,
        ContextKind::Programming,
        ContextKind::Gaming,
        ContextKind::Browsing,
        ContextKind::Creating,
        ContextKind::Communicating,
        ContextKind::Media,
        ContextKind::Unknown,
    ];

    fn exhaustive_kind_gate(kind: ContextKind) {
        match kind {
            ContextKind::Idle
            | ContextKind::Away
            | ContextKind::Locked
            | ContextKind::Working
            | ContextKind::Programming
            | ContextKind::Gaming
            | ContextKind::Browsing
            | ContextKind::Creating
            | ContextKind::Communicating
            | ContextKind::Media
            | ContextKind::Unknown => {}
        }
    }

    #[test]
    fn test_eci_table_is_authoritative_and_covers_all_kinds() {
        // ① 逐值锚定（规范表的字面值，改一个数字必须改这条断言）
        for (kind, want) in [
            (ContextKind::Idle, 0.15_f32),
            (ContextKind::Unknown, 0.15),
            (ContextKind::Browsing, 0.50),
            (ContextKind::Communicating, 0.50),
            (ContextKind::Gaming, 0.70),
            (ContextKind::Media, 0.80),
            (ContextKind::Programming, 0.90),
            (ContextKind::Working, 0.90),
            (ContextKind::Creating, 0.90), // 规范表未列，本层补齐（见 ECI_TABLE 注释）
            (ContextKind::Locked, 1.00),
            (ContextKind::Away, 1.00),
        ] {
            assert_eq!(eci(kind, false), want, "{kind:?} 的 ECI 与规范表不符");
        }

        // ② 覆盖性：**每个变体都有取值**（新增变体漏填时由 `exhaustive_kind_gate`
        //    在编译期拦截，这里再从"表里查得到"的角度断言一次）
        for kind in ALL_CONTEXT_KINDS {
            exhaustive_kind_gate(kind);
            let hit = ECI_TABLE.iter().find(|(k, _)| *k == kind);
            assert!(
                hit.is_some(),
                "{kind:?} 未登记进 ECI_TABLE —— 表漏项 = 该态静默取兜底值"
            );
            assert_eq!(eci(kind, false), hit.map(|(_, v)| *v).unwrap_or(f32::NAN));
        }
        assert_eq!(
            ECI_TABLE.len(),
            ALL_CONTEXT_KINDS.len(),
            "表不应有多余/重复项"
        );
        // 无重复（重复登记会让"查表取第一个"变成一处隐性优先级）
        for (i, (k, _)) in ECI_TABLE.iter().enumerate() {
            assert!(
                !ECI_TABLE[..i].iter().any(|(other, _)| other == k),
                "{k:?} 在 ECI_TABLE 里重复登记"
            );
        }

        // ③ 表是唯一真相源：`eci()` 必须对表里每一行**逐值返回一致**
        for &(kind, v) in ECI_TABLE {
            assert_eq!(eci(kind, false), v, "表与 eci() 漂移：{kind:?}");
            assert!(
                v > 0.0 && v <= 1.0,
                "{kind:?} 的 ECI 越界（应在 (0,1]）：{v}"
            );
        }

        // ④ 结构锚：深工作最贵、空闲最便宜、"无人可扰"拉满
        let deep = eci(ContextKind::Programming, false);
        assert_eq!(
            deep,
            eci(ContextKind::Working, false),
            "编程与办公同为深工作档"
        );
        assert!(deep > eci(ContextKind::Gaming, false));
        assert!(deep > eci(ContextKind::Media, false));
        assert!(eci(ContextKind::Media, false) > eci(ContextKind::Browsing, false));
        assert!(eci(ContextKind::Browsing, false) > eci(ContextKind::Idle, false));
        assert_eq!(eci(ContextKind::Locked, false), 1.0);
        assert_eq!(
            eci(ContextKind::Locked, false),
            eci(ContextKind::Away, false)
        );
    }

    #[test]
    fn test_user_chatting_eci_is_cheapest() {
        assert_eq!(ECI_USER_CHATTING, 0.05);
        let cheapest_kind = ECI_TABLE
            .iter()
            .map(|(_, v)| *v)
            .fold(f32::INFINITY, f32::min);
        assert!(
            ECI_USER_CHATTING < cheapest_kind,
            "对话中的成本必须低于任何 ContextKind（{ECI_USER_CHATTING} vs {cheapest_kind}）"
        );

        // 压过**每一个** kind（新增变体也在内 —— 这条断言不依赖手写清单）
        for kind in ALL_CONTEXT_KINDS {
            assert_eq!(eci(kind, true), ECI_USER_CHATTING, "{kind:?}");
            assert!(
                eci(kind, true) <= eci(kind, false),
                "{kind:?}：用户已给机会，成本只能更低"
            );
        }

        // 语义：她正在聊天时，连"深度工作"的成本都被压到 0.05 —— 于是同一条关怀
        // 在对话中几乎必然越过 λ（走对话内素材注入），而不是被公式判成不划算
        let care = 0.30_f32;
        let in_chat = neva(care, C_TIME_MIN, eci(ContextKind::Programming, true));
        let coding = neva(care, C_TIME_MIN, eci(ContextKind::Programming, false));
        assert!(should_interrupt(in_chat, DEFAULT_NEVA_LAMBDA));
        assert!(!should_interrupt(coding, DEFAULT_NEVA_LAMBDA));
    }

    #[test]
    fn test_programming_requires_high_score_to_interrupt() {
        // ① 数值锚（kind = Programming，c_time 取**深夜**上界 1.6）
        let cost = eci(ContextKind::Programming, false);
        assert_eq!(cost, 0.90);
        let night_c = c_time(true); // 1.6 —— c_time 能达到的最大值
        let at_night = |care: f32| neva(care, night_c, cost);
        assert!(
            !should_interrupt(at_night(0.45), DEFAULT_NEVA_LAMBDA),
            "care=0.45 时 NEVA={} 不该打扰",
            at_night(0.45)
        );
        assert!(
            should_interrupt(at_night(0.70), DEFAULT_NEVA_LAMBDA),
            "care=0.70 时 NEVA={} 应打扰",
            at_night(0.70)
        );

        // ② **旗舰性质的直接证明（白天）**：`c_time = 1.0` 时门槛恰为
        //    `(λ+ECI)/1.0 = 1.0`，而 `care ≤ 1.0` 恒成立 → **数学上不可能 Now**。
        //    穷举整个 care 值域把它钉死，而不是只验一个点。
        let day_c = c_time(false);
        assert_eq!(
            day_c, C_TIME_MIN,
            "白天 c_time 必须是基准（不得有长会话加成）"
        );
        let mut care = 0.0_f32;
        while care < 1.0 {
            let v = neva(care, day_c, cost);
            assert!(
                !should_interrupt(v, DEFAULT_NEVA_LAMBDA),
                "白天深工作下 care={care} 竟然越线：NEVA={v}"
            );
            care += 0.01;
        }
        // care 恰好 1.0 是理论门槛：数学上 NEVA = 1.0 − 0.9 = 0.1 = λ，严格大于不成立。
        // 但 f32 下 `1.0 - 0.9f32` = 0.10000002 而 λ = 0.10f32 = 0.1000000015 →
        // **差 1 ulp 而越线**。这里显式钉住事实而不是假装它不存在：
        // 要触发它，五维必须**同时拉满**（10 小时以上 × 深夜 × 初次 × 当天零投递
        // × 场景边界）—— 而"深夜写了十个小时"恰恰是**最该说话**的那件事，
        // 所以这 1 ulp 的缝隙落在正确的一侧，无需用 ε 去补（补了反而会把这件
        // 最该说的事也一起掐掉）。
        assert!(
            should_interrupt(neva(1.0, day_c, cost), DEFAULT_NEVA_LAMBDA),
            "care=1.0 在 f32 下比 λ 高 1 ulp → 越线（只有五维全满才可达）"
        );
        assert!(
            (neva(1.0, day_c, cost) - DEFAULT_NEVA_LAMBDA).abs() < 1e-6,
            "越线幅度必须是舍入级（<1e-6）；若变大说明 ECI 常量被改坏了"
        );

        // ③ 场景锚："连续写代码 4 小时刚结束"
        //    分数由**真实评分链**算出（`scores::score`），不手写 —— 免得测试通过
        //    而生产算出来是另一个数。
        let saturated = score(&long_session_input(5)); // 当天已投递 5/8 → 饱和度 0.625
                                                       // 该事件此刻**不能** Now —— 而它本身仍然"值得关心"：不是被硬拦，是净收益不够
        let input = TimingInput {
            now: 1_700_000_000,
            hint: TimingHint::Now, // LLM 说"现在就说"
            kind: ContextKind::Programming,
            neva_value: neva(saturated.care, day_c, cost),
            lambda: DEFAULT_NEVA_LAMBDA,
            care_score: saturated.care,
            expires_fast: false,
        };
        let d = decide_timing(&input);
        assert_eq!(
            d.hint,
            TimingHint::Later,
            "白天深工作 → 关心但不打扰（听 NEVA）"
        );
        assert_eq!(d.ready_at, None, "等下一次状态变化，而不是等一个伪造的时刻");

        // ③b **转移感知成本**——"不要立刻问"的实际保证。
        //     真实场景里事件发生时用户**已经切走**（会话刚结束），当前上下文是
        //     Browsing（成本 0.50）。若只按当前状态算成本，那句"写了 4 小时了"会
        //     **立刻**越线；`eci_effective` 在切换后的窗口内仍按 Programming 的 0.90 计。
        let fresh = score(&long_session_input(0));
        let browse = eci(ContextKind::Browsing, false);
        assert!(
            should_interrupt(neva(fresh.care, day_c, browse), DEFAULT_NEVA_LAMBDA),
            "反证前提：只按当前成本算，刚结束的长会话确实会立刻越线（care={}）",
            fresh.care
        );
        let effective = eci_effective(
            ContextKind::Browsing,
            Some(ContextKind::Programming),
            1_699_999_999, // 刚切换（窗口内）
            1_700_000_000,
            false,
        );
        assert_eq!(effective, cost, "刚离开心流 → 成本仍按 Programming");
        assert!(
            !should_interrupt(neva(fresh.care, day_c, effective), DEFAULT_NEVA_LAMBDA),
            "转移窗口内不得立刻打扰（care={}）",
            fresh.care
        );

        // ④ 反证：压制来自**公式**（c_time × ECI × 饱和度），不是写死的禁令 ——
        //    同一个事件在**深夜**（c_time 1.6）就能越过门槛，那正是"深夜劝睡"该有的
        //    行为；而饱和后（当天已说过 5 次）连深夜也不该再说。
        assert!(
            fresh.care > 0.625,
            "未饱和的长会话 care={} 应高于深夜门槛 0.625",
            fresh.care
        );
        assert!(
            should_interrupt(neva(fresh.care, night_c, cost), DEFAULT_NEVA_LAMBDA),
            "深夜同一事件应能 Now（深夜劝睡）——否则说明压制来自硬编码而非公式"
        );
        assert!(
            !should_interrupt(neva(saturated.care, night_c, cost), DEFAULT_NEVA_LAMBDA),
            "饱和后即便深夜也不该再说（care={}）",
            saturated.care
        );
    }

    /// "连续写代码 4 小时刚结束"的评分输入（`scores::score` 的真实入参）。
    ///
    /// 选值理由：长会话是**每天都会发生**的事（`novelty 6/100` → 惊奇度 0.61，
    /// 不是罕见的满分）；疲劳 0.6（写了四小时）→ U = 0.60；
    /// `relevance = SessionBoundary`（事件本身就发生在会话刚结束的边界上）→ 1.0；
    /// 唯一可变量是当天的投递饱和度 —— 它正是"说太多了要收口"的那个量。
    fn long_session_input(delivered_today: u32) -> ScoreInput<'static> {
        ScoreInput {
            rule_id: "long_session_end",
            category: AppCategory::Programming,
            context: ContextKind::Programming,
            duration_secs: 4.0 * 3600.0,
            relevance: Relevance::SessionBoundary,
            novelty_hit_count: 6,
            novelty_total_count: 100,
            fatigue: 0.6,
            night: false,
            delivered_today,
            max_proactive_per_day: 8,
        }
    }

    #[test]
    fn test_neva_lambda_blocks_marginal_cases() {
        // 构成：NEVA = care × c_time − eca
        assert_eq!(neva(1.0, C_TIME_MIN, 0.5), 0.5);
        assert_eq!(neva(0.0, C_TIME_MAX, 0.15), -0.15);
        // c_time 超界被夹到 [1,2]（LLM/配置给了 5.0 也不能把收益放大 5 倍）
        assert_eq!(neva(1.0, 5.0, 0.0), C_TIME_MAX);
        assert_eq!(neva(1.0, 0.0, 0.0), C_TIME_MIN);
        // care 超界同样被夹（负分不得变成"负收益补偿"）
        assert_eq!(neva(-1.0, C_TIME_MIN, 0.5), -0.5);

        // 边界：**恰好等于 λ → 不打扰**（严格 >）
        assert!(!should_interrupt(0.5, 0.5));
        assert!(
            should_interrupt(0.5 + f32::EPSILON, 0.5),
            "刚超过就必须打扰"
        );
        assert!(!should_interrupt(0.0, 0.0), "λ=0 时也不允许 '恰好等于'");
        assert!(should_interrupt(f32::EPSILON, 0.0));

        // 用真实的 λ 再验一次"临界抖动防护"：0.10 的余量必须真的挡住
        assert!(!should_interrupt(DEFAULT_NEVA_LAMBDA, DEFAULT_NEVA_LAMBDA));
        assert!(should_interrupt(
            DEFAULT_NEVA_LAMBDA + 1e-4,
            DEFAULT_NEVA_LAMBDA
        ));

        // 脏输入 → 保守侧（不打扰），且不会把 NaN 传出去污染下游
        assert!(
            !should_interrupt(f32::NAN, DEFAULT_NEVA_LAMBDA),
            "NaN 不打扰"
        );
        assert!(!should_interrupt(f32::NEG_INFINITY, DEFAULT_NEVA_LAMBDA));
        let dirty = neva(f32::NAN, f32::NAN, f32::NAN);
        assert!(
            dirty.is_finite() && dirty < 0.0,
            "NaN 输入必须归到最低收益：{dirty}"
        );
    }

    #[test]
    fn test_c_time_values_and_bounds() {
        // 两个取值点（见 c_time 文档：加班成的只有深夜）
        assert!((c_time(true) - 1.6).abs() < 1e-5, "深夜 → 1.6");
        assert!((c_time(false) - C_TIME_MIN).abs() < 1e-6, "白天 → 基准 1.0");
        // 单调：深夜只能抬高（不允许"深夜反而更不值得说"）
        assert!(c_time(false) < c_time(true));
        // 值域封闭（恒在 [1.0, 1.6] ⊂ [1,2] —— "最多把收益放大 60%"）
        for night in [false, true] {
            let t = c_time(night);
            assert!((C_TIME_MIN..=C_TIME_MAX).contains(&t), "{night} → {t}");
            assert!(t <= C_TIME_MIN + C_TIME_NIGHT_BONUS + 1e-6, "{night} → {t}");
        }
        // ★ 回归锚（2026-09-14 更正）：**长会话刚结束不得有 c_time 加成**。
        //   它会把 Programming 的 Now 门槛从 1.0 压到 0.556，使"连续工作 4 小时
        //   刚结束 → 必然不打扰"这条旗舰性质失效（详见 c_time 文档）。
        //   该信号改由 `eci_effective` 以成本形式表达。
        assert!(
            (c_time(false) - C_TIME_MIN).abs() < 1e-6,
            "白天无论何种事件，c_time 都必须是基准 1.0"
        );
    }

    /// **转移感知成本**：刚离开高成本上下文的一小段窗口内仍按高成本计。
    /// 这条是"连续写代码 4 小时刚结束不要立刻问"的**实际保证**——
    /// 事件发生时用户已经切到别处（Browsing 成本 0.50），若只按当前状态算成本，
    /// 那句关心会立刻越过 NEVA 门槛。
    #[test]
    fn test_eci_effective_keeps_high_cost_across_transition() {
        let now = 1_700_000_000;
        let prog = eci(ContextKind::Programming, false); // 0.90
        let browse = eci(ContextKind::Browsing, false); // 0.50

        // ① 刚切换（窗口内）→ 取旧上下文的更高成本
        let just_switched = eci_effective(
            ContextKind::Browsing,
            Some(ContextKind::Programming),
            now - 1,
            now,
            false,
        );
        assert_eq!(just_switched, prog, "刚离开心流 → 成本仍按 Programming");

        // ② 窗口边界：恰好在窗口内仍生效，超出即回落
        let at_edge = eci_effective(
            ContextKind::Browsing,
            Some(ContextKind::Programming),
            now - ECI_TRANSITION_GRACE_SECS,
            now,
            false,
        );
        assert_eq!(at_edge, prog, "窗口上界（含）仍生效");
        let past = eci_effective(
            ContextKind::Browsing,
            Some(ContextKind::Programming),
            now - ECI_TRANSITION_GRACE_SECS - 1,
            now,
            false,
        );
        assert_eq!(past, browse, "过窗口后回落到当前上下文成本");

        // ③ **只向保守侧生效**：从低成本上下文切到高成本，不得把成本压低
        let up = eci_effective(
            ContextKind::Programming,
            Some(ContextKind::Idle), // 刚才是 Idle（0.15）
            now - 1,
            now,
            false,
        );
        assert_eq!(up, prog, "转移只能抬高成本，不能压低");

        // ④ 无 previous / 时钟回拨 → 回到当前值（回拨不得把窗口无限延长）
        assert_eq!(
            eci_effective(ContextKind::Browsing, None, now, now, false),
            browse
        );
        assert_eq!(
            eci_effective(
                ContextKind::Browsing,
                Some(ContextKind::Programming),
                now + 3600, // 时钟回拨
                now,
                false
            ),
            browse,
            "now < last_changed_at 不得被当成窗口内"
        );

        // ⑤ 用户正在对话中时，转移感知**不适用**（对话中 ECI 恒 0.05，最便宜）
        assert_eq!(
            eci_effective(
                ContextKind::Browsing,
                Some(ContextKind::Programming),
                now,
                now,
                true
            ),
            ECI_USER_CHATTING
        );
    }

    // ── 三、时机引擎 ───────────────────────────────────────────────────────

    #[test]
    fn test_timing_downgrades_now_when_neva_insufficient() {
        let base = TimingInput {
            now: 1_700_000_000,
            hint: TimingHint::Now,
            kind: ContextKind::Programming,
            neva_value: 0.05, // ≤ λ
            lambda: DEFAULT_NEVA_LAMBDA,
            care_score: 0.4,
            expires_fast: false,
        };

        // ① LLM 说现在、NEVA 说不够 → **听 NEVA**，且给出事件驱动的等待理由
        let d = decide_timing(&base);
        assert_eq!(
            d.hint,
            TimingHint::Later,
            "NEVA 不足必须降级（LLM 只有语义视角）"
        );
        assert_eq!(d.ready_at, None, "Programming 下等状态变化，不给伪造时刻");
        assert!(!d.is_now());

        // ② 同一个输入换成空闲态：还是 Later（判据是 NEVA，与 kind 无关），
        //    但 ready_at 变成 now（时间维度上不再有障碍）
        let idle = decide_timing(&TimingInput {
            kind: ContextKind::Idle,
            ..base
        });
        assert_eq!(idle.hint, TimingHint::Later);
        assert_eq!(idle.ready_at, Some(base.now));
        assert!(idle.ready_by(base.now));
        assert!(!idle.ready_by(base.now - 1), "ready_at 表达的是'不早于'");

        // ③ NEVA 刚好等于 λ 也不放行（与 should_interrupt 同一判据）
        let marginal = decide_timing(&TimingInput {
            neva_value: DEFAULT_NEVA_LAMBDA,
            kind: ContextKind::Idle,
            ..base
        });
        assert_eq!(marginal.hint, TimingHint::Later);

        // ④ NEVA 足够 + 有观察者 → Now
        let enough = decide_timing(&TimingInput {
            neva_value: 0.5,
            kind: ContextKind::Idle,
            ..base
        });
        assert_eq!(enough.hint, TimingHint::Now);
        assert_eq!(enough.ready_at, None);
        assert!(enough.is_now());
        assert!(enough.ready_by(base.now), "Now 不存在时间等待");

        // ⑤ 无人在屏幕前（NO_VIEWER）：即便 NEVA 足够也不 Now（弹了也没人看），
        //    但**不是** Never —— 素材保留，回来自有边界（gate 也在这一层硬拦）
        for kind in [ContextKind::Locked, ContextKind::Away] {
            let d = decide_timing(&TimingInput {
                neva_value: 0.9,
                kind,
                ..base
            });
            assert_eq!(d.hint, TimingHint::Later, "{kind:?} 不该弹独立 UI");
            assert_eq!(d.ready_at, None, "{kind:?} 等人回来（事件驱动）");
        }

        // ⑥ Never / NextConversation 原样透传（LLM 的"不提"要尊重；且都不是时间等待）
        for hint in [TimingHint::Never, TimingHint::NextConversation] {
            let d = decide_timing(&TimingInput { hint, ..base });
            assert_eq!(d.hint, hint);
            assert_eq!(d.ready_at, None);
        }

        // ⑦ Later 原样保留并给出最早合适时刻（含"等下一次状态变化"的两种态）
        for (kind, want) in [
            (ContextKind::Programming, None),
            (ContextKind::Working, None),
            (ContextKind::Locked, None),
            (ContextKind::Away, None),
            (ContextKind::Idle, Some(base.now)),
            (ContextKind::Unknown, Some(base.now)),
            (ContextKind::Browsing, Some(base.now)),
            (ContextKind::Gaming, Some(base.now)),
            (ContextKind::Media, Some(base.now)),
            (ContextKind::Creating, Some(base.now)),
            (ContextKind::Communicating, Some(base.now)),
        ] {
            let d = decide_timing(&TimingInput {
                hint: TimingHint::Later,
                kind,
                ..base
            });
            assert_eq!(d.hint, TimingHint::Later, "{kind:?}");
            assert_eq!(d.ready_at, want, "{kind:?} 的 ready_at 不符合 later 规则");
        }
    }

    #[test]
    fn test_timing_expires_fast_never_defers() {
        let base = TimingInput {
            now: 1_700_000_000,
            hint: TimingHint::Now,
            kind: ContextKind::Idle,
            neva_value: 0.5,
            lambda: DEFAULT_NEVA_LAMBDA,
            care_score: 0.9,
            expires_fast: true,
        };

        // ① 「越晚越没用」+ 不能 Now（NEVA 不足）→ Never（**不准入池**）
        let d = decide_timing(&TimingInput {
            neva_value: 0.0,
            ..base
        });
        assert_eq!(
            d.hint,
            TimingHint::Never,
            "越晚越没用的事件一旦错过此刻就只记记忆"
        );
        assert_eq!(d.ready_at, None);

        // ② 同一条在 NO_VIEWER（锁屏）下也不能延迟投递
        let d = decide_timing(&TimingInput {
            kind: ContextKind::Locked,
            ..base
        });
        assert_eq!(d.hint, TimingHint::Never, "锁屏时不能 Now，也不能入池等着");

        // ③ LLM 建议稍后 / 留到下次开口 → 同样收成 Never
        for hint in [TimingHint::Later, TimingHint::NextConversation] {
            let d = decide_timing(&TimingInput { hint, ..base });
            assert_eq!(d.hint, TimingHint::Never, "hint={hint:?}");
        }

        // ④ 反证①不是恒真：`expires_fast` **不妨碍此刻说**
        let now = decide_timing(&base);
        assert_eq!(now.hint, TimingHint::Now, "此刻说划算时，时效性不构成阻碍");

        // ⑤ 非 expires_fast 的同类输入会正常入池（否则①证明不了任何东西）
        let pooled = decide_timing(&TimingInput {
            expires_fast: false,
            neva_value: 0.0,
            ..base
        });
        assert_eq!(pooled.hint, TimingHint::Later);
    }

    // ── 四、延迟准入 ───────────────────────────────────────────────────────

    #[test]
    fn test_defer_eligibility_three_conditions() {
        let base = DeferInput {
            kind: DeferredKind::LongWorkSession,
            care_score: 0.6,
            neva_value: 0.0,
            lambda: DEFAULT_NEVA_LAMBDA,
            expires_fast: false,
        };
        assert_eq!(
            defer_eligibility(&base),
            DeferredEligibility {
                eligible: true,
                reason: DEFER_REASON_ELIGIBLE
            }
        );

        // ① 分数地板：**恰好 0.45 准入**（左闭），差一点不准入
        let at_floor = DeferInput {
            care_score: DEFER_MIN_CARE_SCORE,
            ..base
        };
        assert!(
            defer_eligibility(&at_floor).eligible,
            "0.45 恰好达标 → 准入"
        );
        let below = DeferInput {
            care_score: DEFER_MIN_CARE_SCORE - 0.0001,
            ..base
        };
        assert_eq!(defer_eligibility(&below).reason, DEFER_REASON_CARE_TOO_LOW);
        // 脏值（NaN）也必须落"不准入"侧
        assert!(
            !defer_eligibility(&DeferInput {
                care_score: f32::NAN,
                ..base
            })
            .eligible
        );

        // ② NEVA 界：**恰好等于 λ 准入**（说明"现在说并不划算"），刚超过则不准入
        //    （超过 = 现在说划算 → 该走即时投递，而不是延迟）
        let at_lambda = DeferInput {
            neva_value: DEFAULT_NEVA_LAMBDA,
            ..base
        };
        assert!(
            defer_eligibility(&at_lambda).eligible,
            "NEVA == λ 仍属'此刻不划算'"
        );
        let above = DeferInput {
            neva_value: DEFAULT_NEVA_LAMBDA + 1e-4,
            ..base
        };
        assert_eq!(defer_eligibility(&above).reason, DEFER_REASON_NEVA_TOO_HIGH);
        // 脏值（NaN）也必须落"不准入"侧，**两个操作数各测一条**：`!(neva <= λ)` 的负号写法在
        // 这里是语义不是绕弯 —— 化简成 `neva > λ` 时 NaN 求值为假 ⇒ 会被**准入**（不保守的那侧）。
        assert!(
            !defer_eligibility(&DeferInput {
                neva_value: f32::NAN,
                ..base
            })
            .eligible
        );
        assert!(
            !defer_eligibility(&DeferInput {
                lambda: f32::NAN,
                ..base
            })
            .eligible
        );
        assert!(
            !defer_eligibility(&DeferInput {
                neva_value: 0.9,
                ..base
            })
            .eligible
        );

        // ③ 「越晚越没用」→ **即使分数很高、现在完全不划算也不准入池**
        let useless_later = DeferInput {
            care_score: 0.99,
            neva_value: -1.0,
            expires_fast: true,
            ..base
        };
        let v = defer_eligibility(&useless_later);
        assert!(!v.eligible, "时效性事件不准入池（分数再高也不行）");
        assert_eq!(
            v.reason, DEFER_REASON_EXPIRES_FAST,
            "归因必须指向真正的拦下者"
        );

        // ④ 三条判据的优先级：expires_fast 先于分数（否则归因会把"类型不该延迟"
        //    报成"分数不够"）
        let both_bad = DeferInput {
            care_score: 0.0,
            expires_fast: true,
            ..base
        };
        assert_eq!(
            defer_eligibility(&both_bad).reason,
            DEFER_REASON_EXPIRES_FAST
        );
        let care_and_neva = DeferInput {
            care_score: 0.0,
            neva_value: 9.0,
            ..base
        };
        assert_eq!(
            defer_eligibility(&care_and_neva).reason,
            DEFER_REASON_CARE_TOO_LOW,
            "分数与净收益都不满足时先归因分数"
        );

        // ⑤ 三类 kind 走同一套判据（没有 kind 特例 —— 特例只在 expires_at）
        for kind in [
            DeferredKind::LongWorkSession,
            DeferredKind::LateNight,
            DeferredKind::AwayReturn,
        ] {
            assert!(defer_eligibility(&DeferInput { kind, ..base }).eligible);
            assert!(
                !defer_eligibility(&DeferInput {
                    kind,
                    care_score: 0.1,
                    ..base
                })
                .eligible
            );
        }
        assert_eq!(DeferredKind::LongWorkSession.as_str(), "long_work_session");
        assert_eq!(DeferredKind::LateNight.as_str(), "late_night");
        assert_eq!(DeferredKind::AwayReturn.as_str(), "away_return");
    }

    #[test]
    fn test_expires_at_per_kind() {
        use chrono::{Datelike, Timelike};

        // 固定秒数的两类：直接锚定差值
        let now = 1_700_000_000_i64;
        assert_eq!(expires_at(DeferredKind::LongWorkSession, now), now + 86_400);
        assert_eq!(expires_at(DeferredKind::AwayReturn, now), now + 21_600);
        // 极端输入不 panic（saturating）
        assert_eq!(
            expires_at(DeferredKind::LongWorkSession, i64::MAX),
            i64::MAX,
            "饱和加法（R12：不 panic）"
        );

        // LateNight：**次日 12:00 本地时刻**（跨月、跨年各验一次）
        for (y, m, d) in [(2026_i32, 1_u32, 31_u32), (2026, 12, 31), (2026, 3, 15)] {
            let anchor = local_epoch(y, m, d, 23, 30);
            let exp = expires_at(DeferredKind::LateNight, anchor);
            let dt = local_datetime(exp);

            assert!(exp > anchor, "过期时刻必须在将来");
            assert_eq!(dt.hour(), LATE_NIGHT_EXPIRY_HOUR, "必须是本地 12 点");
            assert_eq!(dt.minute(), 0);
            assert_eq!(dt.second(), 0);
            assert_eq!(
                dt.date_naive(),
                local_date(y, m, d)
                    .checked_add_days(chrono::Days::new(1))
                    .expect("次日"),
                "必须是**次日**（跨月/跨年由日历加法保证）"
            );
            // 关键反例：+86400 会落在次日 23:30（人已睡了一整轮）—— 证明用的是
            // 本地日历的 12:00 而不是"加一天"
            assert_ne!(exp, anchor + 86_400, "不得退化成 now + 24h");
        }

        // 用**今天**再验一次（本机时区无关：两端都用 Local 构造/反查）
        let today = local_datetime(now).date_naive();
        let at = |h: u32, m: u32| local_epoch(today.year(), today.month(), today.day(), h, m);
        let dt = local_datetime(expires_at(DeferredKind::LateNight, at(23, 30)));
        assert_eq!(dt.hour(), 12);
        assert_eq!(
            dt.date_naive(),
            today.checked_add_days(chrono::Days::new(1)).expect("次日")
        );

        // 深夜的边界：本地 00:30（已经过了午夜）→ 仍是"次日 12:00"（当天中午已过）
        let after_midnight = at(0, 30);
        let dt = local_datetime(expires_at(DeferredKind::LateNight, after_midnight));
        assert_eq!(dt.hour(), 12);
        assert_eq!(
            dt.date_naive(),
            today.checked_add_days(chrono::Days::new(1)).expect("次日")
        );
    }

    /// 本地时区的一个墙上时刻 → epoch（测试机器时区无关：构造与反查都用 `Local`）
    fn local_epoch(y: i32, m: u32, d: u32, h: u32, minute: u32) -> i64 {
        use chrono::{Local, LocalResult, TimeZone};
        let naive = local_date(y, m, d)
            .and_hms_opt(h, minute, 0)
            .expect("合法墙上时刻");
        match Local.from_local_datetime(&naive) {
            LocalResult::Single(t) | LocalResult::Ambiguous(t, _) => t.timestamp(),
            LocalResult::None => panic!("测试时刻在本地时区不存在（夏令时空洞）"),
        }
    }

    fn local_date(y: i32, m: u32, d: u32) -> chrono::NaiveDate {
        chrono::NaiveDate::from_ymd_opt(y, m, d).expect("合法日期")
    }

    /// epoch → 本地 `DateTime`（反查断言用；不假设机器时区）
    fn local_datetime(epoch: i64) -> chrono::DateTime<chrono::Local> {
        use chrono::{Local, LocalResult, TimeZone};
        match Local.timestamp_opt(epoch, 0) {
            LocalResult::Single(dt) => dt,
            LocalResult::Ambiguous(dt, _) => dt,
            LocalResult::None => panic!("epoch 在本地时区不可表示：{epoch}"),
        }
    }

    // ── 五、线格式 ─────────────────────────────────────────────────────────

    #[test]
    fn test_care_decision_serde_wire() {
        let local_scores = Scores {
            neva: Some(0.42),
            ..scores_not_computed()
        };
        let d = CareDecision {
            care_level: 0.9,
            memory: MemoryTarget::LongTerm,
            interaction: Interaction::Later,
            timing: TimingHint::NextConversation,
            confidence: 0.8,
            reason: "深夜了".into(),
            scores: local_scores,
            rules_hit: vec!["long_session_end".into(), "late_night".into()],
            warnings: vec![CareWarning::InteractionNowWithoutTimingNow],
        };

        let json = serde_json::to_string(&d).expect("serialize");
        // ① 字段名 camelCase（跨 IPC 的审计记录）
        for want in [
            "\"careLevel\"",
            "\"rulesHit\"",
            "\"warnings\"",
            "\"userState\"",
            "\"neva\"",
        ] {
            assert!(json.contains(want), "缺 {want}：{json}");
        }
        for forbidden in ["care_level", "rules_hit", "user_state"] {
            assert!(
                !json.contains(forbidden),
                "不得漏出 snake_case 字段：{json}"
            );
        }
        // ② 枚举值 snake_case
        assert!(json.contains("\"memory\":\"long_term\""), "{json}");
        assert!(json.contains("\"timing\":\"next_conversation\""), "{json}");
        assert!(json.contains("\"interaction\":\"later\""), "{json}");
        assert!(
            json.contains("\"warnings\":[\"interaction_now_without_timing_now\"]"),
            "警告的线格式：{json}"
        );
        // ③ 往返等值（审计回放：写进去的与读出来的是同一条）
        let back: CareDecision = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, d);

        // ④ `Scores::neva` 可空：未计算时为 null（不是 0 —— 0 是一个真实分数）
        let uncomputed = CareDecision {
            scores: scores_not_computed(),
            warnings: Vec::new(),
            rules_hit: Vec::new(),
            ..d.clone()
        };
        let json = serde_json::to_string(&uncomputed).expect("serialize");
        assert!(json.contains("\"neva\":null"), "未计算必须 null：{json}");
        assert!(
            json.contains("\"warnings\":[]"),
            "空警告也要出现在线上：{json}"
        );
        assert_eq!(
            serde_json::from_str::<CareDecision>(&json).expect("deserialize"),
            uncomputed
        );
        // 只有 LLM 六个字段（camelCase 键）的 JSON 也能反序列化 → 本地字段落到"尚未计算"
        let llm_only = r#"{"careLevel":0.5,"memory":"short_term","interaction":"none",
                          "timing":"later","confidence":0.5,"reason":"ok"}"#;
        let back: CareDecision =
            serde_json::from_str(llm_only).expect("缺 scores/rulesHit/warnings 时用缺省");
        assert_eq!(back.scores, scores_not_computed());
        assert!(back.warnings.is_empty());
        // 反向锚：**LLM 面（snake_case）不是审计面**。用它直接反序列化 `CareDecision`
        // 必须失败 —— 两个面刻意用不同键名，混用会静默丢掉 `careLevel` 这类字段。
        // （跨面唯一合法的通路是 `parse_decision`，它负责映射。）
        assert!(
            serde_json::from_str::<CareDecision>(&full_json(&[])).is_err(),
            "LLM 面 JSON 不得被直接当成审计面结构反序列化"
        );

        // ⑤ 警告的 `code()` 与 serde 线格式同源（防两处字符串漂移）
        assert_eq!(
            serde_json::to_string(&CareWarning::InteractionNowWithoutTimingNow).expect("ser"),
            format!("\"{}\"", CareWarning::InteractionNowWithoutTimingNow.code())
        );

        // ⑥ 本地辅助：`with_local_context` / `with_neva` 是可链式的单一入口
        let filled = parse_decision(VALID_JSON)
            .expect("parse")
            .with_local_context(scores_not_computed(), vec!["late_night".into()])
            .with_neva(0.7);
        assert_eq!(filled.rules_hit, vec!["late_night".to_string()]);
        assert_eq!(filled.scores.neva, Some(0.7));
        // 且 `neva()` 的结果能原样贴回去（审计里"LLM 说现在"与"决策论算出多少"并列）
        assert_eq!(
            filled
                .with_neva(neva(0.6, C_TIME_MAX, eci(ContextKind::Programming, false)))
                .scores
                .neva,
            Some(neva(0.6, C_TIME_MAX, eci(ContextKind::Programming, false)))
        );
    }
}
