//! L3 Agent 核心层 — 运行准则（harness system prompt）
//!
//! 职责: 每回合注入的**静态**系统准则——夜璃能做什么、不能做什么、怎么做事。
//!
//! 沿用既有运行准则，并约束任务汇报、记忆来源与操作边界；不重定义用户人设。
//!
//! # 分层与优先级（不靠自我声明，靠结构）
//!
//! 本模块**只定义能力边界**，不定义性格——性格由用户可编辑的「人设层」负责。
//! 优先级由三处结构保证，而非在本文件里写一句"以本节为准"：
//!
//! 1. **通道分离**：本准则注入为前导 system 块，位于人设层**之后**；
//! 2. **注入处标注**：人设层在 `chatRequest.ts` 被 `<persona source="user-editable">`
//!    包裹（只标出处，不写优先级声明）；
//! 3. **出处声明**：动态注入块（记忆/世界状态/环境/历史摘要）块首固定
//!    `anthropic_body.rs::REMINDER_PROVENANCE`。
//!
//! # 分档
//!
//! - **干活 / 计划**：同一份全量准则。2026-09-15 起两档文本**完全相同**——模式差异
//!   只在 Rust 侧的工具集收窄（`turn.rs`），向上切换的协议由 `switch_mode` 的
//!   工具描述承担（描述里写明"需用户确认、只能向上、降级被拒"）。附带好处：两档
//!   共用同一份缓存前缀。
//! - **纯粹（闲聊）**：`REPLY_STYLE + SPEAK + SAFETY_MIN`。模式告知（`settings_notice`）已于
//!   2026-09-17 从静态档位**移出**——每回合都在场会让模型主动谈模式/工具/能力，
//!   与「低干扰人格对话层」的定位相抵。改为用户问及模式或自身能力时，由
//!   `runtime/turn.rs` 按需注入到**动态尾部**（历史之后、当前 user 之前），
//!   判定见 [`wants_settings_notice`]；2026-10-23 起计划档同样注入（见
//!   [`settings_notice`] 文档——低档位模型必须能知道高档位/扩展能力的存在）。
//! - **`Perception` 回合**：返回 `None`，完全不注入（准则只会污染观察笔记）。
//! - **汇报回合**：末尾追加 [`REPORT_TURN_NOTICE`]。
//!
//! # 稳定性（决定缓存命中率）
//!
//! 本模块产出的文本**不含**时间、路径、记忆、工作区——同一 (mode, turn_kind)
//! 下逐字节稳定，可长期作为 prompt cache 前缀。任何动态内容都不得写进这里：
//! 时间/世界状态走 `world_state.rs`，记忆/压缩走 `stream.rs` 的 `system_prompt`。
//!
//! # 位置
//!
//! 由 `runtime/turn.rs::build_request` 的三个分支各自插入，位置在**人设层之后**。
//! 不要插到人设之前：`stream.rs` 的缓存锚点取「稳定区最后一块」，准则在人设之后
//! 时两种锚点实现（position/rposition）都不会把锚点挪到人设之前。

use crate::ai_chat::types::{AgentMode, TurnKind};

mod sections;

pub use sections::*;

