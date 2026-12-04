//! 评测 harness — 用真实回合入口跑一个场景，把事件/任务/待办原样吐出来。
//!
//! 只做四件事：
//!   1. 起一个 mock Tauri app（MockRuntime，无窗口），把生产路径需要的 state 都装上；
//!   2. 用生产配置（providers / persona / activeId）seed 配置存储；API key 仍由
//!      `resolve_api_key` 走系统钥匙串——harness 不碰任何密钥；
//!   3. 按场景逐步 `RuntimeState::submit_user_message`（前端命令的同一条路径），
//!      监听 `agent://stream` / `orchestrator://task-status-changed` /
//!      `orchestrator://task-progress`，并自动应答工具确认门；
//!   4. 把每个回合的事件、委托终态、TodoStore 快照写成一份 JSON。
//!
//! 用法（在 src-tauri 下）：
//!   cargo run -p yeli-core --example eval_turn -- --scenario s.json --out trace.json
//!
//! 场景 JSON：
//!   {
//!     "session_id": "...", "workspace": "C:\\tmp\\case",
//!     "approval": "auto" | "deny",
//!     "config_source": "C:\\Users\\<u>\\AppData\\Roaming\\com.fg.yeli\\yeli_rust.json",
//!     "steps": [
//!       {"type":"user","request":{...ChatRequest...},"timeout_s":300},
//!       {"type":"sleep","ms":5000},
//!       {"type":"wait_task_terminal","timeout_s":300}
//!     ]
//!   }

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{Listener, Manager};

use yeli_core::ai_chat::tools::todo::TodoStore;
use yeli_core::ai_chat::types::{
    ChatRequest, DelegationWaiters, ImSendWaiters, SessionGrants, StreamEventEnvelope,
    ToolConfirmationWaiters, ToolResultCache, YeliStreamEvent,
};
use yeli_core::config::{ConfigManager, McpToolCache};
use yeli_core::events::{
    ToolConfirmRequiredPayload, EVENT_STREAM, EVENT_TASK_PROGRESS, EVENT_TASK_STATUS,
    EVENT_TOOL_CONFIRM_REQUIRED,
};
use yeli_core::orchestrator::process_manager::ProcessManager;
use yeli_core::runtime::app_server::RuntimeState;
use yeli_core::session_loop::types::{
    ToolCallRegistry, TurnCancelRegistry, TurnPartsRegistry, TurnTimerRegistry,
};

// ─── 场景 / 输出结构 ───────────────────────────────────────────────

#[derive(Deserialize)]
struct Scenario {
    session_id: String,
    workspace: String,
    #[serde(default = "default_approval")]
    approval: String,
    /// ask 表单策略："deny"（默认，不替用户回答）| "first"（选第一项）
    #[serde(default)]
    ask_policy: Option<String>,
    config_source: Option<String>,
    steps: Vec<Step>,
}

