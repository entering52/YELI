// 夜璃 - Tauri 后端 lib crate（app 壳层）
// R2.1.1: 应用装配与启动逻辑集中在 run()，main.rs 仅作二进制入口
//
// 骨架对齐（2026-08-24，参考 codex-rs 分层）：
//   yeli-protocol（纯契约）→ yeli-core（agent 核心）→ yeli（本 crate：app 壳）
// 本 crate 只做组装（run/托盘/窗口事件/ordered_shutdown）、前端 RPC 分发（rpc.rs，边界留痕在
// ipc_error_log.rs）、窗口管理（window_manager.rs）、日志初始化（logging.rs）与打包资源
// （builtin_model.rs）。agent 业务全部在 yeli-core；下方 glob re-export 维持既有路径兼容。
//
// Windows 链接噪音治理（2026-08-19）：CRT 冲突由 .cargo/config.toml 的
// /NODEFAULTLIB:LIBCMT 根治；link.exe 打印"正在创建库 .lib/.exp"属信息性
// stdout（cdylib 导出符号时必现），rustc 会经 linker_messages lint 上报为
// warning——此处 allow 仅压该噪音，真实链接错误仍会正常 fail。
#![allow(linker_messages)]

pub use yeli_core::*;
pub use yeli_protocol;

pub mod acl;
pub(crate) mod builtin_model;
mod embedding;
pub(crate) mod ipc_error_log;
pub mod logging;
pub mod rpc;
pub mod startup;
pub mod window_manager;

#[cfg(test)]
mod drift_guard;
#[cfg(test)]
mod lesson_phase0;

use device_query::{DeviceQuery, DeviceState};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration as StdDuration, Instant};
use tauri::{AppHandle, Emitter, Listener, Manager};

use crate::events::EVENT_GLOBAL_MOUSE_MOVE;
use crate::orchestrator::process_manager::ProcessManager;

/// 窗口弹出提速：这些子窗口的 CloseRequested 被拦截为 hide（webview 保活复用，重开秒开）。
/// hub 单独走 hide-to-tray 分支；deskpet 不在此列（轻量 + 开关语义需要真销毁）。
/// label 清单须与前端 `src/core/windowLabels.ts` 保持一致。
const REUSABLE_WINDOW_LABELS: &[&str] = &[
    "settings",
    "chat-room",
    "agent-space",
    "anima-starmap",
    "console-room",
];

/// Spawn the global mouse polling thread. Returns JoinHandle for lifecycle management.
/// R8.6.3: named thread (P11) — visible in Process Explorer/debugger for thread grouping.
/// 轮询 8ms + 发射节流 16ms：GetCursorPos 极廉价（用户态查询），端到端延迟
/// ≈ 轮询(≤8ms) + 节流(≤16ms) ≈ 24ms，事件率上限 ~60Hz 对齐渲染帧率。
/// 鼠标静止时完全不发射（零 IPC）；移动时 payload 仅 2 个 int，且前端
/// rAF 门控会丢弃渲染帧之间的多余事件，IPC 压力有界（R69 #12724 边界内）。
pub fn spawn_mouse_poller(
    app_handle: AppHandle,
    running: Arc<AtomicBool>,
) -> thread::JoinHandle<()> {
    let app_for_emit = app_handle.clone();
    let builder = thread::Builder::new().name("mouse-poller".to_string());
    match builder.spawn(move || {
        let device_state = DeviceState::new();
        let mut last_x = 0i32;
        let mut last_y = 0i32;
        let mut last_emit = Instant::now();
        while running.load(Ordering::Relaxed) {
            let mouse = device_state.get_mouse();
            let (x, y) = (mouse.coords.0, mouse.coords.1);
            if x != last_x || y != last_y {
                // R69: emit throttle — max ~60Hz (16ms), only while moving.
                // Only update last coords when we actually emit, so the final position
                // is always eventually sent, just with bounded delay.
                let now = Instant::now();
                if now.duration_since(last_emit) >= StdDuration::from_millis(16) {
                    last_x = x;
                    last_y = y;
                    last_emit = now;
                    let _ = app_handle.emit(EVENT_GLOBAL_MOUSE_MOVE, (x, y));
                }
            }
            thread::sleep(StdDuration::from_millis(8));
        }
    }) {
        Ok(handle) => handle,
        // R2.2.1: 禁止 unwrap/expect/panic — 线程创建失败降级为空线程，保证生命周期逻辑不炸
        Err(e) => {
            emit_log(
                &app_for_emit,
                "error",
                "lifecycle",
                &format!("failed to spawn mouse-poller thread: {}", e),
            );
            thread::spawn(|| {})
        }
    }
}

