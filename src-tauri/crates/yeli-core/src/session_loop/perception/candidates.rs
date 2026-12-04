// L3 Agent 核心层 — 记忆候选过滤（不变量 I-1 的落库档位与「能否进 prompt 注入」判定）
//
// 层级：L3 Agent 核心（`session_loop/perception/` 子树的**记忆落点判定段**），宿主无关。
// 定位：设计稿（`docs/superpowers/specs/2026-09-13-windows-context-care-system-design.md`）
//       §六.4「不变量 I-1：LLM 成功返回 ⇒ 必写 anima」的**纯函数那一半** ——
//       把「一条候选（感知观察 / LLM 关怀决策 / 活动结束摘要）」判成三档落库结论
//       （Keep / Defer / Drop）+ 重要度 + tags + **injectable**。
//
// ★ 本模块存在的唯一理由：设计稿 §一#9「长期记忆不能变成操作日志」与约束①
//   「每次 LLM 成功唤醒必写 anima」是**一对张力**。定稿的处方不是"少写"（那会
//   破坏 I-1：被唤醒过却不留痕 = 记忆系统对自身经历撒谎），而是**分级写入 +
//   低档不注入**：痕量照写（可审计、可 `memory_erase(tags=["care"])` 一键清），
//   但**不得作为记忆注入 prompt**。所以本模块的决定性产物不是 `verdict` 而是
//   `injectable`——它是"记忆"与"操作日志"之间的那道闸。
//
// ★ `injectable` 是**新机制**，不是对既有代码的复用（2026-09-13 查证时的情形）：
//   当时 `anima/immune.rs::inject_mark` 是死代码（全库零生产调用点），真实注入路径
//   确实**没有** confidence/fact_kind 过滤。
//   ⚠️ 本段描述现已部分过时（2026-09-24 校正）：注入闸门已经存在——
//   `immune::memory_injectable` 由 `ai_chat/stream.rs` 的 `filter_injectable_memories`
//   在拼「## 相关长期记忆」前消费（回归锁 `test_trace_memory_not_injected`）。
//   仍然成立的部分：本模块**不调用** `inject_mark`（它至今仍是死代码，作者明确
//   记录保留理由），而是自己产出该标志；只**语义对齐**它
//   （`fact_kind = inferred ∧ confidence < 0.6 → 不注入`）：同样是"低可信的推断
//   不进人格上下文"，只是判据从 `confidence` 换成 LLM 显式承诺的**档位**。
//   两者判据不同是有意的，理由见 `INJECTABLE_*` 常量与 `filter` 的 ★ 注释。
//
// 边界契约（与 `scores.rs` / `care.rs` / `gate.rs` 同分工）：本层**纯函数**——
//   没有 LLM 调用、没有 `AppHandle`、没有 async、没有 I/O、没有全局态、不读时钟、
//   不读配置、不落库。落库（`anima_remember` / `anima_memory_candidates`）在
//   `store.rs`，LLM 调用与 anima 写入的接线在调用方（PR-10 的 `MemoryFilter` 接线）。
//   本层只回答"这条该以什么档位、什么重要度、能不能注入"。
//
// ★ 调用方契约（**截断不由本层完成**）：`filter` 不修改 `content`（它拿不到可变
//   引用，也不该拿）。要落库的调用方**必须先**过 `normalize_content`（trim + 按
//   字符截断到 `CONTENT_MAX_CHARS`），再把归一化后的内容既交给 `filter` 做空判定、
//   也交给落库层。若调用方传了未归一化的超长内容，`filter` 不会替你截断——
//   落库层会收到超长文本。这是显式契约，不是遗漏。
//
// 规则：R12（非测试代码无 unwrap/expect/panic）、R2（零新增依赖）、
//       R21/R72（跨 IPC 枚举 serde 与 ts-rs 属性成对）、R73（文件头注释）、
//       R20（禁裸 serde_json::Value）

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::session_loop::perception::types::MemoryTarget;

// ═══════════════════════════════════════════════════════════════════════════
// 一、候选来源与过滤结论
// ═══════════════════════════════════════════════════════════════════════════

/// 候选来源（决定调用方后续走哪条落库路径与 tag 前缀）。
///
/// ★ 为什么是**跨 IPC 的枚举**（带 `serde` + `ts-rs` 成对属性，R21/R72）：
///   落库的候选池 `anima_memory_candidates` 会被前端审计视图读取（"这条痕量是
///   谁写的：感知规则还是 LLM 关怀"），`kind` 是那一列的值，线格式即存储契约，
///   变体名一旦上线不可改（改名 = 存量行读不出）。照 `types.rs` 的写法定
///   `snake_case`（多词变体大小写歧义为零，见 types.rs 的线格式说明）。
///
/// ★ 本层**不按 kind 分支**：三条判定规则（A/B/C）对三种来源完全一致 ——
///   不变量 I-1 说的是"任何一次成功返回的 LLM 决策都要留痕"，与它来自哪条
///   路径无关；本地观察与活动摘要在无 LLM 参与时同样只该进候选池（规则 B）。
///   给 kind 单独开后门（如"活动结束一定 Keep"）会让"记忆为什么多了一条"
///   无法用统一规则解释，也会绕开 `care_score` 这条唯一的本地价值判据。
///   因此 kind 在本层是**透传字段**（调用方用它选落库表与 tag 前缀），
///   不是判定输入 —— 有意如此。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, rename_all = "snake_case")]
pub enum CandidateKind {
    /// 感知规则的观察（away_return / screen_unlock / battery_unplug / app_distraction）
    Observation,
    /// LLM 关怀决策（不变量 I-1 的载体）
    CareDecision,
    /// 活动会话结束（CompletedActivity 的语义化摘要）
    ActivityEnd,
}

/// 过滤结论（三态，**互斥且穷尽**）。
///
/// 不做 `serde`/`ts` 派生：它是本层与 `store.rs` 之间的**内部**结论，
/// 不过 IPC（前端看的是落库后的行，不是这个中间态）。给它加线格式只会
/// 让"内部枚举"与"存储契约"混为一谈，将来想改三态划分就会被线格式钉死。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MemoryVerdict {
    /// 直接落库（`importance` / `tags` 见 `CandidateDecision`）
    Keep,
    /// ★ 定稿未采用：`Defer` 在生产路径上**没有任何落池方**。
    ///   规格（本文档 §六.4 / PR-10）曾设想"低价值候选先攒着，待定再晋升"，但定稿
    ///   改用了另一条实现同一目标的路径——**痕量照写 + `injectable=false` 拦注入**
    ///   （见模块头与本文件 `filter` 的 ★ 注释）。因此 `Defer` 只作为判据存在，
    ///   落库侧无调用者；`anima_memory_candidates` 表在生产中恒为空。
    ///   保留判据的理由：`Keep`/`Drop` 的边界要靠它才穷尽（三态互斥且穷尽），
    ///   删掉会让"为什么只有两档"变成无解释的历史巧合。
    ///   进候选池待定（`anima_memory_candidates`，由 store 落库）
    Defer,
    /// 丢弃（噪声，不落库不入池）
    Drop,
}

/// 待过滤的候选（**纯数据**，所有外部状态由调用方填）。
///
/// 不加 `ts`：本类型不过 IPC（只有 `CandidateKind` 的线格式要落进候选池那一列）。
/// 派生 `Clone/Debug/PartialEq` 是为调用方与测试能检查/对比，`content` 是 `String`
/// 故不能是 `Copy`（R2 允许的范围内不加多余派生）。
#[derive(Clone, Debug, PartialEq)]
pub struct CandidateInput {
    pub kind: CandidateKind,
    /// 候选内容（自然语言）。**不得含窗口标题**——由上游保证，本层不做启发式剥离
    pub content: String,
    /// 本地事件价值评分（无 LLM 参与时是判断依据；有 LLM 时仅作审计）
    pub care_score: f32,
    /// LLM 给的置信度（无 LLM 时传 0.5）
    pub confidence: f32,
    /// LLM 建议的记忆档位；**None = 无 LLM 参与**（纯本地路径）
    pub llm_target: Option<MemoryTarget>,
    /// 触发它的规则 id（无则 None）——用于生成 tag
    pub rule: Option<String>,
}

