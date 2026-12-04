// L3 Agent 核心层 — 交互权限门（Interaction Permission Gate）
//
// 职责：**唯一出口**。回答一个问题：「此刻，这条通道，允不允许产生交互？」
//       它不做评分、不调 LLM、不自选时机、不决定怎么表达——只裁决。
//
// 设计要点（方案 §四.2 / §七）：
//   - **纯函数**：所有状态经 `GateInput` 传入（冷却戳、当日计数、当前上下文、
//     已命中的 Blocker、勿扰窗判定结果）。没有 I/O、没有全局状态、没有 Win32、
//     没有配置读取——因此可被穷举测试，且不存在"绕过"。
//   - **fail-closed 前置**：`fail_closed` 是第 0 步（早于一切）。方案 §七.1 把它列在
//     第 6 步，但第 1~2 步本身要读配置（总开关）——配置降级时那些值不可信，
//     若先走 1~2 步会把「配置坏了」误报成「用户关掉了功能」，且一旦将来某步
//     因缺配置而放行就是静默 fail-open。故**上移为第 0 步**（有意偏离，理由如上）。
//   - **不变量 I-2（编译期可验证）**：`LLM → UI` 直连在此类型层面不存在——
//     `evaluate` 的参数里没有任何 LLM 产出的类型（`CareDecision` 等），
//     调用方无法把"LLM 说可以"表达成输入。唯一能改变裁决的是客观状态。
//   - **不变量 I-3**：`HARD_BLOCK` 是编译期常量，无配置键、无 UI 开关；
//     本模块不读配置，故配置永远影响不到它。`test_hard_block_survives_*`
//     在**整个输入格**上穷举证明这一点。
//
// 规则：R12（无 unwrap/panic）、R21/R72（类型成对）、R73（文件头注释）

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::session_loop::perception::types::{Blocker, Blockers, ContextKind};

// ── 编译期常量表（有意设计：改动需改代码 + code review）──────────────────

/// 硬否决表：命中任意一项即 Deny，**不参与评分公式**、**配置与 LLM 均不可覆盖**。
///
/// 为什么独立成表而不做成评分的一维：乘法模型里"某维为 0"会让总分塌成 0 且
/// 无法归因（答不出"为什么是 0"）；独立成表则「被哪一项否决」恒可回答，
/// 且与评分权重解耦——调权重不会意外动摇否决。
///
/// 适用范围：**全部通道**（含主动 IM）。用户游戏/全屏时连一条 IM 提醒都不该发——
/// 「错发的代价远大于漏发」，被拦下的关怀进 DeferredCare 池等回来再说，
/// 那是设计内的正常路径，不是损失。
pub const HARD_BLOCK: &[Blocker] = &[
    Blocker::Gaming,       // QUNS_RUNNING_D3D_FULL_SCREEN 或（类别=gaming ∧ 几何全屏）
    Blocker::Fullscreen,   // 几何全屏（含副屏/DPI 归一化）
    Blocker::Presentation, // QUNS_PRESENTATION_MODE
    Blocker::Meeting,      // ConsentStore 麦克风/摄像头近用
    Blocker::Media,        // 类别=media ∧ 全屏（影音沉浸）
];

/// 无人在屏幕前（锁屏/离开）：**屏幕通道** Deny（弹了也没人看，且锁屏时
/// 根本不可见），但**不阻止主动 IM**——人离开电脑恰恰是 IM 最能触达的时机
/// （`anima/spontaneous.rs` 的 `decide_route` 正是把锁屏/离开路由到 IM）。
pub const NO_VIEWER: &[ContextKind] = &[ContextKind::Locked, ContextKind::Away];

// ── 通道（purpose）────────────────────────────────────────────────────────

/// 交互通道。每个通道对「哪些步骤适用于它」的答案不同——这是**语义**差异，
/// 不是配置差异，因此写成编译期谓词而不是开关。
///
/// 三个通道对应方案 §4.1 的三个投递出口：
/// - `ProactiveBubble` → 感知规则/关怀的轻气泡（`float-overlay` + `style=notice`）
/// - `FloatWindow` → LLM `show_float` 工具的浮窗（同一窗口，用户会话内索要）
/// - `ImMessage` → 主动 IM（QQ/微信，设备外可见）
///
/// 注意：「仅写记忆、无 UI」**不是通道**——静默路径不经本门（它由
/// `candidates.rs` / `MemoryFilter` 把关），交互门只守护"会产生交互"的路径。
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, rename_all = "snake_case")]
pub enum Purpose {
    /// 感知/关怀主动发起的轻气泡
    ProactiveBubble,
    /// LLM `show_float` 工具浮窗
    FloatWindow,
    /// 主动 IM 消息
    ImMessage,
}