/// Ordered shutdown, four phases (the 3s budget makes the order load-bearing):
/// ① 放行关闭 + 存窗口位置（后者全仓只此一处，且必须排在下面两处无界等待之前）
/// ② 停写者：startup 取消 / running=false / RuntimeState 逐线程关机 / anima 三循环 / 采样线程
/// ③ WAL `checkpoint(TRUNCATE)` 收口数据库
/// ④ 尽力而为：外部子进程与服务回收 → 音频停止 → 通知前端 → 关 hub → `app.exit(0)`
/// 顺序由锚 `scripts/shutdown-order.test.mjs` 判（改这里会让它红，评审 §7.44/§7.45）。
async fn ordered_shutdown(app: &AppHandle) {
    emit_log(app, "info", "lifecycle", "Ordered shutdown initiated");

    // 关机只有 3s 预算，日志此前说不出「走到哪一步就被硬退出」。文案不含阶段标记词，
    // 免得 shutdown-order 锚的「每个标记恰好出现一次」被日志字符串自己打红。
    let t0 = std::time::Instant::now();
    let mark = |tag: &str| {
        emit_log(
            app,
            "info",
            "lifecycle",
            &format!("shutdown {tag} at {:?}", t0.elapsed()),
        );
    };

    // Set shutting_down flag so CloseRequested passes through
    if let Some(flag) = app.try_state::<Arc<Mutex<bool>>>() {
        if let Ok(mut guard) = flag.lock() {
            *guard = true;
        }
    }

    // ★ 窗口位置：紧接着"放行关闭"就做，**排在下面两处无界等待之前**。
    //   `while !worker_finished`（启动 worker 未置完成标志就永不返回）与 `handle.join()`
    //   （轮询线程卡在 Win32 调用里时同样无界）都只被外层 3s 兜住 ⇒ 若让它们排在本步前面，
    //   启动卡住的那次关机就会**丢上次布局**——而这是全仓唯一的写点，没有第二处能补。
    //   它不依赖"setup 已结束"（save_position 对不存在的窗口静默跳过、只 try_state 取已有
    //   状态），所以可以安全地放到最前面。数据库收口仍留在写者停止之后（见下方 ★）。
    if let Err(e) = crate::window_manager::WindowManager::save_all_positions(app) {
        tracing::warn!("关机动图：save_all_positions 没写进去（上次布局会丢）：{e}");
    }
    mark("1-positions-saved");

    // Wait before collecting managed services: setup must not install new state after cleanup.
    // The caller's 3s deadline still forces process exit if blocking initialization cannot return.
    if let Some(startup) = app.try_state::<startup::StartupState>() {
        startup.cancelled.store(true, Ordering::SeqCst);
        while !startup.worker_finished.load(Ordering::SeqCst) {
            tokio::time::sleep(StdDuration::from_millis(20)).await;
        }
    }

    // Startup may be cancelled before a hub exists, so hub Destroyed cannot own this cleanup alone.
    if let Some(running) = app.try_state::<Arc<AtomicBool>>() {
        running.store(false, Ordering::Relaxed);
    }
    if let Some(handles) = app.try_state::<Arc<Mutex<Option<thread::JoinHandle<()>>>>>() {
        let handle = handles.lock().ok().and_then(|mut guard| guard.take());
        if let Some(handle) = handle {
            let _ = tokio::task::spawn_blocking(move || handle.join()).await;
        }
    }

    // Runtime 线程关机（codex shutdown_all_threads_bounded）: 逐线程 Op::Shutdown +
    // rollout zstd 收口。必须在关机开头执行——翻转 running 标志防 3s 窗口内再启新回合，
    // 取消运行中回合 CancelToken（防与 checkpoint 竞争）。
    if let Some(runtime) = app.try_state::<crate::runtime::app_server::RuntimeState>() {
        runtime.inner().shutdown_all(app).await;
    }

    // D3: 翻转 Anima 后台循环退出标志（mood 心跳 / spontaneous / posture 循环的退出条件）
    // + reembed_cancel。必须在关机开头置位，避免关机 3s 窗口内后台持锁写库与
    // 下方 WAL checkpoint（spawn_blocking）竞争。
    if let Some(anima_state) = app.try_state::<crate::anima::commands::AnimaState>() {
        anima_state.anima_running.store(false, Ordering::SeqCst);
        anima_state.reembed_cancel.store(true, Ordering::SeqCst);
    }

    // 环境感知采样线程退出（具身阶段 2）：`stop()` 只翻标志 + 打断泵，**不阻塞调用方**
    // （采样线程自己最长 30s 退出，但关机不等它）。放在 checkpoint 之前，让最后一个
    // 后台写者在收口前停下来（`EnvSnapshotCache::stop` 自己的注释就写着"关机路径只有 3s 预算"）。
    if let Some(env_cache) = app.try_state::<session_loop::env_perception::EnvSnapshotCache>() {
        env_cache.stop();
    }

    // ★ 数据库收口留在这里：必须**晚于**上面三处写者停止（running / runtime 回合取消 /
    //   anima 三循环 / 采样线程），又必须**早于**下面那批外部进程回收——外层只有 3s，而到这里
    //   为止的已知等待是 RuntimeState 的 2s 线程关机上限（`RuntimeState::shutdown_all` 里那个
    //   bound）+ 6 个 kill/shutdown + 200ms 音频等待；排在回收之后就会被打断。
    //   窗口位置不在此列——它排在两处**无界**等待之前（见函数开头）。
    //   Flush DB via WAL checkpoint（已提交数据本身在 -wal 里是崩溃安全的，这一步是把
    //   日志收口 + 让外部读库工具看到完整主库）
    if let Some(anima_state) = app.try_state::<crate::anima::commands::AnimaState>() {
        let conn = anima_state.conn.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let conn = conn.lock();
            if let Err(e) = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);") { tracing::warn!("关机前 WAL checkpoint 没做成 ⇒ -wal 留在盘上（下次启动会自行恢复，已提交数据不丢）：{e}"); }
        })
        .await;
    }

    mark("2-writers-stopped-and-db-closed");
    // Stop all managed shell subprocesses
    if let Some(shell_mgr) = app.try_state::<crate::shell::ShellManager>() {
        shell_mgr.kill_all().await;
    }

    if let Some(mcp_pool) = app.try_state::<crate::runtime::mcp_connection::McpConnectionPool>() {
        mcp_pool.shutdown_all().await;
    } // 持久连接池：kill 不等卡着的 tools/call（mcp_connection.rs 文件头）
      // 插件后端进程 + Shell 环境后台任务 + PTY 终端会话（2026-08-18）：
      // 均为外部子进程，Drop 无法异步 kill —— 关机路径显式回收，防进程泄漏
    if let Some(pm) = app.try_state::<std::sync::Arc<plugins::PluginManager>>() {
        pm.shutdown_all().await;
    }
    if let Some(exec_rt) = app.try_state::<std::sync::Arc<exec_runtime::ExecRuntime>>() {
        exec_rt.shutdown().await;
    }
    if let Some(pty) = app.try_state::<exec_runtime::PtyService>() {
        pty.kill_all().await;
    }

    // A2A HTTP 服务（2026-08-21）：accept loop 退出 + 端口释放
    if let Some(a2a_svc) = app.try_state::<std::sync::Arc<crate::a2a::A2aService>>() {
        a2a_svc.stop().await;
    }

    // IM 网关（阶段四）：停 router + 所有渠道适配器（QQ WebSocket / 微信长轮询后台任务），幂等。
    // 不再依赖 hub 窗口是否加载；前端 IMLifecycle 不再参与。
    if let Some(im) = app.try_state::<crate::im::manager::ImManager<tauri::Wry>>() {
        im.shutdown().await;
    }

    // Shut down orchestrator ACP clients (kill agent child processes + abort monitors)
    // 必须在 exit 前显式调用：Drop 无法异步 kill，否则 opencode acp 子进程泄漏
    if let Some(pm) = app.try_state::<ProcessManager>() {
        pm.shutdown().await;
    }

    // Emit audio stop event to frontend
    let _ = app.emit(crate::events::EVENT_AUDIO_STOP, ());

    // Brief wait for audio cleanup
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    // Notify remaining windows before window close（IM 渠道已由上面的 ImManager::shutdown 停止）
    let _ = app.emit(crate::events::EVENT_APP_SHUTDOWN, ());
    mark("3-reaps-done");

    // Close hub window (shutting_down set → CloseRequested won't prevent)
    if let Some(win) = app.get_webview_window("hub") {
        let _ = win.close();
    }

    emit_log(
        app,
        "info",
        "lifecycle",
        "Ordered shutdown complete, exiting",
    );
    app.exit(0);
}

fn request_ordered_shutdown(app: &AppHandle) {
    if let Some(flag) = app.try_state::<Arc<Mutex<bool>>>() {
        if let Ok(mut guard) = flag.lock() {
            if *guard {
                return;
            }
            *guard = true;
        }
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        if tokio::time::timeout(StdDuration::from_secs(3), ordered_shutdown(&app))
            .await
            .is_err()
        {
            emit_log(
                &app,
                "warn",
                "lifecycle",
                "Shutdown timed out after 3s, forcing exit",
            );
            app.exit(0);
        }
    });
}

/// L4: settings-only user action; reuse the tray's bounded cleanup path.
#[tauri::command]
fn request_app_exit(
    window: tauri::WebviewWindow,
    app: AppHandle,
) -> Result<(), crate::error::ErrorPayload> {
    if window.label() != "settings" {
        return Err(acl::forbidden_from(window.label(), "request_app_exit"));
    }
    request_ordered_shutdown(&app);
    Ok(())
}

