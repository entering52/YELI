// skill_evolution/signals.rs — 夜璃**自身回合**的失败信号 → harvest 证据（2026-11-25）
//
// 进化的证据此前只有委托任务的终结记录（process_manager::record_harvest），不常委托就攒不到证据。
// 设计里另外两类信号「工具失败」「用户拒绝」本可在 session.rs / agent_loop.rs 里挂接，但那两个文件都在
// file-size 棘轮里（只许变小）。这里改为**旁听已有的流事件**，不碰任何运行时文件：
//
//   agent://stream（runtime/agent_loop.rs 已经全局广播）
//     · ToolCall  { tool_call_id, name, args } —— 记下本回合调用过什么（证据的「目标」栏）
//     · ToolError { tool_call_id, name, error } —— 分三类：
//         用户取消 / 批次中断合成的 skipped ⇒ 忽略（不是 harness 的问题）
//         「被用户拒绝」「用户拒绝执行」      ⇒ user_rejected（用户不认这一步 = 最强的偏好信号）
//         其余                              ⇒ tool_failed
//
// 同一回合（request_id）的信号**并入同一条** harvest 记录（task_id = `turn:<id 前 12 位>`），
// 未被消费前持续追加；消费后再来的信号开新记录。流里没有可靠的「回合结束」事件（Finish 变体从不发射），
// 所以不做生命周期跟踪，只做「按回合合并」。
// 不采集的：模型调用级错误（鉴权 / 限流 / 网络 / 配额）——那是基础设施问题，改技能修不了。

use super::{now_ms, truncate_chars, EvolutionStore, HarvestedTask, MAX_HARVEST};
use std::collections::VecDeque;
use std::sync::Mutex;
use tauri::{Listener, Manager};

/// 记住最近 N 个回合的工具调用（只为给证据写「目标」栏；更早的回合信号照收，只是目标栏少了上下文）
const TRACKED_TURNS: usize = 16;
const CALLS_PER_TURN: usize = 8;
const ARGS_CHARS: usize = 120;
const OBJECTIVE_CHARS: usize = 300;
/// 一条回合记录最多保留几条错误行（record_harvest 是 3；回合内连续失败更常见，放宽到 6）
const ERRORS_PER_TURN: usize = 6;
const TAG_REJECTED: &str = "[拒绝]";
const TAG_FAILED: &str = "[失败]";

#[derive(Debug, PartialEq)]
pub(super) enum Signal {
    Call {
        request_id: String,
        name: String,
        args: String,
    },
    Error {
        request_id: String,
        name: String,
        error: String,
    },
}

/// 解析一条 agent://stream 载荷；不是 ToolCall / ToolError 的一律 None。
/// 文本增量占流事件的绝大多数 ⇒ 先做子串预筛，避免每个 delta 都整段反序列化。
pub(super) fn parse(payload: &str) -> Option<Signal> {
    if !(payload.contains("\"ToolCall\"") || payload.contains("\"ToolError\"")) {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(payload).ok()?;
    let field = |k: &str| {
        v.get(k)
            .and_then(|x| x.as_str())
            .unwrap_or_default()
            .to_string()
    };
    let request_id = field("request_id");
    if request_id.is_empty() {
        return None;
    }
    match v.get("type").and_then(|t| t.as_str())? {
        "ToolCall" => Some(Signal::Call {
            request_id,
            name: field("name"),
            args: field("args"),
        }),
        "ToolError" => Some(Signal::Error {
            request_id,
            name: field("name"),
            error: field("error"),
        }),
        _ => None,
    }
}

/// None = 忽略（用户取消 / 合成的 skipped）；否则 "user_rejected" | "tool_failed"
pub(super) fn classify(error: &str) -> Option<&'static str> {
    if error.contains("用户取消") || error.contains("tool call skipped") {
        return None;
    }
    if error.contains("被用户拒绝") || error.contains("用户拒绝") {
        return Some("user_rejected");
    }
    Some("tool_failed")
}

/// 最近几个回合的工具调用（request_id → 调用摘要）
#[derive(Default)]
pub(super) struct TurnCalls(Mutex<VecDeque<(String, Vec<String>)>>);

impl TurnCalls {
    pub(super) fn note(&self, request_id: &str, name: &str, args: &str) {
        let mut g = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let call = format!("{name}({})", truncate_chars(args.trim(), ARGS_CHARS));
        if let Some((_, calls)) = g.iter_mut().find(|(id, _)| id == request_id) {
            if calls.len() < CALLS_PER_TURN && !calls.contains(&call) {
                calls.push(call);
            }
            return;
        }
        g.push_back((request_id.to_string(), vec![call]));
        while g.len() > TRACKED_TURNS {
            g.pop_front();
        }
    }

