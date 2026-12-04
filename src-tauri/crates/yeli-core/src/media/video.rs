// 媒体生成 — 视频任务运行时（建任务 → 前台预算内轮询 → 超预算转后台 → 终态回注）
//
// 生命周期沿用项目既有的「前台预算转后台」（bash/shell 同族：shell_env/executor.rs:101
// 的 `TimeoutBackgrounded`、service.rs:67 的 `已转后台\nbackground_task_id: ` 信封），
// 而不是设计稿否掉的另外两种：
//   - 纯阻塞（Hermes 官方）会撞 LLM_TOTAL_TIMEOUT_SECS=120 与 TOOL_TIMEOUT_SLOW_SECS=120；
//   - 纯后台会让 4 秒的短任务也多等一回合。
//
// 后台轮询终态经 `EVENT_TASK_STATUS` 投递给 NotificationDrainer，合成一个隐藏汇报回合
// （session_loop/notification_drainer.rs:63/106）。**注意终态字符串的取值受那个 match
// 约束**（见 task::TaskStatus::drainer_status 的注释），投错就是静默不回话。
//
// ⚠️ 真机状态：Agnes 视频队列从 2026-09-21 到 2026-09-24 持续 503 `video_queue_full`，
//   所以本文件的**成功路径只有 mock 证据**，没有一手真机证据。对面特有的取值
//   （`metadata.url`、seconds 域、size 档位）全部按未证实假设处理：写在 spec 数据表里、
//   可被配置覆盖，不硬编码进逻辑。跑通后请按修订稿 §5.3 的 checklist 复测。

use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::Duration;

use parking_lot::Mutex;

use rusqlite::{params, Connection};

use super::client;
use super::config::ResolvedEndpoint;
use super::error::{MediaError, MediaErrorKind};
use super::response::{read_poll, read_task_id};
use super::store;
use super::task::{
    next_delay_secs, MediaTask, TaskStatus, DEFAULT_FOREGROUND_BUDGET_SECS,
    DEFAULT_TASK_TIMEOUT_SECS, LIVE_STATUS_SQL_LIST,
};
use super::types::{AssetOrigin, MediaRequest, TaskPhase, TaskPoll};
use crate::runtime::history::now_secs;

/// 前台预算（秒）。R13：必须显著小于 120s 那道墙，留 30s 余量。
pub const FOREGROUND_BUDGET_SECS: u64 = DEFAULT_FOREGROUND_BUDGET_SECS;
/// 轮询退避的基准与上限。基准取 3s 是因为真机 V13 证明**轮询端点自己会 429**，
/// 起步更快只会把限流打得更死。
pub const POLL_BASE_SECS: u64 = 3;
pub const POLL_CAP_SECS: u64 = 15;

/// 运行期取消标志。按我方 task_id 索引；后台循环每轮开头查一次。
static CANCEL_FLAGS: LazyLock<Mutex<HashMap<String, bool>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// 主库路径，由 setup 注入（与 `store::ROOT`、`todo.rs` 同一套 app_data 约定）。
/// 刻意不每次从 AppHandle 现取：轮询循环与冷启动恢复都在异步上下文里到处要写库，
/// 传句柄会把 AppHandle 泛型渗进每一个纯函数。
static DB_PATH: LazyLock<Mutex<Option<std::path::PathBuf>>> = LazyLock::new(|| Mutex::new(None));

/// 在 setup 里与 `store::init_root` 成对调用。
pub fn init_db_path(app_data: &std::path::Path) {
    *DB_PATH.lock() = Some(app_data.join("data").join("yeli.db"));
}

fn mark_cancelled(task_id: &str) {
    *CANCEL_FLAGS
        .lock()
        .entry(task_id.to_string())
        .or_insert(false) = true;
}
fn is_cancelled(task_id: &str) -> bool {
    CANCEL_FLAGS.lock().get(task_id).copied().unwrap_or(false)
}
fn clear_cancel(task_id: &str) {
    CANCEL_FLAGS.lock().remove(task_id);
}