/// 过滤结论 + 落库参数。
///
/// 字段有效性随 `verdict` 变化，**调用方必须按 verdict 读**（这是显式契约，
/// 不是"懒得填"）：`importance` / `tags` 仅在 `Keep` 时有意义；`Defer` / `Drop`
/// 一律 `0.0` / 空 `Vec`，避免调用方把"未计算"误读成"算出来是 0 分"——
/// 与 `scores.rs` 用 `neva: Option<f32>` 区分"尚未计算 / 算出来是 0"同一取向，
/// 只是这里用"verdict 先行"省掉一层 Option（三态已经把语义说清了）。
///
/// `injectable` 是**唯一在 Drop 之外恒有意义的字段**（`Drop` 恒 `false`）：
/// 它是本模块存在的理由，见模块头与 `filter` 的 ★ 注释。
#[derive(Clone, Debug, PartialEq)]
pub struct CandidateDecision {
    pub verdict: MemoryVerdict,
    /// 落库重要度（Keep 时有效；恒在 [0,1] —— 见 `filter` 对脏输入的收口）
    pub importance: f32,
    /// 完整 tag 列表（Keep 时有效；含 `care` 与档位 tag；无空串、无重复）
    pub tags: Vec<String>,
    /// ★ **能否进 prompt 注入**。false = 可落库可 recall，但不得作为记忆注入上下文
    pub injectable: bool,
    /// 稳定短码，落 stats/审计（`&'static str`）
    pub reason: &'static str,
}

// ═══════════════════════════════════════════════════════════════════════════
// 二、常量（改档位/阈值需改代码 + code review，与 gate 的 HARD_BLOCK 同风格）
// ═══════════════════════════════════════════════════════════════════════════

/// 内容截断上限（**按 `chars()` 计，不是字节**）。
///
/// ★ 为什么必须按字符：中文在 UTF-8 下一个字占 3 字节，按字节切会在字符中间
///   切开——Rust 里切出半个码点的后果不是"少半个字"而是**直接 panic**
///   （`&s[..n]` 落在非 char 边界即 panic）。候选内容恰恰以中文为主，
///   按字节截断等于把一条痕量变成一次崩溃。500 字 ≈ 750 字节，对"摘要 + 理由"
///   足够，又远小于任何 embedding 模型的输入上限（不需要截断两次）。
pub const CONTENT_MAX_CHARS: usize = 500;

/// 纯本地路径（无 LLM）的 Keep 门槛 —— 实为 **Defer 门槛**：达到即进候选池，
/// 低于即丢弃。本层对本地路径**从不产出 `Keep`**（规则 B）。
///
/// 0.35 直接对齐 `scores.rs` 的 `DEFAULT_THRESHOLDS[1]`（`MemoryCandidate` 档下界）：
///   低于 0.35 的本地事件连"值得记住"都算不上（`Ignore`/`ShortTerm` 档，短期层
///   由 `perception` 的 recent 段表达，不落库）；达到 0.35 才有资格进池等一个
///   更完整的上下文（例如用户主动开聊时被 LLM 重新审视）。
/// 不在此处直接 `Keep` 的理由：没有 LLM 参与时**没有任何东西**能给出档位与
///   人格语义，本地分数只能回答"值不值得记"，回答不了"该以什么身份记"。
pub const LOCAL_KEEP_MIN_CARE: f32 = 0.35;

/// `LongTerm` 档的重要度下界（设计稿 §六.4：`max(care_level, 0.6)`）。
///
/// ★ 为什么是**下界**而不是把 `care_level` 原样写上：`long_term` 是 LLM 对
///   "这值得长期记住"的**显式承诺**。若照抄一个很低的 `care_level`（她可能因为
///   谨慎而给 0.3），落库后这条记忆会在 `recall` 的五维加权里因为 importance
///   过低而永远排不上来 —— 于是"她明确说该长期记住"被本地分数悄悄否决，
///   表现为"她说记住了，实际永远想不起来"（症状与原因完全脱钩）。
///   0.6 保证它至少落在"重要"侧，同时留出 `care_level` 更高的上浮空间。
pub const LONG_TERM_MIN_IMPORTANCE: f32 = 0.6;

/// `ShortTerm` 档的重要度区间（设计稿 §六.4：`clamp(care_level, 0.2, 0.55)`）。
/// 上界 0.55 **低于** `LONG_TERM_MIN_IMPORTANCE`（0.6）：档位序在重要度上必须
/// 严格可分（trace < short_term < long_term），否则统计与排序会把三档混成一片。
pub const SHORT_TERM_MIN_IMPORTANCE: f32 = 0.2;
pub const SHORT_TERM_MAX_IMPORTANCE: f32 = 0.55;

/// `None` 档（痕量）的重要度区间（设计稿 §六.4：`0.10~0.25`）。
///
/// ★ 为什么痕量也要有**下限** 0.10 而不是 0：0.0 在很多下游口径里等于"无效/已删"
///   （`effective_score` 对 revoked 就返回 0），痕量与"被撤销"在数值上混同会让
///   审计分不清"她没特别记"与"这条被用户抹掉了"。下限保证痕量是一个**可识别的
///   低值**，而不是与"不存在"同形。
/// ★ 上界 0.25 的意义：痕量与短期档的**上界严格可分**（0.25 < 0.55），于是
///   "care 拉满的痕量"（0.25）仍低于"care 拉满的短期"（0.55），且低于
///   `LONG_TERM_MIN_IMPORTANCE`（0.6）——痕量永远够不着"长期"那条线。
///   ★ 注意痕量区间 [0.10, 0.25] 与短期区间 [0.2, 0.55] 在 **[0.2, 0.25] 上有重叠**
///   （设计定稿的取值如此，不是笔误）：档位的判别靠 `tags`（`trace` vs `short_term`），
///   而不是靠 importance —— importance 只决定 `recall` 排序中的权重，
///   **不承担档位编码职责**。有人若想靠"importance 落在哪个区间"反推档位，
///   在 [0.2,0.25] 上必然判错；要判档位就读 tag。
///   `test_trace_level_importance_stays_low` 锚定上界序 + "care 拉满也不越界"。
pub const TRACE_MIN_IMPORTANCE: f32 = 0.10;
pub const TRACE_MAX_IMPORTANCE: f32 = 0.25;

/// 所有关怀来源记忆的公共 tag（设计稿 §六.4 的三个 tags 都以它打头）。
/// 它的实际用途是 `memory_erase(tags=["care"])` 一键清空"感知系统写进来的记忆"
/// —— 用户对"她自作主张记了什么"的最终否决权，靠这个 tag 才有落点。
pub const TAG_CARE: &str = "care";
/// 长期档 tag（可被 recall 命中与注入）
pub const TAG_LONG_TERM: &str = "long_term";
/// 短期档 tag（仅当日短期层）
pub const TAG_SHORT_TERM: &str = "short_term";
/// 痕量档 tag（落库留痕但不进注入）
pub const TAG_TRACE: &str = "trace";