    pub(super) fn calls(&self, request_id: &str) -> Vec<String> {
        let g = self.0.lock().unwrap_or_else(|e| e.into_inner());
        g.iter()
            .find(|(id, _)| id == request_id)
            .map(|(_, c)| c.clone())
            .unwrap_or_default()
    }
}

pub(super) fn turn_task_id(request_id: &str) -> String {
    format!("turn:{}", request_id.chars().take(12).collect::<String>())
}

/// 把一条失败信号并入 harvest 列表（纯函数，便于测试）：同回合未消费的记录就地追加，否则新开一条。
pub(super) fn merge(
    list: &mut Vec<HarvestedTask>,
    request_id: &str,
    kind: &str,
    name: &str,
    error: &str,
    calls: &[String],
    now: u64,
) {
    let task_id = turn_task_id(request_id);
    let tag = if kind == "user_rejected" {
        TAG_REJECTED
    } else {
        TAG_FAILED
    };
    let line = format!("{tag} {name}: {}", truncate_chars(error.trim(), 180));
    let objective = if calls.is_empty() {
        format!("夜璃自身回合（非委托）里调用了 {name}")
    } else {
        truncate_chars(
            &format!("夜璃自身回合（非委托）里的工具调用：{}", calls.join("；")),
            OBJECTIVE_CHARS,
        )
    };
    let idx = list
        .iter()
        .position(|t| t.task_id == task_id && t.consumed_at.is_none());
    let rec = match idx {
        Some(i) => &mut list[i],
        None => {
            list.insert(
                0,
                HarvestedTask {
                    task_id,
                    objective: String::new(),
                    agent: "yeli".into(),
                    status: kind.into(),
                    summary: String::new(),
                    errors: vec![],
                    finished_at: now,
                    consumed_at: None,
                },
            );
            list.truncate(MAX_HARVEST);
            &mut list[0]
        }
    };
    if rec.errors.len() < ERRORS_PER_TURN {
        rec.errors.push(line);
    }
    // 拒绝压过失败：同一回合里只要用户说过一次不，这条证据就按「用户拒绝」看
    if kind == "user_rejected" {
        rec.status = kind.into();
    }
    if objective.chars().count() >= rec.objective.chars().count() {
        rec.objective = objective;
    }
    let failed = rec
        .errors
        .iter()
        .filter(|e| e.starts_with(TAG_FAILED))
        .count();
    let rejected = rec
        .errors
        .iter()
        .filter(|e| e.starts_with(TAG_REJECTED))
        .count();
    rec.summary = format!(
        "回合内工具失败 {failed} 次、被用户拒绝 {rejected} 次（只记前 {ERRORS_PER_TURN} 条）"
    );
    rec.finished_at = now;
}

/// 注册 agent://stream 旁听（应用启动时由 `skill_evolution::install` 调一次）
pub(super) fn listen<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    let calls = std::sync::Arc::new(TurnCalls::default());
    let handle = app.clone();
    app.listen(crate::events::EVENT_STREAM, move |event| {
        match parse(event.payload()) {
            Some(Signal::Call {
                request_id,
                name,
                args,
            }) => calls.note(&request_id, &name, &args),
            Some(Signal::Error {
                request_id,
                name,
                error,
            }) => {
                let Some(kind) = classify(&error) else { return };
                record(
                    &handle,
                    &request_id,
                    kind,
                    &name,
                    &error,
                    &calls.calls(&request_id),
                );
            }
            None => {}
        }
    });
}

fn record<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    request_id: &str,
    kind: &str,
    name: &str,
    error: &str,
    calls: &[String],
) {
    let Some(store) = app.try_state::<EvolutionStore>() else {
        return;
    };
    {
        let mut g = store.harvested.lock().unwrap_or_else(|e| e.into_inner());
        merge(&mut g, request_id, kind, name, error, calls, now_ms());
    }
    if let Some(dir) = super::data_dir(app) {
        store.persist(&dir);
    }
}

#[cfg(test)]
mod tests {
    //! 纯函数单测（不碰文件系统）；mock app 端到端见 skill_evolution/tests.rs
    use super::*;