/// 用户/系统取消一个在跑的任务：置标志 + 落终态。
/// 返回 false = 该任务已是终态（幂等，不覆盖既有结论）。
pub fn cancel(task_id: &str, reason: Option<&str>) -> bool {
    let now = now_secs();
    let existing = match load_task(task_id) {
        Some(t) => t,
        None => return false,
    };
    if existing.status.is_terminal() {
        return false;
    }
    mark_cancelled(task_id);
    let mut t = existing;
    t.cancel(reason, now);
    upsert_task(&t);
    true
}

/// 一次视频调用的结果。
pub enum VideoRunOutcome {
    /// 前台预算内完成，资产已落盘
    Completed {
        stored: Vec<store::StoredMedia>,
        task: MediaTask,
    },
    /// 超预算转后台：工具立刻返回这条，后台循环继续
    Backgrounded { task: MediaTask },
}

/// 「仍在跑」的台账行查询 SQL（冷启动恢复与前端补账**共用一份**）。
///
/// 此前两处各写一遍同样的 14 列清单 + 同样的 `status IN ('queued','running')`——
/// 加一列或加一个状态时必漏一处。状态清单本身取自 `task::LIVE_STATUS_SQL_LIST`，
/// 与 `TaskStatus::is_terminal` 的一致性有机械闸（`task.rs` 的
/// `test_live_status_sql_list_matches_is_terminal`）。
///
/// ⚠️ 返回值必须在 `prepare` 之前**先绑进局部变量**（`&live_tasks_sql()` 作为临时值
/// 会在 `stmt` 借用期间被回收）。清单里只有枚举派生的字面量，无外部输入。
fn live_tasks_sql() -> String {
    format!(
        "SELECT task_id, vendor_task_id, capability, model, spec_id, session_id, prompt,
                status, progress, transport_failures, created_at, updated_at, error, asset_ids
         FROM media_tasks WHERE status IN ({}) ORDER BY created_at",
        LIVE_STATUS_SQL_LIST
    )
}

/// 建任务 + 前台预算内轮询；超预算则转交后台继续。
pub async fn run_video<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    endpoint: ResolvedEndpoint,
    req: &MediaRequest,
    session_id: &str,
) -> Result<VideoRunOutcome, MediaError> {
    let created = create_video_task(&endpoint, req, session_id).await?;
    // 落库先于轮询：进程此刻崩掉，冷启动也认得这个任务（C2c）
    upsert_task(&created);

    let budget = Duration::from_secs(FOREGROUND_BUDGET_SECS);
    match drive(&app, &endpoint, created.clone(), budget).await {
        DriveResult::Settled(t) => finish_to_assets(&endpoint, t).await,
        DriveResult::Handoff(t) => {
            // 只有交接这条臂把句柄与任务移交给后台，所以各 clone 一次：
            // 下面还要把同一个 t 作为「已转后台」的依据返回给工具层拼信封。
            spawn_background(app.clone(), endpoint.clone(), t.clone());
            Ok(VideoRunOutcome::Backgrounded { task: t })
        }
    }
}

