// src-tauri/src/orchestrator/process_manager.rs
// 所属层级：L3 Agent 核心层
// 职责：SDK 委托任务管理 — spawn / monitor_sdk / cancel / collect / list / cleanup / shutdown
// 对应规则：限制.md #73（文件头注释）、#12（禁 unwrap/expect/panic）、#15（tokio 锁）、#16（长任务可取消）
//
// 设计说明：
//   1. SdkClient 驱动每任务独立的 Node 桥接进程，本模块负责任务簿记 + 事件转发 + 取消/超时兜底。
//   2. cancel_flag 记录请求并主动唤醒静默 IO；cancelling 不是终态。
//      monitor 关闭进程后在 status 锁内提交匹配的 result/终态，取消不会伪报成功。

use super::acp::client::AcpCancellation;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration as StdDuration;

use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::Mutex;
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio::time::sleep;
use ts_rs::TS;

use super::acp::{
    ApprovalMode, ConfirmPopupPermissionAsker, ContentBlock, PermissionPolicy, SessionUpdate,
};
use super::briefing::build_delegation_prompt;
#[cfg(test)]
use super::briefing::COMPLETION_GATE_PROMPT;
use super::commands::validate_cwd;
use super::delegation_report::{map_stop_reason, redact_diagnostic};
use super::sdk_client::{validate_agent, SdkClient, SdkEvent, SdkRuntime};
use super::session_store::{SessionRecorder, SessionStore};
use super::transcript::transcript_event;
use super::worker::{
    DelegationResult, DelegationStatus, ExternalTaskHandle, TaskBriefing, TaskStatusEvent,
};
use crate::events::{
    TaskProgressEvent, TaskTranscriptEvent, EVENT_TASK_PROGRESS, EVENT_TASK_SESSION,
    EVENT_TASK_TRANSCRIPT,
};
use yeli_protocol::{DelegationSessionRecord, NativeSessionRef, OpenNativeHint};

// ─── 本机 CLI agent 发现 ─────────────────────────────────────────

/// 只读发现接口：白名单派生，UI 展示「可用 Agent」
#[derive(Clone, serde::Serialize, serde::Deserialize, TS)]
#[ts(export)]
pub struct AgentDescriptor {
    pub name: String,
    /// 解析到的 CLI 可执行绝对路径（不可用时为命令名）
    pub command: String,
    pub default_args: Vec<String>,
    pub available: bool,
    /// 当前白名单统一为本机 CLI
    pub kind: String,
    /// 不可用时的实际原因 + 安装指引（available=true 时为空串）
    pub install_hint: String,
}

pub fn list_agents(resource_dir: Option<&std::path::Path>) -> Vec<AgentDescriptor> {
    super::agent_registry::ensure_availability();
    super::sdk_client::AGENT_WHITELIST
        .iter()
        .map(
            |entry| match super::sdk_client::SdkRuntime::resolve(resource_dir, entry) {
                Ok(runtime) => AgentDescriptor {
                    name: entry.name.to_string(),
                    command: runtime
                        .cli_path
                        .as_ref()
                        .map(|path| path.to_string_lossy().into_owned())
                        .unwrap_or_else(|| entry.cli.unwrap_or(entry.name).to_string()),
                    default_args: vec![runtime.bridge.to_string_lossy().into_owned()],
                    available: true,
                    kind: "cli".to_string(),
                    install_hint: String::new(),
                },
                Err(reason) => AgentDescriptor {
                    name: entry.name.to_string(),
                    command: entry.cli.unwrap_or(entry.name).to_string(),
                    default_args: Vec::new(),
                    available: false,
                    kind: "cli".to_string(),
                    install_hint: reason,
                },
            },
        )
        .collect()
}

// ─── 内部任务状态 ────────────────────────────────────────────────

struct ManagedTask {
    /// SDK 桥接客户端：负责 Node 进程生命周期 + 事件循环。
    /// P0 重构（2026-08-22）：launch 改为后台异步执行（spawn 立即返回 handle），
    /// client 在 launch 成功后回填；期间为 None（cancel/collect 只依赖标志与状态）。
    client: Mutex<Option<Arc<SdkClient>>>,
    adapter_name: String,
    session_id: String,
    /// spawn 入口捕获的真实逻辑线程；None = 非回合内派发（前端 IPC 冷线程等）。
    origin_thread_id: Option<String>,
    objective: String,
    workspace_root: String,
    forbidden_paths: Vec<PathBuf>,
    started_at: u64,
    result: Arc<Mutex<Option<DelegationResult>>>,
    status: Arc<Mutex<String>>,
    /// 请求状态 + 唤醒信号，贯穿 launch / retry / prompt；并非终态标记。
    cancel_flag: Arc<AcpCancellation>,
    /// 用户取消来源；终态事件沿用现有 cancel_source wire 字段。
    cancel_source: Arc<Mutex<Option<String>>>,
    /// 任务级完成通知（codex RunningTask.done 模式，2026-08-24）：终态时
    /// notify_waiters + notify_one，等待者（collect_result / task action=output 回填）只等
    /// 自己的任务。此前全局共享一个 Notify + notify_one：多任务并发时唤醒可能被
    /// 别的任务的等待者消费（错配唤醒），本任务等待者最坏要等到 300s deadline
    /// ——子代理委托「30 分钟才拿到结果」的主因之一。
    done: Arc<Notify>,
    /// monitor_sdk_task 的 JoinHandle：用于 shutdown 时 abort
    monitor_handle: Mutex<Option<JoinHandle<()>>>,
    /// Phase 2(a) 观测（2026-09-18）：子代理 mutation 尝试账本。`event_sink` 累加，
    /// `collect_result` 的**既有 isolation 站点**消费（同一纯函数、同一站点，只落日志）。
    /// **纯观测**——不改 status / file_changes / boundary_violations。生命周期随任务
    /// （`cleanup_finished` 移除任务时一并释放）。
    mutation_log: Arc<std::sync::Mutex<crate::orchestrator::subagent_attempts::AttemptLog>>,
    /// 外部 agent 原生会话引用（SDK 桥上报）。std Mutex：事件 sink 是同步闭包。
    /// live_url 仅存于此内存态，永不落盘。
    native_session: Arc<std::sync::Mutex<Option<NativeSessionRef>>>,
    /// 委托会话档案记录器（record.json + transcript.jsonl）。app_data_dir 不可用时为 None，
    /// 只损失持久化观测，不影响任务执行。
    recorder: Option<Arc<SessionRecorder>>,
}

// ─── ProcessManager ──────────────────────────────────────────────