    fn stream_payload(request_id: &str, event: crate::ai_chat::types::YeliStreamEvent) -> String {
        serde_json::to_string(
            &crate::ai_chat::types::StreamEventEnvelope::with_request_id(request_id, &event),
        )
        .unwrap()
    }

    #[test]
    fn test_signals_parse_reads_real_wire_shape_and_skips_text_deltas() {
        use crate::ai_chat::types::YeliStreamEvent as E;
        // 用真实的信封序列化造载荷 ⇒ wire 形状（flatten + tag=type）一变，这条先红
        let call = stream_payload(
            "R1",
            E::ToolCall {
                tool_call_id: "c1".into(),
                name: "bash".into(),
                args: "{\"cmd\":\"ls\"}".into(),
            },
        );
        assert_eq!(
            parse(&call),
            Some(Signal::Call {
                request_id: "R1".into(),
                name: "bash".into(),
                args: "{\"cmd\":\"ls\"}".into()
            })
        );
        let err = stream_payload(
            "R1",
            E::ToolError {
                tool_call_id: "c1".into(),
                name: "bash".into(),
                error: "boom".into(),
            },
        );
        assert!(matches!(parse(&err), Some(Signal::Error { .. })));
        assert_eq!(
            parse(&stream_payload(
                "R1",
                E::TextDelta {
                    content: "ToolError".into()
                }
            )),
            None,
            "正文里出现关键字也不算"
        );
        assert_eq!(parse("malformed"), None);
    }

    #[test]
    fn test_signals_classify_ignores_cancel_and_skip() {
        assert_eq!(
            classify("Error: tool call cancelled during dispatch（用户取消）"),
            None
        );
        assert_eq!(
            classify("Error: tool call aborted before dispatch（用户取消，此调用未执行）"),
            None
        );
        assert_eq!(
            classify("Error: tool call skipped（本批工具因连续失败达到阈值提前中断）"),
            None
        );
        assert_eq!(classify("工具 'bash' 被用户拒绝"), Some("user_rejected"));
        assert_eq!(classify("用户拒绝执行该命令"), Some("user_rejected"));
        assert_eq!(classify("No such file or directory"), Some("tool_failed"));
    }

    #[test]
    fn test_signals_merge_folds_one_turn_and_rejection_wins() {
        let mut list = vec![];
        let calls = vec!["read_file(a.txt)".to_string()];
        merge(
            &mut list,
            "REQ-0123456789AB",
            "tool_failed",
            "read_file",
            "not found",
            &calls,
            1,
        );
        merge(
            &mut list,
            "REQ-0123456789AB",
            "user_rejected",
            "bash",
            "被用户拒绝",
            &calls,
            2,
        );
        assert_eq!(list.len(), 1, "同一回合并成一条");
        let r = &list[0];
        assert_eq!(
            (r.task_id.as_str(), r.agent.as_str(), r.status.as_str()),
            ("turn:REQ-01234567", "yeli", "user_rejected")
        );
        assert_eq!(r.errors.len(), 2);
        assert!(
            r.summary.contains("失败 1 次") && r.summary.contains("拒绝 1 次"),
            "{}",
            r.summary
        );
        assert!(r.objective.contains("read_file(a.txt)"));
        assert_eq!(r.finished_at, 2);
        // 被消费后同一回合再来信号 ⇒ 新开一条（不往用过的证据里偷往里加）
        list[0].consumed_at = Some(3);
        merge(
            &mut list,
            "REQ-0123456789AB",
            "tool_failed",
            "bash",
            "exit 1",
            &[],
            4,
        );
        assert_eq!(list.len(), 2);
        assert_eq!(
            (list[0].status.as_str(), list[0].consumed_at),
            ("tool_failed", None)
        );
        // 错误行有上限
        for i in 0..20 {
            merge(
                &mut list,
                "REQ-0123456789AB",
                "tool_failed",
                "bash",
                &format!("e{i}"),
                &[],
                5,
            );
        }
        assert_eq!(list[0].errors.len(), 6);
    }

    #[test]
    fn test_signals_turn_calls_bounded_and_deduped() {
        let t = TurnCalls::default();
        for _ in 0..3 {
            t.note("R", "bash", "ls");
        }
        assert_eq!(
            t.calls("R"),
            vec!["bash(ls)".to_string()],
            "同一调用只记一次"
        );
        for i in 0..40 {
            t.note(&format!("R{i}"), "x", "");
        }
        assert!(t.calls("R").is_empty(), "只记最近几个回合");
        assert_eq!(t.calls("R39").len(), 1);
    }
}