/// 视频组端点解析：设置里的配置 → `ResolvedEndpoint`。
///
/// 工具发起与冷启动恢复**共用**这一条路——两处各写一遍的话，「设置里明明配好了，
/// 重启后任务却恢复不了」这类偏差会无声存在。
///
/// 刻意**不**检查 `enabled`：已发起的任务是花过钱的，用一个开关把它们丢掉比跑完更糟；
/// 开关只拦新发起（在 media_tools 的工具臂里判）。
pub fn resolve_video_endpoint<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
) -> Result<ResolvedEndpoint, MediaError> {
    use super::config::{preset_by_id, MediaGroup, MediaGroupConfig};
    use tauri::Manager;
    let Some(cm) = app.try_state::<crate::config::ConfigManager<R>>() else {
        return Err(MediaError::not_configured(
            "配置存储不可用，无法解析视频生成端点",
        ));
    };
    let cfg: MediaGroupConfig = cm.get(MediaGroup::Video.config_key()).unwrap_or_default();
    let preset = cfg.preset_id.as_deref().and_then(preset_by_id);
    // 密钥链**读失败**与**没存过 key** 必须分开报：把前者写成「尚未保存该组的 API Key」，
    // 用户就会去重填一个本来就在的 key，而真正坏掉的密钥链永远不会被去看。
    // （tools/mod.rs:668-681 对 degraded-ConfigManager 已是这个口径，别在新路径上退化。）
    let api_key = match crate::keyring::KeychainManager::get_api_key(
        MediaGroup::Video.keyring_account(),
    ) {
        Ok(k) => k,
        Err(e) => {
            return Err(MediaError::new(
                MediaErrorKind::Unknown,
                format!("读取系统密钥链失败: {e}。这不是「没有填写 API Key」，请先排查密钥链服务是否可用。"),
            ));
        }
    };
    cfg.resolve(preset, MediaGroup::Video, api_key.as_deref())
}

/// 建任务（一次 POST）。不轮询。
pub async fn create_video_task(
    endpoint: &ResolvedEndpoint,
    req: &MediaRequest,
    session_id: &str,
) -> Result<MediaTask, MediaError> {
    endpoint.spec.preflight(req)?;
    let call = endpoint.spec.build_video_call(&endpoint.base_url, req)?;
    let resp = client::call_control_plane(&call, &endpoint.api_key).await?;
    let json = resp.into_json()?;
    let vendor_id = read_task_id(endpoint.spec, &json)?;
    Ok(MediaTask::new(
        vendor_id.clone(),
        req.capability,
        req.model.clone(),
        endpoint.spec.id,
        session_id,
        req.prompt.clone(),
        now_secs(),
    ))
}

enum DriveResult {
    Settled(MediaTask),
    Handoff(MediaTask),
}

/// 在 `budget` 内轮询到终态。超预算返回 Handoff（**不**取消对面任务）。
async fn drive<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    endpoint: &ResolvedEndpoint,
    task: MediaTask,
    budget: Duration,
) -> DriveResult {
    let mut hook = |t: &MediaTask| emit_progress(app, t);
    drive_with_hook(endpoint, task, budget, &mut hook).await
}

/// 与 AppHandle 解耦的轮询核。刻意留出这个缝：前台预算转后台（C2）、预算内当轮出
/// 结果（C2b）、取消后不再轮询（C4）三条验收都能在**没有 Tauri 上下文**的情况下判定，
/// 否则它们就只能靠真机排队碰运气。
///
/// `+ Send` 不是装饰：钩子的类型会渗进 `drive`→`run_video` 的 future，缺了它整条
/// 视频链就是 `!Send`，**任何** `Send` 执行器都 await 不了它（工具臂所在的
/// `run_turn` 正是这种上下文）。本文件此前没暴露这点，只因没有调用方在 Send
/// 上下文里 await 过 `run_video`。
async fn drive_with_hook(
    endpoint: &ResolvedEndpoint,
    mut task: MediaTask,
    budget: Duration,
    on_progress: &mut (dyn FnMut(&MediaTask) + Send),
) -> DriveResult {
    let started = std::time::Instant::now();
    let mut attempt = 0u32;
    loop {
        if is_cancelled(&task.task_id) {
            clear_cancel(&task.task_id);
            task.cancel(Some("已取消"), now_secs());
            upsert_task(&task);
            return DriveResult::Settled(task);
        }
        let poll = poll_once(endpoint, &task).await;
        let keep_going = task.apply_poll(poll, now_secs());
        upsert_task(&task);
        on_progress(&task);
        if !keep_going {
            return DriveResult::Settled(task);
        }
        if started.elapsed() >= budget {
            return DriveResult::Handoff(task);
        }
        // 只有传输失败才拉长间隔；正常推进用基准值，避免把预算白等掉
        attempt = if task.transport_failures > 0 {
            attempt + 1
        } else {
            0
        };
        let delay = next_delay_secs(attempt, POLL_BASE_SECS, POLL_CAP_SECS);
        let remaining = budget.saturating_sub(started.elapsed());
        let nap = Duration::from_secs(delay).min(remaining.max(Duration::from_millis(250)));
        sleep_cancellable(&task.task_id, nap).await;
    }
}

