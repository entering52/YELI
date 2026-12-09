// L3 Agent 核心 — 任务管理原子工具（单一 `task` 工具，action 区分操作）
// 职责: 基于 TodoStore 的 harness 任务模型（可选子代理执行）
// 规则: R3.4.1 限制#62, R2.7.1 限制#15, R3.3.4 限制#34
use std::path::PathBuf;
use std::time::{Duration, Instant};

use tauri::Manager;

use super::todo::{format_todo_list, TodoItem, TodoStore};
use crate::ai_chat::types::{DangerLevel, ToolDefinition, TurnKind};
use crate::orchestrator::process_manager::ProcessManager;
use crate::orchestrator::worker::{DelegationResult, DelegationStatus, TaskBriefing};

/// TOOL_CATALOG 登记项（定义放本文件：mod.rs 受文件行数棘轮约束只许变小）。
/// 原 8 个 `task_*` 工具合并为单一 `task`：目录等级取最严的 Confirm 作兜底，
/// 实际等级由 `effective_danger_level` 按 `action` 细分（list/get/output/wait/view → Safe）；
/// 合并后不再整体并行 / 汇报放行（同一工具名下混有写操作，无法按名静态判定）。
pub(super) const META: super::ToolMeta = super::ToolMeta {
    name: "task",
    danger: DangerLevel::Confirm,
    concurrent: false,
    // 汇报回合按名放行，dispatch 再按 action 收窄到只读子集（见 `tools::report_safe_actions`）
    report_safe: true,
    minimal: false,
    builtin: true,
    // wait 最长 240s 自管等待（调度器不包裹）；其余 action 内部均为秒级
    timeout_secs: super::TOOL_TIMEOUT_SELF_MANAGED,
    retry_on_timeout: false,
    irreversible: false,
};

/// 全部 action（schema 枚举、错误提示与危险分级单测共用这一份清单）。
pub(crate) const TASK_ACTIONS: &[&str] = &[
    "create", "list", "get", "output", "update", "stop", "wait", "view",
];

/// 模型看见的 schema（builtin_tool_definitions 引用）。
pub fn tool_definition() -> ToolDefinition {
    ToolDefinition {
        name: "task".into(),
        description: "任务管理（子代理委托任务与 todo 待办、计划步骤共用同一任务清单），用 action 选择操作：\
create 创建并可选执行一个任务（子代理）并返回 task_id——title 必填且即任务目标，exec=true（默认）立即启动子代理执行并标记 in_progress，exec=false 仅登记为 pending 待办；宿主会自动向子代理注入目标、工作目录与执行边界（含默认禁改路径），goal 只写补充要求与验收点；只读查询/统计/核实类任务传 read_only=true；\
list 列出全部任务（计划步骤 + todo 待办 + 委托任务统一展示）——输出首行「汇总」统计未完成数量，判断是否还有剩余任务以汇总行为准，[x] 条目是已完成的历史记录，可选 status 过滤；\
get 查询单个任务的状态与输出（需 task_id）；\
output 获取任务执行输出（完成时取回最终结果；运行中读取与 Agent 空间同源的最近文本和工具进度，需 task_id）；\
update 更新任务标题或状态（status: pending/in_progress/completed/failed/cancelled，需 task_id）；\
stop 停止任务并标记为取消（绑定子代理时一并取消其进程，需 task_id）；\
wait 等待一个或多个任务完成（需 task_ids，mode=any/all，timeout_secs 默认 30 秒、上限 240 秒，超时返回部分结果）；\
view 用户要求查看具体执行时，直接调出指定任务的原生 Agent 界面（需 task_id，默认 view=native，不让用户先去 Agent 空间找标签；仅明确要求看日志时用 view=live；不支持同会话实时附着时如实说明，绝不另起任务冒充；不重新派发任务；收到打开回执才能说已打开；只问进度用 get）。\
task_id 支持 list 输出中的完整 id 或 8 位短 id（≥4 位前缀即有效）".into(),
        input_schema: serde_json::json!({"type":"object","properties":{
            "action":{"type":"string","enum":TASK_ACTIONS,"description":"操作类型"},
            "task_id":{"type":"string","description":"get/output/update/stop/view 的目标：完整任务 id 或 list 输出的 8 位短 id"},
            "task_ids":{"type":"array","items":{"type":"string"},"description":"wait 的目标任务列表"},
            "title":{"type":"string","description":"create 必填；update 时为新标题"},
            "goal":{"type":"string","description":"create：补充要求与验收点。宿主已自动注入目标（title）、工作目录与执行边界，不要重复复述目标、工作目录或默认禁改路径（.git/node_modules/dist）；简单查询保持 1–3 句，没有补充可省略"},
            "read_only":{"type":"boolean","description":"create：只读查询/统计/核实、不改任何文件的任务设为 true（改用轻量只读模板）；需要写改文件的开发任务保持默认 false"},
            "adapter":{"type":"string","description":"create：执行器名称；只选择本回合检测为可用的本机 CLI，不依据历史记录猜测安装状态"},
            "workspace":{"type":"string","description":"create：子代理工作目录（缺省为当前工作区）"},
            "timeout_secs":{"type":"number","description":"create：子代理超时（默认 300）；wait：等待上限（默认 30，钳制 1-240）"},
            "exec":{"type":"boolean","description":"create：是否立即启动子代理（默认 true）"},
            "status":{"type":"string","enum":super::todo::todo_status_enum(),"description":"list：按状态过滤；update：新状态"},
            "mode":{"type":"string","enum":["any","all"],"description":"wait：任一完成即返回 / 全部完成才返回（默认 all）"},
            "view":{"type":"string","enum":["live","native"],"default":"native","description":"view：打开原生界面或实时日志"}
        },"required":["action"]}),
        output_schema: None,
        danger_level: DangerLevel::Confirm,
    }
}

