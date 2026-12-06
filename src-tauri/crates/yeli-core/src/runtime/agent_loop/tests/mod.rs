//! `agent_loop.rs` 单元测试（自原内联 `mod tests` 并入本目录；测试体逐字未改，按主题分文件；
//! 原有的 `budget_fuse` / `tool_contract` 保持不动）。

use super::*;
mod tool_contract;
// budget 熔断契约（2026-11-02 搬出为独立文件：agent_loop.rs 已顶 file-size 棘轮
// 基线，接线需要腾行数；含原 `build_feedback_request` 两测试 + budget 新增测试）
mod budget_fuse;
// ⚠️ 只在测试里用（生产唯一调用者是 `model_step`，见其文档）——**必须** import 在测试模块内，
// 放顶层会让 lib target 报 `unused import`（零警告门会红）。
use crate::ai_chat::stream::model_step_with_response;
// 同理：生产侧已不再 emit 情绪触发事件（那是流消费层的职责，随 `consume_feedback_stream`
// 删除而移出本模块）；反馈侧探针要监听它，故只在这里 import。
use crate::events::EVENT_EMOTION_TRIGGER;
// 同理：`Duration` 现在只有测试在用（生产侧的 30s 超时随 `consume_feedback_stream`
// 一起搬进了 `stream.rs::model_step`），放顶层会让 lib target 报 unused import。
use tokio::time::Duration;

mod batch_and_doom;
mod dispatch_bash_and_ask;
mod dispatch_gates;
mod feedback_golden;
mod sliding_window;
mod source_anchors;
mod tool_limits_and_danger;