async fn poll_once(endpoint: &ResolvedEndpoint, task: &MediaTask) -> TaskPoll {
    let Some(url) = endpoint.poll_url(&task.task_id, &task.model) else {
        return TaskPoll {
            status: TaskPhase::Failed,
            progress: None,
            assets: Vec::new(),
            error: Some(format!(
                "{} 未声明轮询路径，无法跟进任务",
                endpoint.spec.label
            )),
            transport_error: false,
        };
    };
    let call = super::spec::VendorCall {
        method: super::spec::HttpMethod::Get,
        url,
        body: None,
    };
    match client::call_control_plane(&call, &endpoint.api_key).await {
        Ok(resp) => match resp.into_json() {
            Ok(json) => {
                let mut poll = read_poll(endpoint.spec, &json);
                // 对面报完成但一个资产都取不到 = 过期/字段猜错，不能当成功
                if poll.status == TaskPhase::Completed && poll.assets.is_empty() {
                    poll.status = TaskPhase::Expired;
                    poll.error = Some("任务已完成但响应里取不到资产地址".to_string());
                }
                poll
            }
            Err(e) => TaskPoll {
                status: TaskPhase::Running,
                progress: None,
                assets: Vec::new(),
                error: Some(e.message.clone()),
                transport_error: e.retryable,
            },
        },
        Err(e) => TaskPoll::transport_failure(e.message),
    }
}

/// 转后台：短预算已完成的部分作废，重新给一个总超时继续跑。
fn spawn_background<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    endpoint: ResolvedEndpoint,
    task: MediaTask,
) {
    let origin_thread_id = crate::orchestrator::task_origin::current_thread_id(&task.session_id);
    tauri::async_runtime::spawn(async move {
        let id = task.task_id.clone();
        // 后台不再受「前台预算」约束，但仍受**总超时**约束（否则一个卡死的对面
        // 会让轮询打到天荒地老，且每次都吃 V13 那个限流）
        let mut t = task;
        let deadline = t.created_at + DEFAULT_TASK_TIMEOUT_SECS;
        let mut attempt = t.transport_failures;
        loop {
            if is_cancelled(&id) {
                clear_cancel(&id);
                t.cancel(Some("已取消"), now_secs());
                break;
            }
            if now_secs() > deadline {
                t.status = TaskStatus::Expired;
                t.error = Some("超过任务总超时仍未完成".to_string());
                t.updated_at = now_secs();
                break;
            }
            let poll = poll_once(&endpoint, &t).await;
            if !t.apply_poll(poll, now_secs()) {
                break;
            }
            upsert_task(&t);
            emit_progress(&app, &t);
            attempt = if t.transport_failures > 0 {
                attempt + 1
            } else {
                0
            };
            let secs = next_delay_secs(attempt, POLL_BASE_SECS, POLL_CAP_SECS);
            sleep_cancellable(&id, Duration::from_secs(secs)).await;
        }
        upsert_task(&t);
        // 终态也要广播进度：轮询循环在 `apply_poll` 判终时是直接 break 的，
        // 少了这一条，后台任务的前端卡片会永远停在「生成中」——而这条卡片上的
        // 取消按钮是唯一能让用户停掉它的入口（前台 drive_with_hook 本来就每轮都发）
        emit_progress(&app, &t);
        let result = if t.status == TaskStatus::Done {
            finish_to_assets(&endpoint, t.clone()).await.ok()
        } else {
            None
        };
        if let Some(VideoRunOutcome::Completed { stored, task }) = result {
            // 前台路径会自己 broadcast（工具臂里），后台没有工具臂——不广播的话
            // 用户看不到这条视频，只能等模型在汇报回合里提它（一条事件的事，
            // 但少了它，「转后台」就等于把结果从会话里弄丢）
            super::broadcast_generated(&app, task.capability.as_str(), &stored);
            notify_terminal(&app, &task, stored.len() as u32, None, origin_thread_id).await;
            return;
        }
        notify_terminal(&app, &t, 0, t.error.clone(), origin_thread_id).await;
    });
}