/// 解析工具参数 JSON
fn parse_args(args: &str) -> Result<serde_json::Value, String> {
    serde_json::from_str(args).map_err(|e| format!("参数解析失败: {}", e))
}

mod progress;
use progress::recent_progress;
pub(crate) use progress::{annotate_available_agents, available_agents};

/// 统一 id 匹配谓词（2026-08-22）：完整 id 精确匹配 → ≥4 位短 id 前缀匹配。
/// format_todo_list 展示 8 位短 id，模型回传短 id 时 task action=get 等工具应能命中
///（旧实现仅精确匹配，短 id 一律「任务不存在」）。1~3 位不做前缀匹配——
/// 撞 uuid hex 前缀会误中随机条目。
fn id_matches(t: &TodoItem, id: &str) -> bool {
    let id = id.trim();
    t.id == id || (id.len() >= 4 && t.id.starts_with(id))
}

/// 统一查找（todos + steps 双数组）：task action=get/output/stop/update/
/// task action=wait 共用。计划步骤与待办同体系——旧实现部分工具只查 todos，plan 步骤查不到。
pub(super) fn find_item<'a>(s: &'a super::todo::TodoState, id: &str) -> Option<&'a TodoItem> {
    s.todos
        .iter()
        .chain(s.steps.iter())
        .find(|t| id_matches(t, id))
}

// 超时归入合法状态 failed，具体原因另行展示。
fn status_from_result(s: &DelegationStatus) -> &'static str {
    match s {
        DelegationStatus::Success => "completed",
        DelegationStatus::Failure | DelegationStatus::Timeout => "failed",
        DelegationStatus::Cancelled => "cancelled",
    }
}

/// 终态之外的**原因**行（不受 `TODO_STATUSES` 约束，因为它不是状态词）。
/// 只有当"状态词本身不足以说明发生了什么"时才产出行——`Timeout` 归并成
/// `failed` 会丢掉"是超时而非 agent 自己报错"这一信息，就属于这种情况。
fn status_reason(s: &DelegationStatus) -> Option<&'static str> {
    match s {
        DelegationStatus::Timeout => Some("超时"),
        _ => None,
    }
}

/// 回填最终结果到 TodoItem（两处回填共用，防止某路径漏映射）：output 总是更新；
/// status 仅当当前为 in_progress 时按 DelegationStatus 映射终态（不覆盖手动 completed/cancelled/failed）。
fn apply_backfilled_result(t: &mut TodoItem, out: &str, result: &DelegationResult) {
    t.output = Some(out.to_string());
    if t.status == "in_progress" {
        t.status = status_from_result(&result.status).to_string();
    }
}