/// monitor 单轮结果：Done = 已做终态簿记（正常结束）；EmptyRun = 检出空跑
/// （end_turn 且零输出），未做任何簿记，调用方可换新 client 重试一次；
/// Crashed = 检出子进程崩溃（非主动杀的死亡），未做任何簿记，调用方退避后重启（额度内）。
enum MonitorOutcome {
    Done,
    EmptyRun,
    Crashed,
}

/// 崩溃自动重启上限（2026-11-02 看护三件套，防重启风暴——Jan 反复拉起教训：
/// 无上限的崩溃重启循环会把一个崩溃病态 agent 变成常驻资源黑洞）。
/// 超限后按任务失败收尾（monitor 侧的崩溃日志 + diagnostic 会说明死因）。
const MAX_CRASH_RESTARTS: u32 = 2;

/// 崩溃重启退避：5s → 15s（指数）。恒定短间隔的反复拉起等于重启风暴；
/// 每次重启都经 emit_log 落盘可观测。纯函数便于单测。
fn crash_restart_backoff(restart: u32) -> StdDuration {
    match restart {
        1 => StdDuration::from_secs(5),
        _ => StdDuration::from_secs(15),
    }
}

fn now_millis() -> u64 {
    crate::runtime::history::now_ms() as u64
}

pub struct ProcessManager {
    tasks: Mutex<HashMap<String, Arc<ManagedTask>>>,
    #[cfg(test)]
    reject_tools_for_test: bool,
}

impl Default for ProcessManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ProcessManager {
    /// 创建 ProcessManager（无参 — 不再依赖 AdapterRegistry）
    pub fn new() -> Self {
        Self {
            tasks: Mutex::new(HashMap::new()),
            #[cfg(test)]
            reject_tools_for_test: false,
        }
    }

    // ── spawn ─────────────────────────────────────────────────