/// 下载并落盘一个已完成任务的资产；失败则把任务改回 Failed（不能虚报 Done）。
async fn finish_to_assets(
    endpoint: &ResolvedEndpoint,
    mut task: MediaTask,
) -> Result<VideoRunOutcome, MediaError> {
    let poll_url = endpoint.poll_url(&task.task_id, &task.model);
    let json: serde_json::Value = match &poll_url {
        Some(url) => {
            let call = super::spec::VendorCall {
                method: super::spec::HttpMethod::Get,
                url: url.clone(),
                body: None,
            };
            client::call_control_plane(&call, &endpoint.api_key)
                .await?
                .into_json()?
        }
        None => serde_json::Value::Null,
    };
    let poll = read_poll(endpoint.spec, &json);
    if poll.assets.is_empty() {
        task.status = TaskStatus::Failed;
        task.error = Some("完成态响应里取不到视频地址".to_string());
        upsert_task(&task);
        return Err(MediaError::new(
            MediaErrorKind::EmptyResult,
            task.error.clone().unwrap(),
        ));
    }
    let mut stored = Vec::new();
    for asset in &poll.assets {
        let bytes = match &asset.origin {
            AssetOrigin::Inline(b) => b.clone(),
            AssetOrigin::RemoteUrl(u) => client::download(u, &endpoint.api_key).await?,
        };
        stored.push(store::admit(&bytes, super::types::AssetKind::Video)?);
    }
    task.asset_ids = stored.iter().map(|s| s.id.clone()).collect();
    task.status = TaskStatus::Done;
    task.progress = Some(100);
    task.updated_at = now_secs();
    upsert_task(&task);
    Ok(VideoRunOutcome::Completed { stored, task })
}

/// 终态回注：投 `EVENT_TASK_STATUS`，由 NotificationDrainer 合成隐藏汇报回合。
///
/// 刻意带 `cancel_source`：用户主动取消时 `should_notify`（drainer:36）会过滤掉，
/// 不生成多余回合 —— 这是既有语义，不能在这里破坏。
async fn notify_terminal<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    task: &MediaTask,
    asset_count: u32,
    error: Option<String>,
    origin_thread_id: Option<String>,
) {
    let user_cancelled = task.status == TaskStatus::Cancelled;
    let payload = crate::orchestrator::worker::TaskStatusEvent {
        task_id: task.task_id.clone(),
        adapter_name: format!("media:{}", task.spec_id),
        session_id: task.session_id.clone(),
        origin_thread_id,
        status: task.status.drainer_status().to_string(),
        summary: Some(summary_line(task, asset_count, error.as_deref())),
        result: None,
        cancel_source: if user_cancelled {
            Some("user".to_string())
        } else {
            None
        },
    };
    crate::session_loop::notification_drainer::publish_task_status(app, payload).await;
}

fn summary_line(task: &MediaTask, asset_count: u32, error: Option<&str>) -> String {
    match task.status {
        TaskStatus::Done => format!(
            "视频生成完成（{}），{} 个文件已落盘，可用 {} 等引用取用",
            task.model,
            asset_count,
            task.asset_ids.first().cloned().unwrap_or_default()
        ),
        TaskStatus::Cancelled => "用户取消了视频生成任务".to_string(),
        other => format!(
            "视频生成未成功（{}/{}）：{}",
            task.model,
            other.as_str(),
            error.unwrap_or("供应商未给出原因")
        ),
    }
}