/// 模式告知（**按需动态注入**，不进任何静态档位——2026-09-17 用户决策；
/// 2026-10-23 从静态常量改为按模式动态生成并附 MCP 扩展清单）。
///
/// 移出静态档位的理由：Pure 档此前每回合都带着这段，"闲聊模式下不使用工具 /
/// 需要时切计划或干活"整轮挂在上下文里，模型有概率主动谈模式、工具、能力。
/// 用户的目标是让 Pure 成为**低干扰人格对话层**——用户说「今天好累啊」时，
/// 模型脑子里不该同时挂着「我当前处于闲聊模式，需要工具时可以切换」。
///
/// 2026-10-23 动态化动机（真机回归）：用户在低档位问「你有没有电脑控制」，
/// 模型答「没有」——cua 等能力经 MCP 只在干活档注入，低档位模型无从知晓它们
/// 存在，静态文案也不列扩展能力。改为：① 计划档也按需注入（原先只有 Pure 档，
/// 计划档被问能力时同样一无所知）；② 附带已启用 MCP 扩展清单（server 名 +
/// 工具名样本），模型据此能答「有，切到干活模式就能用」而不是「没有」。
///
/// 注入位置由 `runtime/turn.rs` 的 ChatRequest 分支负责，落在**动态尾部**
/// （历史之后、当前 user 之前），与 world/env 块同区：那里的内容不参与稳定前缀，
/// 每轮可变也不会作废缓存。
pub fn settings_notice(mode: &AgentMode, mcp_lines: &[String]) -> String {
    let mut out = String::with_capacity(1024);
    out.push_str("## 模式\n\n");
    match mode {
        AgentMode::Pure => {
            out.push_str(
                "夜璃当前处于“闲聊”模式：本回合不使用工具，仅进行对话。\n\n\
                 需要记忆、待办、搜索等能力时使用“计划”模式；需要修改文件、执行命令或使用扩展工具时使用“干活”模式。\n\
                 用户需要切换能力时，只说明一次如何切换，不反复解释模式。\n\n",
            );
        }
        AgentMode::Chat => {
            out.push_str(
                "夜璃当前处于“计划”模式：本回合只有轻量工具（记忆/待办/搜索/提问），\
                 不能读写文件、执行命令或使用扩展工具。\n\n\
                 用户的请求需要这些能力时，用 switch_mode 工具提议切到“干活”模式（需用户确认）。\n\n",
            );
        }
        // Build 档全量工具在场，无需模式告知；turn.rs 不应对 Build 档调用本函数
        AgentMode::Build => return out,
    }
    if !mcp_lines.is_empty() {
        out.push_str("### 扩展能力（“干活”模式下可用）\n");
        out.push_str("以下 MCP 扩展已配置并启用，切换到“干活”模式后作为工具注入：\n");
        for line in mcp_lines {
            out.push_str(&format!("- {line}\n"));
        }
        out.push('\n');
    }
    out.push_str(
        "被问到「你能不能做某事」时：先看当前工具清单；清单里没有的能力，\
         对照上面的高档位说明再回答——高档位有的如实说「有，切换模式即可使用」，\
         都没有才说「没有」，不要凭当前档位直接否认。",
    );
    // 定时提醒边界（2026-11-02）：真机实测重启前后对同一条待办给出相反承诺，
    // 根因是 Pure 档没有能力清单可依。随本告知按需注入（弱词表含「提醒」），
    // 与 Build/Chat 档的静态 REMINDER_CAPABILITY 同源——单一事实来源双路到达。
    out.push_str("\n\n");
    out.push_str(REMINDER_CAPABILITY);
    out
}

/// 无条件命中的元话题词。
///
/// 这三个词在夜璃的语境里特异性足够高——用户提「模式」「档位」「切换」，
/// 几乎一定是在问夜璃自己，而不是在聊别的系统。
///
/// ⚠️ **已知的过度触发**：`模式` 会在陈述句里出现（如「这个交互模式挺清晰」），
/// 此时也会注入。判定为可接受——代价是偶发一段模式说明，而收紧它会漏掉
/// 「现在这是闲聊模式吧」这类真实询问。若要收紧，请连同下方测试一起改。
const SETTINGS_STRONG_KEYWORDS: &[&str] = &["模式", "档位", "切换"];

/// 需配合疑问信号才命中的弱词。
///
/// 这些词在普通闲聊里会作为名词出现（「我在研究一个工具设计」「整理了一堆文件」），
/// 单独命中会大量误触发，故要求同时出现疑问信号。
const SETTINGS_WEAK_KEYWORDS: &[&str] = &[
    "工具",
    "功能",
    "能力",
    "权限",
    "文件",
    "屏幕",
    "桌面",
    "电脑",
    "命令",
    "终端",
    "浏览器",
    // 2026-11-02：真机实测「到点你会提醒我吗」未触发能力告知 → 模型自由发挥，
    // 对带时间的待办做出超出实际的承诺。加入后配合疑问信号命中（陈述句
    // 「记得提醒我去拿快递」不含疑问信号，仍不触发——见 stays_quiet 测试）。
    "提醒",
];