    pub async fn spawn<R: tauri::Runtime>(
        &self,
        app: AppHandle<R>,
        adapter_name: String,
        briefing: TaskBriefing,
    ) -> Result<ExternalTaskHandle, String> {
        // task-local 不跨 spawn_blocking：入口只读一次，启动失败/空跑重试/崩溃重启沿用同一身份。
        let origin_thread_id = super::task_origin::current_thread_id(&briefing.session_id);
        let task_id = briefing.task_id.clone();
        let session_id = briefing.session_id.clone();

        let entry = validate_agent(&adapter_name, briefing.adapter_cmd.as_deref())?;
        let resource_dir = app.path().resource_dir().ok();
        let runtime = tokio::task::spawn_blocking(move || {
            SdkRuntime::resolve(resource_dir.as_deref(), entry)
        })
        .await
        .map_err(|e| format!("检测本机执行器失败: {e}"))??;
        let base = entry.name.to_string();

        // 1.1 工作区根校验（L4-3，R4.4.4）：workspace_root 可能来自 LLM 工具参数
        // （task action=create）或前端 TaskBriefing（orchestrator_spawn），两个入口都未经校验。
        // 与 run_project_command 同款 validate_cwd：必须是存在的绝对路径目录，
        // 且不得指向系统关键目录（否则 AutoApprove 策略下 prompt 注入 C:\Windows 即获写权限）。
        // spawn 内统一校验，一次覆盖两个调用入口。
        validate_cwd(&briefing.workspace_root.to_string_lossy())?;

        // 2. 组装权限策略：AutoApprove + 工作区根 + 禁止路径
        // L4-6: forbidden_paths 统一绝对化 —— 调用方可传相对路径（前端 TaskBriefing /
        // LLM task action=create 都传 .git / node_modules / dist），而 check_write_path /
        // check_read_path / detect_out_of_scope_changes 都用 absolute.starts_with(forbidden)
        // 前缀匹配，相对路径永不命中绝对路径 → 禁路径形同虚设（agent 可自由改 .git/）。
        // 在权限边界（spawn）一次性绝对化，任何调用方都被覆盖；结果存 ManagedTask 供 collect 复用。
        let forbidden_paths: Vec<PathBuf> = briefing
            .forbidden_paths
            .iter()
            .map(|p| {
                if p.is_absolute() {
                    super::isolation::normalize_path(p)
                } else {
                    super::isolation::normalize_path(&briefing.workspace_root.join(p))
                }
            })
            .collect();
        // 权限请求**跟随全局写确认开关**——不新增配置键。
        //   auto（tools.confirmWrites=false，默认）→ AutoApprove：与历史行为完全一致（不弹窗）
        //   confirm（true）或 ConfigManager 降级 → AskUser：弹窗问用户，30s 超时 fail-closed 拒绝
        //   （降级态取"确认开启"是 `resolve_confirm_writes` 的既有 fail-closed 口径，与工具门一致）
        let approval_mode =
            resolve_sdk_approval_mode(crate::ai_chat::tools::resolve_confirm_writes(&app));
        #[cfg(test)]
        let approval_mode = if self.reject_tools_for_test {
            ApprovalMode::RejectAll
        } else {
            approval_mode
        };
        let policy = PermissionPolicy {
            forbidden_paths: forbidden_paths.clone(),
            workspace_root: briefing.workspace_root.clone(),
            mode: approval_mode,
        };
        // AskUser 模式的用户裁决器：复用既有确认弹窗（tool://confirm-required）+ 30s fail-closed 等待。
        // 仅在 AskUser 下会被调用；AutoApprove 不读它。
        let permission_asker: std::sync::Arc<dyn crate::orchestrator::acp::PermissionAsker> =
            std::sync::Arc::new(ConfirmPopupPermissionAsker {
                app: app.clone(),
                session_id: session_id.clone(),
            });

        // 2.5 Git 历史快照：任务启动时记录 workspace HEAD，任务完成后 HEAD 变化 →
        // 外部 Agent 提交了本地 Git → 生成 agent-space 历史节点（不扫描未参与的项目）。
        let head_before = crate::git_history::git_head(&briefing.workspace_root);

        // 3. 簿记先行：立即注册 ManagedTask（client 延后回填）并返回 handle。
        // P0 重构（2026-08-22）：spawn 不再等待 launch（此前 .await launch 的
        // spawn_blocking，launch 卡住时整个 IPC 挂起——前端 delegateTask 等待中）。
        // handle 的四个字段（task_id/adapter/session_id/started_at）在 launch 前已知，
        // 立即返回；launch 成败经 TaskStatusEvent 异步通知（failed 分支见下方闭包）。
        let now_ms = now_millis();

        let result = Arc::new(Mutex::new(None));
        let status = Arc::new(Mutex::new("running".to_string()));
        let cancel_flag = Arc::new(AcpCancellation::default());
        let done = Arc::new(Notify::new());

        // 委托会话档案：受理即落 record.json（running），任务执行中持续追加 transcript。
        // app_data_dir 不可用只降级观测，不阻断委托。
        let recorder = app
            .path()
            .app_data_dir()
            .ok()
            .map(|dir| SessionStore::new(dir.join("delegations")))
            .and_then(|store| {
                store.start(DelegationSessionRecord {
                    task_id: task_id.clone(),
                    session_id: session_id.clone(),
                    origin_thread_id: origin_thread_id.clone(),
                    adapter_name: base.clone(),
                    objective: briefing.objective.trim().chars().take(200).collect(),
                    workspace_root: briefing.workspace_root.to_string_lossy().into_owned(),
                    status: "running".into(),
                    started_at: now_ms,
                    finished_at: None,
                    native_session_id: None,
                    native_background_id: None,
                    native_log_path: None,
                    summary: None,
                    transcript_path: None,
                })
            })
            .map(Arc::new);

        let task = Arc::new(ManagedTask {
            client: Mutex::new(None),
            adapter_name: base.clone(),
            session_id: session_id.clone(),
            origin_thread_id: origin_thread_id.clone(),
            objective: briefing.objective.trim().chars().take(80).collect(),
            workspace_root: briefing.workspace_root.to_string_lossy().to_string(),
            forbidden_paths: forbidden_paths.clone(),
            started_at: now_ms,
            result: result.clone(),
            status: status.clone(),
            cancel_flag: cancel_flag.clone(),
            cancel_source: Arc::new(Mutex::new(None)),
            done: done.clone(),
            monitor_handle: Mutex::new(None),
            mutation_log: Arc::new(std::sync::Mutex::new(
                crate::orchestrator::subagent_attempts::AttemptLog::new(),
            )),
            native_session: Arc::new(std::sync::Mutex::new(None)),
            recorder: recorder.clone(),
        });

        self.tasks
            .lock()
            .await
            .insert(task_id.clone(), task.clone());

        // 3.5 P1（2026-08-22）：受理即广播 started。此前 started 在后台 launch
        //（initialize + session/new，opencode 冷启动可达 30s）完成后才发——agent-space
        // 委托执行卡要等整个冷启动才出现，用户感知「派发后 30 秒无反应」。
        // launch 失败仍由 emit_launch_failure 的 failed 事件兜底（事件序 started → failed）。
        crate::session_loop::notification_drainer::publish_task_status(
            &app,
            TaskStatusEvent {
                task_id: task_id.clone(),
                adapter_name: base.clone(),
                session_id: session_id.clone(),
                origin_thread_id: origin_thread_id.clone(),
                status: "started".to_string(),
                summary: Some(briefing.objective.clone()),
                result: None,
                cancel_source: None,
            },
        )
        .await;
        if let Some(recorder) = &recorder {
            if let Err(e) = app.emit(EVENT_TASK_SESSION, recorder.snapshot()) {
                crate::emit_log(&app, "warn", "SDK", &format!("emit task-session 失败: {e}"));
            }
        }

        // 组装 prompt_text（briefing 在 monitor 之前取好字段）
        // L4-3：timeout 钳制到 [5, 3600]s —— LLM 传 0 秒会瞬间超时，传超大值会无限挂起
        //（monitor 的 send_prompt select 依赖此 timeout 兜底）。默认 300s 落在区间内不变。
        let timeout_duration = StdDuration::from_secs(briefing.timeout_secs.clamp(5, 3600));
        // 完成门注入（completionRequirement）：objective + 结构化完成约束 + 可选上下文。
        // 两个入口（LLM task action=create / 前端 orchestrator_spawn）都在此统一组装。
        let prompt_text = build_delegation_prompt(&briefing);

        // 4. 后台任务：单一 current-thread runtime 驱动 launch + monitor 完整生命周期。
        // P0 重构（2026-08-22）：此前 launch 与 monitor 各起一个临时 runtime，client 的
        // AsyncFd/stderr-drain 任务注册在 launch runtime 上，该 runtime 随 launch 闭包结束
        // 被 drop —— 跨 runtime 资源转移导致 monitor 的 read/write 永远 Pending（生产事故：
        // 委托任务永久挂起、300s 超时不触发）。现在 launch 与 monitor 共享同一个存活的
        // runtime，IO 注册与 timer 驱动全程有效；runtime 生命周期 = 任务生命周期。
        let tid = task_id.clone();
        let a_name = base.clone();
        let s_id = session_id.clone();
        let t_app = app.clone();
        // 任务级完成通知（见 ManagedTask.done 注释）：monitor / launch-failure 终态
        // 只唤醒本任务等待者，替代原全局共享 task_completed
        let notify = done;
        let cancel_for_monitor = cancel_flag.clone();
        let cancel_source_for_monitor = task.cancel_source.clone();
        let objective_for_monitor = briefing.objective.clone();
        let ws_root_for_monitor = briefing.workspace_root.clone();
        let client_slot = task.clone();
        let launch_cwd = briefing.workspace_root.clone();
        let monitor_handle = tokio::task::spawn_blocking(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    crate::emit_log(
                        &t_app,
                        "error",
                        "SDK",
                        &format!("构建 monitor runtime 失败: {e}"),
                    );
                    return;
                }
            };
            rt.block_on(async {
                // 空跑重试（QA 2026-08-23）：首轮 monitor 检出 end_turn 且零输出
                // （CLI 冷启动偶发）→ 换新进程完整重试一次；重试轮不再检出空跑
                //（allow_empty_retry=false，避免无限循环）。
                let mut attempt: u32 = 0;
                // 崩溃自动重启额度（防风暴：上限 + 指数退避，见 crash_restart_backoff）
                let mut crash_restarts: u32 = 0;
                loop {
                    attempt += 1;
                    // launch 内部负责 120s 握手超时及取消后的显式进程树清理。
                    // 重试沿用同一取消信号，已取消时不会再次 spawn。
                    let launch_t0 = std::time::Instant::now();
                    let client = match SdkClient::launch(
                        &runtime,
                        &a_name,
                        &launch_cwd,
                        policy.clone(),
                        Some(permission_asker.clone()),
                        &cancel_for_monitor,
                    )
                    .await
                    {
                        Ok(c) => {
                            eprintln!(
                                "[yeli][sdk] launch ok in {:?} (task {tid})",
                                launch_t0.elapsed()
                            );
                            // P1 监控（2026-08-22）：成功路径此前仅 eprintln（stderr，不落盘），
                            // 委托耗时类问题无法事后归因；补齐生命周期落盘
                            crate::emit_log(
                                &t_app,
                                "info",
                                "SDK",
                                &format!("launch ok {:?} (task {tid})", launch_t0.elapsed()),
                            );
                            Arc::new(c)
                        }
                        Err(e) => {
                            eprintln!(
                                "[yeli][sdk] launch err in {:?} (task {tid}): {e}",
                                launch_t0.elapsed()
                            );
                            Self::emit_launch_failure(
                                &t_app,
                                &tid,
                                &a_name,
                                &s_id,
                                origin_thread_id.as_deref(),
                                &result,
                                &status,
                                &notify,
                                &format!("启动 SDK agent 失败: {e}"),
                                client_slot.recorder.clone(),
                            )
                            .await;
                            return;
                        }
                    };

                    // 回填 client（cleanup/shutdown 的防御性 kill 路径用）
                    *client_slot.client.lock().await = Some(client.clone());
                    // started 事件已在 spawn 受理时立即广播（见 spawn 3.5），此处不再重发

                    // ── 阶段二：monitor（send_prompt vs 执行期超时）──
                    let outcome = Self::monitor_sdk_task(
                        t_app.clone(),
                        tid.clone(),
                        a_name.clone(),
                        s_id.clone(),
                        origin_thread_id.clone(),
                        client,
                        cancel_for_monitor.clone(),
                        cancel_source_for_monitor.clone(),
                        result.clone(),
                        status.clone(),
                        client_slot.mutation_log.clone(),
                        timeout_duration,
                        notify.clone(),
                        prompt_text.clone(),
                        objective_for_monitor.clone(),
                        ws_root_for_monitor.clone(),
                        head_before.clone(),
                        attempt == 1 && a_name != "claude",
                        crash_restarts < MAX_CRASH_RESTARTS && a_name != "claude",
                        client_slot.recorder.clone(),
                        client_slot.native_session.clone(),
                    )
                    .await;
                    if matches!(outcome, MonitorOutcome::Crashed) {
                        // 崩溃重启（2026-11-02 看护三件套）：退避后换新进程完整重跑。
                        // 重启沿用同一取消信号：睡眠期间用户取消 → 下一轮 launch 直接
                        // 以取消收尾（launch 内已处理，不会再次 spawn）。
                        crash_restarts += 1;
                        let delay = crash_restart_backoff(crash_restarts);
                        crate::emit_log(
                            &t_app,
                            "warn",
                            "SDK",
                            &format!(
                                "SDK 子进程崩溃，{delay:?} 后自动重启（第 {crash_restarts}/{MAX_CRASH_RESTARTS} 次，task {tid}）"
                            ),
                        );
                        sleep(delay).await;
                        continue;
                    }
                    if !matches!(outcome, MonitorOutcome::EmptyRun) || attempt >= 2 {
                        return;
                    }
                    // EmptyRun → 回到循环顶部重新 launch（第二次也是最后一次）
                }
            });
        });

        // 存储 monitor handle 以便 shutdown 时 abort
        *task.monitor_handle.lock().await = Some(monitor_handle);

        Ok(ExternalTaskHandle {
            task_id,
            adapter_name: base,
            session_id,
            started_at: now_ms,
        })
    }

    /// launch 失败的统一收尾：置终态簿记 + notify 等待者 + emit failed 事件。
    /// P1（2026-08-22）：此前启动失败只经 IPC Err 返回给发起方 webview；Agent 空间/
    /// 主聊天等事件订阅者无从感知，任务树条目永久停留"运行中"。
    #[allow(clippy::too_many_arguments)]
    async fn emit_launch_failure<R: tauri::Runtime>(
        app: &AppHandle<R>,
        task_id: &str,
        adapter_name: &str,
        session_id: &str,
        origin_thread_id: Option<&str>,
        result_store: &Arc<Mutex<Option<DelegationResult>>>,
        status_store: &Arc<Mutex<String>>,
        notify: &Arc<Notify>,
        msg: &str,
        recorder: Option<Arc<SessionRecorder>>,
    ) {
        let result = Self::commit_terminal(
            result_store,
            status_store,
            DelegationResult::failure_with_diagnostic(
                msg.to_string(),
                vec![msg.to_string()],
                redact_diagnostic(msg),
            ),
        )
        .await;
        let cancelled = result.status == DelegationStatus::Cancelled;
        // notify_waiters 唤醒所有已在等待者；notify_one 存一张许可给「即将注册」的
        // 等待者（覆盖完成发生在状态检查与 notified() 注册之间的竞态窗口）
        notify.notify_waiters();
        notify.notify_one();
        crate::session_loop::notification_drainer::publish_task_status(
            &app,
            TaskStatusEvent {
                task_id: task_id.to_string(),
                adapter_name: adapter_name.to_string(),
                session_id: session_id.to_string(),
                origin_thread_id: origin_thread_id.map(str::to_owned),
                status: if cancelled { "cancelled" } else { "failed" }.to_string(),
                summary: Some(result.summary.clone()),
                result: Some(result),
                cancel_source: cancelled.then(|| "user".to_string()),
            },
        )
        .await;
        if let Some(recorder) = recorder {
            recorder.finish(
                if cancelled { "cancelled" } else { "failed" },
                Some(msg.to_string()),
                now_millis(),
            );
            let _ = app.emit(EVENT_TASK_SESSION, recorder.snapshot());
        }
    }

    /// 资源关闭后提交结果。status 锁是 cancel/complete 的线性化点。
    async fn commit_terminal(
        result_store: &Arc<Mutex<Option<DelegationResult>>>,
        status_store: &Arc<Mutex<String>>,
        mut result: DelegationResult,
    ) -> DelegationResult {
        let mut status = status_store.lock().await;
        if *status == "cancelling" {
            result.status = DelegationStatus::Cancelled;
            result.stop_reason = Some("cancelled".into());
        }
        *result_store.lock().await = Some(result.clone());
        *status = if result.status == DelegationStatus::Cancelled {
            "cancelled"
        } else {
            "finished"
        }
        .into();
        result
    }

    // ── monitor_sdk（核心循环）────────────────────────────────

    #[allow(clippy::too_many_arguments)]
    async fn monitor_sdk_task<R: tauri::Runtime>(
        app: AppHandle<R>,
        task_id: String,
        adapter_name: String,
        session_id: String,
        origin_thread_id: Option<String>,
        client: Arc<SdkClient>,
        cancel_flag: Arc<AcpCancellation>,
        cancel_source_store: Arc<Mutex<Option<String>>>,
        result_store: Arc<Mutex<Option<DelegationResult>>>,
        status_store: Arc<Mutex<String>>,
        mutation_log: Arc<std::sync::Mutex<crate::orchestrator::subagent_attempts::AttemptLog>>,
        timeout_duration: StdDuration,
        notify: Arc<Notify>,
        prompt_text: String,
        objective: String,
        workspace_root: std::path::PathBuf,
        head_before: Option<String>,
        allow_empty_retry: bool,
        // 崩溃自动重启额度是否还有余量（2026-11-02 看护三件套）：true = 检出崩溃时
        // 不做终态簿记、shutdown 后返回 [`MonitorOutcome::Crashed`] 交调用方退避重启；
        // false = 额度用尽，按任务失败正常收尾（崩溃事实落日志 + diagnostic）。
        allow_crash_restart: bool,
        recorder: Option<Arc<SessionRecorder>>,
        native_store: Arc<std::sync::Mutex<Option<NativeSessionRef>>>,
    ) -> MonitorOutcome {
        // 事件 sink：SessionUpdate 无 Serialize，payload 仅对 tool 相关变体提取字段（v1 只做进度摘要）。
        // P0（2026-08-22，参考 deepseek-harness AssistantOutputFold）：同步累积
        // AgentMessageChunk 文本到共享缓冲，任务终结时作为 DelegationResult.summary——
        // 此前 summary 恒为 "stop_reason: end_turn"，agent 的实际产出被整体丢弃，
        // 完成汇报/前端气泡/隐藏回合模板全都在汇报一句无意义的话。
        let agent_output: Arc<std::sync::Mutex<String>> =
            Arc::new(std::sync::Mutex::new(String::new()));
        let sink_app = app.clone();
        let sink_task_id = task_id.clone();
        let sink_session_id = session_id.clone();
        let sink_output = agent_output.clone();
        let sink_mutations = mutation_log.clone();
        let sink_recorder = recorder.clone();
        let sink_native = native_store.clone();
        let sink_seq = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let event_sink = move |event: SdkEvent| {
            let update = match event {
                SdkEvent::Session(native) => {
                    if let Ok(mut slot) = sink_native.lock() {
                        *slot = Some(native.clone());
                    }
                    if let Some(recorder) = &sink_recorder {
                        recorder.set_native(&native);
                        let _ = sink_app.emit(EVENT_TASK_SESSION, recorder.snapshot());
                    }
                    let seq = sink_seq.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                    let transcript = TaskTranscriptEvent {
                        task_id: sink_task_id.clone(),
                        session_id: sink_session_id.clone(),
                        seq,
                        kind: "session".into(),
                        text: Some(
                            native
                                .native_session_id
                                .clone()
                                .unwrap_or_else(|| "原生会话已绑定".into()),
                        ),
                        tool_call_id: None,
                        title: None,
                        status: None,
                        input: None,
                        output: None,
                    };
                    if let Some(recorder) = &sink_recorder {
                        recorder.append_transcript(&transcript);
                    }
                    let _ = sink_app.emit(EVENT_TASK_TRANSCRIPT, transcript);
                    return Ok(());
                }
                SdkEvent::Update(update) => update,
            };
            if let SessionUpdate::AgentMessageChunk(chunk) = &update {
                if let ContentBlock::Text(t) = &chunk.content {
                    if let Ok(mut buf) = sink_output.lock() {
                        // 软上限 1MB：防病态 agent 无限流式撑爆内存（超限截断即可，
                        // summary 侧还有 800 字符二次截断）
                        if buf.len() < 1_048_576 {
                            buf.push_str(&t.text);
                        }
                    }
                }
            }
            // Phase 2(a) 观测：**只累加、不评测**（越界判定在 collect_result 的既有站点做，职责单一）
            if let Ok(mut log) = sink_mutations.lock() {
                match &update {
                    SessionUpdate::ToolCall(tc) => log.record_tool_call(tc),
                    SessionUpdate::ToolCallUpdate(tcu) => log.record_tool_call_update(tcu),
                    _ => {}
                }
            }
            let payload: Option<String> = match &update {
                SessionUpdate::ToolCall(tc) => Some(
                    serde_json::json!({
                        "toolCallId": tc.toolCallId,
                        "title": tc.title,
                    })
                    .to_string(),
                ),
                SessionUpdate::ToolCallUpdate(tcu) => Some(
                    serde_json::json!({
                        "toolCallId": tcu.toolCallId,
                        "title": tcu.title.clone().unwrap_or_default(),
                    })
                    .to_string(),
                ),
                _ => None,
            };
            if let Err(e) = sink_app.emit(
                EVENT_TASK_PROGRESS,
                TaskProgressEvent {
                    task_id: sink_task_id.clone(),
                    session_id: sink_session_id.clone(),
                    update_kind: update.kind_name().to_string(),
                    payload,
                },
            ) {
                crate::emit_log(
                    &sink_app,
                    "error",
                    "SDK",
                    &format!("emit task-progress 失败: {e}"),
                );
            }
            // 实时 transcript：文本增量 + 工具调用全量（含入参/出参），供 Agent 空间实时界面。
            let seq = sink_seq.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            if let Some(transcript) =
                transcript_event(&sink_task_id, &sink_session_id, seq, &update)
            {
                if let Some(recorder) = &sink_recorder {
                    recorder.append_transcript(&transcript);
                }
                if let Err(e) = sink_app.emit(EVENT_TASK_TRANSCRIPT, transcript) {
                    crate::emit_log(
                        &sink_app,
                        "warn",
                        "SDK",
                        &format!("emit task-transcript 失败: {e}"),
                    );
                }
            }
            Ok(())
        };

        // send_prompt vs 超时兜底
        let monitor_t0 = std::time::Instant::now();
        let result = tokio::select! {
            r = client.send_prompt(prompt_text, event_sink, cancel_flag.clone()) => {
                eprintln!(
                    "[yeli][sdk] send_prompt done in {:?} (task {task_id}, err={})",
                    monitor_t0.elapsed(),
                    r.is_err()
                );
                match r {
                    Ok(resp) => {
                        let output = agent_output
                            .lock()
                            .map(|b| b.clone())
                            .unwrap_or_default();
                        map_stop_reason(resp.stopReason, &output)
                    }
                    Err(e) => DelegationResult::failure_with_diagnostic(
                        format!("SDK 交互失败: {e}"),
                        vec![e.clone()],
                        redact_diagnostic(&format!(
                            "send_prompt 协议错误（agent {adapter_name}，执行 {:?}）：{e}",
                            monitor_t0.elapsed()
                        )),
                    ),
                }
            }
            _ = sleep(timeout_duration) => {
                eprintln!(
                    "[yeli][sdk] MONITOR TIMEOUT after {:?} (task {task_id})",
                    monitor_t0.elapsed()
                );
                // 超时：置位取消标志，进程清理由下方统一 shutdown 兜底
                cancel_flag.cancel();
                let mut r = DelegationResult::timeout(format!("任务超时 ({timeout_duration:?})"));
                r.diagnostic = Some(redact_diagnostic(&format!(
                    "执行期超时：send_prompt 在 {:?} 内未返回（adapter {adapter_name}，\
                     agent 可能卡在长工具调用或等待交互确认）",
                    monitor_t0.elapsed()
                )));
                r
            }
        };

        // ── 空跑自检（QA 2026-08-23）──
        // 偶发现象：外部 agent 首轮 end_turn 但零文本输出（CLI 冷启动异常），任务
        // "完成"却只有占位 summary。此处检出后不做终态簿记，交调用方换新 client
        // 重试一次（allow_empty_retry 仅首轮为 true）。取消/超时不重试。
        let output_was_empty = agent_output.lock().map(|b| b.is_empty()).unwrap_or(false);
        let user_cancelled =
            cancel_flag.is_cancelled() || status_store.lock().await.clone() == "cancelled";
        let empty_end_turn = result.status == DelegationStatus::Success
            && result.stop_reason.as_deref() == Some("end_turn")
            && output_was_empty;
        if allow_empty_retry && empty_end_turn && !user_cancelled {
            if let Err(e) = client.shutdown().await {
                crate::emit_log(
                    &app,
                    "error",
                    "SDK",
                    &format!("空跑重试前关闭 SDK client 失败 (task {task_id}): {e}"),
                );
            }
            crate::emit_log(
                &app,
                "warn",
                "SDK",
                &format!("检出空跑（end_turn 且零输出），自动换新进程重试 (task {task_id})"),
            );
            return MonitorOutcome::EmptyRun;
        }

        // ── 崩溃检测与自动重启（2026-11-02 看护三件套）──
        // send_prompt 失败 + 子进程「非主动杀」地退出 = 崩溃（vs 协议错误：进程还活着）。
        // 区分标志在传输层（frame.rs child_died_unexpectedly）：kill_and_close（主动杀）
        // 会先取消 closed token，之后的一切死亡都算主动杀——故本检测必须在下方统一
        // shutdown **之前**调用。用户取消不重启（!user_cancelled）。
        let crashed = result.status == DelegationStatus::Failure
            && !user_cancelled
            && client.died_unexpectedly().await;
        if crashed && allow_crash_restart {
            if let Err(e) = client.shutdown().await {
                crate::emit_log(
                    &app,
                    "error",
                    "SDK",
                    &format!("崩溃重启前关闭 SDK client 失败 (task {task_id}): {e}"),
                );
            }
            crate::emit_log(
                &app,
                "warn",
                "SDK",
                &format!("SDK 子进程崩溃，自动换新进程重启 (task {task_id})"),
            );
            return MonitorOutcome::Crashed;
        }
        if crashed {
            crate::emit_log(
                &app,
                "warn",
                "SDK",
                &format!("SDK 子进程崩溃（重启额度已用尽），按任务失败收尾 (task {task_id})"),
            );
        }

        // L4-2: 任务终结（成功/失败/取消/超时）统一关闭 SDK client ——
        // kill 子进程 + 关管道 + abort stderr 排空。kill_and_close 幂等，与
        // ProcessManager::shutdown() 重复调用安全；不依赖调用方自觉，杜绝
        // 完成/取消后 opencode 子进程残留泄漏。
        if let Err(e) = client.shutdown().await {
            crate::emit_log(
                &app,
                "error",
                "SDK",
                &format!("任务终结关闭 SDK client 失败 (task {task_id}): {e}"),
            );
        }

        let result = Self::commit_terminal(&result_store, &status_store, result).await;
        let record_summary = result.summary.clone();
        if result.status == DelegationStatus::Cancelled {
            notify.notify_waiters();
            notify.notify_one();

            // B5（D8 过滤）：真正进入 cancelled 终态只来自 cancel()（用户 OrchestratorCancel /
            // task action=stop 工具），记录 "user"；超时/关机不产生 cancelled 终态（见 cancel_source 字段注释）。
            let cancel_source = cancel_source_store.lock().await.clone();
            // P1 监控（2026-08-22）：取消终态同样落盘，保持终态事件全量可观测
            crate::emit_log(
                &app,
                "warn",
                "SDK",
                &format!(
                    "task-status → cancelled (task {task_id}, adapter {adapter_name}, source {cancel_source:?})"
                ),
            );
            crate::session_loop::notification_drainer::publish_task_status(
                &app,
                TaskStatusEvent {
                    task_id,
                    adapter_name,
                    session_id,
                    origin_thread_id,
                    status: "cancelled".to_string(),
                    summary: Some(result.summary.clone()),
                    result: Some(result),
                    cancel_source,
                },
            )
            .await;
            if let Some(recorder) = &recorder {
                recorder.finish("cancelled", Some(record_summary), now_millis());
                let _ = app.emit(EVENT_TASK_SESSION, recorder.snapshot());
            }
            return MonitorOutcome::Done;
        }

        // 通知等待者（任务级 Notify：只唤醒本任务等待者）
        notify.notify_waiters();
        notify.notify_one();

        // 发送完成事件
        let status_str = match result.status {
            DelegationStatus::Success => "completed",
            DelegationStatus::Failure => "failed",
            DelegationStatus::Timeout => "timeout",
            DelegationStatus::Cancelled => "cancelled",
        };
        crate::session_loop::notification_drainer::publish_task_status(
            &app,
            TaskStatusEvent {
                task_id: task_id.clone(),
                adapter_name: adapter_name.clone(),
                session_id,
                origin_thread_id,
                status: status_str.to_string(),
                summary: Some(result.summary.clone()),
                result: Some(result.clone()),
                // prewire：cancel_source 实际记录逻辑由 agent B 填充，此处恒 None
                cancel_source: None,
            },
        )
        .await;
        if let Some(recorder) = &recorder {
            recorder.finish(status_str, Some(result.summary.clone()), now_millis());
            let _ = app.emit(EVENT_TASK_SESSION, recorder.snapshot());
        }
        // P1 监控（2026-08-22）：终态事件落盘（µs 级 JSON 日志），供通知延迟事后归因
        crate::emit_log(
            &app,
            if status_str == "completed" {
                "info"
            } else {
                "warn"
            },
            "SDK",
            &format!(
                "task-status → {status_str} (task {task_id}, adapter {adapter_name}, 执行 {:?})",
                monitor_t0.elapsed()
            ),
        );

        // ── 任务终结记账（进化 harvest + Git 历史）──
        // cancelled 分支已在上方提前 return，此处均为自然终结（completed/failed/timeout）。
        // 1. harvest：委托任务记录 → 自我进化的证据源
        crate::skill_evolution::record_harvest(
            &app,
            &task_id,
            &objective,
            &adapter_name,
            status_str,
            &result.summary,
            &result.errors,
        );
        // 2. Git 历史：启动快照与当前 HEAD 不同 → 外部 Agent 提交了本地 Git → 历史节点
        crate::git_history::record_if_committed(
            &app,
            &workspace_root,
            head_before.as_deref(),
            &task_id,
            &objective,
            &adapter_name,
        );
        MonitorOutcome::Done
    }

    // ── cancel ────────────────────────────────────────────────

    pub async fn cancel(&self, task_id: &str) -> Result<(), String> {
        let task = {
            let tasks = self.tasks.lock().await;
            tasks.get(task_id).cloned()
        };

        let task = task.ok_or_else(|| format!("任务不存在: {}", task_id))?;

        // 与终态提交共享 status 锁，完成先提交则取消不得覆盖。
        let mut status = task.status.lock().await;
        if *status == "finished" || *status == "cancelled" {
            return Err(format!("任务已完成: {}", task_id));
        }
        if *status == "cancelling" {
            return Ok(());
        }
        *task.cancel_source.lock().await = Some("user".to_string());
        *status = "cancelling".to_string();
        task.cancel_flag.cancel();

        Ok(())
    }

    // ── collect_result ────────────────────────────────────────

    /// 等待任务完成并返回结果（阻塞直到 finished，或被取消且结果已就绪）
    /// 可选 timeout 参数控制最大等待时间
    pub async fn collect_result(
        &self,
        task_id: &str,
        wait_timeout_secs: Option<u64>,
    ) -> Result<DelegationResult, String> {
        let task = {
            let tasks = self.tasks.lock().await;
            tasks.get(task_id).cloned()
        };

        let task = task.ok_or_else(|| format!("任务不存在: {}", task_id))?;

        let wait_duration = StdDuration::from_secs(wait_timeout_secs.unwrap_or(300));

        // 等待完成（带超时）。2026-08-24：等待任务级 task.done（codex RunningTask.done
        // 模式）——原全局共享 Notify 的 notify_one 在多任务并发时会唤醒错误的等待者，
        // 本任务完成后等待者可能拿不到唤醒，最坏空等到 deadline（注释自认的已知缺陷，
        // 子代理结果取回慢的直接来源）。任务级 Notify + 终态双通知（waiters+one）后，
        // 唤醒只归属于本任务；deadline 仅作兜底。
        // L4-1：cancelled 任务不再空等 —— monitor 退出前先写 result（L357）再保留
        // cancelled 状态（L365），故 status=="cancelled" 且 result 已就绪即可取回；
        // 若 result 尚未写入（cancel() 先于 monitor 落盘）则继续等待，deadline 兜底。
        let deadline = tokio::time::Instant::now() + wait_duration;
        loop {
            let notified = task.done.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let status = task.status.lock().await;
                let has_result = task.result.lock().await.is_some();
                if *status == "finished" || (*status == "cancelled" && has_result) {
                    break;
                }
            }

            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining == StdDuration::from_secs(0) {
                return Err(format!("等待任务结果超时: {}", task_id));
            }

            tokio::select! {
                _ = notified => {},
                _ = sleep(remaining) => {
                    return Err(format!("等待任务结果超时: {}", task_id));
                }
            }
        }

        // 直接读取已缓存的结果
        let result = task.result.lock().await;
        let mut stored = result.clone().ok_or_else(|| "任务结果为空".to_string())?;

        // ── Phase 2(a) 观测（2026-09-18，零功能行为）──
        // 用**同一纯函数、同一站点**，把已有的越界检测跑在本委托累计的 **mutation 尝试**上
        // （`stored.file_changes` 恒空，故下方既有分支是死代码）。结果**只落日志**：
        // ⚠️ `stored` 是克隆副本——写它任何字段都会经下方既有分支把**返回给调用方的副本**
        //    真的翻成 Failure，那不是观测该做的事。
        // ⚠️ 用 `tracing`（落 %TEMP%/yeli_logs 文件、**不广播**）而非 `emit_log`：后者会
        //    `app.emit` 全局广播，大批量改写会产生 IPC 风暴。密度约束：非越界只计数 /
        //    越界逐条落行（稀缺有界）/ 每委托一行汇总。
        if let Ok(log) = task.mutation_log.lock() {
            let counts = log.counts();
            let changes: Vec<crate::orchestrator::worker::FileChange> = log
                .attempts()
                .iter()
                .map(|at| crate::orchestrator::worker::FileChange {
                    path: at.target.clone(),
                    change_type: match at.kind {
                        crate::orchestrator::subagent_attempts::AttemptKind::Delete => {
                            crate::orchestrator::worker::ChangeType::Deleted
                        }
                        // Edit 与 Move 都算"目标被改写"（Move 的源侧另有 Delete 语义，
                        // 但观测只关心**是否越界**，不区分类型）
                        _ => crate::orchestrator::worker::ChangeType::Modified,
                    },
                })
                .collect();
            let oos = super::isolation::detect_out_of_scope_changes(
                &PathBuf::from(&task.workspace_root),
                &task.forbidden_paths,
                &changes,
            );
            for v in &oos {
                tracing::warn!("MUTOBS oos task={task_id} {v}");
            }
            tracing::info!(
                "MUTOBS-SUMMARY task={task_id} toolcalls={} with_kind={} mutation={} with_loc={} attempts={} oos={}",
                counts.toolcalls,
                counts.with_kind,
                counts.mutation,
                counts.with_loc,
                counts.attempts,
                oos.len()
            );
        }

        // isolation 检查
        let violations = super::isolation::detect_out_of_scope_changes(
            &PathBuf::from(&task.workspace_root),
            &task.forbidden_paths,
            &stored.file_changes,
        );
        if !violations.is_empty() {
            stored.boundary_violations = violations.clone();
            stored.status = DelegationStatus::Failure;
            stored.errors.extend(violations);
        }

        Ok(stored)
    }

    // ── list_active ───────────────────────────────────────────

    pub async fn list_active(&self) -> Vec<ExternalTaskHandle> {
        let tasks = self.tasks.lock().await;
        let mut result = Vec::new();

        for (task_id, task) in tasks.iter() {
            let status = task.status.lock().await;
            if *status == "running" || *status == "cancelling" {
                result.push(ExternalTaskHandle {
                    task_id: task_id.clone(),
                    adapter_name: task.adapter_name.clone(),
                    session_id: task.session_id.clone(),
                    started_at: task.started_at,
                });
            }
        }

        result
    }

    // ── 会话档案 / 原生界面 ─────────────────────────────────────

    pub async fn owns_task(&self, task_id: &str) -> bool {
        self.tasks.lock().await.contains_key(task_id)
    }

    /// 活跃任务的内存态档案（含最新原生会话绑定）。
    pub async fn session_record(&self, task_id: &str) -> Option<DelegationSessionRecord> {
        let task = self.tasks.lock().await.get(task_id).cloned();
        task.and_then(|t| t.recorder.as_ref().map(|r| r.snapshot()))
    }

    /// 推导「打开原生工作界面」动作。程序与参数全部由 open_native 白名单拼装。
    pub async fn open_native<R: tauri::Runtime>(
        &self,
        app: &AppHandle<R>,
        task_id: &str,
    ) -> Result<OpenNativeHint, String> {
        let task = self
            .tasks
            .lock()
            .await
            .get(task_id)
            .cloned()
            .ok_or_else(|| format!("任务不存在: {task_id}"))?;
        let native = task
            .native_session
            .lock()
            .map(|slot| slot.clone())
            .unwrap_or(None);
        let live_url = native.as_ref().and_then(|n| n.live_url.clone());
        let sdk_runtime = validate_agent(&task.adapter_name, None)
            .ok()
            .and_then(|entry| {
                SdkRuntime::resolve(app.path().resource_dir().ok().as_deref(), entry).ok()
            });
        let cli_program = sdk_runtime
            .as_ref()
            .and_then(|runtime| runtime.cli_path.clone())
            .map(|path| path.to_string_lossy().into_owned());
        let running = matches!(task.status.lock().await.as_str(), "running" | "cancelling");
        let ctx = super::open_native::OpenContext {
            native: native.as_ref(),
            live_url: live_url.as_deref(),
            workspace: std::path::Path::new(&task.workspace_root),
            running,
            cli_program,
        };
        Ok(super::open_native::build_hint(&task.adapter_name, &ctx))
    }

    // ── cleanup_finished ──────────────────────────────────────

    /// 清理已完成/已取消的任务记录（释放内存）
    pub async fn cleanup_finished(&self) -> usize {
        // 先在锁外收集待清理任务（不持锁跨 await，遵守限制#15）
        let done: Vec<(String, Arc<ManagedTask>)> = {
            let tasks = self.tasks.lock().await;
            tasks
                .iter()
                .filter(|(_, t)| {
                    t.status
                        .try_lock()
                        .map(|s| *s == "finished" || *s == "cancelled")
                        .unwrap_or(false)
                        && t.result.try_lock().map(|r| r.is_some()).unwrap_or(false)
                        && t.monitor_handle
                            .try_lock()
                            .map(|h| h.as_ref().map(JoinHandle::is_finished).unwrap_or(true))
                            .unwrap_or(false)
                })
                .map(|(id, t)| (id.clone(), t.clone()))
                .collect()
        };

        // L4-2: 防御性清理 —— monitor 已在任务终结时统一 shutdown client，
        // 此处再确保进程被杀（kill_and_close 幂等），防止未来不经 monitor 的
        // 直接清理路径泄漏子进程。
        for (_, task) in &done {
            if let Some(c) = task.client.lock().await.as_ref() {
                let _ = c.shutdown().await;
            }
        }

        let mut tasks = self.tasks.lock().await;
        let mut removed = 0;
        for (id, task) in &done {
            if tasks
                .get(id)
                .is_some_and(|current| Arc::ptr_eq(current, task))
            {
                tasks.remove(id);
                removed += 1;
            }
        }
        removed
    }

    // ── shutdown ────────────────────────────────────────────────

    /// 唤醒全部任务、关闭已就绪 client，再 join monitor（包含启动中的任务）。
    /// 应在 app 退出前调用，防止子进程泄漏
    pub async fn shutdown(&self) {
        let tasks: Vec<_> = self.tasks.lock().await.values().cloned().collect();
        // 先唤醒全部任务（包含尚未回填 client 的静默握手）。
        for task in &tasks {
            task.cancel_flag.cancel();
        }
        for task in &tasks {
            // client 尚未回填时，由 launch 内部收到信号后显式关闭进程树。
            let client = task.client.lock().await.clone();
            if let Some(c) = client {
                if let Err(e) = c.shutdown().await {
                    // A2 / R2.4.4: shutdown 方法无 AppHandle，先脱敏再写 stderr。
                    eprintln!(
                        "{}",
                        crate::sanitize_log_message(&format!(
                            "[acp] shutdown SDK client 失败: {e}"
                        ))
                    );
                }
            }

            if let Some(h) = task.monitor_handle.lock().await.take() {
                if let Err(e) = h.await {
                    eprintln!("[yeli][sdk] monitor shutdown join failed: {e}");
                }
            }
        }
        // drain all entries to prevent HashMap accumulation across sessions
        self.tasks.lock().await.clear();
    }
}

