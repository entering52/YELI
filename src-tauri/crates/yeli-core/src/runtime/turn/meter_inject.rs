//! Per-turn Meter 的注入判定与消息构造：`[meter]` 单行 system 块，**仅供 `dynamic_tail` 使用**。
//! 内容每回合必变，进稳定前缀会作废整段 KV 缓存（Anthropic 路径靠
//! `anthropic_body::is_dynamic_system_block` 识别 `[meter]` 前缀，首轮历史为空时也不会被提进顶层 system）。

use crate::ai_chat::types::{AgentMode, ChatMessage, TurnKind};
use crate::runtime::session::Session;

/// `[meter]` 是否对该回合注入。只给**模型真有 `context_fold` 可调**的回合——看得见却折叠不了只是白占 token：
/// - `Normal` 用户回合仅 `AgentMode::Full`（工作模式全量内置工具）；日常 Minimal 6 件套不含 context_fold；
/// - `GoalStep`（长任务、会快速填满窗口）按 Full 工具集；
/// - `HiddenReport` / `GoalCompletionReport`（只读汇报，保持极简）与 `Perception`（空工具单轮采样）一律不注入。
pub(super) fn meter_applies(kind: &TurnKind, mode: &AgentMode) -> bool {
    matches!(kind, TurnKind::Normal | TurnKind::GoalStep) && *mode == AgentMode::Full
}

/// 本回合的 `[meter]` 消息；不适用或空会话（无上下文估算且无采样）返回 `None`。
pub(super) async fn meter_message(
    sess: &Session,
    kind: &TurnKind,
    mode: &AgentMode,
) -> Option<ChatMessage> {
    if !meter_applies(kind, mode) {
        return None;
    }
    let content = sess.context().lock().await.render_meter()?;
    Some(ChatMessage {
        role: "system".into(),
        content,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 注入面真值表：只有 (Normal | GoalStep) × Full。
    #[test]
    fn applies_only_where_context_fold_is_callable() {
        let kinds = [
            (TurnKind::Normal, true),
            (TurnKind::GoalStep, true),
            (TurnKind::HiddenReport, false),
            (TurnKind::GoalCompletionReport, false),
            (TurnKind::Perception, false),
        ];
        for (kind, full_expected) in kinds {
            assert_eq!(
                meter_applies(&kind, &AgentMode::Full),
                full_expected,
                "{kind:?} × Full"
            );
            assert!(
                !meter_applies(&kind, &AgentMode::Minimal),
                "{kind:?} × Minimal"
            );
        }
    }
}