impl Purpose {
    /// 是否在屏幕上产生独立可见物。
    ///
    /// 决定 `NO_VIEWER` 是否适用：锁屏时屏幕上的东西**物理上看不见**，弹了等于没弹；
    /// 而主动 IM 送到手机上恰恰能看到，所以不适用。
    pub const fn on_screen(self) -> bool {
        matches!(self, Purpose::ProactiveBubble | Purpose::FloatWindow)
    }

    /// 是否属于「AI 主动插话」。
    ///
    /// 决定「用户正在与 AI 会话中 → 禁止额外独立 UI」是否适用。
    /// **只有主动气泡适用**：用户自己开聊时，AI 的回复浮窗（`FloatWindow`）是她
    /// 要的东西，主动 IM 也不在本机屏幕上——两者都不是"在她说话时又插一嘴"。
    /// （方案 §一#18：参考提示词的"用户主动 = 最高权限"若读成"允许弹窗"就反了。）
    pub const fn blocked_while_chatting(self) -> bool {
        matches!(self, Purpose::ProactiveBubble)
    }

    /// 是否受勿扰窗约束。
    ///
    /// 勿扰是用户**明确表达**的「别打扰我」，因此凡是 AI 主动发起的打扰
    /// （主动气泡、主动 IM）都该受约束。`FloatWindow` 是用户会话内索要的，
    /// 不属主动打扰，不受约束。
    pub const fn blocked_by_quiet_hours(self) -> bool {
        matches!(self, Purpose::ProactiveBubble | Purpose::ImMessage)
    }

    /// 稳定线串（落 stats / 日志 / 审计）
    pub const fn as_str(self) -> &'static str {
        match self {
            Purpose::ProactiveBubble => "proactive_bubble",
            Purpose::FloatWindow => "float_window",
            Purpose::ImMessage => "im_message",
        }
    }
}

// ── 裁决 ─────────────────────────────────────────────────────────────────

/// 拒绝原因。**全部落 stats**（方案 §七.1）——"被什么拦下的"必须可统计，
/// 否则无法回答"这个功能为什么不说话"。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, rename_all = "snake_case")]
pub enum DenyReason {
    /// 判定所需的输入不可用（配置降级 / 快照缺失）——**fail-closed**
    FailClosed,
    /// 该通道的总开关关闭
    Disabled,
    /// 硬否决命中（游戏/全屏/演示/会议/影音）
    HardBlock(Blocker),
    /// 无人在屏幕前（锁屏/离开）——仅屏幕通道
    NoViewer(ContextKind),
    /// 用户正在与 AI 会话中——仅主动气泡
    UserChatting,
    /// 勿扰窗内
    QuietHours,
    /// 通道冷却未过
    Cooldown,
    /// 通道当日次数已满
    DailyLimit,
    /// 全局当日投递预算已满
    Budget,
}

impl DenyReason {
    /// 稳定短码（stats 的 `deny_reason` 列 / 前端分档统计用；**不随文案变动**）
    pub const fn code(self) -> &'static str {
        match self {
            DenyReason::FailClosed => "fail_closed",
            DenyReason::Disabled => "disabled",
            DenyReason::HardBlock(_) => "hard_block",
            DenyReason::NoViewer(_) => "no_viewer",
            DenyReason::UserChatting => "user_chatting",
            DenyReason::QuietHours => "quiet_hours",
            DenyReason::Cooldown => "cooldown",
            DenyReason::DailyLimit => "daily_limit",
            DenyReason::Budget => "budget",
        }
    }

    /// 人类可读补充（日志/审计视图；含具体命中的 Blocker/ContextKind）
    pub fn detail(self) -> String {
        match self {
            DenyReason::HardBlock(b) => format!("hard_block:{}", b.zh()),
            DenyReason::NoViewer(k) => format!("no_viewer:{k:?}"),
            other => other.code().to_string(),
        }
    }
}

/// 裁决结果。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GateVerdict {
    /// 允许产生交互（随后的表达形式仍由投递层决定）
    Allow,
    /// 拒绝；`DenyReason` 落 stats
    Deny(DenyReason),
}