#[tauri::command]
fn cua_emergency_status(
    window: tauri::WebviewWindow,
    app: AppHandle,
) -> Result<serde_json::Value, crate::error::ErrorPayload> {
    if !matches!(window.label(), "settings" | "agent-space") {
        return Err(acl::forbidden_from(window.label(), "cua_emergency_status"));
    }
    Ok(yeli_core::runtime::cua_goal::desktop_safety_status(&app))
}

// ============================================================================
// 🌟 Tauri 应用启动
// ============================================================================

pub fn run() {
    // 固定日志目录 + 迁移旧 %TEMP% 日志（旧位置会被磁盘清理器清掉），见 prepare_log_dir。
    crate::logging::init_logging(Some(&crate::logging::prepare_log_dir()));

    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            // R1.2.1: 二次启动唤醒已有实例的 hub 窗口，禁止双开
            if !crate::startup::show_splash(app) {
                if let Some(hub_win) = app.get_webview_window("hub") {
                    let _ = hub_win.show();
                    let _ = hub_win.set_focus();
                }
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .manage(tokio::sync::Mutex::new(
            crate::orchestrator::writer_coordinator::WriterCoordinator::new(),
        ))
        .manage(ProcessManager::new())
        .manage(Arc::new(AtomicBool::new(true))) // running flag (mouse poller)
        .manage(Arc::new(Mutex::new(None::<thread::JoinHandle<()>>))) // mouse thread handle (R1.2.3)
        .manage(Arc::new(Mutex::new(false))) // shutting_down flag (ordered shutdown)
        .manage(shell::ShellManager::new())
        .manage(ai_chat::DelegationWaiters::new())
        .manage(ai_chat::ToolConfirmationWaiters::new())
        .manage(ai_chat::SessionGrants::new())
        .manage(ai_chat::ToolResultCache::new())
        .manage(crate::config::McpToolCache::new())
        .manage(crate::runtime::mcp_connection::McpConnectionPool::new()) // 持久 MCP 连接池（修 cua 等有状态 server 跨调用会话丢失）
        .manage(crate::sherpa::SherpaState::new())
        .manage(crate::ai_chat::tools::todo::TodoStore::new())
        // A2A 服务句柄（setup 末尾按 a2a.enabled 自启动）
        .manage(std::sync::Arc::new(crate::a2a::A2aService::new()))
        // L2：GoalStep 可暂停计时器注册表（task_wait_exempt；线程串行下至多一个活跃）
        .manage(session_loop::types::TurnTimerRegistry::default())
        // 双 lane 抢占：当前回合取消令牌（task action=wait 等待循环感知用户消息抢占/取消）
        .manage(session_loop::types::TurnCancelRegistry::default())
        // L2：回合内实际调用工具名序列注册表（I1 stationarity 采集）
        .manage(session_loop::types::ToolCallRegistry::default())
        // L2：回合 parts 素材注册表（Rust 侧落库 chat_history 用，R3.1.3）
        .manage(session_loop::types::TurnPartsRegistry::default())
        // 环境感知快照缓存（具身智能阶段 2 · PR1）：setup 内启动常驻采样线程，
        // world_state::build_environment_block 读取生成 <environment> 上下文块
        .manage(session_loop::env_perception::EnvSnapshotCache::new())
        // ToolRouter 请求级路由索引（codex ToolRouter/registry 对齐，2026-08-28）:
        // stream 注入段组装 builtin+MCP+plugin 路由表并按 request_id 登记，
        // dispatch 侧 tool_loop 优先查路由（MCP server 直连 / Dynamic 第四执行路）
        .manage(std::sync::Arc::new(
            runtime::tool_router::ToolRouterRegistry::default(),
        ))
        // 回合钩子注册表（codex hook_runtime 对齐，2026-08-28）: stop / after-agent
        // 插入点；setup 内挂入 PluginTurnHookBridge（插件 turn.stop / turn.after_agent
        // 事件桥）——空订阅时直通，进程内钩子（委托守护等）可另行 register
        .manage(std::sync::Arc::new(
            runtime::hooks::TurnHookRegistry::default(),
        ))
        .manage(startup::StartupState::default())
        .setup(|app| {
            let handle = app.handle().clone();
            // CUA Phase 1：急停热键（Ctrl+Alt+F12）+ 计划注册表（runtime/cua_goal.rs）
            yeli_core::runtime::cua_goal::install(&handle, true);
            yeli_core::orchestrator::agent_registry::spawn_prewarm();
            tauri::async_runtime::spawn(async move {
                let worker = handle.clone();
                let result = tokio::time::timeout(
                    StdDuration::from_secs(60),
                    tauri::async_runtime::spawn_blocking(move || {
                        let result = initialize_backend(&worker).map_err(|e| e.to_string());
                        worker
                            .state::<startup::StartupState>()
                            .worker_finished
                            .store(true, Ordering::SeqCst);
                        result
                    }),
                )
                .await;
                match result {
                    Ok(Ok(Ok(()))) => {}
                    Ok(Ok(Err(error))) => startup::fail(&handle, error),
                    Ok(Err(error)) => startup::fail(&handle, error),
                    Err(error) => startup::fail(&handle, error),
                }
            });
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() == "splash" {
                // Successful handoff destroys only splash; closing it early cancels startup.
                if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                    if window.app_handle().state::<startup::StartupState>().stage()
                        != startup::StartupStage::Ready
                    {
                        api.prevent_close();
                        startup::fail(window.app_handle(), "Startup cancelled");
                        request_ordered_shutdown(window.app_handle());
                    }
                }
                return;
            }
            match event {
                tauri::WindowEvent::CloseRequested { api, .. } => {
                    let shutting_down = window
                        .app_handle()
                        .try_state::<Arc<Mutex<bool>>>()
                        .and_then(|f| f.lock().ok().map(|g| *g))
                        .unwrap_or(false);
                    if shutting_down {
                        // Allow close — ordered shutdown in progress
                    } else if window.label() == "hub" {
                        // Prevent close, hide to tray instead
                        api.prevent_close();
                        let _ = window.hide();
                        emit_log(
                            window.app_handle(),
                            "info",
                            "lifecycle",
                            "Hub window minimized to tray (close prevented)",
                        );
                    } else if REUSABLE_WINDOW_LABELS.contains(&window.label()) {
                        // 窗口弹出提速：子窗口关闭 → hide 复用（webview 保活，重开即 show，秒开）。
                        // 覆盖设置/聊天室/AgentSpace/星图/日志中心；deskpet 除外（轻量，开关语义需要真销毁）。
                        // 真销毁走 destroy()（绕过 CloseRequested）；关机期 shutting_down 放行。
                        api.prevent_close();
                        let _ = window.hide();
                    }
                }
                tauri::WindowEvent::Destroyed => {
                    // 1c：窗口销毁释放该窗口在 Runtime 线程的认领（claim 表按 window_label 记录）。
                    // 释放后未过期隐藏汇报 turn 可被另一窗口 claim/poll（不因窗口关闭丢失）。
                    // 释放需跨线程 await（全线程扫描）——窗口事件回调为 sync，spawn 后台执行。
                    {
                        let app_handle = window.app_handle().clone();
                        let label = window.label().to_string();
                        tauri::async_runtime::spawn(async move {
                            if let Some(runtime) =
                                app_handle.try_state::<crate::runtime::app_server::RuntimeState>()
                            {
                                let released =
                                    runtime.inner().release_claims_for_window(&label).await;
                                if released > 0 {
                                    crate::emit_log(
                                        &app_handle,
                                        "info",
                                        "Runtime",
                                        &format!("窗口 {label} 销毁，释放 {released} 条认领"),
                                    );
                                }
                            }
                        });
                    }
                    if window.label() == "hub" {
                        if let Some(running) = window.app_handle().try_state::<Arc<AtomicBool>>() {
                            // R1.2.3: 停止轮询线程后等待资源释放，不使用 std::process::exit(0) 跳过析构函数
                            running.store(false, Ordering::Relaxed);
                            // Join mouse thread (R1.2.3: proper cleanup instead of detached thread)
                            if let Some(handle_state) = window
                                .app_handle()
                                .try_state::<Arc<Mutex<Option<thread::JoinHandle<()>>>>>()
                            {
                                if let Ok(mut guard) = handle_state.lock() {
                                    if let Some(handle) = guard.take() {
                                        let _ = handle.join();
                                    }
                                }
                            }
                            // Short safety sleep in case JoinHandle storage failed (thread polls every 50ms)
                            thread::sleep(StdDuration::from_millis(50));
                        }
                    }
                }
                _ => {}
            }
        })
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_store::Builder::new().build())
        .plugin(tauri_plugin_fs::init())
        .plugin(tauri_plugin_opener::init())
        .invoke_handler(tauri::generate_handler![
            request_app_exit,
            // CUA 急停热键健康状态（设置面「急停不可用」警示）
            cua_emergency_status,
            crate::rpc::rpc_handler,
            crate::startup::get_startup_status,
            crate::startup::report_startup_stage,
            crate::anima::commands::anima_remember,
            crate::anima::commands::anima_recall,
            crate::anima::commands::anima_get_mood,
            crate::anima::commands::anima_reflect,
            crate::anima::commands::anima_wander,
            crate::anima::commands::anima_stats,
            crate::anima::commands::anima_clear_all,
            crate::anima::commands::anima_delete_memory,
            crate::anima::commands::anima_get_embedding_status,
            embedding::anima_open_embedding_dir,
            crate::anima::commands::anima_start_reembed,
            crate::anima::commands::anima_stop_reembed,
            crate::anima::commands::anima_set_embedder,
            crate::anima::graph::anima_graph_query,
            crate::anima::graph::anima_graph_detail,
            crate::anima::commands::anima_memory_erase,
            crate::anima::commands::anima_memory_restore,
            crate::anima::commands::anima_memory_list_revoked,
            crate::anima::commands::anima_memory_history,
            crate::anima::memory_book::anima_memory_book_list,
            crate::anima::memory_book::anima_memory_set_pinned,
            crate::anima::memory_book::anima_memory_correct,
            crate::anima::memory_book::anima_memory_forget,
            crate::anima::relations::anima_relation_interact,
            crate::anima::backup::anima_export,
            // 感知关怀系统的三张只读视图（延迟关怀池 / 决策审计 / 当日统计）
            crate::session_loop::perception::commands::anima_deferred_care_list,
            crate::session_loop::perception::commands::anima_care_decisions,
            crate::session_loop::perception::commands::anima_perception_stats,
            crate::builtin_model::get_builtin_model_path,
            crate::window_manager::window_restore_position,
            crate::window_manager::toggle_mouse_tracking,
            // A2A 服务（设置页开关 / 端口 / 令牌 / 监听模式 / 每日上限 / 状态查询）
            crate::a2a::a2a_get_config,
            crate::a2a::a2a_set_enabled,
            crate::a2a::a2a_set_port,
            crate::a2a::a2a_set_token,
            crate::a2a::a2a_set_bind,
            crate::a2a::a2a_set_max_calls,
            crate::ai_chat::tools::todo::get_todo_state,
            crate::ai_chat::tools::todo::todo_edit,
            // 设置页技能管理：文件源技能列表（与 skill 工具同一聚合结果，
            // 2026-09-11 取代前端 fs 插件扫描——ACL 仅 settings 窗口放行）
            crate::ai_chat::tools::skill_tool::list_skill_files,
            // show_float 浮窗挂载后拉取暂存载荷（float-overlay 窗口补偿路径）
            crate::ai_chat::tools::float_window::get_pending_float,
            // SessionLoop 渲染交接 + IM 迁移 + L2 GoalEngine（prewire 接口 stub，行为并行 agent 填充）
            crate::session_loop::commands::claim_turn,
            crate::session_loop::commands::turn_poll,
            crate::session_loop::commands::goal_confirm,
            crate::session_loop::commands::goal_confirm_steps,
            crate::session_loop::commands::goal_cancel,
            crate::session_loop::commands::goal_pause,
            crate::session_loop::commands::goal_resume,
            // Git 任务历史 + 自我进化（SkillOpt 风格 harvest→mine→gate→stage→adopt）
            crate::git_history::git_history_list,
            crate::skill_evolution::evolution_run_cycle,
            crate::skill_evolution::evolution_staging_list,
            crate::skill_evolution::evolution_last_report,
            crate::skill_evolution::evolution_adopt,
            crate::skill_evolution::evolution_discard,
        ])
        .build(tauri::generate_context!())
        .expect("运行夜璃 Tauri 应用时出错")
        .run(crate::window_manager::on_run_event);
}