fn default_approval() -> String {
    "auto".into()
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Step {
    User {
        request: ChatRequest,
        #[serde(default = "default_timeout")]
        timeout_s: u64,
    },
    Sleep {
        ms: u64,
    },
    WaitTaskTerminal {
        #[serde(default = "default_timeout")]
        timeout_s: u64,
    },
    CancelActiveTasks,
}

fn default_timeout() -> u64 {
    300
}

#[derive(Serialize, Clone)]
struct CapturedEvent {
    ts_ms: u128,
    request_id: String,
    event: Value,
}

#[derive(Serialize, Default, Clone)]
struct UsageAgg {
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_write_tokens: u64,
}

#[derive(Serialize)]
struct OutTurn {
    step: usize,
    turn_id: String,
    reply: String,
    usage: UsageAgg,
    duration_ms: u128,
    submitted_at_ms: u128,
    finished_at_ms: u128,
    finish_reason: Option<String>,
    error: Option<String>,
}

#[derive(Serialize)]
struct Out {
    ok: bool,
    turns: Vec<OutTurn>,
    events: Vec<CapturedEvent>,
    task_events: Vec<Value>,
    progress_events: Vec<Value>,
    todo: Value,
    active_tasks: Vec<Value>,
    workspace: String,
    error: Option<String>,
}

#[derive(Default)]
struct Captured {
    events: Vec<CapturedEvent>,
    task_events: Vec<Value>,
    progress_events: Vec<Value>,
}

fn now_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

// ─── main ─────────────────────────────────────────────────────────

#[tokio::main]
async fn main() {
    let mut scenario_path: Option<PathBuf> = None;
    let mut out_path: Option<PathBuf> = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--scenario" => scenario_path = args.next().map(PathBuf::from),
            "--out" => out_path = args.next().map(PathBuf::from),
            other => {
                eprintln!("未知参数: {other}");
                std::process::exit(2);
            }
        }
    }
    let (Some(scenario_path), Some(out_path)) = (scenario_path, out_path) else {
        eprintln!("用法: eval_turn --scenario <json> --out <json>");
        std::process::exit(2);
    };

    let raw = std::fs::read_to_string(&scenario_path).expect("读场景失败");
    let scenario: Scenario = serde_json::from_str(&raw).expect("场景 JSON 解析失败");

    let out = run(scenario).await;

    let text = serde_json::to_string_pretty(&out).expect("输出序列化失败");
    std::fs::write(&out_path, text).expect("写输出失败");
    if !out.ok {
        std::process::exit(1);
    }
}

