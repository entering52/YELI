// src-tauri/crates/yeli-core/src/orchestrator/transcript.rs
// 所属层级：L3 Agent 核心层
// 职责：ACP 会话更新 → 可回放实时记录事件（纯函数，无 IO）。
// 从 process_manager.rs 拆出（2026-11-14 多 Agent 委托升级）。

use super::acp::{ContentBlock, SessionUpdate};
use crate::events::TaskTranscriptEvent;

fn tool_status_text(status: &Option<super::acp::types::ToolCallStatus>) -> Option<String> {
    use super::acp::types::ToolCallStatus;
    status.as_ref().map(|s| {
        match s {
            ToolCallStatus::Pending => "pending",
            ToolCallStatus::InProgress => "in_progress",
            ToolCallStatus::Completed => "completed",
            ToolCallStatus::Failed => "failed",
            ToolCallStatus::Unknown => "unknown",
        }
        .to_string()
    })
}

fn json_field(value: &Option<serde_json::Value>) -> Option<String> {
    value
        .as_ref()
        .map(|v| super::session_store::truncate_field(&v.to_string()))
}

fn text_field(value: &str) -> String {
    super::session_store::truncate_field(value)
}

/// 把 ACP 会话更新转成可回放的实时记录事件（纯函数，便于对抗性单测）。
pub(crate) fn transcript_event(
    task_id: &str,
    session_id: &str,
    seq: u64,
    update: &SessionUpdate,
) -> Option<TaskTranscriptEvent> {
    let base = |kind: &str| TaskTranscriptEvent {
        task_id: task_id.to_string(),
        session_id: session_id.to_string(),
        seq,
        kind: kind.to_string(),
        text: None,
        tool_call_id: None,
        title: None,
        status: None,
        input: None,
        output: None,
    };
    match update {
        SessionUpdate::AgentMessageChunk(chunk) => {
            let ContentBlock::Text(text) = &chunk.content else {
                return None;
            };
            if text.text.is_empty() {
                return None;
            }
            let mut event = base("text");
            event.text = Some(super::session_store::truncate_field(&text.text));
            Some(event)
        }
        SessionUpdate::ToolCall(call) => {
            let mut event = base("tool_call");
            event.tool_call_id = Some(text_field(&call.toolCallId));
            event.title = Some(text_field(&call.title));
            event.status = tool_status_text(&call.status);
            event.input = json_field(&call.rawInput);
            event.output = json_field(&call.rawOutput);
            Some(event)
        }
        SessionUpdate::ToolCallUpdate(call) => {
            let mut event = base("tool_update");
            event.tool_call_id = Some(text_field(&call.toolCallId));
            event.title = call.title.as_deref().map(text_field);
            event.status = tool_status_text(&call.status);
            event.input = json_field(&call.rawInput);
            event.output = json_field(&call.rawOutput);
            Some(event)
        }
        _ => None,
    }
}

/// SDK 桥事件：ACP 会话更新 或 外部 agent 原生会话引用上报。
/// 原生引用只携带 id/路径/回环地址，绝不含可执行命令（见 open_native.rs）。
pub enum SdkEvent {
    Update(SessionUpdate),
    Session(yeli_protocol::NativeSessionRef),
}

pub fn parse_native_session(message: &serde_json::Value) -> yeli_protocol::NativeSessionRef {
    let string_field = |keys: &[&str]| -> Option<String> {
        keys.iter().find_map(|key| {
            message
                .get(*key)
                .and_then(|value| value.as_str())
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
        })
    };
    yeli_protocol::NativeSessionRef {
        native_session_id: string_field(&["nativeSessionId", "sessionId", "session_id"]),
        background_id: string_field(&["backgroundId"]),
        log_path: string_field(&["logPath", "log_path"]),
        live_url: string_field(&["liveUrl", "live_url", "url"]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orchestrator::acp::types::ToolCall;

    #[test]
    fn tool_identity_fields_are_bounded() {
        let call = ToolCall {
            toolCallId: "i".repeat(5000),
            title: "t".repeat(5000),
            kind: None,
            status: None,
            content: vec![],
            locations: vec![],
            rawInput: None,
            rawOutput: None,
        };
        let event = transcript_event("task", "session", 1, &SessionUpdate::ToolCall(call)).unwrap();
        assert!(event.tool_call_id.unwrap().contains("[截断]"));
        assert!(event.title.unwrap().contains("[截断]"));
    }
}