/// 可靠的生产段切片 —— **必须**切在「`#[cfg(test)]` 之后第一个非空行以 `mod ` 开头」处。
///
/// ⚠️ **本项目此前普遍写 `src.split("#[cfg(test)]").next()`，那个切法在
/// `agent_loop.rs` / `stream.rs` 上是错的**：`#[cfg(test)]` 首次出现的位置修饰的是
/// **函数**而不是测试模块——
/// - `agent_loop.rs`：首次出现在 `doom_target_debug_len`（`#[cfg(test)] fn`），测试模块
///   远在其后。用错切法只剩前半段，**中间 10 个生产项全部不可见**：
///   `record_doom_signatures` / `clear_doom_call_counts` /
///   `execute_anima_memory_tool` / `execute_anima_history_tool` /
///   `extract_mcp_content` / `execute_mcp_routed` / `execute_mcp_via_internal_command` 等。
/// - `stream.rs`：首次修饰 `parse_response_stream`，于是 `send_chat_request` /
///   `stream_response_with_emit` / `model_step` **全在被切掉的那一段里**。
///
/// ⇒ 用错切法写的锚，**无论被扫的符号出现在哪都会绿**，等于**假锚**。
/// 写新锚一律用本函数；`test_prod_src_actually_truncates` 守着它本身不退化成假锚。
fn prod_src(src: &'static str) -> &'static str {
    const MARK: &str = "#[cfg(test)]";
    let mut from = 0usize;
    while let Some(rel) = src[from..].find(MARK) {
        let pos = from + rel;
        let after = &src[pos + MARK.len()..];
        let next = after
            .split('\n')
            .find(|l| !l.trim().is_empty())
            .unwrap_or("");
        if next.trim_start().starts_with("mod ") {
            return &src[..pos];
        }
        from = pos + MARK.len();
    }
    // 没有测试模块 ⇒ 整文件即生产段
    src
}

// ---------- helpers ----------

fn make_request(tools: Vec<ToolDefinition>) -> ChatRequest {
    ChatRequest {
        session_id: "s-1".into(),
        messages: vec![],
        system_prompt: String::new(),
        provider: ProviderConfig {
            id: "p1".into(),
            name: "t".into(),
            provider: String::new(),
            base_url: "http://localhost".into(),
            model_name: "gpt-4".into(),
            api_key: "sk-x".into(),
            temperature: None,
            thinking_level: None,
            max_tokens: None,
        },
        tools,
        workspace_path: String::new(),
        temperature: None,
        round: 0,
        request_id: String::new(),
        turn_kind: TurnKind::Normal,
        tools_curated: false,
        agent_mode: AgentMode::Full,
        subject: String::new(),
    }
}

fn tool_def(name: &str, level: DangerLevel) -> ToolDefinition {
    ToolDefinition {
        name: name.into(),
        description: String::new(),
        input_schema: serde_json::json!({}),
        output_schema: None,
        danger_level: level,
    }
}

// ---------- dispatch_tool 三路由 (R3.3.1/R3.2.3) ----------

fn mock_app() -> (
    tauri::App<tauri::test::MockRuntime>,
    tauri::AppHandle<tauri::test::MockRuntime>,
    crate::config::TestStoreGuard,
) {
    let _store_lock = crate::config::test_store_lock();
    let app = tauri::test::mock_builder()
        .plugin(tauri_plugin_store::Builder::new().build())
        .build(crate::test_support::isolated_mock_context())
        .expect("mock app build failed");
    let handle = app.handle().clone();
    handle.manage(
        ConfigManager::from_app(&handle).expect("ConfigManager::from_app under mock runtime"),
    );
    // mock 的 app_data_dir 在并行测试间共享 → 清空 store 保证隔离
    use tauri_plugin_store::StoreExt;
    let store = handle.store("yeli_rust.json").expect("open store");
    store.clear();
    store.save().expect("save cleared store");
    handle.manage(crate::config::McpToolCache::new());
    // enumerate_mcp_tools/run_mcp_tool 现经 McpConnectionPool 取（或建）连接——
    // 共享夹具须注册，否则落入"连接池未初始化"分支，污染各测试的错误断言
    handle.manage(crate::runtime::mcp_connection::McpConnectionPool::new());
    handle.manage(crate::ai_chat::types::DelegationWaiters::new());
    handle.manage(crate::ai_chat::types::ToolConfirmationWaiters::new());
    handle.manage(crate::ai_chat::types::ImSendWaiters::new());
    handle.manage(crate::ai_chat::types::SessionGrants::new());
    handle.manage(crate::ai_chat::tools::todo::TodoStore::new());
    // ProcessManager（P0 2026-08-22：delegate_to_* 直连 task action=create 需要）
    handle.manage(crate::orchestrator::process_manager::ProcessManager::new());
    // 工具结果缓存（web 工具 dispatch 路径需要；2026-08-11 补齐）
    handle.manage(crate::ai_chat::types::ToolResultCache::new());
    (app, handle, _store_lock)
}

/// 开启 tools.confirmWrites 确认门（auto 模式测试用；mock store 每次新建为空）
fn enable_confirm_writes(handle: &tauri::AppHandle<tauri::test::MockRuntime>) {
    handle
        .state::<crate::config::ConfigManager<tauri::test::MockRuntime>>()
        .set("tools.confirmWrites", true)
        .unwrap();
}

// ---------- 滑动窗口调度语义（run_sliding_window_group = dsh runGroup 移植锚定） ----------

/// 调度观测轨迹：start（fill 补位 dispatch）/ complete（future 完成）时刻。
/// 从多个并发 future 写入 → Arc<Mutex>。时刻取 `tokio::time::Instant`（虚拟钟）而非 std 墙钟：这 5 条测试都带 `start_paused = true`——真墙钟下 20ms 的间距会被负载吃掉（同一条 70 次跑红 2 次）。
#[derive(Default)]
struct SchedTrace {
    starts: Vec<(usize, tokio::time::Instant)>,
    completes: Vec<(usize, tokio::time::Instant)>,
}

fn idx_seq(events: &[(usize, tokio::time::Instant)]) -> Vec<usize> {
    events.iter().map(|(i, _)| *i).collect()
}