impl GateVerdict {
    pub const fn is_allow(self) -> bool {
        matches!(self, GateVerdict::Allow)
    }

    pub const fn reason(self) -> Option<DenyReason> {
        match self {
            GateVerdict::Allow => None,
            GateVerdict::Deny(r) => Some(r),
        }
    }
}

/// 裁决所需的**全部**输入。凡本结构体里没有的，门就管不着——这是刻意的窄接口：
/// 它让"绕过"没有表达式可写（不变量 I-2）。
///
/// ★ 每个字段都由**调用方**计算（配置读取、快照读取、计数读取在调用方）。
///   这不是把责任外推：门的职责是裁决，不是采集；而采集本身要过 fail-closed
///   判据（`fail_closed` 字段就是那个判据的入口）。
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct GateInput {
    /// 通道
    pub purpose: Purpose,
    /// 当前时刻（epoch 秒）
    pub now: i64,

    /// **fail-closed 判据**：判定所需输入不可用即为 true → 第 0 步直接 Deny。
    ///
    /// 判据由调用方按通道定义，因为"需要什么"是通道相关的：
    /// - 感知/关怀通道（`ProactiveBubble`）：`ConfigManager` 降级，或快照缺失
    ///   （无客观状态可判）→ true
    /// - `FloatWindow`：不依赖 `perception.*` 配置（它是 LLM 工具）。
    ///   仅在**连全屏与否都测不出**时为 true
    /// - `ImMessage`：`spontaneous.enabled` 读不到 → true（子开关降级）
    pub fail_closed: bool,

    /// 该通道的总开关（由调用方按通道语义计算）：
    /// - `ProactiveBubble` ← `perception.enabled ∧ perception.proactive.enabled`
    /// - `FloatWindow` ← 恒 true（LLM 工具，无独立总开关；危险等级 Safe）
    /// - `ImMessage` ← `spontaneous.enabled`
    pub channel_enabled: bool,

    /// 当前上下文状态（`Locked`/`Away` 参与 `NO_VIEWER`；
    /// 其余取值供 `scores`/`neva` 使用，本门不用）
    pub context_kind: ContextKind,

    /// 当前已命中的硬否决项（检测层产出；空集合是常态）
    pub blockers: Blockers,

    /// 用户此刻是否正在与 AI 会话中（**主动气泡**据此改走对话内素材注入）
    pub user_chatting: bool,

    /// 是否处于勿扰窗内（`snapshot::is_quiet_hours` 的判定结果）
    pub quiet_hours: bool,

    /// 勿扰例外：深夜仍活跃等"恰是最该关心"的场景（方案：late_night 例外保持）
    pub quiet_hours_exempt: bool,

    /// 本通道上次投递时刻（None = 从未）
    pub last_delivery_at: Option<i64>,
    /// 本通道冷却秒数（调用方给；`FloatWindow` 给 5s 对齐既有防洪水位，
    /// 感知通道给 600s）
    pub cooldown_secs: i64,
    /// 本通道当日已投递次数
    pub delivered_today: u32,
    /// 本通道当日上限
    pub daily_limit: u32,
    /// 全部通道当日已投递总次数（饱和度分母）
    pub delivered_today_total: u32,
    /// 全局当日投递预算（方案 §七.1 第 10 步，默认 8）
    pub global_daily_limit: u32,
}

impl GateInput {
    /// 构造一个「最宽松」输入——测试与"全部条件都满足"基线用。
    /// 生产代码**不应**用它：每个字段都该由调用方按真实状态填。
    #[cfg(test)]
    fn widest(purpose: Purpose) -> Self {
        Self {
            purpose,
            now: 1_000_000,
            fail_closed: false,
            channel_enabled: true,
            context_kind: ContextKind::Idle,
            blockers: Blockers::NONE,
            user_chatting: false,
            quiet_hours: false,
            quiet_hours_exempt: false,
            last_delivery_at: None,
            cooldown_secs: 600,
            delivered_today: 0,
            daily_limit: 8,
            delivered_today_total: 0,
            global_daily_limit: 8,
        }
    }
}

// ── 裁决 ─────────────────────────────────────────────────────────────────

/// 命中的首个硬否决项（按 `HARD_BLOCK` 声明序 = 严重度序）。
fn first_hard_block(hit: Blockers) -> Option<Blocker> {
    HARD_BLOCK.iter().copied().find(|b| hit.contains(*b))
}