/// 进度广播。前端 `agent://progress` 的 payload 里**没有百分比字段**（修订稿 §6），
/// 所以这里发一条媒体专属事件而不是硬塞进那个协议 —— 扩协议是独立一步，别顺手改。
///
/// 带 `capability`/`model` 是有意的：事件**先于**任何一次 RPC 拉取到达，
/// 只给 taskId 的话，卡片就只能显示一个空标题或现编一个——而任务卡上写的必须是
/// 真实在跑的那件事。刻意不带 `prompt`：那是用户原文，每 3–15 秒广播一次不值得。
fn emit_progress<R: tauri::Runtime>(app: &tauri::AppHandle<R>, task: &MediaTask) {
    use tauri::Emitter;
    let _ = app.emit(
        crate::events::EVENT_MEDIA_TASK_PROGRESS,
        serde_json::json!({
            "taskId": task.task_id,
            "status": task.status.as_str(),
            "progress": task.progress,
            "sessionId": task.session_id,
            "capability": task.capability,
            "model": task.model,
        }),
    );
}

async fn sleep_cancellable(task_id: &str, dur: Duration) {
    let mut ticker = tokio::time::interval(Duration::from_millis(500));
    let deadline = tokio::time::Instant::now() + dur;
    loop {
        ticker.tick().await;
        if is_cancelled(task_id) || tokio::time::Instant::now() >= deadline {
            return;
        }
    }
}

// ─────────────────────────── 持久化（media_tasks 表） ───────────────────────────
//
// 连接方式沿用 `ai_chat/tools/todo.rs:130` 的既有先例：按 app_data 路径自开一个
// rusqlite 连接。为什么不塞进 AnimaState：那条路径要求每个调用点都拿到 tauri State，
// 而冷启动恢复、工具分发、设置页三处都有；沿用 todo 的做法是本项目已经跑通过的样子。

fn db_path() -> Option<std::path::PathBuf> {
    DB_PATH.lock().clone()
}

fn conn() -> Option<Connection> {
    let path = db_path()?;
    // 打不开时 `open_db_or_none` 已经把带原因的留痕写进日志层 ⇒ 这里返回 `None` 不再等于"悄无声息"。
    let c = crate::db_open::open_db_or_none(&path, "媒体任务")?;
    // WAL + busy_timeout：这张表和会话/记忆共用主库，冷启动恢复与前台轮询会同时写
    if let Err(e) = c.execute_batch("PRAGMA journal_mode=WAL; PRAGMA busy_timeout=5000;") {
        tracing::warn!(
            "WAL / busy_timeout 没设上 ⇒ 冷启动恢复与前台轮询并发写会报 database is locked：{e}"
        );
    }
    Some(c)
}

pub fn upsert_task(task: &MediaTask) {
    let Some(c) = conn() else { return };
    let row = task.to_row();
    // 只更新会变的那些列；`INSERT OR REPLACE` 会把没列出的列写成默认值，
    // 所以这里显式列出全部可变量。
    if let Err(e) = c.execute(
        "INSERT INTO media_tasks (
            task_id, vendor_task_id, capability, model, spec_id, session_id, prompt,
            status, progress, transport_failures, created_at, updated_at, error, asset_ids
         ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)
         ON CONFLICT(task_id) DO UPDATE SET
            status = excluded.status,
            progress = excluded.progress,
            transport_failures = excluded.transport_failures,
            updated_at = excluded.updated_at,
            error = excluded.error,
            asset_ids = excluded.asset_ids",
        params![
            row.task_id,
            row.vendor_task_id,
            row.capability,
            row.model,
            row.spec_id,
            row.session_id,
            row.prompt,
            row.status,
            row.progress,
            row.transport_failures,
            row.created_at,
            row.updated_at,
            row.error,
            row.asset_ids
        ],
    ) {
        tracing::warn!(target: "MediaVideo", "任务状态 upsert 失败（库里还是旧状态）: {e}");
    }
}