async fn run(scenario: Scenario) -> Out {
    let mut out = Out {
        ok: true,
        turns: Vec::new(),
        events: Vec::new(),
        task_events: Vec::new(),
        progress_events: Vec::new(),
        todo: Value::Null,
        active_tasks: Vec::new(),
        workspace: scenario.workspace.clone(),
        error: None,
    };

    // ── mock app ──
    let app = match tauri::test::mock_builder()
        .plugin(tauri_plugin_store::Builder::new().build())
        .build(yeli_core::test_support::isolated_mock_context())
    {
        Ok(a) => a,
        Err(e) => {
            out.ok = false;
            out.error = Some(format!("mock app 构建失败: {e}"));
            return out;
        }
    };
    let handle = app.handle().clone();

    // ── 配置：从生产 yeli_rust.json 只取 provider / persona，不碰密钥 ──
    let cm = match ConfigManager::from_app(&handle) {
        Ok(cm) => cm,
        Err(e) => {
            out.ok = false;
            out.error = Some(format!("ConfigManager 初始化失败: {e}"));
            return out;
        }
    };
    if let Err(e) = seed_config(&cm, scenario.config_source.as_deref(), &scenario.workspace) {
        out.ok = false;
        out.error = Some(e);
        return out;
    }
    // deny 模式必须同时打开确认门：生产默认 confirmWrites=false，Confirm 级工具会
    // **直接执行、不弹窗** —— 不打开这一项，harness 的“拒绝”根本轮不到生效。
    let _ = cm.set_raw("tools.confirmWrites", json!(scenario.approval == "deny"));
    handle.manage(cm);

    // ── 生产路径需要的 state（缺一个就会在 dispatch 里 panic）──
    handle.manage(McpToolCache::new());
    handle.manage(DelegationWaiters::new());
    handle.manage(ToolConfirmationWaiters::new());
    handle.manage(ImSendWaiters::new());
    handle.manage(SessionGrants::new());
    handle.manage(ToolResultCache::new());
    handle.manage(TodoStore::new());
    handle.manage(ProcessManager::new());
    handle.manage(yeli_core::shell::ShellManager::new());
    handle.manage(yeli_core::runtime::mcp_connection::McpConnectionPool::new());
    handle.manage(TurnTimerRegistry::default());
    handle.manage(TurnCancelRegistry::default());
    handle.manage(ToolCallRegistry::default());
    handle.manage(TurnPartsRegistry::default());

    // Anima：空记忆库（隔离 app_data）。装上它，memory 工具才不会 panic。
    let embedder = yeli_core::anima::embedder::resolve_embedder(
        yeli_core::anima::embedder::EmbedderKind::Hash,
        Path::new(""),
        "",
    );
    if let Ok(anima) = yeli_core::anima::commands::AnimaState::new(&handle, embedder) {
        handle.manage(anima);
    }

    // ── 运行时（线程存储 / 会话映射）──
    let data_dir = match handle.path().app_data_dir() {
        Ok(d) => d.join("runtime"),
        Err(e) => {
            out.ok = false;
            out.error = Some(format!("app_data_dir: {e}"));
            return out;
        }
    };
    if let Err(e) = std::fs::create_dir_all(&data_dir) {
        out.ok = false;
        out.error = Some(format!("创建 runtime 目录失败: {e}"));
        return out;
    }
    match RuntimeState::init_with_root(&handle, data_dir).await {
        Ok(rt) => {
            handle.manage(rt);
        }
        Err(e) => {
            out.ok = false;
            out.error = Some(format!("RuntimeState 初始化失败: {e}"));
            return out;
        }
    }

    // ── 事件捕获 + 确认门自动应答 ──
    let captured: Arc<Mutex<Captured>> = Arc::new(Mutex::new(Captured::default()));

    let cap = captured.clone();
    handle.listen(EVENT_STREAM, move |ev| {
        let payload = ev.payload().to_string();
        if let Ok(env) = serde_json::from_str::<StreamEventEnvelope>(&payload) {
            let value = serde_json::to_value(&env.event).unwrap_or(Value::Null);
            if let Ok(mut g) = cap.lock() {
                g.events.push(CapturedEvent {
                    ts_ms: now_ms(),
                    request_id: env.request_id,
                    event: value,
                });
            }
        }
    });

    let cap = captured.clone();
    handle.listen(EVENT_TASK_STATUS, move |ev| {
        if let Ok(mut v) = serde_json::from_str::<Value>(&ev.payload().to_string()) {
            if let Some(obj) = v.as_object_mut() {
                obj.insert("ts_ms".into(), json!(now_ms()));
            }
            if let Ok(mut g) = cap.lock() {
                g.task_events.push(v);
            }
        }
    });

    let cap = captured.clone();
    handle.listen(EVENT_TASK_PROGRESS, move |ev| {
        if let Ok(v) = serde_json::from_str::<Value>(&ev.payload().to_string()) {
            if let Ok(mut g) = cap.lock() {
                g.progress_events.push(v);
            }
        }
    });

    // 确认门：auto = 允许（非 ask 类）；deny = 一律拒绝。
    // ask 表单默认**不替用户回答**（approved=false）——评测不该伪造一个用户决定；
    // 需要「选第一项」的场景显式设 ask_policy: "first"。
    let approval_mode = scenario.approval.clone();
    let ask_policy = scenario.ask_policy.clone().unwrap_or_else(|| "deny".into());
    let handle_for_confirm = handle.clone();
    handle.listen(EVENT_TOOL_CONFIRM_REQUIRED, move |ev| {
        let Ok(payload) =
            serde_json::from_str::<ToolConfirmRequiredPayload>(&ev.payload().to_string())
        else {
            return;
        };
        let is_ask = payload.ask_form.is_some();
        let approve = approval_mode == "auto" && (!is_ask || ask_policy == "first");
        let answers = if approve && is_ask {
            payload.ask_form.as_ref().map(|form| {
                let items: Vec<Value> = form
                    .questions
                    .iter()
                    .map(|q| {
                        let first = q
                            .options
                            .first()
                            .map(|o| o.label.clone())
                            .unwrap_or_default();
                        json!({"question": q.question, "selected": [first]})
                    })
                    .collect();
                json!({ "answers": items }).to_string()
            })
        } else {
            None
        };
        let id = payload.tool_call_id;
        let h = handle_for_confirm.clone();
        tauri::async_runtime::spawn(async move {
            let waiters = h.state::<ToolConfirmationWaiters>();
            waiters.notify_full(&id, approve, false, answers).await;
        });
    });

    // ── 逐步执行 ──
    for (step_idx, step) in scenario.steps.iter().enumerate() {
        match step {
            Step::User { request, timeout_s } => {
                let mut req = request.clone();
                req.session_id = scenario.session_id.clone();
                req.workspace_path = scenario.workspace.clone();
                // 由 submit_user_message 生成 turn_id（不要沿用前端空串）
                req.request_id = String::new();

                let state = handle.state::<RuntimeState>();
                let submitted_at_ms = now_ms();
                let turn_id = match state.submit_user_message(&handle, req).await {
                    Ok(id) => id,
                    Err(e) => {
                        out.ok = false;
                        out.error = Some(format!("第 {step_idx} 步提交失败: {e}"));
                        break;
                    }
                };
                let started = Instant::now();
                let deadline = started + Duration::from_secs(*timeout_s);

                // 等终局：Finish(stop) / Error / 超时
                let (finish_reason, err) = loop {
                    if Instant::now() > deadline {
                        break (None, Some("turn timeout".to_string()));
                    }
                    if let Ok(g) = captured.lock() {
                        let mut reason = None;
                        let mut error = None;
                        for e in g.events.iter().filter(|e| e.request_id == turn_id) {
                            match e.event.get("type").and_then(|t| t.as_str()) {
                                Some("Finish") => {
                                    let fr = e
                                        .event
                                        .get("finish_reason")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("");
                                    if fr == "stop" || fr == "length" {
                                        reason = Some(fr.to_string());
                                    }
                                }
                                Some("Error") => {
                                    error = Some(
                                        e.event
                                            .get("message")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("error")
                                            .to_string(),
                                    );
                                }
                                _ => {}
                            }
                        }
                        if reason.is_some() || error.is_some() {
                            break (reason, error);
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                };

                let duration_ms = started.elapsed().as_millis();
                let (reply, usage) = summarize_turn(&captured, &turn_id);
                out.turns.push(OutTurn {
                    step: step_idx,
                    turn_id,
                    reply,
                    usage,
                    duration_ms,
                    submitted_at_ms,
                    finished_at_ms: now_ms(),
                    finish_reason,
                    error: err.clone(),
                });
                if err.is_some() {
                    out.ok = false;
                }
            }
            Step::Sleep { ms } => {
                tokio::time::sleep(Duration::from_millis(*ms)).await;
            }
            Step::WaitTaskTerminal { timeout_s } => {
                wait_task_terminal(&handle, &captured, Duration::from_secs(*timeout_s)).await;
            }
            Step::CancelActiveTasks => {
                let pm = handle.state::<ProcessManager>();
                let active = pm.list_active().await;
                for t in active {
                    let _ = pm.cancel(&t.task_id).await;
                }
            }
        }
    }

    // ── 终态快照 ──
    if let Ok(g) = captured.lock() {
        out.events = g.events.clone();
        out.task_events = g.task_events.clone();
        out.progress_events = g.progress_events.clone();
    }

    let store = handle.state::<TodoStore>();
    let snap = store.snapshot().await;
    out.todo = serde_json::to_value(&snap).unwrap_or(Value::Null);

    let pm = handle.state::<ProcessManager>();
    out.active_tasks = pm
        .list_active()
        .await
        .iter()
        .map(|h| {
            json!({
                "task_id": h.task_id,
                "adapter": h.adapter_name,
                "session_id": h.session_id,
                "started_at": h.started_at,
            })
        })
        .collect();

    // 让后台任务收尾（不影响结果，只是别留下忙等的子进程）
    for t in pm.list_active().await {
        let _ = pm.cancel(&t.task_id).await;
    }

    out
}

// ─── 辅助 ─────────────────────────────────────────────────────────

fn seed_config(
    cm: &ConfigManager<tauri::test::MockRuntime>,
    source: Option<&str>,
    workspace: &str,
) -> Result<(), String> {
    let path = match source {
        Some(p) => PathBuf::from(p),
        None => default_config_path().ok_or_else(|| "找不到生产配置 yeli_rust.json".to_string())?,
    };
    let raw = std::fs::read_to_string(&path)
        .map_err(|e| format!("读配置失败 {}: {e}", path.display()))?;
    let v: Value = serde_json::from_str(&raw).map_err(|e| format!("配置 JSON 解析失败: {e}"))?;

    let providers = v
        .get("providers.list")
        .cloned()
        .ok_or_else(|| "生产配置里没有 providers.list".to_string())?;
    let active = v
        .get("providers.activeId")
        .cloned()
        .ok_or_else(|| "生产配置里没有 providers.activeId".to_string())?;
    cm.set_raw("providers.list", providers)
        .map_err(|e| format!("写入 providers.list 失败: {e}"))?;
    cm.set_raw("providers.activeId", active)
        .map_err(|e| format!("写入 providers.activeId 失败: {e}"))?;
    if let Some(persona) = v.get("persona") {
        cm.set_raw("persona", persona.clone())
            .map_err(|e| format!("写入 persona 失败: {e}"))?;
    }
    cm.set_workspace_path(workspace)
        .map_err(|e| format!("写入 workspace.path 失败: {e}"))?;
    Ok(())
}

fn default_config_path() -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA")?;
    let p = PathBuf::from(appdata)
        .join("com.fg.yeli")
        .join("yeli_rust.json");
    p.is_file().then_some(p)
}

fn summarize_turn(captured: &Arc<Mutex<Captured>>, turn_id: &str) -> (String, UsageAgg) {
    let mut reply = String::new();
    let mut usage = UsageAgg::default();
    if let Ok(g) = captured.lock() {
        for e in g.events.iter().filter(|e| e.request_id == turn_id) {
            match e.event.get("type").and_then(|t| t.as_str()) {
                Some("TextDelta") => {
                    if let Some(s) = e.event.get("content").and_then(|v| v.as_str()) {
                        reply.push_str(s);
                    }
                }
                Some("Usage") => {
                    usage.input_tokens += e
                        .event
                        .get("input_tokens")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    usage.output_tokens += e
                        .event
                        .get("output_tokens")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    usage.cache_read_tokens += e
                        .event
                        .get("cache_read_tokens")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    usage.cache_write_tokens += e
                        .event
                        .get("cache_write_tokens")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                }
                _ => {}
            }
        }
    }
    (reply, usage)
}

/// 等委托终态：至少一条终态事件 + 无活动任务 + 静默 3s；再把后续隐藏汇报回合等完。
async fn wait_task_terminal<R: tauri::Runtime>(
    handle: &tauri::AppHandle<R>,
    captured: &Arc<Mutex<Captured>>,
    timeout: Duration,
) {
    let started = Instant::now();
    let deadline = started + timeout;

    loop {
        if Instant::now() > deadline {
            return;
        }
        let active = handle.state::<ProcessManager>().list_active().await;
        let (any_terminal, last_event_ms, pending_turns) = {
            let g = match captured.lock() {
                Ok(g) => g,
                Err(_) => return,
            };
            let terminal = g.task_events.iter().any(|e| {
                matches!(
                    e.get("status").and_then(|s| s.as_str()),
                    Some("completed") | Some("failed") | Some("cancelled") | Some("timeout")
                )
            });
            let last = g.events.last().map(|e| e.ts_ms).unwrap_or(0).max(
                g.task_events
                    .last()
                    .and_then(|e| e.get("ts_ms"))
                    .and_then(|v| v.as_u64())
                    .map(|v| v as u128)
                    .unwrap_or(0),
            );
            // 有事件但还没有**终局** Finish 的 request_id = 仍在跑的回合
            let mut seen: std::collections::HashMap<String, bool> = Default::default();
            for e in &g.events {
                let done = match e.event.get("type").and_then(|t| t.as_str()) {
                    Some("Finish") => {
                        let fr = e
                            .event
                            .get("finish_reason")
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        fr == "stop" || fr == "length"
                    }
                    Some("Error") => true,
                    _ => false,
                };
                *seen.entry(e.request_id.clone()).or_insert(false) |= done;
            }
            let pending = seen.values().filter(|d| !**d).count();
            (terminal, last, pending)
        };

        let quiet_ms = now_ms().saturating_sub(last_event_ms);
        if any_terminal && active.is_empty() && pending_turns == 0 && quiet_ms > 5000 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

// 保持 imports 使用（不同 cfg 下可能未用到）
#[allow(dead_code)]
fn _assert_types(_: &YeliStreamEvent) {}