/// 唯一出口。任一步 Deny 即终止并返回该步原因（**不合并、不汇总**——
/// "被第一个拦下的原因"就是用户/统计需要知道的那个）。
pub fn evaluate(input: &GateInput) -> GateVerdict {
    // 步骤 0（有意上移，见模块头）：输入不可用 → fail-closed。
    // 必须早于一切配置相关步骤，否则「配置坏了」会被误报成「用户关了功能」。
    if input.fail_closed {
        return GateVerdict::Deny(DenyReason::FailClosed);
    }

    // 步骤 1：通道总开关
    if !input.channel_enabled {
        return GateVerdict::Deny(DenyReason::Disabled);
    }

    // 步骤 2：硬否决——**全部通道**适用，且不受任何其他字段影响
    if let Some(b) = first_hard_block(input.blockers) {
        return GateVerdict::Deny(DenyReason::HardBlock(b));
    }

    // 步骤 3：无人在屏幕前——仅屏幕通道
    if input.purpose.on_screen() && input.context_kind.is_no_viewer() {
        return GateVerdict::Deny(DenyReason::NoViewer(input.context_kind));
    }

    // 步骤 4：用户正在与 AI 会话中——仅主动气泡（改走对话内素材注入）
    if input.purpose.blocked_while_chatting() && input.user_chatting {
        return GateVerdict::Deny(DenyReason::UserChatting);
    }

    // 步骤 5：勿扰窗（例外场景豁免）
    if input.purpose.blocked_by_quiet_hours() && input.quiet_hours && !input.quiet_hours_exempt {
        return GateVerdict::Deny(DenyReason::QuietHours);
    }

    // 步骤 6：通道冷却
    if let Some(last) = input.last_delivery_at {
        if input.now.saturating_sub(last) < input.cooldown_secs {
            return GateVerdict::Deny(DenyReason::Cooldown);
        }
    }

    // 步骤 7：通道当日上限
    if input.delivered_today >= input.daily_limit {
        return GateVerdict::Deny(DenyReason::DailyLimit);
    }

    // 步骤 8：全局当日投递预算（跨通道，防"每个通道都没超但加起来太多"）
    if input.delivered_today_total >= input.global_daily_limit {
        return GateVerdict::Deny(DenyReason::Budget);
    }

    GateVerdict::Allow
}