/// 汇总 DelegationResult 为 TodoItem.output 的摘要文本（终态回填在 notification_drainer 复用它）
pub(crate) fn summarize_result(r: &DelegationResult) -> String {
    let mut out = format!("状态: {}\n", status_from_result(&r.status));
    // 原因单独一行：它不是状态词，因此不会诱导模型写出白名单外的 status
    if let Some(reason) = status_reason(&r.status) {
        out.push_str(&format!("原因: {reason}\n"));
    }
    out.push_str(&format!("摘要: {}\n", r.summary));
    if !r.errors.is_empty() {
        out.push_str(&format!("错误: {}\n", r.errors.join("; ")));
    }
    // diagnostic（dsh 语义）：运行时失败归因（脱敏后），与 agent 自己的汇报（summary）分离
    if let Some(d) = &r.diagnostic {
        out.push_str(&format!("诊断: {}\n", d));
    }
    if !r.file_changes.is_empty() {
        out.push_str(&format!("文件变更: {} 个\n", r.file_changes.len()));
    }
    if !r.boundary_violations.is_empty() {
        out.push_str(&format!("越界: {}\n", r.boundary_violations.join("; ")));
    }
    out
}

/// 惰性取回（task action=output/get 共用）：子代理已结束（不在活跃列表）时
/// `collect_result(2s)` 取回结果并回填 TodoItem.output（status 仍 in_progress 则按
/// DelegationStatus 映射终态：Success→completed / Failure|Timeout→failed / Cancelled→cancelled）。
/// 返回回填后的输出文本；子代理仍活跃 / 结果暂不可用返回 None。
async fn try_backfill_output<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    store: &TodoStore,
    id: &str,
    exec_id: &str,
) -> Option<String> {
    let pm = app.state::<ProcessManager>();
    let active = pm.list_active().await;
    if active.iter().any(|h| h.task_id == exec_id) {
        return None; // 仍活跃，未结束
    }
    match pm.collect_result(exec_id, Some(2)).await {
        Ok(result) => {
            let out = summarize_result(&result);
            let out_clone = out.clone();
            let id_owned = id.to_string();
            store
                .apply(app, |s| {
                    // todos + steps 双数组（对齐 find_item：plan 步骤绑定 exec 同样回填）
                    if let Some(t) = s
                        .todos
                        .iter_mut()
                        .chain(s.steps.iter_mut())
                        .find(|t| id_matches(t, &id_owned))
                    {
                        apply_backfilled_result(t, &out_clone, &result);
                    }
                })
                .await;
            Some(out)
        }
        Err(_) => None,
    }
}

/// task action=wait 超时钳制：默认 30s，钳制 [1, 240]。
/// 2026-08-24 上限 60 → 240：task action=wait 为串行工具（concurrent=false），不受滑动窗口组
/// 120s 硬超时约束；GoalStep 回合 task_wait_exempt 已暂停 max_duration 计时。此前上限
/// 60s 迫使模型对长委托任务反复「task action=wait 超时 → 反馈轮（完整 LLM 调用）→ 再
/// task action=wait」，每轮白付一次 LLM 往返（数秒到数十秒），子代理委托整体耗时被拉长
/// 数倍——单次等待拉长后 LLM 往返次数成倍减少。
fn clamp_timeout_secs(raw: Option<u64>) -> u64 {
    raw.unwrap_or(30).clamp(1, 240)
}

/// task action=wait 单任务等待结果（中间态，汇总后给 LLM）
struct WaitResult {
    id: String,
    status: String,
    output: String,
    missing: bool,
}