// L1: blocking setup runs off the UI thread so the independent splash can paint.
fn initialize_backend(app: &AppHandle) -> Result<(), Box<dyn std::error::Error>> {
    let app_handle = app.clone();
    // 图片规范化存储根（2026-08-22 附件链路）：启动即初始化，后续
    // vision action=read 工具 / ImageAdmit / ImageRefPath RPC 正常路径直接可用。
    // 解析失败不阻断启动——各调用方仍有幂等兜底 init_root。
    if let Ok(data_dir) = app.path().app_data_dir() {
        crate::ai_chat::tools::image_store::init_root(&data_dir);
        // 媒体生成落盘根（app_data/media，原样字节不重压缩）+ 把媒体 bucket 接进
        // [image:sha256:…] 引用命名空间，否则模型下一轮引用不到自己生成的图（验收 B4）。
        crate::media::store::init_root(&data_dir);
        // 视频任务台账要写主库，路径同样在 setup 注入（media/video.rs 的 DB_PATH）
        crate::media::video::init_db_path(&data_dir);
        crate::ai_chat::tools::image_store::set_external_resolver(crate::media::store::resolve);
    }

    // B4 (R2.4.1): 密钥兜底存储目录必须在任何 keyring 读写前初始化。
    // app_data_dir 解析失败时仅日志（config 迁移会降级，不阻断启动）。
    if let Ok(data_dir) = app.path().app_data_dir() {
        crate::keyring::KeychainManager::init(&data_dir);
    } else {
        emit_log(
            app,
            "error",
            "ConfigManager",
            "app_data_dir 解析失败，密钥兜底存储（DPAPI secrets）不可用",
        );
    }

    // ConfigManager 初始化（必须在其他状态之前）。B4：失败不再整 app 不可用——
    // 记录错误后跳过 manage，后续依赖点全部经 try_state 降级（rpc/stream/lib 均已处理）。
    let config_manager = match crate::config::ConfigManager::from_app(app) {
        Ok(cm) => Some(cm),
        Err(e) => {
            // R2.2.1 / R1 P2-8：禁止 expect/panic。recover_from_bak 已在 from_app
            // 内部先行兜底（B3）。此处降级继续启动，配置功能返回明确错误。
            emit_log(
                app,
                "error",
                "ConfigManager",
                &format!(
                    "初始化失败，配置功能将降级（聊天/设置受限），请检查 yeli_rust.json 或重启应用: {e}"
                ),
            );
            None
        }
    };

    if let Some(ref cm) = config_manager {
        if let Err(e) = cm.migrate_from_legacy(app) {
            // A2 / R2.4.4: setup 内可拿 app handle → 经 emit_log 脱敏后广播，
            // 不再 eprintln 直写 stderr（绕过 SanitizingWriter）。
            crate::emit_log(
                app,
                "warn",
                "ConfigManager",
                &format!("migration warning: {e}"),
            );
        }
    }

    if let Some(cm) = config_manager {
        app.manage(cm);
    }

    startup::advance(app, startup::StartupStage::Config);
    if !startup::active(app) {
        return Ok(());
    }

    let _ = yeli_core::db_merge::run_startup(app); // 旧库合并 + schema 迁移（原前端 ensureMerged/initDB）：窗口前同步幂等，须先于任何读写 yeli.db 的模块；失败只落日志、下次启动重试（db_merge.rs）
                                                   // ── Runtime（codex 化大爆炸重构，2026-08-27）──
                                                   // RuntimeState: ThreadManager + 会话↔线程映射 + rollout 存储（线程惰性启动）。
                                                   // init 含一次性 chat_history → rollout 迁移（幂等标记守门）。失败不阻断
                                                   // 启动——命令/rpc 侧 try_state 降级为明确错误（聊天不可用）。
                                                   // block_on: setup 为同步上下文；init 内 spawn_blocking 读旧库不阻塞主线程池。
    {
        let handle = app.clone();
        match tauri::async_runtime::block_on(crate::runtime::app_server::RuntimeState::init(
            &handle,
        )) {
            Ok(rt) => {
                app.manage(rt);
            }
            Err(e) => {
                crate::emit_log(
                    app,
                    "error",
                    "Runtime",
                    &format!("RuntimeState 初始化失败（聊天功能将不可用）: {e}"),
                );
            }
        }
    }

    startup::advance(app, startup::StartupStage::Runtime);
    if !startup::active(app) {
        return Ok(());
    }

    // ── 全量对话记录检索索引（2026-09-23，裁决 D8-2）──
    // ⚠️ **时序意义**：三个同步触发器必须**先于任何写入**存在，否则那段时间里
    // 写进 chat_history 的行（`chat_history_insert` 写的 user 行）永远不会被索引。
    // 本调用位于 DB 迁移之后、后台任务之前，且在窗口加载之前跑完 ⇒ 窗口期为零。
    // 失败不阻断启动（索引是增强不是依赖：history 工具自动降级为纯 LIKE）。
    tauri::async_runtime::block_on(crate::chat_index::ensure_chat_index_on_startup(app));

    // Git 任务历史 + 自我进化（SkillOpt 风格）状态：manage + 启动恢复
    {
        let gh = git_history::GitHistoryStore::new();
        let evo = skill_evolution::EvolutionStore::new();
        if let Ok(dir) = app.path().app_data_dir() {
            gh.restore(&dir);
            evo.restore(&dir);
        }
        app.manage(gh);
        skill_evolution::install(app, evo);
    }

    // ── 插件系统 + Shell 环境装配（2026-08-18）──
    // ToolRegistry: 全部工具源单一真相源（stream 注入 / tool_loop 分发都走它）。
    // BuiltinProvider（内置原子工具，优先级 0）+ PluginProvider（插件聚合，100）。
    // 注册失败仅日志（registry 未装配时 tool_loop 有 builtin 直连降级路径）。
    let plugin_manager = std::sync::Arc::new(plugins::PluginManager::new());
    {
        use plugins as plg;
        let registry = std::sync::Arc::new(plg::ToolRegistry::<tauri::Wry>::new());
        if let Err(e) = registry.register(
            "builtin",
            plg::PRIORITY_BUILTIN,
            std::sync::Arc::new(plg::builtin::BuiltinProvider::new()),
        ) {
            emit_log(
                app,
                "error",
                "PluginSystem",
                &format!("内置提供者注册失败: {e}"),
            );
        }
        if let Err(e) = registry.register(
            "plugin",
            plg::PRIORITY_PLUGIN,
            std::sync::Arc::new(plg::PluginProvider::new(plugin_manager.clone())),
        ) {
            emit_log(
                app,
                "warn",
                "PluginSystem",
                &format!("插件提供者注册失败: {e}"),
            );
        }
        // tool_loop/stream 以 try_state::<Arc<ToolRegistry<R>>> 取用（与 manage 的类型严格一致；
        // 曾因裸类型取用 miss → 插件工具注入/分发静默降级 MCP 兜底，2026-08-18 修复）
        app.manage(registry);
    }
    app.manage(plugin_manager.clone());
    // 回合钩子插件桥接（2026-08-28，codex hooks 对齐）: turn.stop /
    // turn.after_agent 插件事件经 PluginTurnHookBridge 挂进 TurnHookRegistry
    // ——订阅插件可阻断回合收束（block + 续跑提示）/ 强制停止 / after-agent
    // 中止。registry 为 std 锁注册（setup 同步可调）；桥接钩子内部
    // try_state 取 PluginManager（常驻，插件启停不操作注册表）。
    if let Some(hook_reg) = app.try_state::<std::sync::Arc<runtime::hooks::TurnHookRegistry>>() {
        hook_reg.inner().register(std::sync::Arc::new(
            runtime::hooks::PluginTurnHookBridge::new(app.clone()),
        ));
    }
    // 命令执行运行时/PTY 服务（bash/shell/exec_job 工具 + TerminalPanel RPC 的后端）
    app.manage(std::sync::Arc::new(exec_runtime::ExecRuntime::new()));
    app.manage(exec_runtime::PtyService::new());

    // 启动加载已启用且权限齐全的插件（异步——spawn backend 含进程启动与
    // NDJSON 握手，不阻塞 setup；单个失败在 load_all 内部仅日志）
    {
        let pm = plugin_manager.clone();
        let handle = app.clone();
        tauri::async_runtime::spawn(async move {
            let Some(data_dir) = crate::db_open::app_data_dir_logged(&handle, "插件启动加载")
            else {
                return;
            };
            if handle
                .state::<startup::StartupState>()
                .cancelled
                .load(Ordering::SeqCst)
            {
                return;
            }
            pm.load_all(&handle, &data_dir).await;
            if handle
                .state::<startup::StartupState>()
                .cancelled
                .load(Ordering::SeqCst)
            {
                pm.shutdown_all().await;
            }
        });
    }

    // 项目携带 skill 安装（打包自带，缺省写入 {appData}/skills/；已存在则不覆盖
    // —— 用户/skill 的修改优先）。当前：screenshot（屏幕感知工作流）。
    {
        const BUNDLED_SKILLS: &[(&str, &str)] =
            &[("screenshot", include_str!("skills/screenshot.md"))];
        if let Ok(dir) = app.path().app_data_dir() {
            let skills_dir = dir.join("skills");
            let _ = std::fs::create_dir_all(&skills_dir);
            for (name, content) in BUNDLED_SKILLS {
                let target = skills_dir.join(format!("{name}.md"));
                if !target.exists() {
                    if let Err(e) = std::fs::write(&target, content) {
                        emit_log(
                            app,
                            "warn",
                            "Skills",
                            &format!("内置技能 {name} 安装失败: {e}"),
                        );
                    }
                }
            }
        }
    }

    // todo 状态启动恢复（yeli.db todo_state 单行快照 → 内存 TodoStore；
    // 独立于 anima 初始化——TodoStore 在 builder 链已 manage）
    {
        let handle = app.clone();
        tauri::async_runtime::spawn(async move {
            crate::ai_chat::tools::todo::restore_todo_state(&handle).await;
        });
    }

    // 视频任务冷启动恢复（验收 C2c）：轮询中途崩掉时 media_tasks 里会留下 queued/running
    // 的行。不重挂就是「假装还在跑」——前端进度条永远停在 40%，而对面早就不认这个任务了。
    // 与 todo 恢复同样异步：它要读配置与 keyring，不该压在启动路径上。
    {
        let handle = app.clone();
        tauri::async_runtime::spawn(async move {
            crate::media::video::reattach_pending(&handle, |spec_id| {
                crate::media::video::resolve_video_endpoint(&handle)
                    .ok()
                    // 按 spec 比对：用户在重启期间换了供应商协议，旧任务的 vendor_task_id
                    // 在新对面根本查不到——那种情况让它结算成失败，别拿错端点瞎轮询
                    .filter(|e| e.spec.id == spec_id)
            });
            // 台账清理接在恢复**之后**（同一个异步块里顺序执行，保证"该先结算的先结算"）：
            // 全仓此前没有任何 DELETE，终态行只增不减。30 天以上的终态行没有读者，
            // 论证与被测前提见 `media::video::prune_terminal_tasks`。
            let pruned = crate::media::video::prune_terminal_tasks();
            if pruned > 0 {
                emit_log(
                    &handle,
                    "info",
                    "Media",
                    &format!("清理 {pruned} 条超期的媒体任务台账行（终态且逾 30 天）"),
                );
            }
            // 增长采样搭这趟车（R2.5.4：DB 读走 spawn_blocking；不新增定时器，
            // 这个块本来就是"启动后跑一次"的现成接缝）。它是评审 R8 唯一的数据来源：
            // chat_history 的保留期要等真实增长速度，而此前没有任何地方在统计它。
            let sampler = handle.clone();
            let _ = tokio::task::spawn_blocking(move || {
                crate::chat_history::log_growth_sample(&sampler)
            });
        });
    }

    // IM 网关自启动（阶段四）：Rust 侧 ImManager 取代前端 IMLifecycle——setup 内创建并 manage，
    // 后台自启动已启用渠道（不再依赖 hub 窗口是否加载/刷新）；启动失败仅日志，不阻断应用。
    // 阶段四：设置页经强类型 RPC（rpc/im.rs）控制渠道，结果经 im://* 事件回传。
    {
        let handle = app.clone();
        let mgr = crate::im::manager::ImManager::new(handle.clone());
        handle.manage(mgr.clone());
        tauri::async_runtime::spawn(async move {
            let cancelled = |h: &tauri::AppHandle| {
                h.state::<startup::StartupState>()
                    .cancelled
                    .load(Ordering::SeqCst)
            };
            if cancelled(&handle) {
                return;
            }
            mgr.start().await;
            if cancelled(&handle) {
                mgr.shutdown().await;
            }
        });
    }

    // A2A 服务自启动（a2a.enabled，默认关闭；启动失败仅日志，不阻断应用）
    {
        let handle = app.clone();
        tauri::async_runtime::spawn(async move {
            let (enabled, port) = handle
                .try_state::<crate::config::ConfigManager>()
                .map(|cm| {
                    (
                        cm.get::<bool>(crate::a2a::KEY_ENABLED).unwrap_or(false),
                        cm.get::<u16>(crate::a2a::KEY_PORT)
                            .unwrap_or(crate::a2a::DEFAULT_PORT),
                    )
                })
                .unwrap_or((false, crate::a2a::DEFAULT_PORT));
            if enabled {
                if handle
                    .state::<startup::StartupState>()
                    .cancelled
                    .load(Ordering::SeqCst)
                {
                    return;
                }
                let svc = handle.state::<std::sync::Arc<crate::a2a::A2aService>>();
                if let Err(e) = svc.inner().start(&handle, port).await {
                    crate::emit_log(&handle, "error", "A2A", &format!("自启动失败: {e}"));
                }
                if handle
                    .state::<startup::StartupState>()
                    .cancelled
                    .load(Ordering::SeqCst)
                {
                    svc.inner().stop().await;
                }
            }
        });
    }

    // Sherpa 语音引擎后台加载（STT 固定 SenseVoice + TTS VITS）
    {
        let app_handle = app.clone();
        let asr_dir: String;
        let tts_dir: String;
        let threads: i32;
        let resource_dir: std::path::PathBuf;
        {
            // B4: ConfigManager 可选化 —— 不可用时用默认值（空目录 → 加载失败降级，不阻断启动）
            let cm = app.try_state::<crate::config::ConfigManager>();
            asr_dir = cm
                .as_ref()
                .and_then(|c| c.get::<String>("voice.sherpa.asrModelDir"))
                .unwrap_or_default();
            tts_dir = cm
                .as_ref()
                .and_then(|c| c.get::<String>("voice.sherpa.ttsModelDir"))
                .unwrap_or_default();
            threads = cm
                .as_ref()
                .and_then(|c| c.get::<i32>("voice.sherpa.numThreads"))
                .unwrap_or(2);
            resource_dir = cm.map(|c| c.app_path_resource_dir()).unwrap_or_else(|| {
                app.path()
                    .resource_dir()
                    .unwrap_or_else(|_| std::env::current_dir().unwrap_or_default())
            });
        }
        tauri::async_runtime::spawn(async move {
            let st = app_handle.state::<crate::sherpa::SherpaState>().inner();
            let result = tokio::task::spawn_blocking(move || {
                crate::sherpa::load_models_blocking(&asr_dir, &tts_dir, threads, &resource_dir)
            })
            .await;
            if app_handle
                .state::<startup::StartupState>()
                .cancelled
                .load(Ordering::SeqCst)
            {
                return;
            }
            match result {
                Ok(Ok((rec, tts))) => {
                    *st.recognizer.lock().await = Some(rec);
                    *st.tts.lock().await = Some(tts);
                    st.init_status.store(1, Ordering::Relaxed);
                }
                Ok(Err(e)) => {
                    *st.init_error.lock().await = e;
                    st.init_status.store(2, Ordering::Relaxed);
                }
                Err(e) => {
                    *st.init_error.lock().await = format!("加载线程失败: {e}");
                    st.init_status.store(2, Ordering::Relaxed);
                }
            }
        });
    }

    startup::advance(app, startup::StartupStage::Services);
    if !startup::active(app) {
        return Ok(());
    }

    // Anima 记忆灵魂系统初始化
    // 语义嵌入模型从配置读取（anima.embedding.*）：缺文件/sha 不匹配 → resolve_embedder 自动降级
    let cm = app.try_state::<crate::config::ConfigManager>();
    let model = cm
        .as_ref()
        .and_then(|c| c.get::<String>("anima.embedding.model"))
        .unwrap_or_else(|| "hash".into());
    let sha256 = cm
        .as_ref()
        .and_then(|c| c.get::<String>("anima.embedding.modelSha256"))
        .unwrap_or_default();
    let kind = crate::anima::embedder::EmbedderKind::parse_kind(&model);
    let model_dir = crate::anima::commands::resolve_model_dir(app);
    let resolved_embedder = crate::anima::embedder::resolve_embedder(kind, &model_dir, &sha256);
    match crate::anima::commands::AnimaState::new(app, resolved_embedder) {
        Ok(anima_state) => {
            if !startup::active(app) {
                return Ok(());
            }
            let anima_conn = anima_state.conn.clone();
            let anima_mood = anima_state.mood.clone();
            let anima_running_flag = anima_state.anima_running.clone();
            let mood_loop_active = anima_state.mood_loop_active.clone();

            app.manage(anima_state);

            // 自发想念守护进程（泊松+贝叶斯+冗余闸门，60s tick；spontaneous.enabled 默认关）与 Live2D 姿态事件（anima://posture，5s 采样）
            crate::anima::spontaneous::spawn_spontaneous(app.clone(), anima_running_flag.clone());
            crate::session_loop::posture::spawn_posture_emitter(
                app.clone(),
                anima_running_flag.clone(),
            );

            // v1.1 autoReembed（anima.embedding.autoReembed，默认 true）：存在旧模型存量记忆时启动后自动后台重嵌入（与 anima_start_reembed 共用单飞 CAS）
            crate::anima::commands::spawn_auto_reembed_if_stale(app.clone());

            // 心境自然回归基线心跳（每 5 分钟；基线固定，见 `anima::clock::BASELINE_VALENCE`）
            // R1.2.5: mood_loop_active CAS guard prevents duplicate loops on re-spawn
            if mood_loop_active
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::Relaxed)
                .is_ok()
            {
                let mood_running = anima_running_flag.clone();
                let mood_conn = anima_conn.clone();
                let mood_app = app.clone();
                tauri::async_runtime::spawn(async move {
                    let mut tick: u64 = 0;
                    loop {
                        tokio::time::sleep(std::time::Duration::from_secs(300)).await;
                        if !mood_running.load(Ordering::Relaxed) {
                            break;
                        }
                        anima_mood.decay_toward_baseline_to(crate::anima::clock::BASELINE_VALENCE);
                        // 保留期清理（mood_log 30 天 / 审计日志 90 天），每 6 个心跳 = 30 分钟；幂等 + best-effort，失败仅 warn。
                        tick += 1;
                        if tick.is_multiple_of(6) {
                            let conn = mood_conn.clone();
                            let app_log = mood_app.clone();
                            match tokio::task::spawn_blocking(move || {
                                crate::anima::lifecycle::retention_sweep(&conn.lock())
                            })
                            .await
                            {
                                Ok(Ok(n)) if n > 0 => crate::emit_log(
                                    &app_log,
                                    "info",
                                    "AnimaMood",
                                    &format!("保留期清理删除 {n} 条（mood_log/审计日志）"),
                                ),
                                Ok(Ok(_)) => {}
                                Ok(Err(e)) => crate::emit_log(
                                    &app_log,
                                    "warn",
                                    "AnimaMood",
                                    &format!("保留期清理失败: {e}"),
                                ),
                                Err(e) => crate::emit_log(
                                    &app_log,
                                    "warn",
                                    "AnimaMood",
                                    &format!("保留期清理任务异常: {e}"),
                                ),
                            }
                        }
                    }
                    mood_loop_active.store(false, Ordering::Relaxed);
                });
            }
        }
        Err(e) => {
            // A2 / R2.4.4: setup 内可拿 app handle → 经 emit_log 脱敏后广播。
            crate::emit_log(app, "error", "Anima", &format!("init failed: {e}"));
        }
    }

    if !startup::active(app) {
        return Ok(());
    }
    let running = app.state::<Arc<AtomicBool>>().inner().clone();

    // R1.2.2: 系统托盘 — 关闭 hub 窗口时最小化到托盘，退出通过托盘菜单
    {
        use tauri::menu::{MenuBuilder, MenuItemBuilder, PredefinedMenuItem};
        use tauri::tray::TrayIconBuilder;

        let show_item = MenuItemBuilder::with_id("show", "显示夜璃").build(app)?;
        let sep = PredefinedMenuItem::separator(app)?;
        let quit_item = MenuItemBuilder::with_id("exit", "退出夜璃").build(app)?;
        let menu = MenuBuilder::new(app)
            .item(&show_item)
            .item(&sep)
            .item(&quit_item)
            .build()?;

        if let Some(icon) = app.default_window_icon().cloned() {
            let _tray = TrayIconBuilder::new()
                .menu(&menu)
                .icon(icon)
                .on_menu_event(move |app, event| match event.id().as_ref() {
                    "show" => {
                        if startup::show_splash(app) {
                            return;
                        }
                        if let Some(win) = app.get_webview_window("hub") {
                            let _ = win.show();
                            let _ = win.set_focus();
                        }
                    }
                    "exit" => {
                        request_ordered_shutdown(app);
                    }
                    _ => {}
                })
                .build(app);
            if let Err(ref e) = _tray {
                emit_log(
                    app,
                    "warn",
                    "lifecycle",
                    &format!("Tray icon creation failed: {}", e),
                );
            }
        } else {
            emit_log(
                app,
                "warn",
                "lifecycle",
                "No default window icon found, skipping tray",
            );
        }
    }

    // R69: 全局鼠标位置广播（仅位置变化时发射，减少 IPC 压力）
    // R1.2.6: Config-driven — only spawn if user has mouse tracking enabled
    // B4: ConfigManager 不可用时默认启用（与默认值一致）
    let mouse_tracking_enabled = app
        .try_state::<crate::config::ConfigManager>()
        .and_then(|c| c.get::<bool>("mouse_tracking.enabled"))
        .unwrap_or(true); // default: enabled
                          // running 标志与持久化配置对齐：关闭时必须翻成 false，
                          // 否则 toggle_mouse_tracking(true) 会因「Already running」提前返回，
                          // 不拉起 poller 也不落盘 → 重启后开关回弹为关（持久化失效）
    running.store(mouse_tracking_enabled, Ordering::Relaxed);
    if mouse_tracking_enabled {
        let mouse_handle = spawn_mouse_poller(app_handle.clone(), running.clone());
        if let Ok(mut guard) = app
            .state::<Arc<Mutex<Option<thread::JoinHandle<()>>>>>()
            .lock()
        {
            *guard = Some(mouse_handle);
        }
    }

    // 环境感知采样线程（具身智能阶段 2 · PR1；PR2 起**事件驱动**）：由事件泵
    // （perception/win_events.rs：WinEvent 钩子 + WTS 会话 + 电源通知）唤醒，
    // 等待时长按「下一个阈值跨越时刻 / 截图地板 / 60s 心跳」自适应取最小；
    // 泵失效时退化为纯定时采样（心跳兜底，不会失明）。详见 wiki/fn/12。
    // 每轮重读 perception.* 配置——总开关关闭时零 Win32 调用、**零钩子注册**
    // 并清空快照（「关了就绝不采样」），子开关变化 60s 内自动生效，
    // 无需 config 监听收敛（config://changed 只服务 mouse poller，见下）。
    // perception.enabled（2026-10-14 起默认开）被用户关掉时钩子不注册、线程只在心跳醒来（开销可忽略）。
    if let Some(env_cache) = app.try_state::<session_loop::env_perception::EnvSnapshotCache>() {
        env_cache.spawn_sampler(&app_handle);
    }

    // mouse_tracking.enabled 的统一运行时收敛点：agent 经 config action=set 直改本 key
    // 时绕过 toggle_mouse_tracking（只落盘不启停 poller），导致配置与运行态漂移、
    // 且 input://mouse-move-toggle 不广播使各窗口开关 UI 滞留旧值。此处监听
    // config://changed：任意写路径（设置页开关 / agent config action=set）都重读配置、
    // 幂等同步 poller 并广播 toggle 事件。设置页开关路径下运行态已一致 → no-op，
    // toggle 事件同值回环（前端幂等）无害。
    let cfg_listen_app = app_handle.clone();
    app_handle.listen(crate::events::EVENT_CONFIG_CHANGED, move |event| {
        let payload: serde_json::Value = match serde_json::from_str(event.payload()) {
            Ok(v) => v,
            Err(_) => return,
        };
        if payload["key"].as_str() != Some("mouse_tracking.enabled") {
            return;
        }
        let enabled = cfg_listen_app
            .try_state::<crate::config::ConfigManager>()
            .and_then(|c| c.get::<bool>("mouse_tracking.enabled"))
            .unwrap_or(true);
        crate::window_manager::apply_mouse_tracking_runtime(&cfg_listen_app, enabled);
        let _ = cfg_listen_app.emit(crate::events::EVENT_MOUSE_MOVE_TOGGLE, enabled);
    });

    // R1.2.4: 自启动插件（默认关闭，由用户在设置面板显式开启）
    #[cfg(desktop)]
    {
        use tauri_plugin_autostart::MacosLauncher;
        app.plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            None,
        ))?;
    }

    // runtime 线程已就绪（上方 RuntimeState::init 已 manage）：
    // 线程惰性启动（首条消息 ensure），无独立常驻 actor 需要拉起；
    // 关机由 ordered_shutdown → RuntimeState::shutdown_all 收口。
    if !startup::active(app) {
        return Ok(());
    }
    startup::advance(app, startup::StartupStage::Backend);
    create_hub_window(app)?;
    crate::window_manager::WindowManager::restore_position(app, "hub", None, None);
    startup::spawn_frontend_watchdog(app);
    Ok(())
}