impl Drop for ProcessManager {
    fn drop(&mut self) {
        // NOTE: AppHandle is unavailable in Drop — use eprintln as fallback.
        // Call shutdown() explicitly for structured teardown logging.
        // Drop 无法 join；唤醒包括 launch 在内的全部 monitor，使其自行走清理。
        // spawn_blocking 的 abort 对已经运行的闭包无效，不能作为取消机制。
        if let Ok(tasks) = self.tasks.try_lock() {
            let active_count = tasks.len();
            if active_count > 0 {
                eprintln!(
                    "[yeli] ProcessManager dropped with {} active tasks — ACP agent 子进程可能泄漏。\
                     正常退出应调用 shutdown()。",
                    active_count
                );
            }
            for task in tasks.values() {
                task.cancel_flag.cancel();
                // Abort monitor (synchronous — try_lock returns Result)
                if let Ok(mut handle_guard) = task.monitor_handle.try_lock() {
                    if let Some(h) = handle_guard.take() {
                        h.abort();
                    }
                }
            }
        }
    }
}

#[cfg(test)]
const REAL_OPENCODE_TEST_EXE: &str =
    "D:/software/npm/node_global/node_modules/opencode-ai/bin/opencode.exe";

/// SDK 权限请求的**批准模式解析**（纯函数，便于单测）：跟随全局 `tools.confirmWrites`。
///
/// 隔离成纯函数是为了可测——真值来源仍是 `tools::resolve_confirm_writes`（单一真相源，
/// 含"ConfigManager 降级 → 按确认开启"的 fail-closed 口径），本函数只做布尔 → 模式的映射。
fn resolve_sdk_approval_mode(confirm_writes: bool) -> ApprovalMode {
    if confirm_writes {
        ApprovalMode::AskUser
    } else {
        ApprovalMode::AutoApprove
    }
}

// ConfirmPopupPermissionAsker 已迁至 acp/permission_asker.rs（2026-11-02 债 D 接线批，
// 棘轮腾位；函数体逐字未改）——生产调用点在 spawn 的 permission_asker 组装处。

#[cfg(test)]
mod tests;

mod facts;
pub(crate) use facts::{TaskFactState, ThreadTaskFact};
