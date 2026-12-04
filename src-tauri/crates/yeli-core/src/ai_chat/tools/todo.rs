// L3 Agent 核心 — todo/plan 会话内存态工具
// 职责: 计划与待办的内存 CRUD + todo://changed 事件广播 + yeli.db 持久化（重启恢复）
// 规则: R3.4.1 限制#62（会话短期态驻内存）, R2.7.1 限制#15, R8.6.4 限制#73,
//       R2.5.4（DB 操作在 spawn_blocking）, R2.2.1（无 unwrap/expect）
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use tauri::{Emitter, Manager, State};
use ts_rs::TS;

use crate::events::{TodoChangedPayload, EVENT_TODO_CHANGED};

/// 状态校验、错误文案与 schema 共用这份清单，避免各入口互相矛盾。
pub const TODO_STATUSES: &[&str] = &["pending", "in_progress", "completed", "failed", "cancelled"];

pub fn todo_status_hint() -> String {
    TODO_STATUSES.join("/")
}

pub fn todo_status_enum() -> serde_json::Value {
    serde_json::json!(TODO_STATUSES)
}

pub fn validate_todo_status(st: &str) -> Result<(), String> {
    if TODO_STATUSES.contains(&st) {
        Ok(())
    } else {
        Err(format!("无效状态: {st}（允许 {}）", todo_status_hint()))
    }
}

#[derive(Clone, Default, Serialize, Deserialize, Debug, TS)]
#[ts(export)]
pub struct TodoItem {
    pub id: String,
    pub title: String,
    /// 取值见 [`TODO_STATUSES`]（字符串而非枚举：`todo_state` 存的是 JSON 快照，
    /// 枚举化会改变 wire 形状，需过 codegen，另列排期）
    pub status: String,
    pub order: u32,
    /// 可选：子代理执行句柄（ProcessManager task_id）。有值 = 任务绑定了执行
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "string | null")]
    pub exec_task_id: Option<String>,
    /// 执行输出/结果摘要（惰性回填：task_output/task_get 访问时从 ProcessManager 取回）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "string | null")]
    pub output: Option<String>,
    /// 定时提醒时刻（unix 秒；本地时区语义由写入方解析保证，见 [`parse_remind_at`]）。
    /// 到点由后台调度器 [`reminder_tick`] 弹浮窗提醒；None = 普通待办不提醒
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remind_at: Option<i64>,
    /// 已成功提醒的时刻（unix 秒）。Some = 已投递过浮窗，不再重复提醒；
    /// update 重设 remind_at 时清空（重新武装）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reminded_at: Option<i64>,
}

#[derive(Clone, Serialize, Deserialize, TS)]
#[ts(export)]
#[derive(Default)]
pub struct TodoState {
    pub plan_title: Option<String>,
    pub plan_goal: Option<String>,
    pub steps: Vec<TodoItem>,
    pub todos: Vec<TodoItem>,
}

pub struct TodoStore {
    inner: tokio::sync::Mutex<TodoState>,
}

impl Default for TodoStore {
    fn default() -> Self {
        Self::new()
    }
}

impl TodoStore {
    pub fn new() -> Self {
        Self {
            inner: tokio::sync::Mutex::new(TodoState::default()),
        }
    }
    pub async fn snapshot(&self) -> TodoState {
        self.inner.lock().await.clone()
    }
    /// 变更内存态并广播 todo://changed（任务工具与 todo/plan 工具共用写路径）。
    /// 先释放锁再 emit，避免监听方回调内 try_lock 读到「store 忙」。
    /// 变更后异步持久化到 yeli.db（失败仅日志——软状态，不阻塞主流程）。
    pub async fn apply<R: tauri::Runtime>(
        &self,
        app: &tauri::AppHandle<R>,
        f: impl FnOnce(&mut TodoState),
    ) {
        let mut state = self.inner.lock().await;
        f(&mut state);
        let snapshot = state.clone();
        drop(state);
        let _ = app.emit(
            EVENT_TODO_CHANGED,
            TodoChangedPayload {
                state: snapshot.clone(),
            },
        );
        persist_todo_state(app, &snapshot).await;
    }
}