pub fn load_task(task_id: &str) -> Option<MediaTask> {
    let c = conn()?;
    let mut stmt = c
        .prepare(
            "SELECT task_id, vendor_task_id, capability, model, spec_id, session_id, prompt,
                    status, progress, transport_failures, created_at, updated_at, error, asset_ids
             FROM media_tasks WHERE task_id = ?1",
        )
        .ok()?;
    stmt.query_row(params![task_id], row_to_task).ok()
}

fn row_to_task(r: &rusqlite::Row<'_>) -> rusqlite::Result<MediaTask> {
    let status_str: String = r.get(7)?;
    let asset_ids: String = r.get(13)?;
    Ok(MediaTask {
        task_id: r.get(0)?,
        vendor_task_id: r.get(1)?,
        capability: r.get(2)?,
        model: r.get(3)?,
        spec_id: r.get(4)?,
        session_id: r.get(5)?,
        prompt: r.get(6)?,
        status: match status_str.as_str() {
            "done" => TaskStatus::Done,
            "failed" => TaskStatus::Failed,
            "expired" => TaskStatus::Expired,
            "cancelled" => TaskStatus::Cancelled,
            "running" => TaskStatus::Running,
            _ => TaskStatus::Queued,
        },
        progress: r.get::<_, Option<i64>>(8)?.map(|v| v.clamp(0, 100) as u8),
        transport_failures: r.get::<_, i64>(9)?.max(0) as u32,
        created_at: r.get(10)?,
        updated_at: r.get(11)?,
        error: r.get(12)?,
        asset_ids: serde_json::from_str(&asset_ids).unwrap_or_default(),
    })
}

/// 冷启动恢复（验收 C2c）：把未超时、未终态的任务重新挂上轮询。
/// 已超时的直接结算成 Expired —— 让它们躺在表里假装在跑是最坏的结果。
pub fn reattach_pending<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    endpoint_resolver: impl Fn(&str) -> Option<ResolvedEndpoint>,
) {
    let Some(c) = conn() else { return };
    let now = now_secs();
    let mut tasks = Vec::new();
    let sql = live_tasks_sql();
    if let Ok(mut stmt) = c.prepare(&sql) {
        if let Ok(rows) = stmt.query_map([], row_to_task) {
            tasks = rows.filter_map(Result::ok).collect();
        }
    }
    for t in tasks {
        if super::task::settle_stale(&t, now, DEFAULT_TASK_TIMEOUT_SECS).is_some() {
            let mut stale = t.clone();
            stale.status = TaskStatus::Expired;
            stale.error = Some("应用重启前未完成的已超时任务".to_string());
            stale.updated_at = now;
            upsert_task(&stale);
            continue;
        }
        let Some(endpoint) = endpoint_resolver(&t.spec_id) else {
            // 配置被删/改过：不猜，结算掉并留痕。留着它只会每轮冷启动重试一次
            let mut orphan = t.clone();
            orphan.status = TaskStatus::Failed;
            orphan.error = Some(format!("无法恢复：供应商 {} 的配置已不可用", t.spec_id));
            orphan.updated_at = now;
            upsert_task(&orphan);
            continue;
        };
        emit_progress(app, &t);
        spawn_background(app.clone(), endpoint, t);
    }
}

/// 列出**仍在跑**的任务（queued/running），供前端冷启动时补齐任务卡。
///
/// 为什么需要这条 RPC：进度只在事件里发一次，而事件**不补发**——聊天窗口在
/// 任务运行期间被关掉/重开（或 app 重启）后，光靠事件那张卡就永远不出现了，
/// 于是用户既看不到进度也点不到取消，只能等模型在汇报回合里提一句。
pub fn list_live_tasks() -> Vec<MediaTask> {
    let Some(c) = conn() else { return Vec::new() };
    let sql = live_tasks_sql();
    let Ok(mut stmt) = c.prepare(&sql) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([], row_to_task) else {
        return Vec::new();
    };
    rows.filter_map(Result::ok).collect()
}

