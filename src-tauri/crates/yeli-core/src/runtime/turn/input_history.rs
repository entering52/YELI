// 保留回合来源，内部任务和续跑模板不作为用户发言归档。
use crate::ai_chat::types::TurnKind;
use crate::runtime::history::{ResponseItem, ResponseItemEnvelope, RolloutItem};
use crate::runtime::protocol::{TurnInputPayload, TurnInputRequest};
use crate::runtime::session::Session;
use crate::session_loop::types::TurnSource;

/// 本回合回复落 `chat_history` 时的 `source` 列；`None` = 不落这张表。
///
/// `chat_history` 是**用户可见**的对话投影：落库即 HISTORY_UPDATED ⇒ 各窗口 refetch ⇒ 渲染成她的气泡；
/// 主动消息生成（`anima::spontaneous::load_recent_chat`，不按 turn_kind 筛）与全文检索
/// 也都把它当「她对主人说过的话」读。
/// 感知观察回合的产物是**内心笔记**（提示词明写「这段笔记不会被用户看到」）——落进来就会以
/// 她的口吻出现在聊天里（「这家伙切来切去的……」），并被当成已说出口的话喂回主动消息生成。
/// 2026-11-26 实测真库里 3 行就是这样来的。笔记仍在 rollout（带运行时指令标签，模型上下文里语义正确）
/// 与 anima 里，不落这里不丢信息。穷举匹配：新增 `TurnKind` 必须在这里表态。
pub(super) fn chat_row_source(kind: &TurnKind, source: &TurnSource) -> Option<&'static str> {
    match kind {
        TurnKind::Perception => None,
        TurnKind::Normal
        | TurnKind::HiddenReport
        | TurnKind::GoalStep
        | TurnKind::GoalCompletionReport => Some(match source {
            TurnSource::ImMessage => "im",
            _ => "local",
        }),
    }
}

pub(super) fn turn_input_item(payload: &TurnInputPayload) -> Option<ResponseItem> {
    Some(match payload {
        TurnInputPayload::ChatRequest(req) => {
            match req.messages.iter().rev().find(|m| m.role == "user") {
                Some(m) => ResponseItem::message("user", m.content.clone()),
                None => return None,
            }
        }
        TurnInputPayload::ImMessage { content, .. } => {
            ResponseItem::message("user", content.clone())
        }
        TurnInputPayload::Instruction {
            user_message,
            system_prompt_override,
        } => {
            let text = user_message.as_ref().or(system_prompt_override.as_ref());
            match text.filter(|s| !s.is_empty()) {
                Some(text) => ResponseItem::runtime_instruction(text.clone()),
                None => return None,
            }
        }
    })
}

pub(super) async fn request_history(
    sess: &Session,
    request: &TurnInputRequest,
    pending: &[TurnInputRequest],
    active_ids: &[String],
) -> Vec<crate::ai_chat::types::ChatMessage> {
    let active: Vec<_> = active_ids.iter().map(String::as_str).collect();
    let represented: Vec<_> = std::iter::once(request.turn_id.as_str())
        .chain(pending.iter().map(|p| p.turn_id.as_str()))
        .collect();
    sess.context()
        .lock()
        .await
        .prompt_history_messages_for_turn(&active, &represented)
}

pub(super) async fn record_turn_input(sess: &Session, request: &TurnInputRequest) {
    let Some(item) = turn_input_item(&request.payload) else {
        return;
    };
    sess.record_item(RolloutItem::ResponseItem(ResponseItemEnvelope {
        item,
        turn_id: Some(request.turn_id.clone()),
    }))
    .await;
}

pub(super) async fn record_assistant_reply(sess: &Session, turn_id: &str, reply: &str) {
    if reply.trim().is_empty() {
        return;
    }
    let item = RolloutItem::ResponseItem(ResponseItemEnvelope {
        item: ResponseItem::message("assistant", reply),
        turn_id: Some(turn_id.to_string()),
    });
    sess.record_item(item).await;
}

pub(super) async fn record_hook_prompt(sess: &Session, turn_id: &str, prompt: &str) {
    let item = RolloutItem::ResponseItem(ResponseItemEnvelope {
        item: ResponseItem::runtime_instruction(prompt),
        turn_id: Some(turn_id.to_string()),
    });
    sess.record_item(item).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::context::ContextManager;

    #[test]
    fn chat_row_source_drops_only_perception_and_keeps_source_mapping() {
        // 内心笔记：不论来源都不落 chat_history（否则 refetch 后就是一个她的气泡）
        for source in [
            TurnSource::Perception,
            TurnSource::UserMessage,
            TurnSource::ImMessage,
        ] {
            assert_eq!(
                chat_row_source(&TurnKind::Perception, &source),
                None,
                "{source:?}"
            );
        }
        // 其余四种回合行为不变：IM → im，其余 → local
        for kind in [
            TurnKind::Normal,
            TurnKind::HiddenReport,
            TurnKind::GoalStep,
            TurnKind::GoalCompletionReport,
        ] {
            assert_eq!(
                chat_row_source(&kind, &TurnSource::ImMessage),
                Some("im"),
                "{kind:?}"
            );
            assert_eq!(
                chat_row_source(&kind, &TurnSource::UserMessage),
                Some("local"),
                "{kind:?}"
            );
            assert_eq!(
                chat_row_source(&kind, &TurnSource::GoalCompletion),
                Some("local"),
                "{kind:?}"
            );
        }
    }

    #[test]
    fn represented_user_inputs_are_filtered_by_turn_id_not_text() {
        let items = [
            ("user", "同一句话", "past"),
            ("assistant", "上一次的回应", "past"),
            ("user", "同一句话", "current"),
            ("user", "刚插入的补充", "pending"),
        ]
        .into_iter()
        .map(|(role, text, turn)| {
            RolloutItem::ResponseItem(ResponseItemEnvelope {
                item: ResponseItem::message(role, text),
                turn_id: Some(turn.into()),
            })
        })
        .collect();
        let mut ctx = ContextManager::from_stored(items);
        ctx.record(RolloutItem::ResponseItem(ResponseItemEnvelope {
            item: ResponseItem::runtime_instruction("当前 hook"),
            turn_id: Some("current".into()),
        }));
        let messages =
            ctx.prompt_history_messages_for_turn(&["current", "pending"], &["current", "pending"]);
        assert_eq!(
            messages.iter().filter(|m| m.content == "同一句话").count(),
            1
        );
        assert!(!messages.iter().any(|m| m.content == "刚插入的补充"));
        assert!(messages.iter().any(|m| m.content.contains("当前 hook")
            && m.content
                .starts_with(crate::runtime::history::ACTIVE_INSTRUCTION_LABEL)));
        let continued = ctx.prompt_history_messages_for_turn(&["current", "pending"], &["current"]);
        assert!(continued.iter().any(|m| m.content == "刚插入的补充"));
        assert_eq!(
            ctx.prompt_history_messages()
                .iter()
                .filter(|m| m.content == "同一句话")
                .count(),
            2
        );
    }
}
