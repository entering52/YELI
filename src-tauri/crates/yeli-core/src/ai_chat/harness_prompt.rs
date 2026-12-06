//! L3 Agent 核心层 — 运行准则（harness system prompt）
//!
//! 职责: 每回合注入的**静态**系统准则。只有三节：运行环境（含定时提醒边界）、
//! 表达与协作、安全与边界；工具用法与参数枚举写在各工具自己的 Schema 里，不在此重复。
//! 不重定义用户人设。
//!
//! # 分层与优先级（不靠自我声明，靠结构）
//!
//! 本模块**只定义能力边界**，不定义性格——性格由用户可编辑的「人设层」负责。
//! 优先级由三处结构保证，而非在本文件里写一句"以本节为准"：
//!
//! 1. **通道分离**：本准则注入为前导 system 块，位于人设层**之后**；
//! 2. **注入处标注**：人设层在 `chatRequest.ts`（前端）被 `<persona source="user-editable">`
//!    包裹（只标出处，不写优先级声明）；
//! 3. **出处声明**：动态注入块（记忆/世界状态/环境/历史摘要）块首固定
//!    `anthropic_body.rs::REMINDER_PROVENANCE`。
//!
//! # 分档
//!
//! - **日常（`Minimal`）/ 工作（`Full`）**：同一份准则，两档文本**逐字节相同**——
//!   模式差异只在 Rust 侧的工具集收窄（`turn.rs`）。附带好处：两档共用同一份缓存前缀。
//!   静态准则体积有硬上限（见 `tests.rs` 的防膨胀门禁）。
//! - **目标提案协议**：仅 `Full` 用户回合追加（[`goal_proposal_fragment`]），
//!   不进静态准则，因此不破坏两档共用的前缀。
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

/// 情绪前缀片段的开关装配（纯函数——不读全局配置，便于单测与缓存前缀推理）。
/// 关态返回 `None`：准则文本与历史版本逐字节相同（回归护栏）。
pub fn emotion_protocol_fragment(enabled: bool) -> Option<&'static str> {
    enabled.then_some(EMOTION_OUTPUT_PROTOCOL)
}

/// 目标提案协议片段：仅 `Full` 档的 `Normal` 回合注入（日常档无目标工具链路；
/// 汇报 / 感知等非用户对话回合不需要提案卡）。纯函数，文本逐字节稳定。
pub fn goal_proposal_fragment(mode: &AgentMode, turn_kind: &TurnKind) -> Option<&'static str> {
    (matches!(mode, AgentMode::Full) && matches!(turn_kind, TurnKind::Normal))
        .then_some(GOAL_PROPOSAL_PROTOCOL)
}

/// 组装运行准则。
///
/// - `Perception` 回合返回 `None`（空工具单轮采样，产出写入记忆，准则只会污染观察笔记）
/// - 日常 / 工作：同一份三节准则（差异只在 Rust 侧工具集）
/// - 汇报回合追加 [`REPORT_TURN_NOTICE`]
///
/// 产出在同一 `(mode, turn_kind)` 下逐字节稳定，可直接作为缓存前缀。
pub fn build_harness(mode: &AgentMode, turn_kind: &TurnKind) -> Option<String> {
    // 感知回合：不注入
    if matches!(turn_kind, TurnKind::Perception) {
        return None;
    }
    // 两档同一份准则（差异只在 Rust 侧工具集），`mode` 保留为签名参数。
    let _ = mode;

    let mut out = String::with_capacity(2048);
    // 第 1 节：运行环境 + 定时提醒边界（同一节的两条）
    out.push_str(RUNTIME_ENV);
    out.push('\n');
    out.push_str(REMINDER_CAPABILITY);
    out.push_str("\n\n");
    // 第 2、3 节
    out.push_str(COLLABORATION);
    out.push_str("\n\n");
    out.push_str(SAFETY);

    if matches!(
        turn_kind,
        TurnKind::HiddenReport | TurnKind::GoalCompletionReport
    ) {
        out.push_str("\n\n");
        out.push_str(REPORT_TURN_NOTICE);
    }
    Some(out)
}

#[cfg(test)]
mod tests;