/// 稳定短码（落 stats / 审计；**不随中文文案变动**，与 `care.rs` 的
/// `DEFER_REASON_*`、`gate.rs` 的 `DenyReason::code()` 同风格）。
pub const REASON_LLM_LONG_TERM: &str = "llm_long_term";
pub const REASON_LLM_SHORT_TERM: &str = "llm_short_term";
pub const REASON_LLM_TRACE: &str = "llm_trace";
pub const REASON_LOCAL_DEFER: &str = "local_defer";
pub const REASON_LOCAL_LOW_VALUE: &str = "local_low_value";
pub const REASON_EMPTY_CONTENT: &str = "empty_content";

// ═══════════════════════════════════════════════════════════════════════════
// 三、内容归一化（**调用方的义务**，见模块头「调用方契约」）
// ═══════════════════════════════════════════════════════════════════════════

/// 归一化候选内容：去首尾空白 + 按**字符**截断到 `CONTENT_MAX_CHARS`。
///
/// ★ 为什么这件事**必须**由调用方在本函数之外做，而不是 `filter` 顺手做：
///   `filter(&CandidateInput)` 拿的是不可变引用，无法把截断结果交回调用方；
///   若让 `filter` 内部截一份放进 `CandidateDecision`，就会出现"判定用的是截断后
///   的内容、落库用的是原文"的分叉（`CandidateDecision` 按规范**不返回 content**）。
///   所以截断归属调用方，`filter` 只保证一件事：**判定口径与落库口径同源**
///   （两边都读调用方归一化后的那一份）。
///
/// ★ 为什么 trim 用 `str::trim`（`char::is_whitespace`）而不是自定义 ASCII 表：
///   它涵盖全角空格（U+3000）、制表、各平台换行（`\r\n`）——"看起来是空的"
///   中文内容照样被收敛成空串，进而被 `filter` 判 `empty_content`（规则 C）。
///   自定义 ASCII 表会把全角空格当成有内容，于是"空内容"能绕过前置校验落库。
///
/// 纯函数、零分配之外无副作用；按字符 `take` 后 `collect` 得到的**必然**是合法
/// UTF-8（`char` 是码点单位，不存在切半个码点的可能）。
pub fn normalize_content(s: &str) -> String {
    s.trim().chars().take(CONTENT_MAX_CHARS).collect()
}

// ═══════════════════════════════════════════════════════════════════════════
// 四、过滤（唯一入口）
// ═══════════════════════════════════════════════════════════════════════════