/// hub 窗口必须在主线程创建：后台线程经 `Message::CreateWindow` 派发时，
/// tauri-runtime-wry 2.10.1 的 Err 分支只 `log::error!` 不回传错误——
/// `build()?` 返回 Ok 而窗口实际未创建，启动随后空等前端看门狗超时
/// （2026-09-07 日志实录：WebView2 0x8007139F ERROR_INVALID_STATE，
/// 前一实例非正常退出后 WebView2 状态未清干净时高概率复现）。
/// 主线程直接 build 可拿到真实错误；对瞬时 WebView2 状态错误重试 3 次。
fn create_hub_window(app: &AppHandle) -> Result<tauri::WebviewWindow, Box<dyn std::error::Error>> {
    const MAX_ATTEMPTS: u32 = 3;
    let hub_config = app
        .config()
        .app
        .windows
        .iter()
        .find(|w| w.label == "hub")
        .ok_or("Missing hub window configuration")?;
    let mut attempt = 1;
    loop {
        match build_hub_on_main_thread(app, hub_config) {
            Ok(window) => return Ok(window),
            Err(error) => {
                emit_log(
                    app,
                    "error",
                    "Startup",
                    &format!("hub 窗口创建失败（第 {attempt}/{MAX_ATTEMPTS} 次）: {error}"),
                );
                if attempt >= MAX_ATTEMPTS {
                    return Err(error);
                }
                attempt += 1;
                // build 报 Err 时窗口不会挂进 manager；若它其实已创建成功，
                // 直接复用（先查再睡：这正是重试要救的那条路径，不该白等 2s）。
                if let Some(window) = app.get_webview_window("hub") {
                    return Ok(window);
                }
                // WebView2 浏览器进程/用户数据目录锁需要一点时间释放
                thread::sleep(StdDuration::from_secs(2));
            }
        }
    }
}

/// `run_on_main_thread` 不回传闭包返回值，用一次性 channel 把真实的
/// build 结果（含错误）取回调用线程。
/// 带 10s 上限：若主线程被卡住（模态框 / WebView2 COM 停滞，正是本次修复
/// 针对的故障类），无限 `recv()` 会让 `initialize_backend` 永不返回——而它
/// 自身就是那个被阻塞的 future，60s 初始化预算与前端看门狗都还没武装，
/// 该路径将完全没有超时。超时按本次尝试失败计，重试/失败路径保持可达。
fn build_hub_on_main_thread(
    app: &AppHandle,
    config: &tauri::utils::config::WindowConfig,
) -> Result<tauri::WebviewWindow, Box<dyn std::error::Error>> {
    let (tx, rx) = std::sync::mpsc::channel();
    let app_for_main = app.clone();
    let config = config.clone();
    app.run_on_main_thread(move || {
        let _ = tx.send(
            tauri::WebviewWindowBuilder::from_config(&app_for_main, &config)
                .and_then(|b| b.build()),
        );
    })?;
    rx.recv_timeout(StdDuration::from_secs(10))
        .map_err(|error| format!("hub window creation did not respond: {error}"))?
        .map_err(Into::into)
}