/// task action=wait 单任务当前状态：返回 (status, output, terminal)。
/// terminal = 无需再等待（无 exec 立即终态；有 exec 且已不在活跃列表 = 已结束）。
/// 有 exec 且已结束 → 惰性回填 output（复用 try_backfill_output，不重复实现 collect_result）。
async fn wait_task_state<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    store: &TodoStore,
    item: &TodoItem,
) -> (String, String, bool) {
    let Some(exec_id) = item.exec_task_id.clone() else {
        // 无 exec_task_id：立即视作「非运行中」，直接取 status + output，不走轮询
        return (
            item.status.clone(),
            item.output.clone().unwrap_or_default(),
            true,
        );
    };
    let pm = app.state::<ProcessManager>();
    let active = pm.list_active().await;
    let still_active = active.iter().any(|h| h.task_id == exec_id);
    if still_active {
        // 子代理仍在跑：非终态
        return (
            item.status.clone(),
            item.output.clone().unwrap_or_default(),
            false,
        );
    }
    // 已结束 → try_backfill_output 取回并回填（结果暂不可用则保留现有 output）
    let out = match try_backfill_output(app, store, &item.id, &exec_id).await {
        Some(out) => out,
        None => item.output.clone().unwrap_or_default(),
    };
    // 回填可能把 status 从 in_progress 置 completed，重读最新 status
    let snap = store.snapshot().await;
    let status = find_item(&snap, &item.id)
        .map(|t| t.status.clone())
        .unwrap_or_else(|| item.status.clone());
    (status, out, true)
}

/// task action=wait 汇总输出：逐任务 task_id: status + output（LLM 可读）；超时前缀提示
fn format_wait_results(results: &[WaitResult], timed_out: bool) -> String {
    let mut out = String::new();
    if timed_out {
        out.push_str("已超时：等待超时，仍有任务未完成。\n");
    }
    for r in results {
        if r.missing {
            out.push_str(&format!("{}: 任务不存在\n", r.id));
            continue;
        }
        out.push_str(&format!("{}: {}\n", r.id, r.status));
        if !r.output.is_empty() {
            out.push_str(&format!("  输出: {}\n", r.output));
        }
    }
    out
}

/// `task` 工具入口（dispatch_tool 经 execute_builtin_tool 路由）：按 `action` 分流。
/// `view` 走 Agent 空间窗口联动（仅用户对话回合），其余 action 操作 TodoStore，
/// create/stop/output 可选联动 ProcessManager。
pub(crate) async fn execute_task<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    args: &str,
    session_id: &str,
    workspace: &str,
    turn_kind: &TurnKind,
) -> Result<String, String> {
    let v = parse_args(args)?;
    let action = v["action"].as_str().map(str::trim).unwrap_or_default();
    match action {
        "view" => super::task_view::execute(app, args, turn_kind).await,
        a if TASK_ACTIONS.contains(&a) => {
            execute_task_action(app, a, args, session_id, workspace).await
        }
        "" => Err(format!("缺少 action 参数（{}）", TASK_ACTIONS.join("/"))),
        other => Err(format!(
            "未知 action: {other}（允许 {}）",
            TASK_ACTIONS.join("/")
        )),
    }
}