pub(crate) async fn persist_todo_state<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    state: &TodoState,
) {
    let app2 = app.clone();
    let json = serde_json::to_string(state).unwrap_or_default();
    let ok = tokio::task::spawn_blocking(move || -> Result<(), String> {
        let data_dir = app2
            .path()
            .app_data_dir()
            .map_err(|e| format!("app_data_dir: {e}"))?;
        let db_path = data_dir.join("data").join("yeli.db");
        let conn = Connection::open(&db_path).map_err(|e| format!("open: {e}"))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA busy_timeout=5000; PRAGMA synchronous=NORMAL;",
        )
        .map_err(|e| format!("pragma: {e}"))?;
        conn.execute(
            "CREATE TABLE IF NOT EXISTS todo_state (
                id INTEGER PRIMARY KEY CHECK(id=1),
                json TEXT NOT NULL,
                updated_at INTEGER NOT NULL
            )",
            [],
        )
        .map_err(|e| format!("create: {e}"))?;
        let now = crate::runtime::history::now_secs();
        conn.execute(
            "INSERT INTO todo_state (id, json, updated_at) VALUES (1, ?1, ?2)
             ON CONFLICT(id) DO UPDATE SET json=excluded.json, updated_at=excluded.updated_at",
            rusqlite::params![json, now],
        )
        .map_err(|e| format!("upsert: {e}"))?;
        Ok(())
    })
    .await
    .map(|r| r.is_ok())
    .unwrap_or(false);
    if !ok {
        crate::emit_log(
            app,
            "warn",
            "TodoPersist",
            "todo 状态持久化失败（已跳过，不影响内存态）",
        );
    }
}

fn mark_interrupted_delegations(state: &mut TodoState) -> bool {
    let mut changed = false;
    for item in state.todos.iter_mut().chain(state.steps.iter_mut()) {
        if item.status == "in_progress" && item.exec_task_id.is_some() {
            item.status = "failed".into();
            item.output = Some(format!(
                "应用重启，委托跟踪已中断；旧进程状态与执行结果未确认，未验收。\n{}",
                item.output.as_deref().unwrap_or_default()
            ));
            changed = true;
        }
    }
    changed
}

/// 启动恢复：读 todo_state 单行 → 写回内存 store。空表/损坏 JSON 静默跳过（全新状态）。
pub async fn restore_todo_state<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    ensure_reminder_scheduler(app);
    let app2 = app.clone();
    let restored = tokio::task::spawn_blocking(move || -> Result<Option<TodoState>, String> {
        let data_dir = app2
            .path()
            .app_data_dir()
            .map_err(|e| format!("app_data_dir: {e}"))?;
        let db_path = data_dir.join("data").join("yeli.db");
        if !db_path.exists() {
            return Ok(None); // 首次启动无库
        }
        let conn = Connection::open(&db_path).map_err(|e| format!("open: {e}"))?;
        let json: Option<String> = conn
            .query_row("SELECT json FROM todo_state WHERE id=1", [], |r| r.get(0))
            .ok();
        match json {
            None => Ok(None),
            Some(j) => serde_json::from_str::<TodoState>(&j)
                .map(Some)
                .map_err(|e| format!("损坏快照: {e}")),
        }
    })
    .await
    .unwrap_or_else(|_| Err("join".into()));
    match restored {
        Ok(Some(mut state)) if !state.todos.is_empty() || state.plan_title.is_some() => {
            let interrupted = mark_interrupted_delegations(&mut state);
            if interrupted {
                persist_todo_state(app, &state).await;
            }
            // 直接写内存 + 广播（不走 apply——避免恢复刚读完又触发一次持久化回写）
            let store = app.state::<TodoStore>();
            {
                let mut s = store.inner.lock().await;
                *s = state.clone();
            }
            let _ = app.emit(EVENT_TODO_CHANGED, TodoChangedPayload { state });
            crate::emit_log(app, "info", "TodoPersist", "todo 状态已从 yeli.db 恢复");
        }
        Ok(_) => {} // 空快照：全新启动
        Err(e) => crate::emit_log(app, "warn", "TodoPersist", &format!("todo 恢复跳过: {e}")),
    }
}

#[tauri::command]
pub fn get_todo_state(store: State<'_, TodoStore>) -> Result<TodoState, String> {
    let state = store
        .inner
        .try_lock()
        .map_err(|_| "todo store 忙".to_string())?;
    Ok(state.clone())
}

