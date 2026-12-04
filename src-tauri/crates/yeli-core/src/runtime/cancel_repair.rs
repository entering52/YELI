//! runtime/cancel_repair.rs — 取消路径的工具结果修复（批 2026-11-02 修复1）
//!
//! 动机（参照 Anthropic computer-use-demo commit 5264b72）：用户中断/任务取消时，
//! 对话流里可能已有悬挂的 tool_use——初始采样（CollectOnly）下 stream.rs 的
//! mark_tool 已落 registry、前端已见 ToolInputStart/Delta；反馈轮（EmitNow）下
//! 前端工具条目已建。只 emit Error(Cancelled) 而不为每个 tool_call_id 补一个
//! 合成的配对结果，会留下三类伤口：
//!   1. TurnPartsRegistry 标记永远停在 running → rebuild_parts_json 把 running
//!      工具整条滤掉不落库，本回合的工具轨迹静默丢失；
//!   2. 前端工具条目永久转圈（无终态事件）；
//!   3. 「取消后立即继续对话」时悬挂 tool_use 无 tool_result 配对——上下文重建
//!      已有结构性防御（context.rs prompt_history_messages 跳过工具条目，跨回合
//!      请求不可能带悬挂 tool_use），本模块是同口径的**事件面**修复：取消出口
//!      必经这里，保证每个悬挂 id 都有终态事件。
//!
//! 2026-11-02 刀 1：自 agent_loop.rs 迁入 emit_synthetic_skip / emit_aborted_skips
//!（函数体逐字未改，仅可见性升 pub(crate)），新增 emit_cancel_repair 并在
//! agent_loop 的两处流内取消出口（初始采样 / 反馈轮）接线。

use crate::ai_chat::types::{StreamEventEnvelope, YeliStreamEvent};
use crate::events::EVENT_STREAM;
use tauri::Emitter;
use tauri::Manager;

/// 为未执行的 skipped 调用发合成 ToolError 事件 + registry 终态化
///（2026-08-22 对齐 dsh appendSkippedToolCall：abort/中断也要让每个 tool_call_id
/// 有配对结果——前端条目与 TurnPartsRegistry 不再残留 running 态）。
pub(crate) fn emit_synthetic_skip<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    request_id: &str,
    tool_call_id: &str,
    name: &str,
    text: &str,
) {
    if let Some(reg) = app.try_state::<crate::session_loop::types::TurnPartsRegistry>() {
        reg.finish_tool(request_id, tool_call_id, "cancelled", text);
    }
    let event = YeliStreamEvent::ToolError {
        tool_call_id: tool_call_id.to_string(),
        name: name.to_string(),
        error: text.to_string(),
    };
    let _ = app.emit(
        EVENT_STREAM,
        StreamEventEnvelope::with_request_id(request_id, &event),
    );
}

/// 批前取消：为**全部**未启动调用合成 aborted 结果，使前端条目与 registry 终态化。
///
/// 2026-08-22 对齐 dsh `appendSkippedToolCall`：整批 skipped（started=0）也要补合成——
/// 顶层在调用前已 emit 全部 `ToolCall` 事件（`stream.rs`），静默 return 会留下**永远
/// running** 的前端条目；dsh 同样为整组未启动调用记录合成结果。
///
/// `calls` 是**去重之前**的原始列表（补合成要覆盖每一个 `tool_call_id`）。
/// 2026-09-19 刀 1：从 `execute_tool_loop` 的批前取消段**逐字**抽成纯函数——原先它
/// 内联在控制流里，测试只能经「跑完整个工具循环」才能触达；抽出后可直接断言。
pub(crate) fn emit_aborted_skips<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    request_id: &str,
    calls: &[(&str, &str, &str)],
) {
    for &(id, name, _) in calls {
        emit_synthetic_skip(
            app,
            request_id,
            id,
            name,
            "【工具执行失败】Error: tool call aborted before dispatch（用户取消，此调用未执行）",
        );
    }
}