/// 非 view 的任务操作。全部操作 TodoStore；create/stop/output 可选联动 ProcessManager。
pub(crate) async fn execute_task_action<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    action: &str,
    args: &str,
    session_id: &str,
    workspace: &str,
) -> Result<String, String> {
    let v = parse_args(args)?;
    match action {
        // ── task action=create: 建 TodoItem（exec=true 时 spawn 子代理并绑 exec_task_id）──
        "create" => {
            let title = v["title"].as_str().ok_or("缺少 title 参数")?.to_string();
            let goal = v["goal"].as_str().map(String::from);
            let exec = v["exec"].as_bool().unwrap_or(true);
            let adapter = if let Some(name) = v["adapter"].as_str() {
                name.to_owned()
            } else if exec {
                available_agents(app)
                    .await?
                    .into_iter()
                    .find(|a| a.available)
                    .map(|a| a.name)
                    .ok_or("未检测到可用的本机执行器，未派发任务；可用 exec=false 仅登记待办")?
            } else {
                String::new()
            };
            let ws = v["workspace"].as_str().unwrap_or(workspace);
            let timeout_secs = v["timeout_secs"].as_u64().unwrap_or(300);
            let id = uuid::Uuid::new_v4().to_string();
            let store = app.state::<TodoStore>();

            store
                .apply(app, |s| {
                    s.todos.push(TodoItem {
                        id: id.clone(),
                        title: title.clone(),
                        status: if exec {
                            "in_progress".to_string()
                        } else {
                            "pending".to_string()
                        },
                        order: s.todos.len() as u32,
                        // PM 返回前可能已发终态，首次发布时就绑定原样传入的 id。
                        exec_task_id: exec.then(|| id.clone()),
                        output: None,
                        // 跟随提醒模块新增字段（todo.rs TodoItem）的机械补齐：
                        // task action=create 无提醒入参，新建即未武装提醒。
                        remind_at: None,
                        reminded_at: None,
                    });
                })
                .await;

            if exec {
                let briefing = TaskBriefing {
                    task_id: id.clone(),
                    session_id: session_id.to_string(),
                    objective: title.clone(),
                    context_excerpt: goal.unwrap_or_default(),
                    workspace_root: PathBuf::from(ws),
                    forbidden_paths: vec![
                        PathBuf::from(".git"),
                        PathBuf::from("node_modules"),
                        PathBuf::from("dist"),
                    ],
                    timeout_secs,
                    adapter_cmd: None,
                    read_only: v["read_only"].as_bool().unwrap_or(false),
                };
                match app
                    .state::<ProcessManager>()
                    .spawn(app.clone(), adapter, briefing)
                    .await
                {
                    Ok(_) => {
                        Ok(serde_json::json!({"task_id": id, "status": "in_progress"}).to_string())
                    }
                    Err(e) => {
                        // spawn 失败：任务不 panic，置 failed + 错误文案回填 output（R3.3.4）
                        let err_text = format!("子代理启动失败: {}", e);
                        store
                            .apply(app, |s| {
                                if let Some(t) = s.todos.iter_mut().find(|t| t.id == id.clone()) {
                                    t.status = "failed".to_string();
                                    t.exec_task_id = None;
                                    t.output = Some(err_text.clone());
                                }
                            })
                            .await;
                        Ok(
                            serde_json::json!({"task_id": id, "status": "failed", "error": e})
                                .to_string(),
                        )
                    }
                }
            } else {
                Ok(serde_json::json!({"task_id": id, "status": "pending"}).to_string())
            }
        }
        // ── task action=list: 复用 format_todo_list 语义（含 plan + todos），可选 status 过滤 ──
        "list" => {
            let store = app.state::<TodoStore>();
            let mut snap = store.snapshot().await;
            if let Some(status) = v["status"].as_str() {
                snap.todos.retain(|t| t.status == status);
                snap.steps.retain(|t| t.status == status);
            }
            Ok(format_todo_list(&snap))
        }
        // ── task action=get: 查单任务；有 exec_task_id 且子代理已结束 → 先惰性回填 output ──
        // 2026-08-22：查找范围扩展 todos + steps（plan 步骤同样可查）+ 短 id 前缀匹配
        "get" => {
            let id = v["task_id"].as_str().ok_or("缺少 task_id 参数")?;
            let store = app.state::<TodoStore>();
            {
                let snap = store.snapshot().await;
                let item = find_item(&snap, id).ok_or_else(|| {
                    format!(
                        "任务不存在: {}（可先调用 task action=list 查看任务 id）",
                        id
                    )
                })?;
                if let Some(exec_id) = item.exec_task_id.clone() {
                    let _ = try_backfill_output(app, &store, id, &exec_id).await;
                }
            }
            let snap = store.snapshot().await;
            let item = find_item(&snap, id).ok_or_else(|| {
                format!(
                    "任务不存在: {}（可先调用 task action=list 查看任务 id）",
                    id
                )
            })?;
            let mut output = item.output.clone().unwrap_or_default();
            if item.status == "in_progress" {
                if let Some(exec_id) = &item.exec_task_id {
                    output = recent_progress(app, exec_id).await;
                }
            }
            Ok(format!(
                "任务: {}\n状态: {}\n输出:\n{}",
                item.title, item.status, output
            ))
        }
        // ── task action=output: 惰性取回执行输出（完成则回填最终结果）──
        "output" => {
            let id = v["task_id"].as_str().ok_or("缺少 task_id 参数")?;
            let store = app.state::<TodoStore>();
            let snap = store.snapshot().await;
            let item = find_item(&snap, id).ok_or_else(|| {
                format!(
                    "任务不存在: {}（可先调用 task action=list 查看任务 id）",
                    id
                )
            })?;
            let (exec_id, last_output) = (item.exec_task_id.clone(), item.output.clone());
            drop(snap);
            let Some(exec_id) = exec_id else {
                return Ok(format!(
                    "任务未绑定子代理执行，无执行输出。上次输出:\n{}",
                    last_output.unwrap_or_default()
                ));
            };
            let pm = app.state::<ProcessManager>();
            let active = pm.list_active().await;
            if active.iter().any(|h| h.task_id == exec_id) {
                return Ok(format!(
                    "任务执行中…\n{}",
                    recent_progress(app, &exec_id).await
                ));
            }
            match pm.collect_result(&exec_id, Some(2)).await {
                Ok(result) => {
                    let out = summarize_result(&result);
                    let out_clone = out.clone();
                    let id_owned = id.to_string();
                    store
                        .apply(app, |s| {
                            // todos + steps 双数组（对齐 find_item）
                            if let Some(t) = s
                                .todos
                                .iter_mut()
                                .chain(s.steps.iter_mut())
                                .find(|t| id_matches(t, &id_owned))
                            {
                                apply_backfilled_result(t, &out_clone, &result);
                            }
                        })
                        .await;
                    Ok(out)
                }
                Err(e) => Ok(format!(
                    "未能取得任务结果（{}），不能据此认定任务已完成。\n上次输出:\n{}",
                    e,
                    last_output.unwrap_or_default()
                )),
            }
        }
        // ── task action=stop: 有 exec_task_id → cancel 子代理；TodoItem 标 cancelled ──
        "stop" => {
            let id = v["task_id"].as_str().ok_or("缺少 task_id 参数")?;
            let store = app.state::<TodoStore>();
            let snap = store.snapshot().await;
            let item = find_item(&snap, id).ok_or_else(|| {
                format!(
                    "任务不存在: {}（可先调用 task action=list 查看任务 id）",
                    id
                )
            })?;
            let exec_id = item.exec_task_id.clone();
            drop(snap);
            let msg = if let Some(exec_id) = exec_id {
                match app.state::<ProcessManager>().cancel(&exec_id).await {
                    Ok(()) => format!("任务已停止，子代理已取消: {}", id),
                    Err(e) => format!("任务已停止（子代理取消失败: {}）: {}", e, id),
                }
            } else {
                format!("任务已停止: {}", id)
            };
            let id_owned = id.to_string();
            store
                .apply(app, |s| {
                    // todos + steps 双数组（对齐 find_item）
                    if let Some(t) = s
                        .todos
                        .iter_mut()
                        .chain(s.steps.iter_mut())
                        .find(|t| id_matches(t, &id_owned))
                    {
                        t.status = "cancelled".to_string();
                    }
                })
                .await;
            Ok(msg)
        }
        // ── task action=update: 更新 title/status（status 白名单校验）──
        // P0-1 ①：查找范围扩展 todos + steps——GoalStep 回合内 agent 用 task action=update 把
        // 当前计划步骤标记 completed/failed，引擎回合结束据此判定步骤成败（反向信号通道）。
        "update" => {
            let id = v["task_id"].as_str().ok_or("缺少 task_id 参数")?;
            let title = v["title"].as_str();
            let status = v["status"].as_str();
            if let Some(st) = status {
                // 校验与文案共用 todo::TODO_STATUSES 这一份真相源
                super::todo::validate_todo_status(st)?;
            }
            let store = app.state::<TodoStore>();
            {
                let snap = store.snapshot().await;
                if find_item(&snap, id).is_none() {
                    return Err(format!(
                        "任务不存在: {}（可先调用 task action=list 查看任务 id）",
                        id
                    ));
                }
            }
            let id_owned = id.to_string();
            let title_owned = title.map(String::from);
            let status_owned = status.map(String::from);
            store
                .apply(app, |s| {
                    // todos + steps 双数组 + 短 id 前缀（对齐 find_item）
                    for t in s
                        .todos
                        .iter_mut()
                        .chain(s.steps.iter_mut())
                        .filter(|t| id_matches(t, &id_owned))
                    {
                        if let Some(title) = &title_owned {
                            t.title = title.clone();
                        }
                        if let Some(status) = &status_owned {
                            t.status = status.clone();
                        }
                    }
                })
                .await;
            Ok(format!("任务已更新: {}", id))
        }
        // ── task action=wait: 等待一个或多个任务完成（mode=any 任一完成返 / mode=all 全部完成返）──
        "wait" => {
            let task_ids: Vec<String> = v["task_ids"]
                .as_array()
                .ok_or("缺少 task_ids 参数")?
                .iter()
                .map(|x| {
                    x.as_str()
                        .map(String::from)
                        .ok_or("task_ids 元素必须为字符串")
                })
                .collect::<Result<_, _>>()?;
            if task_ids.is_empty() {
                return Err("task_ids 不能为空数组".to_string());
            }
            let mode = v["mode"].as_str().unwrap_or("all");
            if mode != "any" && mode != "all" {
                return Err(format!("无效 mode: {}（允许 any/all）", mode));
            }
            let timeout_secs = clamp_timeout_secs(v["timeout_secs"].as_u64());

            let store = app.state::<TodoStore>();
            // L2（G8）：GoalStep `task_wait_exempt` —— task action=wait 等待子代理的时间不计入
            // max_duration。pause_for_session 暂停当前 session 的回合计时器（多会话并发架构）。
            let registry = app.try_state::<crate::session_loop::types::TurnTimerRegistry>();
            if let Some(reg) = &registry {
                reg.pause_for_session(session_id);
            }
            let deadline = Instant::now() + Duration::from_secs(timeout_secs);
            loop {
                let snap = store.snapshot().await;
                let mut results: Vec<WaitResult> = Vec::with_capacity(task_ids.len());
                let mut all_terminal = true;
                let mut any_terminal = false;

                for id in &task_ids {
                    match find_item(&snap, id) {
                        Some(item) => {
                            let (status, output, terminal) =
                                wait_task_state(app, &store, item).await;
                            any_terminal |= terminal;
                            if !terminal {
                                all_terminal = false;
                            }
                            results.push(WaitResult {
                                id: id.clone(),
                                status,
                                output,
                                missing: false,
                            });
                        }
                        None => {
                            // 任务不存在：记入结果继续等待（视为已终态，不整体失败 R3.3.4）
                            any_terminal = true;
                            results.push(WaitResult {
                                id: id.clone(),
                                status: String::new(),
                                output: String::new(),
                                missing: true,
                            });
                        }
                    }
                }

                let done = if mode == "any" {
                    any_terminal
                } else {
                    all_terminal
                };
                if done || Instant::now() >= deadline {
                    // 超时也返回部分结果 + 「已超时」提示，而非 Err（R3.3.4 不中断回合）
                    if let Some(reg) = &registry {
                        reg.resume_for_session(session_id);
                    }
                    return Ok(format_wait_results(&results, !done));
                }
                // 双 lane 抢占（2026-08-25）：回合被取消（用户消息抢占 GoalStep / CancelTurn /
                // max_duration 到期）→ 立即中止等待。必须先 resume_for_session 再返回（否则回合计时器
                // 永久暂停泄漏）；Err 而非部分结果——取消路径回合必亡，错误文本进取消回合的
                // 反馈轮由 tool_loop 批后取消检查短路（不会发起 LLM 反馈轮）。
                if app
                    .try_state::<crate::session_loop::types::TurnCancelRegistry>()
                    .is_some_and(|reg| reg.is_cancelled_for_session(session_id))
                {
                    if let Some(reg) = &registry {
                        reg.resume_for_session(session_id);
                    }
                    return Err(
                        "task action=wait 被中止：回合已取消（用户抢占或显式取消）".to_string()
                    );
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
        _ => Err(format!("未知任务操作: {}", action)),
    }
}

#[cfg(test)]
mod action_tests;
#[cfg(test)]
mod tests;