/// 用户编辑入口（Agent 工作空间面板编辑模式，2026-08-22）：用户直接对
/// 计划/待办增删改——与 LLM 的 todo/plan/task_* 工具共用同一 TodoStore，
/// 变更同样走广播 + 持久化（store.apply 收口）。
/// op: add（title）/ remove（id，绑定运行中子代理先取消）/ update（id + title/status）
///     / clear_completed / plan_clear。id 支持完整 id 或 ≥4 位短 id 前缀。
#[tauri::command]
pub async fn todo_edit<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    store: State<'_, TodoStore>,
    op: String,
    id: Option<String>,
    title: Option<String>,
    status: Option<String>,
) -> Result<String, String> {
    match op.as_str() {
        "add" => {
            let title = title
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty())
                .ok_or("缺少 title 参数")?;
            store
                .apply(&app, |s| {
                    s.todos.push(TodoItem {
                        id: uuid::Uuid::new_v4().to_string(),
                        title: title.clone(),
                        status: "pending".to_string(),
                        order: s.todos.len() as u32,
                        exec_task_id: None,
                        output: None,
                        remind_at: None,
                        reminded_at: None,
                    });
                })
                .await;
            Ok("已添加".into())
        }
        "remove" => {
            let id = id
                .map(|i| i.trim().to_string())
                .filter(|i| !i.is_empty())
                .ok_or("缺少 id 参数")?;
            let matched = |t: &TodoItem| t.id == id || (id.len() >= 4 && t.id.starts_with(&id));
            // 绑定运行中子代理 → 先取消进程（对齐 task_stop 语义），再移除条目
            let snap = store.snapshot().await;
            if let Some(it) = snap
                .todos
                .iter()
                .chain(snap.steps.iter())
                .find(|t| matched(t))
            {
                if let (Some(exec), "in_progress") = (&it.exec_task_id, it.status.as_str()) {
                    let pm = app.state::<crate::orchestrator::process_manager::ProcessManager>();
                    if let Err(e) = pm.cancel(exec).await {
                        crate::emit_log(
                            &app,
                            "warn",
                            "TodoEdit",
                            &format!("子代理取消失败（继续移除条目）: {e}"),
                        );
                    }
                }
            }
            let mut removed = 0usize;
            store
                .apply(&app, |s| {
                    let before = s.todos.len() + s.steps.len();
                    s.todos.retain(|t| !matched(t));
                    s.steps.retain(|t| !matched(t));
                    removed = before - s.todos.len() - s.steps.len();
                })
                .await;
            if removed == 0 {
                return Err("未找到匹配条目".into());
            }
            Ok(format!("已移除 {} 项", removed))
        }
        "update" => {
            let id = id
                .map(|i| i.trim().to_string())
                .filter(|i| !i.is_empty())
                .ok_or("缺少 id 参数")?;
            if let Some(st) = status.as_deref() {
                validate_todo_status(st)?;
            }
            let id_matched = |t: &TodoItem| t.id == id || (id.len() >= 4 && t.id.starts_with(&id));
            let mut hit = false;
            store
                .apply(&app, |s| {
                    for t in s.todos.iter_mut().chain(s.steps.iter_mut()) {
                        if id_matched(t) {
                            if let Some(title) = title.as_deref() {
                                if !title.trim().is_empty() {
                                    t.title = title.trim().to_string();
                                }
                            }
                            if let Some(status) = status.as_deref() {
                                t.status = status.to_string();
                            }
                            hit = true;
                        }
                    }
                })
                .await;
            if !hit {
                return Err("未找到匹配条目".into());
            }
            Ok("已更新".into())
        }
        "clear_completed" => {
            let mut removed = 0usize;
            store
                .apply(&app, |s| {
                    let before = s.todos.len() + s.steps.len();
                    let finished = |t: &TodoItem| {
                        matches!(t.status.as_str(), "completed" | "failed" | "cancelled")
                    };
                    s.todos.retain(|t| !finished(t));
                    s.steps.retain(|t| !finished(t));
                    removed = before - s.todos.len() - s.steps.len();
                })
                .await;
            Ok(format!("已清理 {} 项已完结条目", removed))
        }
        "plan_clear" => {
            // 有运行中子代理的步骤先逐个取消（用户显式操作，不阻断）
            let snap = store.snapshot().await;
            for t in snap
                .steps
                .iter()
                .filter(|t| t.exec_task_id.is_some() && t.status == "in_progress")
            {
                if let Some(exec) = &t.exec_task_id {
                    let pm = app.state::<crate::orchestrator::process_manager::ProcessManager>();
                    let _ = pm.cancel(exec).await;
                }
            }
            let count = snap.steps.len();
            store
                .apply(&app, |s| {
                    s.plan_title = None;
                    s.plan_goal = None;
                    s.steps.clear();
                })
                .await;
            Ok(format!("计划已清空（移除 {} 个步骤）", count))
        }
        _ => Err(format!("不支持的操作: {}", op)),
    }
}