/// 流内取消（初始采样 / 反馈轮）的悬挂 tool_use 修复（2026-11-02 修复1）：
/// 为已收集但未派发的每个 ToolCall 合成 cancelled 配对结果。
///
/// 两个调用点（agent_loop.rs）都在 emit Error(Cancelled) **之前**调用——先配对、
/// 后广播取消，前端先看到各工具的终态、再看到回合级取消。
/// - 初始采样出口：CollectOnly 下 mark_tool 已落 registry、前端已见 ToolInput 事件，
///   step.tool_calls 若直接丢弃即悬挂；
/// - 反馈轮出口：EmitNow 下 ToolCall 已 emit + 已 mark，out.tool_calls 若随 break
///   丢弃即悬挂。
pub(crate) fn emit_cancel_repair<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    request_id: &str,
    tool_events: &[YeliStreamEvent],
) {
    for event in tool_events {
        if let YeliStreamEvent::ToolCall {
            tool_call_id, name, ..
        } = event
        {
            emit_synthetic_skip(
                app,
                request_id,
                tool_call_id,
                name,
                "【工具执行失败】Error: tool call cancelled before dispatch（用户取消，此调用未执行）",
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_loop::types::TurnPartsRegistry;
    use tauri::Manager;

    /// 轻量夹具：只 manage TurnPartsRegistry（本模块全部函数只依赖它 + EVENT_STREAM
    /// emit，无需 ConfigManager / store 等重组件——agent_loop 侧的回归测试保留原夹具）。
    fn light_app() -> (
        tauri::App<tauri::test::MockRuntime>,
        tauri::AppHandle<tauri::test::MockRuntime>,
    ) {
        let app = tauri::test::mock_builder()
            .build(crate::test_support::isolated_mock_context())
            .expect("mock app build failed");
        let handle = app.handle().clone();
        handle.manage(TurnPartsRegistry::default());
        (app, handle)
    }

    /// 用户取消：未启动调用补 'aborted before dispatch' 合成结果（dsh 同义文案），
    /// 前端条目与 registry 终态化。
    ///
    /// 2026-09-19 刀 1：本测试的**靶心是合成结果本身**（不是控制流），故直接调抽出的
    /// `emit_aborted_skips`——原先它内联在 `execute_tool_loop` 里，只能靠"跑完整个循环
    /// + 预置取消"才能触达。取消标记的向上传播由循环层的测试覆盖。
    /// 2026-11-02 自 agent_loop.rs 随函数迁入（断言逐字未改）。
    #[tokio::test]
    async fn test_cancel_skips_give_synthetic_aborted_results() {
        use tauri::Listener;
        let (app, handle) = light_app();
        let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(16);
        let tx_listener = tx.clone();
        let _l = app.listen(EVENT_STREAM, move |ev| {
            let _ = tx_listener.try_send(ev.payload().to_string());
        });

        let calls: Vec<(&str, &str, &str)> =
            vec![("call-1", "rm_x", "{}"), ("call-2", "rm_x", "{}")];
        emit_aborted_skips(&handle, "test-cancel-synth", &calls);

        let mut payloads = Vec::new();
        while let Ok(p) = rx.try_recv() {
            payloads.push(p);
        }
        let aborted = payloads
            .iter()
            .filter(|p| p.contains("aborted before dispatch"))
            .count();
        assert_eq!(
            aborted, 2,
            "两个未执行调用都应有 aborted 合成结果: {payloads:?}"
        );
    }

    /// 修复1 主用例：「取消后立即继续对话」——流内取消时，已 mark 的工具必须全部
    /// 终态化（registry 无 running 残留 → 本回合工具轨迹照常落库，read_clear 取走
    /// 的是完整素材），且每个悬挂 tool_call_id 都有一条配对 ToolError 事件
    ///（tool_use/tool_result 配对，5264b72 语义）。
    #[tokio::test]
    async fn test_cancel_repair_pairs_hanging_tool_uses() {
        use tauri::Listener;
        let (app, handle) = light_app();
        let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(16);
        let tx_listener = tx.clone();
        let _l = app.listen(EVENT_STREAM, move |ev| {
            let _ = tx_listener.try_send(ev.payload().to_string());
        });

        // 复现生产时序：stream.rs 在 CollectOnly/EmitNow 两种策略下都会先 mark_tool
        //（running），随后流被取消——若无修复，这些 mark 永远停在 running。
        let reg = handle.state::<TurnPartsRegistry>();
        reg.mark_tool("req-x", "call-1", "web_search", "{}");
        reg.mark_tool("req-x", "call-2", "bash", "{}");

        let tool_events = vec![
            YeliStreamEvent::ToolCall {
                tool_call_id: "call-1".into(),
                name: "web_search".into(),
                args: "{}".into(),
            },
            YeliStreamEvent::ToolCall {
                tool_call_id: "call-2".into(),
                name: "bash".into(),
                args: "{}".into(),
            },
        ];
        emit_cancel_repair(&handle, "req-x", &tool_events);

        // ① registry：全部终态化，无 running 残留（「取消后立即继续对话」的前提）
        let parts = reg.read_clear("req-x").expect("req-x 的 parts 应存在");
        assert_eq!(
            parts.marks.len(),
            2,
            "两个 mark 都应在（ToolMark 无 Debug，不整打印）"
        );
        for m in &parts.marks {
            assert_eq!(m.status, "cancelled", "mark id={} 必须终态化", m.id);
            assert!(
                m.detail.contains("cancelled before dispatch"),
                "detail 应说明取消原因: {}",
                m.detail
            );
        }

        // ② 事件面：每个悬挂 tool_use 各得一条配对 ToolError（前端条目不再转圈）
        let mut payloads = Vec::new();
        while let Ok(p) = rx.try_recv() {
            payloads.push(p);
        }
        let errors = payloads.iter().filter(|p| p.contains("ToolError")).count();
        assert_eq!(
            errors, 2,
            "每个悬挂 tool_call_id 都要有配对终态事件: {payloads:?}"
        );
    }

    /// 空 tool_events（纯文本回合被取消）不得发任何合成事件——修复只在有悬挂
    /// tool_use 时动刀，不改变无工具回合的取消行为。
    #[tokio::test]
    async fn test_cancel_repair_noop_without_tool_calls() {
        use tauri::Listener;
        let (app, handle) = light_app();
        let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(16);
        let tx_listener = tx.clone();
        let _l = app.listen(EVENT_STREAM, move |ev| {
            let _ = tx_listener.try_send(ev.payload().to_string());
        });

        emit_cancel_repair(&handle, "req-y", &[]);

        let mut payloads = Vec::new();
        while let Ok(p) = rx.try_recv() {
            payloads.push(p);
        }
        assert!(
            payloads.is_empty(),
            "无悬挂工具时不得发合成事件: {payloads:?}"
        );
    }
}