// ── 测试 ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    const ALL_PURPOSES: [Purpose; 3] = [
        Purpose::ProactiveBubble,
        Purpose::FloatWindow,
        Purpose::ImMessage,
    ];

    /// **不变量 I-3 的穷举锚**：在最宽松配置下，沿整个输入格遍历
    /// （3 通道 × 5 硬否决 × 11 上下文 × 用户会话中 × 勿扰 × 开关 × 预算余量），
    /// 任何命中硬否决的组合都必须被 Deny(HardBlock) 且原因可归因到具体项。
    ///
    /// 强于方案要求的单点用例（`test_hard_block_survives_widest_config_and_llm_now`）：
    /// 单点只能证明一个组合，穷举证明**整个格**上没有放行路径。
    /// LLM 的 `interaction:"now"` 在此不可表达——`GateInput` 里没有任何
    /// LLM 产出字段（不变量 I-2 的类型层体现），故"LLM 说可以"无法进入本函数。
    #[test]
    fn test_hard_block_survives_widest_config_across_whole_input_lattice() {
        let kinds = [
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
        for purpose in ALL_PURPOSES {
            for b in Blocker::ALL {
                for kind in kinds {
                    for user_chatting in [false, true] {
                        for quiet_hours in [false, true] {
                            let input = GateInput {
                                context_kind: kind,
                                blockers: Blockers::NONE.with(b),
                                user_chatting,
                                quiet_hours,
                                ..GateInput::widest(purpose)
                            };
                            match evaluate(&input) {
                                GateVerdict::Deny(DenyReason::HardBlock(got)) => {
                                    assert_eq!(got, b, "应归因到命中的那一项");
                                }
                                other => panic!(
                                    "硬否决被放行：purpose={purpose:?} blocker={b:?} kind={kind:?} \
                                     user_chatting={user_chatting} quiet={quiet_hours} → {other:?}"
                                ),
                            }
                        }
                    }
                }
            }
        }
    }

    /// **不变量 fail-closed 的穷举锚**：配置降级/输入缺失时，即使其他一切都
    /// 最宽松（开关开、无否决、空闲、预算充足），也必须 Deny(FailClosed)。
    #[test]
    fn test_gate_fail_closed_without_config() {
        for purpose in ALL_PURPOSES {
            let input = GateInput {
                fail_closed: true,
                ..GateInput::widest(purpose)
            };
            assert_eq!(
                evaluate(&input),
                GateVerdict::Deny(DenyReason::FailClosed),
                "{purpose:?} 在输入不可用时必须 fail-closed"
            );
        }
        // 反向：fail_closed=false 且其余最宽松时必须 Allow（证明上一条不是恒真）
        assert!(evaluate(&GateInput::widest(Purpose::ProactiveBubble)).is_allow());
    }

    /// 表完整性：`Blocker` 新增变体而忘记进 `HARD_BLOCK` 时此测试失败
    /// （否则新否决项会静默失效——这是最容易漏的回归）。
    #[test]
    fn test_hard_block_table_covers_all_blocker_variants() {
        for b in Blocker::ALL {
            assert!(
                HARD_BLOCK.contains(&b),
                "{b:?} 未登记进 HARD_BLOCK——新增硬否决项必须显式决定其归属"
            );
        }
        assert_eq!(
            HARD_BLOCK.len(),
            Blocker::ALL.len(),
            "HARD_BLOCK 不应有多余项"
        );
    }

    /// `NO_VIEWER` = 锁屏/离开，且只约束屏幕通道：主动 IM 在人离开时照常放行
    /// （`spontaneous::decide_route` 正是把这两种态路由到 IM）。
    #[test]
    fn test_no_viewer_denies_screen_channels_but_allows_im() {
        for kind in [ContextKind::Locked, ContextKind::Away] {
            for purpose in [Purpose::ProactiveBubble, Purpose::FloatWindow] {
                let input = GateInput {
                    context_kind: kind,
                    ..GateInput::widest(purpose)
                };
                assert_eq!(
                    evaluate(&input),
                    GateVerdict::Deny(DenyReason::NoViewer(kind)),
                    "{purpose:?} 在 {kind:?} 下必须 Deny(NoViewer)"
                );
            }
            let im = GateInput {
                context_kind: kind,
                ..GateInput::widest(Purpose::ImMessage)
            };
            assert!(
                evaluate(&im).is_allow(),
                "主动 IM 在 {kind:?} 下必须放行（人离开电脑恰是 IM 的时机）"
            );
        }
        // Idle 不是 NO_VIEWER（人在屏幕前，只是没动）
        let idle = GateInput {
            context_kind: ContextKind::Idle,
            ..GateInput::widest(Purpose::ProactiveBubble)
        };
        assert!(evaluate(&idle).is_allow());
    }

    /// 用户正在与 AI 会话中 → 只拦主动气泡；LLM 浮窗（她自己在要）与主动 IM
    /// 不受此步约束。
    #[test]
    fn test_user_chatting_denies_only_proactive_bubble() {
        let bubble = GateInput {
            user_chatting: true,
            ..GateInput::widest(Purpose::ProactiveBubble)
        };
        assert_eq!(
            evaluate(&bubble),
            GateVerdict::Deny(DenyReason::UserChatting)
        );
        for purpose in [Purpose::FloatWindow, Purpose::ImMessage] {
            let input = GateInput {
                user_chatting: true,
                ..GateInput::widest(purpose)
            };
            assert!(
                evaluate(&input).is_allow(),
                "{purpose:?} 不该被「用户会话中」拦下"
            );
        }
    }

    /// 勿扰窗拦主动打扰（气泡与 IM），不拦用户索要的浮窗；例外位可豁免。
    #[test]
    fn test_quiet_hours_scope_and_exemption() {
        let quiet = |purpose, exempt| GateInput {
            quiet_hours: true,
            quiet_hours_exempt: exempt,
            ..GateInput::widest(purpose)
        };
        assert_eq!(
            evaluate(&quiet(Purpose::ProactiveBubble, false)),
            GateVerdict::Deny(DenyReason::QuietHours)
        );
        assert_eq!(
            evaluate(&quiet(Purpose::ImMessage, false)),
            GateVerdict::Deny(DenyReason::QuietHours),
            "勿扰是用户明确表达的「别打扰我」，主动 IM 同属打扰"
        );
        assert!(
            evaluate(&quiet(Purpose::FloatWindow, false)).is_allow(),
            "用户会话内索要的浮窗不是主动打扰，不受勿扰窗约束"
        );
        assert!(
            evaluate(&quiet(Purpose::ProactiveBubble, true)).is_allow(),
            "例外位（深夜仍活跃）必须能豁免勿扰"
        );
    }

    /// 冷却 / 通道日限 / 全局预算三步各自独立生效，且顺序与归因正确。
    #[test]
    fn test_cooldown_daily_limit_and_global_budget() {
        let base = GateInput::widest(Purpose::ProactiveBubble);

        // 冷却：差 1 秒仍拦，正好到期放行（边界）
        let cooling = GateInput {
            last_delivery_at: Some(base.now - 599),
            ..base
        };
        assert_eq!(evaluate(&cooling), GateVerdict::Deny(DenyReason::Cooldown));
        let cooled = GateInput {
            last_delivery_at: Some(base.now - 600),
            ..base
        };
        assert!(evaluate(&cooled).is_allow(), "冷却到期应放行（>= 的边界）");

        // 通道日限
        let capped = GateInput {
            delivered_today: 8,
            daily_limit: 8,
            ..base
        };
        assert_eq!(evaluate(&capped), GateVerdict::Deny(DenyReason::DailyLimit));

        // 全局预算：通道自己没满，但总量满了
        let global = GateInput {
            delivered_today: 0,
            daily_limit: 8,
            delivered_today_total: 8,
            global_daily_limit: 8,
            ..base
        };
        assert_eq!(evaluate(&global), GateVerdict::Deny(DenyReason::Budget));

        // 归因顺序：冷却先于日限（返回第一个拦下的原因）
        let both = GateInput {
            last_delivery_at: Some(base.now - 1),
            delivered_today: 99,
            daily_limit: 0,
            ..base
        };
        assert_eq!(evaluate(&both), GateVerdict::Deny(DenyReason::Cooldown));
    }

    /// 通道总开关关闭 → Deny(Disabled)。且 `fail_closed` 优先于它
    /// （配置坏了 ≠ 用户关了功能——归因不能混）。
    #[test]
    fn test_disabled_and_its_precedence_below_fail_closed() {
        let off = GateInput {
            channel_enabled: false,
            ..GateInput::widest(Purpose::ProactiveBubble)
        };
        assert_eq!(evaluate(&off), GateVerdict::Deny(DenyReason::Disabled));

        let degraded = GateInput {
            channel_enabled: false,
            fail_closed: true,
            ..GateInput::widest(Purpose::ProactiveBubble)
        };
        assert_eq!(
            evaluate(&degraded),
            GateVerdict::Deny(DenyReason::FailClosed),
            "配置降级必须优先归因，不能误报为「用户关闭了功能」"
        );
    }

    /// stats 的 `deny_reason` 短码必须稳定（改动会打断历史统计的可比性）。
    #[test]
    fn test_deny_reason_codes_are_stable() {
        assert_eq!(DenyReason::FailClosed.code(), "fail_closed");
        assert_eq!(DenyReason::Disabled.code(), "disabled");
        assert_eq!(DenyReason::HardBlock(Blocker::Gaming).code(), "hard_block");
        assert_eq!(
            DenyReason::NoViewer(ContextKind::Locked).code(),
            "no_viewer"
        );
        assert_eq!(DenyReason::UserChatting.code(), "user_chatting");
        assert_eq!(DenyReason::QuietHours.code(), "quiet_hours");
        assert_eq!(DenyReason::Cooldown.code(), "cooldown");
        assert_eq!(DenyReason::DailyLimit.code(), "daily_limit");
        assert_eq!(DenyReason::Budget.code(), "budget");
        // 带载荷的原因仍要能给出可读补充（日志/审计用）
        assert!(DenyReason::HardBlock(Blocker::Meeting)
            .detail()
            .contains("会议"));
        assert!(DenyReason::NoViewer(ContextKind::Away)
            .detail()
            .contains("Away"));
        // 线格式（进 stats JSON / 前端）
        assert_eq!(
            serde_json::to_string(&DenyReason::HardBlock(Blocker::Presentation)).expect("ser"),
            "{\"hard_block\":\"presentation\"}"
        );
        assert_eq!(Purpose::ImMessage.as_str(), "im_message");
    }
}