/// 终态任务的保留天数。**30 天不是随手拍的数**：`session_loop/perception/store.rs:37`
/// 的 `DECISIONS_RETENTION_DAYS` 就是 30（同文件 `:34` 的 `STATS_RETENTION_DAYS` 是 90）。
/// 台账与"关怀决策"同粒度（都是短期运行记录，不是用户的记忆档），故取前者，
/// 并沿用邻居的形状：`purge_*(conn, now - RETENTION_DAYS * 86_400)` 返回删除条数。
pub const TASKS_RETENTION_DAYS: i64 = 30;

/// 清理超期的**终态**台账行，返回删除条数。冷启动调一次（`lib.rs` 接在
/// `reattach_pending` 之后——先让恢复路径把该结算的结算掉，再清）。
///
/// 为什么这条**不需要等运行时数据**就能做（与评审 R8 的 `chat_history` retention 划开）：
/// 终态行只剩两个读点，而两者对「行不存在」的答复与「已是终态」**逐字一致**——
/// `cancel()` 见 `load_task` 为 None 直接 `return false`（与"已终态、不覆盖既有结论"
/// 同一个返回值），`is_terminal()` 用 `unwrap_or(true)`。前端的任务卡只来自
/// `list_live_tasks()`（非终态），所以 30 天前的终态行没有任何读者。
/// 该前提由 `missing_ledger_rows_answer_like_terminal_ones` 测着，不是靠这段注释自证。
///
/// 失败方向是安全的：连接拿不到或 SQL 报错都返回 0 = **多留一些行**，不是多删。
/// （邻居 `purge_decisions_before` 返回 `Result` 是因为它的调用方在一条 `?` 链上；
/// 这里是启动路径的尽力清理，不该把错误带出去。）
///
/// ⚠️ 唯一被删掉的信息是**归属**：`asset_ids` 记着"这个任务产出了哪些文件"，逾期的终态行
/// 一删就问不出来了。今天没有读者（全仓没有任何"按任务清媒体桶"的路径，媒体 bucket 也
/// 根本没有清理入口），所以这不构成回归；但**将来要做产物清理时不能只靠这张表**——
/// 得按 bucket 枚举（`v16` 迁移注释警告的是同一件事的整表版本）。
///
/// 时钟不开放给这条签名（启动路径没有资格挑一个"现在"）；可注入的是
/// `prune_terminal_before`，测试用它。
pub fn prune_terminal_tasks() -> usize {
    match conn() {
        Some(c) => {
            let before = now_secs() - TASKS_RETENTION_DAYS * 86_400;
            prune_terminal_before(&c, before)
        }
        None => 0,
    }
}

/// 删「终态且 `updated_at` 严格早于 `before`」的行，返回删除条数。
///
/// 按 `updated_at`（终态落定时刻）而不是 `created_at`：一个跑了很久才超时结算的任务，
/// 按 `created_at` 会被立刻删掉。判据取严格 `<` ⇒ 恰好到期的那一行本轮保留。
/// 索引走 `idx_media_tasks_status_created` 的 status 前缀；终态行本就是少数，
/// 不为一条启动清理另立索引。清单里只有 `LIVE_STATUS_SQL_LIST` 的字面量，无外部输入。
fn prune_terminal_before(c: &Connection, before: i64) -> usize {
    let sql = format!(
        "DELETE FROM media_tasks WHERE status NOT IN ({}) AND updated_at < ?1",
        LIVE_STATUS_SQL_LIST
    );
    c.execute(&sql, params![before]).unwrap_or(0)
}

/// 供工具层判断「这个任务还活着吗」（避免取消后又被别的路径改写）。
pub fn is_terminal(task_id: &str) -> bool {
    load_task(task_id)
        .map(|t| t.status.is_terminal())
        .unwrap_or(true)
}

#[cfg(test)]
mod tests;