/// 状态操作层：无 app handle，仅变更内存态（事件广播由 execute_todo_tool 负责）
pub(crate) async fn apply_action(
    store: &TodoStore,
    name: &str,
    args: &str,
) -> Result<String, String> {
    let v: serde_json::Value =
        serde_json::from_str(args).map_err(|e| format!("参数解析失败: {}", e))?;
    let action = v["action"].as_str().ok_or("缺少 action 参数")?;
    let report = match (name, action) {
        ("todo", "add") => {
            let items = v["items"].as_array().ok_or("缺少 items 参数")?;
            // remind_at 先整批解析再落库：格式错整批报错，不留「报错却加了半批」
            // 的中间态（信任短板修复的基本要求——报错语义必须与实际状态一致）
            let remind_ats: Vec<Option<i64>> = items
                .iter()
                .map(|it| parse_remind_at(&it["remind_at"]))
                .collect::<Result<Vec<_>, _>>()?;
            let mut state = store.inner.lock().await;
            let mut added = 0usize;
            let mut skipped = 0usize;
            for (item, remind_at) in items.iter().zip(remind_ats) {
                if let Some(title) = item["title"].as_str() {
                    let title = title.trim();
                    if title.is_empty() {
                        continue;
                    }
                    // 标题去重：同一回合模型可能重复调用 todo add（e2e 实测「买牛奶/洗衣服」
                    // 添加两次 → todos=4）。已存在同标题（含 pending/in_progress）则跳过，
                    // 避免重复待办；已完成/取消的旧条目允许重建。
                    let dup = state.todos.iter().any(|t| {
                        t.title.trim() == title
                            && matches!(t.status.as_str(), "pending" | "in_progress")
                    });
                    if dup {
                        skipped += 1;
                        continue;
                    }
                    let order = state.todos.len() as u32 + added as u32;
                    state.todos.push(TodoItem {
                        id: uuid::Uuid::new_v4().to_string(),
                        title: title.to_string(),
                        status: "pending".to_string(),
                        order,
                        exec_task_id: None,
                        output: None,
                        remind_at,
                        reminded_at: None,
                    });
                    added += 1;
                }
            }
            if skipped > 0 {
                format!("已添加 {} 个待办（跳过 {} 个重复标题）", added, skipped)
            } else {
                format!("已添加 {} 个待办", added)
            }
        }
        ("todo", "complete") => {
            // e2e 实测 bug：模型传不存在/编造的 id 时静默失败却报「已完成 1 项」——
            // Agent 空间状态不变，模型与用户被误导。改为：按实际匹配计数，支持
            // title 匹配（LLM 难以持有 uuid，用户话术通常是标题），0 匹配报错引导重试。
            let items = v["items"].as_array().ok_or("缺少 items 参数")?;
            let mut state = store.inner.lock().await;
            let mut done = 0usize;
            for item in items {
                let id = item["id"].as_str().unwrap_or_default().trim().to_string();
                let title = item["title"]
                    .as_str()
                    .map(str::trim)
                    .filter(|t| !t.is_empty());
                let mut hit = false;
                // 跨字段 chain 需先 reborrow（同 update 分支）：MutexGuard Deref 不支持并行借用
                let s = &mut *state;
                for t in s.todos.iter_mut().chain(s.steps.iter_mut()) {
                    // id 前缀匹配：format_todo_list 展示的是 8 位短 id，模型自然回传短 id。
                    // ≥4 位才做前缀匹配——1~3 位（尤其纯序号）撞 uuid hex 前缀会误中随机条目
                    let matched = (id.len() >= 4 && t.id.starts_with(&id))
                        || title.is_some_and(|ti| t.title.trim() == ti);
                    if matched {
                        t.status = "completed".to_string();
                        hit = true;
                    }
                }
                if hit {
                    done += 1;
                }
            }
            if done == 0 {
                return Err("未找到匹配的待办/步骤（可先调用 todo list 查看现有条目）".to_string());
            }
            format!("已完成 {} 项", done)
        }
        ("todo", "update") => {
            let items = v["items"].as_array().ok_or("缺少 items 参数")?;
            let mut state = store.inner.lock().await;
            // P0-1 ①：todos + steps 双数组更新（agent 回合内同步计划步骤状态；
            // todo update 与 task_update 同为 TodoStore 反向信号通道）。
            // 2026-08-22 缺陷修复：旧实现仅精确 id 匹配——模型按工具描述回传 8 位短 id
            // 时静默不命中，却返回「已更新待办」（complete 已修过的同类假成功）。
            // 对齐 complete/delete：≥4 位短 id 前缀 + 标题精确匹配 + 0 命中报错。
            let s = &mut *state;
            let mut hit = 0usize;
            for item in items {
                let id = item["id"].as_str().unwrap_or_default().trim().to_string();
                let title = item["title"]
                    .as_str()
                    .map(str::trim)
                    .filter(|t| !t.is_empty());
                if let Some(st) = item["status"].as_str() {
                    validate_todo_status(st)?;
                }
                for t in s.todos.iter_mut().chain(s.steps.iter_mut()) {
                    let matched = (id.len() >= 4 && t.id.starts_with(&id))
                        || title.is_some_and(|ti| t.title.trim() == ti);
                    if matched {
                        // 标题匹配时 title 即原值，重赋无害；id 匹配时可借 title 更新
                        if let Some(ti) = item["title"].as_str() {
                            if !ti.trim().is_empty() {
                                t.title = ti.trim().to_string();
                            }
                        }
                        if let Some(status) = item["status"].as_str() {
                            t.status = status.to_string();
                        }
                        // 显式携带 remind_at（含 null）才动提醒字段：重设即重新武装
                        //（清掉旧 reminded_at，到点重新弹）；null = 撤销提醒
                        if let Some(v) = item.get("remind_at") {
                            t.remind_at = parse_remind_at(v)?;
                            t.reminded_at = None;
                        }
                        hit += 1;
                    }
                }
            }
            if hit == 0 {
                return Err("未找到匹配的待办/步骤（可先调用 todo list 查看现有条目）".to_string());
            }
            format!("已更新 {} 项", hit)
        }
        ("todo", "delete") => {
            // e2e 实测（2026-08-22）：todo 只有一条且已完成，用户让 agent「移除」——
            // 旧实现无 delete 动作，模型只能 hallucinate「已移除」，todo list 再查
            // 已完成条目仍在。现提供真正的删除（todos + steps 双数组）。
            // 绑定运行中子代理（exec_task_id + in_progress）的条目不可直接删除——
            // 会孤儿化进程，先 task_stop（报错引导）。
            let items = v["items"].as_array().ok_or("缺少 items 参数")?;
            let mut state = store.inner.lock().await;
            let mut removed = 0usize;
            let mut blocked = 0usize;
            for item in items {
                let id = item["id"].as_str().unwrap_or_default().trim().to_string();
                let title = item["title"]
                    .as_str()
                    .map(str::trim)
                    .filter(|t| !t.is_empty());
                let matched = |t: &TodoItem| {
                    t.id == id
                        || (id.len() >= 4 && t.id.starts_with(&id))
                        || title.is_some_and(|ti| t.title.trim() == ti)
                };
                let s = &mut *state;
                if s.todos
                    .iter()
                    .chain(s.steps.iter())
                    .any(|t| matched(t) && t.exec_task_id.is_some() && t.status == "in_progress")
                {
                    blocked += 1;
                    continue;
                }
                let before = s.todos.len() + s.steps.len();
                s.todos.retain(|t| !matched(t));
                s.steps.retain(|t| !matched(t));
                removed += before - s.todos.len() - s.steps.len();
            }
            if blocked > 0 {
                return Err(format!(
                    "有 {} 项绑定运行中子代理，不可直接删除（请先 task_stop 停止）",
                    blocked
                ));
            }
            if removed == 0 {
                return Err("未找到匹配的待办/步骤（可先调用 todo list 查看现有条目）".to_string());
            }
            format!("已移除 {} 项", removed)
        }
        ("todo", "clear_completed") => {
            // 清理全部已完结条目（completed/failed/cancelled；保留 pending/in_progress）
            let mut state = store.inner.lock().await;
            let before = state.todos.len() + state.steps.len();
            let finished =
                |t: &TodoItem| matches!(t.status.as_str(), "completed" | "failed" | "cancelled");
            let s = &mut *state;
            s.todos.retain(|t| !finished(t));
            s.steps.retain(|t| !finished(t));
            let removed = before - s.todos.len() - s.steps.len();
            format!("已清理 {} 项已完结条目", removed)
        }
        ("todo", "list") => {
            let snap = store.snapshot().await;
            format_todo_list(&snap)
        }
        ("plan", "create") => {
            // 覆盖旧计划前拦截运行中子代理（对齐 plan clear）：create 直接替换
            // state.steps 会孤儿化绑定进程——先 task_stop 再重建。
            {
                let snap = store.snapshot().await;
                if snap
                    .steps
                    .iter()
                    .any(|t| t.exec_task_id.is_some() && t.status == "in_progress")
                {
                    return Err(
                        "当前计划有绑定运行中子代理的步骤，请先 task_stop 停止再创建新计划"
                            .to_string(),
                    );
                }
            }
            let plan = &v["plan"];
            let title = plan["title"].as_str().unwrap_or("未命名计划").to_string();
            let goal = plan["goal"].as_str().map(String::from);
            let steps: Vec<TodoItem> = plan["steps"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .enumerate()
                        .filter_map(|(i, st)| {
                            st["title"].as_str().map(|t| TodoItem {
                                id: uuid::Uuid::new_v4().to_string(),
                                title: t.to_string(),
                                status: "pending".to_string(),
                                order: i as u32,
                                exec_task_id: None,
                                output: None,
                                remind_at: None,
                                reminded_at: None,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let mut state = store.inner.lock().await;
            state.plan_title = Some(title.clone());
            state.plan_goal = goal.clone();
            state.steps = steps.clone();
            format!("计划「{}」已创建，共 {} 步", title, steps.len())
        }
        ("plan", "list") => {
            let snap = store.snapshot().await;
            format_todo_list(&snap)
        }
        ("plan", "complete") => {
            // 同 todo complete：0 匹配时报错而非静默成功；支持 title 匹配（id 优先）。
            // e2e 实测：format_todo_list 步骤行只显示「序号. 标题」，模型拿不到 uuid 时
            // 自然回传序号（"1"/"2"）——按 order 序号匹配；纯数字短串不再走 uuid 前缀
            // （1~3 位撞 hex 前缀会误中随机步骤）。
            let plan = &v["plan"];
            let id = plan["id"].as_str().unwrap_or_default().trim().to_string();
            let title = plan["title"]
                .as_str()
                .map(str::trim)
                .filter(|t| !t.is_empty());
            // 纯数字 → 步骤序号（order+1）；否则 ≥4 位才做 uuid 前缀匹配
            let ordinal = id.parse::<usize>().ok().filter(|n| *n >= 1);
            let id_prefix = if ordinal.is_none() && id.len() >= 4 {
                Some(id.as_str())
            } else {
                None
            };
            let mut state = store.inner.lock().await;
            let mut hit = false;
            for (idx, t) in state.steps.iter_mut().enumerate() {
                let ord_match = ordinal.is_some_and(|n| n == idx + 1);
                let id_match = id_prefix.is_some_and(|p| t.id.starts_with(p));
                let title_match = title.is_some_and(|ti| t.title.trim() == ti);
                if ord_match || id_match || title_match {
                    t.status = "completed".to_string();
                    hit = true;
                }
            }
            if !hit {
                return Err("未找到匹配的计划步骤（可先调用 plan list 查看现有步骤）".to_string());
            }
            "计划步骤已完成".to_string()
        }
        ("plan", "delete") => {
            // 删除计划步骤（匹配规则同 complete：序号 / ≥4 位短 id / 标题精确匹配）。
            // 绑定运行中子代理的步骤不可直接删除（先 task_stop）。
            let plan = &v["plan"];
            let id = plan["id"].as_str().unwrap_or_default().trim().to_string();
            let title = plan["title"]
                .as_str()
                .map(str::trim)
                .filter(|t| !t.is_empty());
            let ordinal = id.parse::<usize>().ok().filter(|n| *n >= 1);
            let id_prefix = if ordinal.is_none() && id.len() >= 4 {
                Some(id.as_str())
            } else {
                None
            };
            let mut state = store.inner.lock().await;
            let mut blocked = false;
            for (idx, t) in state.steps.iter().enumerate() {
                let ord_match = ordinal.is_some_and(|n| n == idx + 1);
                let id_match = id_prefix.is_some_and(|p| t.id.starts_with(p));
                let title_match = title.is_some_and(|ti| t.title.trim() == ti);
                if (ord_match || id_match || title_match)
                    && t.exec_task_id.is_some()
                    && t.status == "in_progress"
                {
                    blocked = true;
                }
            }
            if blocked {
                return Err(
                    "该步骤绑定运行中子代理，不可直接删除（请先 task_stop 停止）".to_string(),
                );
            }
            let before = state.steps.len();
            // 倒序收集待删下标（序号匹配依赖原始下标，不能边遍历边删）
            let mut to_remove: Vec<usize> = Vec::new();
            for (idx, t) in state.steps.iter().enumerate() {
                let ord_match = ordinal.is_some_and(|n| n == idx + 1);
                let id_match = id_prefix.is_some_and(|p| t.id.starts_with(p));
                let title_match = title.is_some_and(|ti| t.title.trim() == ti);
                if ord_match || id_match || title_match {
                    to_remove.push(idx);
                }
            }
            let removed = to_remove.len();
            if removed == 0 {
                return Err("未找到匹配的计划步骤（可先调用 plan list 查看现有步骤）".to_string());
            }
            for &idx in to_remove.iter().rev() {
                state.steps.remove(idx);
            }
            debug_assert_eq!(before.saturating_sub(state.steps.len()), removed);
            format!("已删除 {} 个计划步骤", removed)
        }
        ("plan", "clear") => {
            // 清空整个计划（标题/目标/全部步骤）。有运行中子代理的步骤时拒绝。
            let mut state = store.inner.lock().await;
            if state
                .steps
                .iter()
                .any(|t| t.exec_task_id.is_some() && t.status == "in_progress")
            {
                return Err("计划中有绑定运行中子代理的步骤，请先 task_stop 停止".to_string());
            }
            let count = state.steps.len();
            state.plan_title = None;
            state.plan_goal = None;
            state.steps.clear();
            format!("计划已清空（移除 {} 个步骤）", count)
        }
        _ => return Err(format!("不支持的操作: {} / {}", name, action)),
    };
    Ok(report)
}

/// 工具执行（LLM 调用）：应用变更后广播 todo://changed + 持久化
///（apply_action 内部直接改 inner，不经 apply——持久化在此收口）
pub(crate) async fn execute_todo_tool<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    name: &str,
    args: &str,
) -> Result<String, String> {
    let store = app.state::<TodoStore>();
    let report = apply_action(&store, name, args).await?;
    let state = store.snapshot().await;
    let _ = app.emit(
        EVENT_TODO_CHANGED,
        TodoChangedPayload {
            state: state.clone(),
        },
    );
    persist_todo_state(app, &state).await;
    Ok(report)
}

pub(crate) fn format_todo_list(s: &TodoState) -> String {
    let mut out = String::new();
    // 汇总行（2026-08-22）：e2e 实测模型把 [x] 已完成条目误读为「还有任务」——
    // 首行给出未完成/已完成统计，判断是否还有剩余任务以汇总行为准。
    let all: Vec<&TodoItem> = s.steps.iter().chain(s.todos.iter()).collect();
    if !all.is_empty() {
        let active = all
            .iter()
            .filter(|t| matches!(t.status.as_str(), "pending" | "in_progress"))
            .count();
        let done = all.iter().filter(|t| t.status == "completed").count();
        let other = all.len() - active - done;
        out.push_str(&format!("汇总: {} 项未完成", active));
        if done > 0 {
            out.push_str(&format!("，{} 项已完成", done));
        }
        if other > 0 {
            out.push_str(&format!("，{} 项失败/取消", other));
        }
        out.push_str("（[x] 已完成 / [!] 失败 / [-] 取消 / [ ] 未完成）\n");
    }
    if let Some(t) = &s.plan_title {
        out.push_str(&format!("计划: {}\n", t));
        if let Some(g) = &s.plan_goal {
            out.push_str(&format!("目标: {}\n", g));
        }
        for (idx, st) in s.steps.iter().enumerate() {
            let mark = match st.status.as_str() {
                "completed" => "[x]",
                "failed" => "[!]",
                "cancelled" => "[-]",
                _ => "[ ]", // pending / in_progress / 未知值
            };
            // 短 id 与序号并列展示：模型 complete 回传时无论 echo id 还是序号都能命中。
            // 序号用数组下标 idx+1 而非 order+1（2026-08-22 缺陷修复）：plan delete/
            // clear_completed 从中间删除步骤后 order 出现空洞（order+1 显示 1,3,4），
            // 而 plan complete/delete 的序号匹配按数组下标——显示序号必须与匹配口径一致，
            // 否则模型引用显示的「3」匹配不到任何步骤。
            // 完整 id 展示（缺陷 G 展示层，realtest4）：cua-bc89-1 / cua-bc89-2 的
            // 8 位截断都是 "cua-bc89"——序号被截掉，AI 连续两轮误读成「步骤共用
            // id」（step complete 报「找不到唯一目标」）。完整 id 只有 ~10 字符，
            // 全量展示零负担；回传兼容不变（todo 的匹配本就接受 ≥4 位前缀）。
            out.push_str(&format!(
                "  {} {}. {} (id:{})\n",
                mark,
                idx + 1,
                st.title,
                st.id
            ));
        }
        out.push('\n');
    }
    for t in &s.todos {
        let mark = match t.status.as_str() {
            "completed" => "[x]",
            "failed" => "[!]",
            "cancelled" => "[-]",
            _ => "[ ]", // pending / in_progress / 未知值
        };
        // 定时提醒标注（计划步骤不设提醒——步骤是执行单元，不是用户闹钟）。
        // 模型需要从这里读出「提醒已发/未发」，避免对已提醒条目重复承诺
        let rem = match (t.remind_at, t.reminded_at) {
            (_, Some(_)) => "（已提醒）".to_string(),
            (Some(at), None) => format!("（定时提醒 {}）", fmt_remind_time(at)),
            (None, None) => String::new(),
        };
        out.push_str(&format!(
            "{} {}: {}{}\n",
            mark,
            t.id.chars().take(8).collect::<String>(),
            t.title,
            rem
        ));
    }
    if out.is_empty() {
        out = "（暂无计划与待办）".to_string();
    }
    out
}

// ─────────────────────────────────────────────────────────────────────
// 定时提醒（2026-11-02，真机实测信任短板修复）
//
// 现症：带时间的待办只被动记账，到点不响；且闲聊档被问「到点你会提醒我吗」时
// 没有能力告知注入（settings_notice 触发词不含「提醒」），模型只能自由发挥——
// 真机实测同一条待办重启前后给出相反承诺。能力边界的**单一事实来源**是
// `harness_prompt::sections::REMINDER_CAPABILITY`（Build/Chat 常驻 + Pure 按需），
// 本节实现它承诺的部分；砍掉本节必须同步改那份声明，否则就是新的自述不一致。
//
// 闭环：todo add 带 remind_at → 后台 30s 扫描（reminder_tick）→ 到点未提醒的
// 条目经 show_float 投递浮窗 → 成功后标 reminded_at（todo list 显示「已提醒」）。
// 撤销 = 删除待办或标记完成/取消（调度器只扫 pending/in_progress）。
// 全屏/锁屏/离开时浮窗被感知门控拦下 → 不标记，按 RETRY_GAP_SECS 节流重试
//（用户回来后补弹，不丢失——对齐 PRD §6.3「需要决策级」通知语义）。
// ─────────────────────────────────────────────────────────────────────

/// 提醒时间格式化为本地可读串（列表展示 + 迟到提醒文案共用）
fn fmt_remind_time(at: i64) -> String {
    use chrono::TimeZone;
    chrono::Local
        .timestamp_opt(at, 0)
        .single()
        .map(|d| d.format("%m-%d %H:%M").to_string())
        .unwrap_or_else(|| at.to_string())
}

/// 解析 remind_at 入参：RFC3339 / 本地无时区格式（"YYYY-MM-DD HH:MM" 等）/ epoch 秒。
/// Null/空串 = 未设置（Ok(None)）；无法解析 = Err（错误文案带格式要求，模型可重试）。
pub(crate) fn parse_remind_at(v: &serde_json::Value) -> Result<Option<i64>, String> {
    use chrono::TimeZone;
    match v {
        serde_json::Value::Null => Ok(None),
        serde_json::Value::Number(n) => n
            .as_i64()
            .map(Some)
            .ok_or_else(|| "remind_at 数字须为整数的 epoch 秒".to_string()),
        serde_json::Value::String(s) => {
            let s = s.trim();
            if s.is_empty() {
                return Ok(None);
            }
            if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(s) {
                return Ok(Some(dt.timestamp()));
            }
            for fmt in [
                "%Y-%m-%d %H:%M",
                "%Y-%m-%d %H:%M:%S",
                "%Y-%m-%dT%H:%M",
                "%Y-%m-%dT%H:%M:%S",
                "%Y-%m-%d",
            ] {
                if let Ok(naive) = chrono::NaiveDateTime::parse_from_str(s, fmt) {
                    return chrono::Local
                        .from_local_datetime(&naive)
                        .single()
                        .map(|dt| Some(dt.timestamp()))
                        .ok_or_else(|| format!("remind_at 落在本地时区歧义区间: {s}"));
                }
            }
            Err(format!(
                "remind_at 无法解析: {s}（支持 YYYY-MM-DD HH:MM、ISO8601 或 epoch 秒）"
            ))
        }
        _ => Err("remind_at 须为时间字符串或 epoch 秒数字".to_string()),
    }
}

/// 纯函数：快照里「到期未提醒」的条目 (id, title, remind_at)。
/// 只认未完结状态——完成/取消/失败即自然撤销提醒。
pub(crate) fn collect_due(s: &TodoState, now: i64) -> Vec<(String, String, i64)> {
    s.todos
        .iter()
        .chain(s.steps.iter())
        .filter(|t| matches!(t.status.as_str(), "pending" | "in_progress"))
        .filter_map(|t| match (t.remind_at, t.reminded_at) {
            (Some(at), None) if at <= now => Some((t.id.clone(), t.title.clone(), at)),
            _ => None,
        })
        .collect()
}

/// 调度循环间隔（秒）与被拦条目的重试间隔（秒——防锁屏期间 warn 日志刷屏）
const REMINDER_TICK_SECS: u64 = 30;
const RETRY_GAP_SECS: i64 = 120;

static REMINDER_SCHEDULER_ON: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// 启动到点提醒调度（幂等）。挂载点：[`restore_todo_state`] 首行——lib.rs 对
/// todo 子系统只有那一个 spawn，空快照全新启动同样会走到这里。
pub(crate) fn ensure_reminder_scheduler<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    use std::sync::atomic::Ordering;
    if REMINDER_SCHEDULER_ON.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut interval =
            tokio::time::interval(std::time::Duration::from_secs(REMINDER_TICK_SECS));
        let mut attempts: std::collections::HashMap<String, i64> = std::collections::HashMap::new();
        loop {
            interval.tick().await;
            reminder_tick(&app, &mut attempts).await;
        }
    });
}

/// 单轮扫描投递：到期条目逐个走 show_float（安全裁决/防洪限流由它承担），
/// 弹出成功的标 reminded_at；被拦下的不标记、记入 attempts 节流。
/// 返回本轮成功标记数。调度循环与测试共用（测试直接调用覆盖投递→标记链路）。
pub(crate) async fn reminder_tick<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    attempts: &mut std::collections::HashMap<String, i64>,
) -> usize {
    let now = chrono::Utc::now().timestamp();
    let store = match app.try_state::<TodoStore>() {
        Some(s) => s,
        None => return 0,
    };
    let snap = store.snapshot().await;
    let due = collect_due(&snap, now);
    let mut marked = 0usize;
    for (id, title, at) in due {
        let last = attempts.get(&id).copied().unwrap_or(0);
        if now.saturating_sub(last) < RETRY_GAP_SECS {
            continue;
        }
        attempts.insert(id.clone(), now);
        // 迟到提醒（跨重启/长时间被门控拦下后补弹）标注原定时间
        let content = if now - at > 300 {
            format!("迟到的待办提醒：{title}（原定 {}）", fmt_remind_time(at))
        } else {
            format!("待办到点：{title}")
        };
        let args =
            serde_json::json!({ "content": content, "style": "notice", "duration": 8 }).to_string();
        if crate::ai_chat::tools::float_window::show_float_tool_best_effort(app, &args).await {
            let mut hit = false;
            store
                .apply(app, |s| {
                    for t in s.todos.iter_mut().chain(s.steps.iter_mut()) {
                        if t.id == id {
                            t.reminded_at = Some(now);
                            hit = true;
                        }
                    }
                })
                .await;
            if hit {
                attempts.remove(&id);
                marked += 1;
            }
        }
    }
    marked
}

#[cfg(test)]
include!("todo_tests.rs");