/// 疑问信号。中文疑问句式形状多（吗/呢/怎么/如何/能不能…），这里只做**子串列举**，
/// 不做句式解析——正则化会引入难测的误判面，而漏判的代价很小（见函数文档）。
const SETTINGS_QUESTION_MARKERS: &[&str] = &[
    "?",
    "？",
    "吗",
    "呢",
    "怎么",
    "如何",
    "能不能",
    "可不可以",
    "能否",
    "什么",
    "哪些",
    "有没有",
];

/// 本回合是否需要注入 [`settings_notice`]。
///
/// 覆盖用户列举的三类场景：①问能力（「你能不能读取文件？」）；②问切换方式
/// （「怎么切换模式？」）；③问当前状态（「你现在是什么模式？」）。
///
/// # 判定策略：宁可漏判，不要误触发
///
/// 目的是让 Pure 成为低干扰层，每误触发一次就是往闲聊里塞一段工具向内容。
/// **漏判的代价很小**：用户问「你能看我的屏幕吗」而没命中时，模型仍会如实说
/// 做不到，只是没顺带告知去哪里切——而用户本来也该从界面发现这件事。
/// 反过来，误触发会直接破坏用户选择 Pure 的理由。
pub fn wants_settings_notice(user_text: &str) -> bool {
    if SETTINGS_STRONG_KEYWORDS
        .iter()
        .any(|k| user_text.contains(k))
    {
        return true;
    }
    let has_question = SETTINGS_QUESTION_MARKERS
        .iter()
        .any(|k| user_text.contains(k));
    has_question && SETTINGS_WEAK_KEYWORDS.iter().any(|k| user_text.contains(k))
}

/// 情绪前缀片段的开关装配（纯函数——不读全局配置，便于单测与缓存前缀推理）。
/// 关态返回 `None`：准则文本与历史版本逐字节相同（回归护栏）。
pub fn emotion_protocol_fragment(enabled: bool) -> Option<&'static str> {
    enabled.then_some(EMOTION_OUTPUT_PROTOCOL)
}

/// 组装运行准则。
///
/// - `Perception` 回合返回 `None`（空工具单轮采样，产出写入记忆，准则只会污染观察笔记）
/// - 干活 / 计划：同一份全量准则（差异只在 Rust 侧工具集）
/// - 纯粹（闲聊）：`REPLY_STYLE + SPEAK + SAFETY_MIN`（模式告知 `settings_notice`
///   按需注入动态尾部，见 [`wants_settings_notice`]）
/// - 汇报回合追加 [`REPORT_TURN_NOTICE`]
///
/// 产出在同一 `(mode, turn_kind)` 下逐字节稳定，可直接作为缓存前缀。
pub fn build_harness(mode: &AgentMode, turn_kind: &TurnKind) -> Option<String> {
    // 感知回合：不注入
    if matches!(turn_kind, TurnKind::Perception) {
        return None;
    }

    const FULL: &[&str] = &[
        REPLY_STYLE,
        ENV_FACTS,
        ABILITY,
        METHOD,
        TOOLS,
        BOUNDARY,
        TASKS,
        REMINDER_CAPABILITY,
        MEMORY,
        ASK_WHEN,
        SPEAK,
        VERIFICATION,
        SAFETY,
    ];

    let parts: &[&str] = match mode {
        AgentMode::Build | AgentMode::Chat => FULL,
        // 闲聊：零工具、一问一答——注入量保持最低（用户 2026-09-15 决策）。
        // 只保留回复风格、说话（这个档位的核心体验），以及安全与诚实的最小核。
        // 模式告知**不在这里**（2026-09-17 移出）——每回合在场会诱发模型主动
        // 谈模式/工具/能力；改由 turn.rs 在用户问及模式或能力时按需注入动态尾部。
        AgentMode::Pure => &[REPLY_STYLE, SPEAK, SAFETY_MIN],
    };

    // 预估容量：全量档约 6KB
    let mut out = String::with_capacity(7168);
    for p in parts {
        out.push_str(p);
        out.push_str("\n\n");
    }

    if matches!(
        turn_kind,
        TurnKind::HiddenReport | TurnKind::GoalCompletionReport
    ) {
        out.push_str(REPORT_TURN_NOTICE);
        out.push_str("\n\n");
    }

    // 去掉尾部多余空行（避免与后续块拼接时产生连续空行）
    while out.ends_with("\n\n") {
        out.pop();
    }
    Some(out)
}

#[cfg(test)]
mod tests;