/// 记忆候选过滤（**唯一入口**，纯函数）。
///
/// 判定顺序（**前置校验先于档位判定**，与规范 C→A/B 一致）：
///
///   **C. 前置校验**：内容 trim 后为空 → `Drop(empty_content)`。
///
///   **A. 有 LLM 参与**（`llm_target.is_some()`）—— 不变量 I-1：**一律不 Drop**。
///   | 档位 | importance | tags | injectable |
///   |---|---|---|---|
///   | `LongTerm` | `max(care, 0.6)` | `care/long_term` + rule | **true** |
///   | `ShortTerm` | `clamp(care, 0.2, 0.55)` | `care/short_term` + rule | false |
///   | `None` | `clamp(care, 0.10, 0.25)` | `care/trace` + rule | false |
///
///   **B. 无 LLM**（`llm_target.is_none()`）：`care >= 0.35` → `Defer`，否则 `Drop`。
///
/// ★ 为什么不变量 I-1 要求"LLM 参与就不 Drop"：
///   I-1 的完整表述是"**任何一次成功返回的 LLM 关怀决策都必须写入 anima 记忆**"。
///   它的理由不是"这条内容有价值"，而是**"被唤醒过"本身是事实**：
///   后台 LLM 唤醒是花真钱的（`llm_gate` 双预算 + 最小间隔），一次唤醒意味着
///   "感知系统认为此刻值得动用 LLM"——这个判断本身就是关于她与用户这一天的事实。
///   若因为 `memory: "none"` 就什么都不留，那么事后复盘（"她为什么今天这么安静 /
///   她是不是根本没在看"）就失去了证据：**决策记录与决策事实分家**。
///   所以 `None` 档不是"不记"，而是"**只留痕**"（重要性压到 0.25 以下）。
///   注意这里 Drop 的**唯一**例外是"没有可留的痕"（空内容，见规则 C 的论证）——
///   内容为空时 I-1 的语义前提（"留痕"）本身不成立。
///
/// ★ 为什么 `LongTerm` 之外两档**必须不可注入**（`injectable = false`）：
///   注入 = 把这些文字放进 AI 的 system prompt，成为她"人格上下文"的一部分。
///   `trace` 档每天可能有几十条（每次 LLM 唤醒一条），`short_term` 是"仅当日有效"
///   的中间态 —— 把它们注入，等于让 AI 的自我认知被**操作日志**填满：她会开始
///   "记得"自己每小时都被唤醒过一次、记得电池拔插与解锁事件。这不是记忆变多，
///   是记忆的**语义**被稀释（人格上下文里"发生过的事"与"我做过的事"混成一锅）。
///   定稿 §一#9 的处方正是这一条：**写得多不等于污染，不可控才等于污染**。
///   与 `immune.rs::inject_mark` 的语义对齐点也在这里 —— 它挡的是"低置信推断"，
///   本层挡的是"低档位痕量"，同一个位置、同一条原则：**证据不足的东西不得
///   进入人格上下文**（只是判据来源不同，见模块头）。
///
/// ★ 为什么 `confidence` **不参与** `injectable` 判定（与 `inject_mark` 的差异，有意）：
///   `inject_mark` 用 `fact_kind = inferred ∧ confidence < 0.6` 挡幻觉。本层不照搬，
///   因为**判据已经更强**：`MemoryTarget` 是 LLM 在同一个 JSON 里对"该不该长期记"
///   的**显式承诺**，比一个 0..1 的连续置信度更硬；而 `care.rs::parse_decision`
///   已经用"缺字段/未知枚举值一律 Err"的严格内核挡住了不可靠输出（连 `Err` 都进不了
///   本函数）。若再加一道 `confidence < 0.6 → 降级不可注入`，会造成**静默降级**：
///   同样的 `long_term` 决策，只因为模型这次给了 0.55 就永远不进上下文，而调用方
///   无从区分"她没记"与"记了但被本地打折"——与 care.rs「未知枚举值必须 Err，
///   不能静默落默认值」是同一条原则。`confidence` 因此在本层**仅作审计**（透传落库），
///   不产生任何分支（`test_long_term_is_injectable_others_are_not` 用极端 confidence
///   锚定这一点）。
///
/// ★ 脏输入收口（R12 取向）：`care_score` 先过 `clamp01`（NaN → 0.0，越界夹回
///   [0,1]）。`f32::clamp` 对 NaN 返回 NaN，若不收口，`importance` 会变成 NaN
///   落库并在 `recall` 的五维加权里静默表现成"永远排不上"（NaN 参与的比较恒假）；
///   而 NaN 归 0 是**保守侧**（重要性最低 = 最不容易被想起来、最不容易被注入）。
///   上界夹回 1.0 的理由：`care_score` 的产出方 `scores::score` 已保证 [0,1]，
///   越界只可能是脏输入，而落库层对 importance 的契约是 [0,1]。
pub fn filter(input: &CandidateInput) -> CandidateDecision {
    // ── C. 前置校验：没有可留的痕 ──────────────────────────────────────────
    //
    // ★ "空内容能 Drop"与不变量 I-1 不冲突的论证（必须显式，不能含糊）：
    //   I-1 的语义是"被唤醒过要留痕"。它要求的产物是**一条内容**——留痕的载体
    //   是内容本身，而不是"一行占位记录"。内容为空（trim 后为空串）时：
    //     ① **没有可留的痕**：落一条空 content 的记忆，对 `recall` 毫无贡献
    //        （embedding 对空串退化，五维加权后必然沉底），对审计也答不出
    //        "她当时说了什么"——它只贡献了一行噪声，且永久占一条 embedding 预算。
    //     ② **I-1 真正要保的不是"行数"而是"决策可复盘"**：可复盘性由
    //        `anima_care_decisions`（决策审计表，由 `care.rs`/`store.rs` 负责）
    //        保证；空内容这条决策**照样进审计表**，只是不产生记忆行。也就是说
    //        "被唤醒过"这个事实仍然留痕，缺的只是那条**没有内容的记忆**。
    //     ③ 空内容几乎总是**上游故障信号**（LLM 话被截断、摘要器返回空白、
    //        上游没剥干净模板），把它当"有效痕量"落库会掩盖故障：痕量表看起来
    //        正常增长，实际全是没有内容的行 —— 与 care.rs 拒绝未知枚举值同理，
    //        宁可让故障可见。
    //   因此规则 C **先于** A 执行：它不是 I-1 的例外，而是 I-1 前提不成立时的
    //   短路（"没有痕可留"就不适用"必须留痕"）。
    //   代价（已知情）：LLM 参与时空内容照样 Drop，调用方若要留证据，
    //   应落 `anima_care_decisions` 审计行而非记忆行 —— 那是 store 的职责。
    if input.content.trim().is_empty() {
        return discarded(REASON_EMPTY_CONTENT);
    }

    let care = clamp01(input.care_score);

    // ── A. 有 LLM 参与：分档写入，**一律不 Drop**（不变量 I-1）──────────────
    if let Some(target) = input.llm_target {
        return match target {
            MemoryTarget::LongTerm => keep(
                // 下界 0.6：LLM 显式承诺"长期记住"不得被本地低分悄悄否决（见常量注释）
                care.max(LONG_TERM_MIN_IMPORTANCE),
                build_tags(TAG_LONG_TERM, input.rule.as_deref()),
                true,
                REASON_LLM_LONG_TERM,
            ),
            MemoryTarget::ShortTerm => keep(
                care.clamp(SHORT_TERM_MIN_IMPORTANCE, SHORT_TERM_MAX_IMPORTANCE),
                build_tags(TAG_SHORT_TERM, input.rule.as_deref()),
                false,
                REASON_LLM_SHORT_TERM,
            ),
            MemoryTarget::None => keep(
                care.clamp(TRACE_MIN_IMPORTANCE, TRACE_MAX_IMPORTANCE),
                build_tags(TAG_TRACE, input.rule.as_deref()),
                false,
                REASON_LLM_TRACE,
            ),
        };
    }

    // ── B. 无 LLM（纯本地路径）：只进候选池或丢弃，**从不 Keep** ─────────────
    //
    // 边界归属：`>=`（左闭）—— 阈值点归**入选**侧，与 `scores::route` 的
    // "阈值点归更高一档"一致（调低阈值的人期望的是"更容易达到"，不是"必须超过"）。
    // NaN 已在 `clamp01` 归 0 → 落到 Drop，取保守侧。
    if care >= LOCAL_KEEP_MIN_CARE {
        // 进池待定。★ 池中条目**不可注入**（injectable = false）：
        // 池子里的东西还没有档位、没有 LLM 的语义判断，只是"本地分数够高、
        // 先别丢"。它们要等被 LLM 重新审视（`memory: long_term`）才可能变成
        // 可注入的记忆——在那之前注入，等于让"分数"直接冒充"人格上下文"。
        deferred()
    } else {
        discarded(REASON_LOCAL_LOW_VALUE)
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// 五、内部辅助
// ═══════════════════════════════════════════════════════════════════════════

/// 收口 [0,1]；NaN → 0.0（保守侧：低重要性）。
///
/// 不复用 `care.rs::clamp01`（同名私有 fn，两处语义相同但是**不同的契约面**：
/// 那边管 LLM 输出的 `care_level`/`confidence`，这边管落库重要度的输入域；
/// 跨模块引用一个私有函数会迫使它变成 `pub`，反而扩大 API 面）。
fn clamp01(v: f32) -> f32 {
    if v.is_nan() {
        0.0
    } else {
        v.clamp(0.0, 1.0)
    }
}

/// 组装 tag 列表：`[care, <档位 tag>]` + （可选）规则 id。
///
/// ★ **不变量**（`test_tags_include_rule_and_have_no_duplicates_or_empties` 锚定）：
///   无空串、无重复。两条都是落库层的硬要求 —— 空串 tag 会在按 tag 查询/清空时
///   变成"匹配一切"的通配（`memory_erase(tags=[""])` 的语义无法定义），
///   重复 tag 则让按 tag 计数的统计虚高（同一条记忆被数两次）。
///   `rule` 先 `trim` 再判空：上游传 `Some("  ")` 时（规则 id 只是空白）
///   必须是"不追加"，而不是追加一个空白 tag。
fn build_tags(tier_tag: &str, rule: Option<&str>) -> Vec<String> {
    let mut tags = vec![TAG_CARE.to_string(), tier_tag.to_string()];
    if let Some(raw) = rule {
        let r = raw.trim();
        if !r.is_empty() && !tags.iter().any(|t| t == r) {
            tags.push(r.to_string());
        }
    }
    tags
}

/// Keep 结论（`importance` / `tags` 有意义）。
fn keep(
    importance: f32,
    tags: Vec<String>,
    injectable: bool,
    reason: &'static str,
) -> CandidateDecision {
    CandidateDecision {
        verdict: MemoryVerdict::Keep,
        importance,
        tags,
        injectable,
        reason,
    }
}

/// Defer 结论：进候选池待定。`importance` / `tags` 有意留空 —— 档位未定，
/// 池子的消费方（LLM 复审）会重新走一遍 `filter` 并给出真正的档位。
fn deferred() -> CandidateDecision {
    CandidateDecision {
        verdict: MemoryVerdict::Defer,
        importance: 0.0,
        tags: Vec::new(),
        // 进池 ≠ 可以注入：池中条目尚未获得档位语义（见 `filter` 规则 B 的注释）
        injectable: false,
        reason: REASON_LOCAL_DEFER,
    }
}

/// Drop 结论：不落库、不入池。`injectable` 恒 `false`（不存在的东西不能被注入）。
fn discarded(reason: &'static str) -> CandidateDecision {
    CandidateDecision {
        verdict: MemoryVerdict::Drop,
        importance: 0.0,
        tags: Vec::new(),
        injectable: false,
        reason,
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// 测试
// ═══════════════════════════════════════════════════════════════════════════

#[cfg(test)]
mod tests {
    use super::*;

    /// 三档 + 无 LLM（`None` 在 `Option<MemoryTarget>` 上有**两种**含义，
    /// 下面两个清单必须分开用，混用是这类测试最容易犯的错）：
    ///   - `ALL_TARGETS`：LLM 参与时给出的三个档位
    ///   - `NO_LLM`：`Option::None` = 没有任何 LLM 参与
    const ALL_TARGETS: [MemoryTarget; 3] = [
        MemoryTarget::None,
        MemoryTarget::ShortTerm,
        MemoryTarget::LongTerm,
    ];
    const NO_LLM: Option<MemoryTarget> = None;

    /// 穷举用的分数点（含两端与三档区间的边界附近：0.2/0.25/0.35/0.55/0.6）
    const CARE_POINTS: [f32; 9] = [0.0, 0.2, 0.25, 0.35, 0.5, 0.55, 0.6, 0.9, 1.0];

    /// 中性输入（各用例只覆盖自己关心的字段，`..base()` 补其余）。
    fn base() -> CandidateInput {
        CandidateInput {
            kind: CandidateKind::CareDecision,
            content: "她连续写了四小时代码，刚停下来".to_string(),
            care_score: 0.5,
            confidence: 0.5,
            llm_target: Some(MemoryTarget::ShortTerm),
            rule: Some("long_session_end".to_string()),
        }
    }

    /// 生成输入的快捷构造（测试可读性优先于少写几个参数）。
    fn input(care: f32, target: Option<MemoryTarget>, rule: Option<&str>) -> CandidateInput {
        CandidateInput {
            care_score: care,
            llm_target: target,
            rule: rule.map(|r| r.to_string()),
            ..base()
        }
    }

    /// tag 列表的结构不变量：无空串、无重复（多处断言共用）。
    fn assert_tags_well_formed(tags: &[String]) {
        assert!(
            tags.iter().all(|t| !t.trim().is_empty()),
            "tags 不得含空串：{tags:?}"
        );
        for (i, t) in tags.iter().enumerate() {
            assert!(
                !tags[..i].iter().any(|other| other == t),
                "tags 不得重复（{t}）：{tags:?}"
            );
        }
    }

    // ── 1. 不变量 I-1 的直接锚 ──────────────────────────────────────────────

    /// **穷举** `llm_target × care_score`：只要 LLM 参与了，就永远不是 `Drop`。
    ///
    /// 这是不变量 I-1 在类型/数值层面的锚："被唤醒过就要留痕"不得有任何
    /// 分数或档位的例外——分数再低（0.0）、档位再轻（`None`）也必须留一条。
    /// 同时断言 `Defer` 也不出现：`Defer` 是**纯本地路径**的产物，
    /// LLM 参与的候选有明确档位，不需要"待定"。
    #[test]
    fn test_invariant_i1_llm_participation_never_drops() {
        for target in ALL_TARGETS {
            for care in CARE_POINTS {
                // 规则给了与没给两种情况都要覆盖：任何一条路径都不得 Drop
                for rule in [None, Some("late_night")] {
                    let d = filter(&input(care, Some(target), rule));
                    assert_ne!(
                        d.verdict,
                        MemoryVerdict::Drop,
                        "I-1 被破坏：target={target:?} care={care} rule={rule:?} → {:?}({})",
                        d.verdict,
                        d.reason
                    );
                    assert_ne!(
                        d.verdict,
                        MemoryVerdict::Defer,
                        "LLM 参与的候选档位明确，不该进池待定：{target:?} care={care}"
                    );
                    assert_eq!(d.verdict, MemoryVerdict::Keep, "{target:?} care={care}");
                    // 留痕的载体必须存在：importance 有效、tags 可辨识、reason 可归因
                    assert!(
                        d.reason.starts_with("llm_"),
                        "reason 必须是 LLM 侧的码：{}",
                        d.reason
                    );
                    assert_tags_well_formed(&d.tags);
                    assert!(
                        d.tags.iter().any(|t| t == TAG_CARE),
                        "tags 必须含 care：{:?}",
                        d.tags
                    );
                }
            }
        }

        // 反证（证明这条断言不是空转）：**同样三个分数点**在无 LLM 时确实会 Drop，
        // 说明上面的"永不 Drop"来自 `llm_target` 的存在，而不是分数本身够高。
        for care in [0.0_f32, 0.2, 0.3] {
            assert_eq!(
                filter(&input(care, NO_LLM, None)).verdict,
                MemoryVerdict::Drop,
                "反证前提：care={care} 的纯本地候选就是噪声"
            );
        }
    }

    // ── 2. 「记忆不是操作日志」的锚 ────────────────────────────────────────

    /// 三档的 `injectable` 严格为 `true / false / false`。
    ///
    /// 这条是"记忆不是操作日志"的锚：只有 LLM 显式承诺 `long_term` 的条目
    /// 才允许进入人格上下文；`short_term`（当日层）与 `trace`（痕量）可以落库、
    /// 可以被 `recall` 之外的审计读到，但**不得注入**。
    #[test]
    fn test_long_term_is_injectable_others_are_not() {
        // ① 三档 × 分数区间端点：injectable 只由档位决定，**与分数无关**
        for care in [0.0_f32, 0.2, 0.5, 0.9, 1.0] {
            assert!(
                filter(&input(care, Some(MemoryTarget::LongTerm), None)).injectable,
                "long_term 必须可注入（care={care}）"
            );
            assert!(
                !filter(&input(care, Some(MemoryTarget::ShortTerm), None)).injectable,
                "short_term 不得注入（care={care}）"
            );
            assert!(
                !filter(&input(care, Some(MemoryTarget::None), None)).injectable,
                "trace 不得注入（care={care}）"
            );
        }

        // ② `confidence` 不参与注入判定（与 immune.rs 的 `inject_mark` 差异，见 filter 的 ★）：
        //    极端置信度下三档结论必须一字不变 —— 否则就是"静默降级"
        for conf in [0.0_f32, 0.59, 0.6, 1.0] {
            for target in ALL_TARGETS {
                let d = filter(&CandidateInput {
                    confidence: conf,
                    ..input(0.7, Some(target), None)
                });
                let want = target == MemoryTarget::LongTerm;
                assert_eq!(
                    d.injectable, want,
                    "confidence={conf} 不得改变档位结论（target={target:?}）"
                );
            }
        }

        // ③ 反证：追加载荷来自档位而非"分数高"。care 拉满的**纯本地**候选
        //    也绝不可注入（它连 Keep 都不是），说明 injectable 不是分数阈值
        let local_max = filter(&input(1.0, NO_LLM, None));
        assert_eq!(local_max.verdict, MemoryVerdict::Defer);
        assert!(!local_max.injectable, "本地候选进池也不得注入");

        // ④ 非 Keep 的两态恒不可注入（Drop 的东西不存在，Defer 的还没档位）
        for care in [0.0_f32, 0.34] {
            let d = filter(&input(care, NO_LLM, None));
            assert_eq!(d.verdict, MemoryVerdict::Drop);
            assert!(!d.injectable);
        }
        assert!(
            !filter(&CandidateInput {
                content: "   ".to_string(),
                llm_target: Some(MemoryTarget::LongTerm),
                ..base()
            })
            .injectable
        );
    }

    // ── 3. 三档重要度区间（边界穷举）──────────────────────────────────────

    /// `LongTerm` ≥ 0.6；`None` 恒在 [0.10, 0.25]；`ShortTerm` 恒在 [0.2, 0.55]。
    ///
    /// 三档区间**两两不重叠**（trace 上界 0.25 < short 上界 0.55 < long 下界 0.6）
    /// 是"档位"一词的最低要求：重叠会让"这条是痕量还是短期"在数值上不可判，
    /// 统计与排序随之混成一片。
    #[test]
    fn test_trace_level_importance_stays_low() {
        // 穷举分数点（含越界脏值与 NaN —— 收口后仍必须落在各自区间内）
        let mut points: Vec<f32> = CARE_POINTS.to_vec();
        points.extend_from_slice(&[-1.0, 2.0, f32::NAN]);

        for care in points {
            let long = filter(&input(care, Some(MemoryTarget::LongTerm), None));
            assert!(
                long.importance >= LONG_TERM_MIN_IMPORTANCE - 1e-6,
                "long_term 下界 0.6 被破坏：care={care} → {}",
                long.importance
            );
            assert!(
                long.importance <= 1.0 + 1e-6,
                "importance 越界：{}",
                long.importance
            );
            // 下界不是"抬到 0.6 就完事"：care 更高时必须保留上浮空间（不是常数）。
            // 比的是**收口后**的 care（脏输入已被 clamp01 夹进 [0,1]，见 filter 的 ★）
            let care_clamped = if care.is_nan() {
                0.0
            } else {
                care.clamp(0.0, 1.0)
            };
            if care_clamped > LONG_TERM_MIN_IMPORTANCE {
                assert!(
                    long.importance >= care_clamped - 1e-6,
                    "long_term 不得把高于 0.6 的 care 压低：care={care} → {}",
                    long.importance
                );
            }

            let short = filter(&input(care, Some(MemoryTarget::ShortTerm), None));
            assert!(
                short.importance >= SHORT_TERM_MIN_IMPORTANCE - 1e-6
                    && short.importance <= SHORT_TERM_MAX_IMPORTANCE + 1e-6,
                "short_term 必须恒在 [0.2, 0.55]：care={care} → {}",
                short.importance
            );

            let trace = filter(&input(care, Some(MemoryTarget::None), None));
            assert!(
                trace.importance >= TRACE_MIN_IMPORTANCE - 1e-6
                    && trace.importance <= TRACE_MAX_IMPORTANCE + 1e-6,
                "trace 必须恒在 [0.10, 0.25]：care={care} → {}",
                trace.importance
            );
        }

        // 区间结构（**上界序**，这才是定稿取值真正保证的东西）：
        //   trace 上界 0.25 < short 上界 0.55 < long 下界 0.6
        // 于是"care 拉满的痕量"仍低于"care 拉满的短期"，且永远够不着长期。
        // ★ 不主张"两两不重叠"：trace [0.10,0.25] 与 short [0.2,0.55] 在
        //   [0.2,0.25] 上确实重叠（定稿取值如此）。档位判别读 `tags`，不读
        //   importance —— 若将来有人试图用"importance 落在哪个区间"反推档位，
        //   这条断言下面的注释就是那个反例的出处。
        assert!(
            TRACE_MAX_IMPORTANCE < SHORT_TERM_MAX_IMPORTANCE,
            "痕量上界必须严格低于短期上界（care 拉满的痕量不得等于短期）"
        );
        assert!(
            SHORT_TERM_MAX_IMPORTANCE < LONG_TERM_MIN_IMPORTANCE,
            "短期上界必须严格低于长期下界（长期不得与短期在分值上混同）"
        );
        assert!(
            TRACE_MAX_IMPORTANCE < LOCAL_KEEP_MIN_CARE,
            "痕量上界必须低于本层对本地候选的门槛（痕量永远够不着候选档的分量感）"
        );

        // 具体取值锚（改常量必须改这里）：care=0.5 的三个代表值
        let d = filter(&input(0.5, Some(MemoryTarget::None), None));
        assert!(
            (d.importance - 0.25).abs() < 1e-6,
            "clamp(0.5, .10, .25) = 0.25：{}",
            d.importance
        );
        let d = filter(&input(0.5, Some(MemoryTarget::ShortTerm), None));
        assert!(
            (d.importance - 0.5).abs() < 1e-6,
            "clamp(0.5, .2, .55) = 0.5：{}",
            d.importance
        );
        let d = filter(&input(0.5, Some(MemoryTarget::LongTerm), None));
        assert!(
            (d.importance - 0.6).abs() < 1e-6,
            "max(0.5, 0.6) = 0.6：{}",
            d.importance
        );

        // 痕量档"恒低"的语义：即使是 care=1.0 的完美评分，痕量也不得越过 0.25
        // （痕量的低不是"分值低"，是**档位低**——分数再高也不改变它只是留痕）
        assert!(
            filter(&input(1.0, Some(MemoryTarget::None), None)).importance <= TRACE_MAX_IMPORTANCE
        );
    }

    // ── 4. 纯本地路径的阈值（左闭边界）────────────────────────────────────

    /// 0.34 → Drop；0.35 → Defer（`LOCAL_KEEP_MIN_CARE` 是**左闭**边界）。
    #[test]
    fn test_local_path_keeps_and_drops_by_threshold() {
        assert_eq!(LOCAL_KEEP_MIN_CARE, 0.35, "阈值是设计定稿的取值");

        let below = filter(&input(0.34, NO_LLM, None));
        assert_eq!(below.verdict, MemoryVerdict::Drop);
        assert_eq!(below.reason, REASON_LOCAL_LOW_VALUE);

        let at = filter(&input(LOCAL_KEEP_MIN_CARE, NO_LLM, None));
        assert_eq!(at.verdict, MemoryVerdict::Defer, "0.35 归入选侧（左闭）");
        assert_eq!(at.reason, REASON_LOCAL_DEFER);

        // 边界两侧紧邻点（浮点断言用范围/变体，不做位级比较）
        assert_eq!(
            filter(&input(0.3499, NO_LLM, None)).verdict,
            MemoryVerdict::Drop
        );
        assert_eq!(
            filter(&input(0.3501, NO_LLM, None)).verdict,
            MemoryVerdict::Defer
        );
        assert_eq!(
            filter(&input(0.0, NO_LLM, None)).verdict,
            MemoryVerdict::Drop
        );
        assert_eq!(
            filter(&input(1.0, NO_LLM, None)).verdict,
            MemoryVerdict::Defer
        );

        // 非 Keep 的两态：importance / tags 有意留空（调用方不得读——
        // 池中条目由 LLM 复审时重新走 filter 给出真正的档位）
        for d in [below, at] {
            assert!(!d.injectable, "非 Keep 恒不可注入");
            assert!(
                (d.importance - 0.0).abs() < 1e-6,
                "非 Keep 的 importance 无意义：{}",
                d.importance
            );
            assert!(d.tags.is_empty(), "非 Keep 的 tags 无意义：{:?}", d.tags);
        }

        // 纯本地路径**从不** Keep（档位只能来自 LLM 的显式承诺）——
        // 穷举整个 [0,1] 值域把它钉死，而不是只验两个点
        let mut care = 0.0_f32;
        while care <= 1.0 {
            let d = filter(&input(care, NO_LLM, None));
            assert_ne!(
                d.verdict,
                MemoryVerdict::Keep,
                "本地路径不得产出 Keep：care={care}"
            );
            care += 0.01;
        }

        // 脏输入（NaN / 越界）→ 保守侧：NaN 归 0 → Drop；2.0 夹回 1.0 → Defer
        assert_eq!(
            filter(&input(f32::NAN, NO_LLM, None)).verdict,
            MemoryVerdict::Drop
        );
        assert_eq!(
            filter(&input(-1.0, NO_LLM, None)).verdict,
            MemoryVerdict::Drop
        );
        assert_eq!(
            filter(&input(2.0, NO_LLM, None)).verdict,
            MemoryVerdict::Defer
        );
    }

    // ── 5. 空内容（前置校验）──────────────────────────────────────────────

    /// 空串 / 纯空白 / 纯换行 → `Drop(empty_content)`，**即使有 LLM 参与**。
    ///
    /// ★ 与测试 1（I-1：LLM 参与就不 Drop）的关系——**不是冲突，是有意的前置短路**：
    ///   I-1 的语义是"被唤醒过要留痕"，而"内容为空"意味着**没有可留的痕**：
    ///     ① 落一条空 content 的记忆，对 `recall` 零贡献（空串 embedding 退化、
    ///        五维加权后必然沉底），只白占一条 embedding 与一行存储；
    ///     ② I-1 真正要保的是**决策可复盘**，而"某次唤醒产出了空内容"这件事
    ///        由 `anima_care_decisions`（审计表）承载，不依赖记忆行——证据没丢；
    ///     ③ 空内容几乎总是上游故障（流被截断 / 摘要器返回空白 / 模板没剥干净），
    ///        把它当"有效痕量"落库会让故障不可见（痕量表看着正常增长，
    ///        实际全是空行）。
    ///   故规则 C **先于** A：I-1 在此处不是被例外，而是**前提不成立**
    ///   （"必须留痕"以"存在痕"为前提）。代价已知情：空内容连审计也要靠
    ///   调用方另行落 `anima_care_decisions`，而不是靠记忆行兜底。
    #[test]
    fn test_empty_content_drops_regardless_of_llm() {
        // 各种"看起来空"的形态：半角/全角空格、制表、CRLF、混合
        let blanks = ["", " ", "   ", "\n", "\n\t\r\n", "　", " 　 \t\n"];
        for blank in blanks {
            for target in ALL_TARGETS {
                for care in [0.0_f32, 0.5, 1.0] {
                    let d = filter(&CandidateInput {
                        content: blank.to_string(),
                        ..input(care, Some(target), Some("long_session_end"))
                    });
                    assert_eq!(
                        d.verdict,
                        MemoryVerdict::Drop,
                        "空内容必须 Drop（blank={blank:?} target={target:?} care={care}）"
                    );
                    assert_eq!(d.reason, REASON_EMPTY_CONTENT, "归因必须是 empty_content");
                    assert!(!d.injectable, "空内容不得注入");
                    assert!((d.importance - 0.0).abs() < 1e-6);
                    assert!(d.tags.is_empty());
                }
            }
            // 纯本地路径同样 Drop（前置校验先于 A/B，两条路径共用同一个短路）
            assert_eq!(
                filter(&CandidateInput {
                    content: blank.to_string(),
                    ..input(1.0, NO_LLM, None)
                })
                .verdict,
                MemoryVerdict::Drop,
                "blank={blank:?}"
            );
        }

        // 反证：非空只差一个字符就不 Drop —— 说明判的不是别的条件
        // （care 取 0.0 且无 LLM 时仍会因低价值 Drop，故这里用有 LLM 的输入）
        let d = filter(&CandidateInput {
            content: " ".to_string() + "嗯",
            ..input(0.0, Some(MemoryTarget::None), None)
        });
        assert_eq!(d.verdict, MemoryVerdict::Keep, "有一个字符就不是空内容");

        // 边界：内容只有 500 个字符的空白也会被 trim 成空 —— trim 与截断互不干扰
        let d = filter(&CandidateInput {
            content: " ".repeat(CONTENT_MAX_CHARS),
            ..input(0.9, Some(MemoryTarget::LongTerm), None)
        });
        assert_eq!(d.verdict, MemoryVerdict::Drop);
        assert_eq!(d.reason, REASON_EMPTY_CONTENT);
    }

    // ── 6. 内容归一化（按字符，不是字节）──────────────────────────────────

    /// 首尾空白被去除；超长按**字符**截断；产物恒为合法 UTF-8。
    #[test]
    fn test_normalize_content_trims_and_truncates_by_chars() {
        // ① 200 个中文字符：**600 字节 > 500**，但它只有 200 字 → 不该被截断。
        //    这条正是"按字符而不是按字节"的判据：按字节实现会砍到 166 字左右
        //    （500/3），甚至切出半个码点。
        let cn200 = "关".repeat(200);
        assert_eq!(cn200.chars().count(), 200);
        assert_eq!(cn200.len(), 600, "中文 3 字节/字");
        let normalized = normalize_content(&cn200);
        assert_eq!(normalized.chars().count(), 200, "未超上限不得截断");
        assert_eq!(normalized, cn200, "内容必须逐字不变");
        assert!(normalized.chars().count() <= CONTENT_MAX_CHARS);
        assert_eq!(
            normalized.len(),
            600,
            "600 字节仍然合法（>500 不影响按字符计数）"
        );

        // ② trim：半角/全角空白、CRLF 一律去除；内部空白保留（不是"清洗"）
        for (raw, want) in [
            ("  内容  ", "内容"),
            ("\n\t一条痕量\r\n", "一条痕量"),
            ("　全角空格　", "全角空格"),
            ("  中间 有 空格  ", "中间 有 空格"),
            ("   \n  ", ""),
        ] {
            assert_eq!(normalize_content(raw), want, "raw={raw:?}");
        }

        // ③ 超长（2000 字）→ 恰好 500 字，且是**前 500 字**（不是别的切法）
        let cn2000 = "字".repeat(2000);
        let cut = normalize_content(&cn2000);
        assert_eq!(cut.chars().count(), CONTENT_MAX_CHARS);
        assert_eq!(cut, "字".repeat(CONTENT_MAX_CHARS));
        assert_eq!(
            cut.len(),
            CONTENT_MAX_CHARS * '字'.len_utf8(),
            "每字 3 字节，共 1500"
        );
        // 合法性锚：按字节截 500 会切在码点中间（`&s[..500]` 会 panic），
        // 按字符截则必然是从码点边界切开 —— 产物一定是合法 UTF-8
        assert_eq!(
            std::str::from_utf8(cut.as_bytes()).expect("必须合法 UTF-8"),
            cut
        );

        // ④ 多字节混合（emoji 4 字节 / 中文 3 字节）同样不被切坏
        let mixed = "😀".repeat(600);
        let cut = normalize_content(&mixed);
        assert_eq!(cut.chars().count(), CONTENT_MAX_CHARS);
        assert_eq!(
            cut.len(),
            CONTENT_MAX_CHARS * '😀'.len_utf8(),
            "每字 4 字节，共 2000"
        );
        assert!(cut.chars().all(|c| c == '😀'), "不得出现替换符/半个码点");
        assert_eq!(
            std::str::from_utf8(cut.as_bytes()).expect("必须合法 UTF-8"),
            cut
        );

        // ⑤ 边界：恰好 500 字不动、501 字截到 500
        assert_eq!(
            normalize_content(&"a".repeat(CONTENT_MAX_CHARS))
                .chars()
                .count(),
            500
        );
        assert_eq!(
            normalize_content(&"a".repeat(CONTENT_MAX_CHARS + 1))
                .chars()
                .count(),
            500
        );

        // ⑥ 与 `filter` 的分工（模块头的调用方契约）：`filter` **不修改** content，
        //    所以调用方必须先归一化；这里断言 filter 对同一内容不产生长度副作用
        let long = "字".repeat(2000);
        let input = CandidateInput {
            content: long.clone(),
            ..base()
        };
        let _ = filter(&input);
        assert_eq!(
            input.content, long,
            "filter 不得修改（也不该试图修改）content"
        );
    }

    // ── 7. tag 生成 ────────────────────────────────────────────────────────

    /// 档位 tag 恒存在；rule 去空白后追加；空/重复一律不追加。
    #[test]
    fn test_tags_include_rule_and_have_no_duplicates_or_empties() {
        // ① 三档的基础 tags（无 rule）
        for (target, tier) in [
            (MemoryTarget::LongTerm, TAG_LONG_TERM),
            (MemoryTarget::ShortTerm, TAG_SHORT_TERM),
            (MemoryTarget::None, TAG_TRACE),
        ] {
            let d = filter(&input(0.6, Some(target), None));
            assert_eq!(
                d.tags,
                vec![TAG_CARE.to_string(), tier.to_string()],
                "{target:?}"
            );
            assert_tags_well_formed(&d.tags);
        }

        // ② rule = Some("  ")（纯空白）→ **丢弃**，不是追加一个空白 tag
        for raw in ["", " ", "   ", "\t\n", "　"] {
            let d = filter(&input(0.6, Some(MemoryTarget::LongTerm), Some(raw)));
            assert_eq!(
                d.tags,
                vec![TAG_CARE.to_string(), TAG_LONG_TERM.to_string()],
                "空白 rule 必须被丢弃：{raw:?}"
            );
        }

        // ③ rule 与档位 tag 重复 → 只留一个（不得出现 ["care","long_term","long_term"]）
        for dup in [TAG_LONG_TERM, TAG_CARE] {
            let d = filter(&input(0.6, Some(MemoryTarget::LongTerm), Some(dup)));
            assert_eq!(
                d.tags,
                vec![TAG_CARE.to_string(), TAG_LONG_TERM.to_string()],
                "重复 rule（{dup}）必须被去重"
            );
            assert_tags_well_formed(&d.tags);
        }
        // 去重口径是**字符串相等**，不是"语义去重"：rule = "short_term" 出现在
        // long_term 档里时，它与档位 tag "long_term" 并不相等，因此原样保留
        // （规范只要求"不得出现空串或重复项"）。这里钉住该口径，避免将来有人
        // 把去重实现成"跨档互斥"——那会让上游用档位名当规则 id 时静默丢 tag。
        let d = filter(&input(
            0.6,
            Some(MemoryTarget::LongTerm),
            Some(TAG_SHORT_TERM),
        ));
        assert_tags_well_formed(&d.tags);
        assert_eq!(
            d.tags,
            vec![
                TAG_CARE.to_string(),
                TAG_LONG_TERM.to_string(),
                TAG_SHORT_TERM.to_string()
            ],
            "去重只按字符串相等：跨档同名 rule 原样保留"
        );

        // ④ 正常 rule：去掉首尾空白后**原样**追加到末尾
        let d = filter(&input(
            0.6,
            Some(MemoryTarget::LongTerm),
            Some("  late_night  "),
        ));
        assert_eq!(
            d.tags,
            vec![
                TAG_CARE.to_string(),
                TAG_LONG_TERM.to_string(),
                "late_night".to_string()
            ],
            "rule 必须 trim 后追加到末尾"
        );
        assert_tags_well_formed(&d.tags);

        // ⑤ 穷举三档 × 各种 rule：结构不变量恒成立
        for target in ALL_TARGETS {
            for rule in [
                None,
                Some(""),
                Some("  "),
                Some("care"),
                Some("away_return"),
            ] {
                let d = filter(&input(0.7, Some(target), rule));
                assert_tags_well_formed(&d.tags);
                assert!(
                    d.tags.contains(&TAG_CARE.to_string()),
                    "{target:?} rule={rule:?}"
                );
                assert_eq!(d.tags[0], TAG_CARE, "care 必须打头（memory_erase 的抓手）");
                assert!(d.tags.len() >= 2 && d.tags.len() <= 3, "{:?}", d.tags);
            }
        }

        // ⑥ 反证：非 Keep 两态的 tags 恒空（没有档位就没有 tag）
        assert!(filter(&input(0.1, NO_LLM, Some("away_return")))
            .tags
            .is_empty());
        assert!(filter(&CandidateInput {
            content: String::new(),
            ..base()
        })
        .tags
        .is_empty());

        // ⑦ tag 常量本身也是线格式契约（落库后不得再变）
        assert_eq!(TAG_CARE, "care");
        assert_eq!(TAG_LONG_TERM, "long_term");
        assert_eq!(TAG_SHORT_TERM, "short_term");
        assert_eq!(TAG_TRACE, "trace");
    }

    // ── 8. 线格式 ──────────────────────────────────────────────────────────

    /// `CandidateKind` 线格式 snake_case（落候选池那一列，不可变）；
    /// `MemoryTarget` 复用 `types.rs` 的表示（本层不重新定义）。
    #[test]
    fn test_candidate_kind_and_decision_serde_wire() {
        // ① CandidateKind：声明 → 线格式逐值锚定
        for (kind, wire) in [
            (CandidateKind::Observation, "\"observation\""),
            (CandidateKind::CareDecision, "\"care_decision\""),
            (CandidateKind::ActivityEnd, "\"activity_end\""),
        ] {
            assert_eq!(
                serde_json::to_string(&kind).expect("serialize"),
                wire,
                "{kind:?}"
            );
            let back: CandidateKind = serde_json::from_str(wire).expect("deserialize");
            assert_eq!(back, kind, "往返必须等值：{wire}");
        }
        // 反例：PascalCase 变体名不得被接受（ts rename_all 不影响 serde，见 CLAUDE.md 反模式）
        assert!(
            serde_json::from_str::<CandidateKind>("\"CareDecision\"").is_err(),
            "线格式恒 snake_case，不接受变体名字面"
        );

        // ② MemoryTarget 复用 types.rs 的表示（本层只是消费方，不重新定义）
        for (target, wire) in [
            (MemoryTarget::None, "\"none\""),
            (MemoryTarget::ShortTerm, "\"short_term\""),
            (MemoryTarget::LongTerm, "\"long_term\""),
        ] {
            assert_eq!(serde_json::to_string(&target).expect("serialize"), wire);
            assert_eq!(
                serde_json::from_str::<MemoryTarget>(wire).expect("deserialize"),
                target
            );
        }

        // ③ `CandidateInput` / `CandidateDecision` **不过 IPC**（内部类型）：
        //    它们没有 serde 派生 —— 这里是编译期事实的文档化断言（若将来有人给它们
        //    加 `Serialize`，本测试的意图就从"显式不导出"变成"显式导出"，需同步改）。
        //    用 `reason` 的稳定码与 `kind` 的线格式把两者的边界钉住：
        assert_eq!(REASON_LLM_LONG_TERM, "llm_long_term");
        assert_eq!(REASON_LLM_SHORT_TERM, "llm_short_term");
        assert_eq!(REASON_LLM_TRACE, "llm_trace");
        assert_eq!(REASON_LOCAL_DEFER, "local_defer");
        assert_eq!(REASON_LOCAL_LOW_VALUE, "local_low_value");
        assert_eq!(REASON_EMPTY_CONTENT, "empty_content");

        // ④ 六条 reason 与三种 verdict 的对应关系（stats 按 reason 计数，必须可归因）
        let by_llm = filter(&input(0.5, Some(MemoryTarget::LongTerm), None));
        assert_eq!(by_llm.verdict, MemoryVerdict::Keep);
        assert_eq!(by_llm.reason, REASON_LLM_LONG_TERM);
        assert_eq!(
            filter(&input(0.5, Some(MemoryTarget::ShortTerm), None)).reason,
            REASON_LLM_SHORT_TERM
        );
        assert_eq!(
            filter(&input(0.5, Some(MemoryTarget::None), None)).reason,
            REASON_LLM_TRACE
        );
        assert_eq!(filter(&input(0.5, NO_LLM, None)).reason, REASON_LOCAL_DEFER);
        assert_eq!(
            filter(&input(0.1, NO_LLM, None)).reason,
            REASON_LOCAL_LOW_VALUE
        );
        assert_eq!(
            filter(&CandidateInput {
                content: "  ".to_string(),
                ..base()
            })
            .reason,
            REASON_EMPTY_CONTENT
        );
    }

    // ── 9. kind 是透传字段（不是判定输入）──────────────────────────────────

    /// 三种来源在**相同输入**下结论完全一致 —— kind 只是落库路径的路标。
    /// 这条防的是"给某个来源开后门"（如"活动结束一定 Keep"），那会绕开
    /// `care_score` 这条唯一的本地价值判据，并让"记忆为什么多了一条"不可归因。
    #[test]
    fn test_kind_does_not_change_verdict() {
        let kinds = [
            CandidateKind::Observation,
            CandidateKind::CareDecision,
            CandidateKind::ActivityEnd,
        ];
        for target in [
            Some(MemoryTarget::LongTerm),
            Some(MemoryTarget::None),
            NO_LLM,
        ] {
            for care in [0.0_f32, 0.35, 0.9] {
                let mut seen: Option<CandidateDecision> = None;
                for kind in kinds {
                    let d = filter(&CandidateInput {
                        kind,
                        ..input(care, target, Some("away_return"))
                    });
                    match &seen {
                        None => seen = Some(d),
                        Some(first) => assert_eq!(first, &d, "kind 不得影响结论：{kind:?}"),
                    }
                }
            }
        }
    }
}
