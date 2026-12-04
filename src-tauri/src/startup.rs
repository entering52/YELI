//! L1/L4 - startup window lifecycle and read-only progress snapshot.
//! Rules: minimum window authority, bounded startup, no sensitive error payloads.

use serde::{Deserialize, Serialize};
use std::sync::{
    atomic::{AtomicBool, AtomicU32, Ordering},
    Mutex,
};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};
use ts_rs::TS;

#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, TS,
)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub enum StartupStage {
    #[default]
    Starting,
    Config,
    Runtime,
    Services,
    Backend,
    Theme,
    Sdk,
    View,
    Ready,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub enum StartupTheme {
    Dark,
    Light,
}

impl StartupTheme {
    fn from_saved(value: Option<&str>) -> Self {
        if value == Some("light") {
            Self::Light
        } else {
            Self::Dark
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct StartupSnapshot {
    pub stage: StartupStage,
    pub theme: StartupTheme,
    /// 固定日志目录（启动失败提示要给出真实可找的路径；初始化前兜底为 null）。
    pub log_dir: Option<String>,
}

#[derive(Default)]
pub struct StartupState {
    stage: Mutex<StartupStage>,
    pub cancelled: AtomicBool,
    pub worker_finished: AtomicBool,
    /// 启动时间线零点：首次阶段推进的时刻（更早的进程启动过程没有阶段锚点，
    /// 日志里的 since boot 从 Config 起算）。
    boot: Mutex<Option<Instant>>,
    /// 上一次阶段**真正前进**的时刻，用于计算阶段间耗时。
    last_advance: Mutex<Option<Instant>>,
    /// hub 代数：看门狗每次自动 reload +1。reload 后前端从零重新引导并重报
    /// Theme，阶段时间线会出现「倒带」，日志必须带代数才能区分 reload 前后。
    generation: AtomicU32,
}

/// 一次真实的阶段推进（advance 真正生效时返回），供埋点日志输出。
pub struct StageProgress {
    pub prev: StartupStage,
    pub since_prev: Duration,
    pub since_boot: Duration,
}

impl StartupState {
    pub fn stage(&self) -> StartupStage {
        self.stage
            .lock()
            .map(|s| *s)
            .unwrap_or(StartupStage::Failed)
    }

    pub fn generation(&self) -> u32 {
        self.generation.load(Ordering::SeqCst)
    }

    /// 看门狗 reload 分支专用：代数 +1 并返回新代数。
    pub fn bump_generation(&self) -> u32 {
        self.generation.fetch_add(1, Ordering::SeqCst) + 1
    }

    fn mark_failed(&self) -> bool {
        let mut stage = self.stage.lock().unwrap_or_else(|error| error.into_inner());
        if *stage >= StartupStage::Ready {
            return false;
        }
        *stage = StartupStage::Failed;
        self.cancelled.store(true, Ordering::SeqCst);
        true
    }

    /// 阶段真正前进时更新状态并返回推进信息（上一阶段 / 距上次推进 / 距零点）；
    /// 重复上报同一阶段、回退、以及 Ready 之后的迟到上报都返回 None。
    fn advance(&self, next: StartupStage) -> Option<StageProgress> {
        let mut stage = self.stage.lock().unwrap_or_else(|error| error.into_inner());
        let mut boot = self.boot.lock().unwrap_or_else(|error| error.into_inner());
        let mut last = self
            .last_advance
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if *stage >= StartupStage::Ready || next <= *stage {
            return None;
        }
        let now = Instant::now();
        let prev = *stage;
        *stage = next;
        if boot.is_none() {
            *boot = Some(now);
        }
        let since_prev = last
            .map(|t| now.duration_since(t))
            .unwrap_or(Duration::ZERO);
        *last = Some(now);
        let since_boot = now.duration_since((*boot).expect("boot is set above"));
        Some(StageProgress {
            prev,
            since_prev,
            since_boot,
        })
    }
}

pub fn advance(app: &AppHandle, stage: StartupStage) {
    let state = app.state::<StartupState>();
    if let Some(progress) = state.advance(stage) {
        crate::emit_log(
            app,
            "info",
            "Startup",
            &format!(
                "[gen {}] stage {:?} -> {:?} (+{}ms, {}ms since boot)",
                state.generation(),
                progress.prev,
                stage,
                progress.since_prev.as_millis(),
                progress.since_boot.as_millis()
            ),
        );
    }
}

pub fn fail(app: &AppHandle, error: impl std::fmt::Display) {
    let state = app.state::<StartupState>();
    if !state.mark_failed() {
        return;
    }
    let generation = state.generation();
    crate::emit_log(
        app,
        "error",
        "Startup",
        &format!("[gen {generation}] Startup failed: {error}"),
    );
    // 失败后立即销毁 hub（此刻它必然还不可见）：掐断前端的初始化尾巴——
    // 预热窗口的 setTimeout、桌宠恢复、整串事件订阅都会随 webview 一起消失。
    // 不销毁的实录（2026-11-02 dev-launch-log.txt）：看门狗 06:41:31 判失败后，
    // hub 仍在 06:42:20 预热出 settings/chat-room/agent-space 三个渲染进程，
    // 应用以 10 进程常驻且无任何可见入口。失败后的唯一界面是 splash 的
    // 关闭按钮，它走既有 ordered_shutdown。
    if let Some(hub) = app.get_webview_window("hub") {
        if let Err(e) = hub.destroy() {
            crate::emit_log(
                app,
                "warn",
                "Startup",
                &format!("[gen {generation}] Failed to destroy hub after startup failure: {e}"),
            );
        }
    }
    // splash 初始 visible:false（首帧自显示）——若启动在 splash.js 运行前就
    // 失败（如后端初始化出错），必须由 Rust 兜底显示，否则用户什么都看不到。
    if !show_splash(app) {
        // splash 已随成功交接销毁：失败面只剩日志，不能让这次判死无声无息。
        crate::emit_log(
            app,
            "warn",
            "Startup",
            &format!("[gen {generation}] splash already destroyed; failure surfaced to logs only"),
        );
    }
}

/// 让 splash 回到屏幕上：初始 `visible:false` 意味着隐藏态窗口只 `set_focus`
/// 是看不见的，show 必须先行。返回 splash 是否仍存在，调用方据此决定是否
/// 回退到 hub（启动完成后 splash 已销毁）。
pub fn show_splash(app: &AppHandle) -> bool {
    let Some(splash) = app.get_webview_window("splash") else {
        return false;
    };
    let _ = splash.show();
    let _ = splash.set_focus();
    true
}

pub fn active(app: &AppHandle) -> bool {
    let state = app.state::<StartupState>();
    !state.cancelled.load(Ordering::SeqCst) && state.stage() < StartupStage::Ready
}

/// 前端静默预算：连续这么久没有推进阶段就判超时。dev 走 Vite 按需编译 +
/// WebView2 冷启动，Windows 真机实测首次上报耗时可到 67–78s（2026-10-22）；
/// 2026-11-03 启动排查进一步实测：冷窗口内单模块首次 transform 需 18–35s
/// （main.ts 18.3s / App.vue 34.5s / theme.ts 21.1s），数百模块排队时 180s
/// 预算仍会在 Backend 阶段静默耗尽（2026-11-02 dev-launch-log.txt），故 dev
/// 放宽到 420s（约 12–20 个冷模块的串行预算）。release 资源本地打包，45s
/// 足够，生产环境不该等 7 分钟。看门狗允许每次真实进展续期，所以这是
/// 「静默量」而不是整段启动的墙钟。超时不再是死路：先自动重载 hub 一次并
/// 重新给满预算（见 spawn_frontend_watchdog），重载后仍无进展才进 Failed 终态。
pub fn frontend_timeout() -> std::time::Duration {
    if cfg!(debug_assertions) {
        std::time::Duration::from_secs(420)
    } else {
        std::time::Duration::from_secs(45)
    }
}

/// 看门狗轮询间隔：1s 的最大判超时误差，不值得为一次启动多唤醒几十次。
const WATCHDOG_POLL: Duration = Duration::from_secs(1);

/// 前端启动看门狗。固定墙钟会把「还活着但某一步慢」的启动判死（例如 View
/// 上报后 `initialize`/`loadRegistry` 超过一个预算），45s 固定预算已被真机
/// 证明会误伤。规则：阶段真正推进就重新给满一个预算。阶段单调且集合封闭
/// （Backend 之后最多 Theme/Sdk/View/Ready 四次推进）⇒ 续期次数有上界；
/// 最后一次进展后沉默满一个预算仍判超时，真挂起不会被无限拖长。
pub struct FrontendWatchdog {
    budget: Duration,
    last_stage: StartupStage,
    deadline: Instant,
}

impl FrontendWatchdog {
    pub fn new(now: Instant, budget: Duration, stage: StartupStage) -> Self {
        Self {
            budget,
            last_stage: stage,
            deadline: now + budget,
        }
    }

    /// 距最近一次阶段前进（或看门狗启动）已沉默多久：deadline = 上次进展 +
    /// budget，反推即得上次进展时刻。判超时的日志用它回答「卡了多久」。
    fn silence(&self, now: Instant) -> Duration {
        let last_progress = self.deadline - self.budget;
        now.checked_duration_since(last_progress)
            .unwrap_or(Duration::ZERO)
    }

    /// true = 该判超时。只有阶段严格前进才续期：重复上报同一阶段与（理论上
    /// 不会发生的）回退都不算进展。
    pub fn expired(&mut self, stage: StartupStage, now: Instant) -> bool {
        if stage > self.last_stage {
            self.last_stage = stage;
            self.deadline = now + self.budget;
        }
        now >= self.deadline
    }
}

/// 启动看门狗的唯一装配点：等待前端推进阶段。预算耗尽不再直接判死——先
/// 自动重载 hub 一次（冷缓存导致的超时，重载即恢复：Vite 已编译完、WebView2
/// 已就绪；异常 wedged 的 webview 也靠重载自救），重载后重新给满一个预算；
/// 仍无进展才走统一的失败路径（失败时 fail() 会销毁 hub 停止后续预热）。
/// 失败消息保留最后阶段，日志能区分「一直没上报」与「报完 View 才挂」。
pub fn spawn_frontend_watchdog(app: &AppHandle) {
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let stage = handle.state::<StartupState>().stage();
        let budget = frontend_timeout();
        let generation = handle.state::<StartupState>().generation();
        crate::emit_log(
            &handle,
            "info",
            "Startup",
            &format!(
                "[gen {generation}] frontend watchdog armed: budget {}s, stage {stage:?}",
                budget.as_secs()
            ),
        );
        let mut watchdog = FrontendWatchdog::new(Instant::now(), budget, stage);
        let mut reloaded = false;
        loop {
            tokio::time::sleep(WATCHDOG_POLL).await;
            if !active(&handle) {
                return;
            }
            let stage = handle.state::<StartupState>().stage();
            let now = Instant::now();
            if !watchdog.expired(stage, now) {
                continue;
            }
            let silence = watchdog.silence(now);
            if !reloaded {
                reloaded = true;
                // reload 属新一代 hub：此后前端从零引导并重报 Theme，阶段
                // 日志的代数随之 +1，时间线「倒带」不会与旧代混淆。
                let new_generation = handle.state::<StartupState>().bump_generation();
                crate::emit_log(
                    &handle,
                    "warn",
                    "Startup",
                    &format!(
                        "[gen {new_generation}] frontend stalled at {stage:?} for {}s (silence budget {}s), reloading hub once before failing",
                        silence.as_secs(),
                        budget.as_secs()
                    ),
                );
                let reloadable = handle
                    .get_webview_window("hub")
                    .and_then(|hub| hub.eval("window.location.reload()").ok());
                if reloadable.is_some() {
                    // 重载即重新计一个满预算：页面从零重新引导，Theme 是它
                    // 重启后的第一个前进阶段，不能拿旧阶段当已观察到的进展。
                    watchdog = FrontendWatchdog::new(Instant::now(), budget, StartupStage::Backend);
                    continue;
                }
                // hub 已不存在或 eval 被拒（WebView2 死锁）：重载不可行，直接判死。
                crate::emit_log(
                    &handle,
                    "warn",
                    "Startup",
                    &format!(
                        "[gen {new_generation}] hub reload not feasible (window missing or eval denied), failing"
                    ),
                );
            } else {
                crate::emit_log(
                    &handle,
                    "warn",
                    "Startup",
                    &format!(
                        "frontend still stalled at {stage:?} for {}s after reload, failing",
                        silence.as_secs()
                    ),
                );
            }
            fail(
                &handle,
                format!("Frontend startup timed out (last stage: {stage:?}, silent {silence:?})"),
            );
            return;
        }
    });
}

// No frontend events: polling a retained snapshot cannot miss early setup stages.
#[tauri::command]
pub fn get_startup_status(
    window: tauri::WebviewWindow,
    app: AppHandle,
) -> Result<StartupSnapshot, crate::error::ErrorPayload> {
    if window.label() != "splash" {
        return Err(crate::acl::forbidden_from(
            window.label(),
            "get_startup_status",
        ));
    }
    // Expose only a closed appearance enum and the log dir, never arbitrary config or its errors.
    let saved = app
        .try_state::<crate::config::ConfigManager>()
        .and_then(|config| config.get::<String>("theme"));
    Ok(StartupSnapshot {
        stage: app.state::<StartupState>().stage(),
        theme: StartupTheme::from_saved(saved.as_deref()),
        log_dir: crate::logging::current_log_dir().map(|p| p.display().to_string()),
    })
}

#[tauri::command]
pub fn report_startup_stage(
    window: tauri::WebviewWindow,
    app: AppHandle,
    stage: StartupStage,
    detail: Option<String>,
) -> Result<(), crate::error::ErrorPayload> {
    if window.label() != "hub" || stage < StartupStage::Theme {
        return Err(crate::acl::forbidden_from(
            window.label(),
            "report_startup_stage",
        ));
    }
    if !active(&app) {
        // 启动已终止（失败/取消）时改为拒绝：调用方（main.ts bootstrap /
        // HubView onMounted）的初始化链会立刻断掉——预热窗口、桌宠恢复、
        // 事件订阅全挂在链上，静默 no-op 会让一个被判死的前端把整套常驻
        // 进程拉起来（2026-11-02 真机实录）。Ready 之后的整窗重载（配置
        // 清空后 location.reload）不受影响：那是正常运行态，必须放行。
        if app.state::<StartupState>().stage() >= StartupStage::Ready {
            return Ok(());
        }
        return Err(crate::error::AppError::Internal("启动已终止".into()).to_payload());
    }
    if stage == StartupStage::Failed {
        // Failed is a real terminal failure, not merely a progress marker: route it
        // through the same cancellation/splash fallback as backend failures.
        // detail 携带前端早期错误（如 initTheme/chunk 加载失败的 Error.message）：
        // 此前它只进前端 console（F12_Error），Startup 通道里只剩一句无因的
        // "frontend reported startup failure"，排障时对不上号。截断到 500 字符，
        // 脱敏仍由 emit_log 统一负责。
        let detail = detail
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .map(|d| format!(": {}", d.chars().take(500).collect::<String>()))
            .unwrap_or_default();
        fail(&app, format!("frontend reported startup failure{detail}"));
        return Ok(());
    }
    if stage == StartupStage::Ready {
        // Show must succeed before removing the only visible window.
        if let Err(error) = window.show() {
            fail(&app, error);
            return Err(crate::error::AppError::Internal("无法显示主窗口".into()).to_payload());
        }
        advance(&app, stage);
        if let Some(splash) = app.get_webview_window("splash") {
            if let Err(error) = splash.destroy() {
                crate::emit_log(
                    &app,
                    "error",
                    "Startup",
                    &format!("Close splash failed: {error}"),
                );
            }
        }
    } else {
        advance(&app, stage);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_is_monotonic_and_terminal() {
        for terminal in [StartupStage::Ready, StartupStage::Failed] {
            let state = StartupState::default();
            let _ = state.advance(StartupStage::Backend);
            let _ = state.advance(StartupStage::Config);
            assert_eq!(state.stage(), StartupStage::Backend);
            let _ = state.advance(terminal);
            let _ = state.advance(StartupStage::View);
            let _ = state.advance(StartupStage::Failed);
            assert_eq!(state.stage(), terminal);
        }
    }

    #[test]
    fn advance_reports_progress_only_on_real_movement() {
        let state = StartupState::default();
        let first = state
            .advance(StartupStage::Config)
            .expect("first advance moves");
        assert_eq!(first.prev, StartupStage::Starting);
        // 首次推进同时建立时间线零点：两个耗时都是 0。
        assert_eq!(first.since_prev, Duration::ZERO);
        assert_eq!(first.since_boot, Duration::ZERO);
        // 重复上报与回退不算进展，不产生日志负载。
        assert!(state.advance(StartupStage::Config).is_none());
        assert!(state.advance(StartupStage::Starting).is_none());
        let second = state
            .advance(StartupStage::Backend)
            .expect("forward advance moves");
        assert_eq!(second.prev, StartupStage::Config);
        assert!(second.since_boot >= second.since_prev);
    }

    #[test]
    fn generation_bumps_only_via_watchdog_reload() {
        let state = StartupState::default();
        assert_eq!(state.generation(), 0);
        let _ = state.advance(StartupStage::Config);
        assert_eq!(state.generation(), 0, "普通阶段推进不改代数");
        assert_eq!(state.bump_generation(), 1);
        assert_eq!(state.generation(), 1);
    }

    #[test]
    fn failure_cancels_once_and_rejects_late_ready() {
        let state = StartupState::default();
        let _ = state.advance(StartupStage::View);
        assert!(state.mark_failed());
        assert!(state.cancelled.load(Ordering::SeqCst));
        assert_eq!(state.stage(), StartupStage::Failed);
        assert!(!state.mark_failed());
        let _ = state.advance(StartupStage::Ready);
        assert_eq!(state.stage(), StartupStage::Failed);
    }

    #[test]
    fn late_failure_does_not_cancel_a_ready_application() {
        let state = StartupState::default();
        let _ = state.advance(StartupStage::Ready);
        assert!(!state.mark_failed());
        assert!(!state.cancelled.load(Ordering::SeqCst));
        assert_eq!(state.stage(), StartupStage::Ready);
    }

    #[test]
    fn splash_capability_is_minimal_and_window_attributes_match_hub() {
        let capability: serde_json::Value =
            serde_json::from_str(include_str!("../capabilities/splash.json")).unwrap();
        assert_eq!(capability["windows"], serde_json::json!(["splash"]));
        assert_eq!(
            capability["permissions"],
            serde_json::json!([
                "allow-get-startup-status",
                "core:window:allow-close",
                "core:window:allow-show",
                "core:window:allow-start-dragging"
            ])
        );
        let config: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let windows = config["app"]["windows"].as_array().unwrap();
        let hub = windows.iter().find(|w| w["label"] == "hub").unwrap();
        assert_eq!(hub["create"], false);
        assert_eq!(hub["visible"], false);
        let splash = windows.iter().find(|w| w["label"] == "splash").unwrap();
        assert_eq!(splash["url"], "splash.html");
        // splash 首帧自显示：初始隐藏以消除 WebView2 初始化期的纯色矩形
        assert_eq!(splash["visible"], false);
        for key in ["decorations", "shadow"] {
            assert_eq!(splash[key], hub[key]);
        }
        assert_eq!(splash["transparent"], false);
        assert_eq!(splash["backgroundColor"], "#171717");
        assert_eq!(splash["resizable"], false);
    }

    #[cfg(debug_assertions)]
    #[test]
    fn dev_frontend_budget_covers_vite_cold_start() {
        // 2026-10-22 真机实录：Windows + Vite dev，hub 首次上报耗时 67–78s。
        assert!(
            frontend_timeout() >= std::time::Duration::from_secs(120),
            "dev 前端预算 {}s 低于冷启动实测上界，正常启动会被判超时",
            frontend_timeout().as_secs()
        );
    }

    #[test]
    fn snapshot_exposes_only_closed_appearance_and_log_path() {
        for saved in [
            None,
            Some("dark"),
            Some("starglass"),
            Some("candleglass"),
            Some("unknown"),
        ] {
            assert_eq!(StartupTheme::from_saved(saved), StartupTheme::Dark);
        }
        let snapshot = StartupSnapshot {
            stage: StartupStage::Config,
            theme: StartupTheme::from_saved(Some("light")),
            log_dir: None,
        };
        let value = serde_json::to_value(snapshot).unwrap();
        assert_eq!(
            value,
            serde_json::json!({ "stage": "config", "theme": "light", "logDir": null })
        );
        // 真实日志目录要能原样到达 splash 失败提示（错误提示可行动性，2026-11-02）
        let snapshot = StartupSnapshot {
            stage: StartupStage::Failed,
            theme: StartupTheme::Dark,
            log_dir: Some(r"C:\Users\y\AppData\Roaming\com.fg.yeli\logs".into()),
        };
        let value = serde_json::to_value(snapshot).unwrap();
        assert_eq!(
            value["logDir"],
            serde_json::json!(r"C:\Users\y\AppData\Roaming\com.fg.yeli\logs")
        );
        let decoded: StartupSnapshot = serde_json::from_value(value).unwrap();
        assert_eq!(
            decoded.log_dir.as_deref(),
            Some(r"C:\Users\y\AppData\Roaming\com.fg.yeli\logs")
        );
        assert!(serde_json::from_str::<StartupTheme>("\"starglass\"").is_err());
    }

    #[test]
    fn frontend_stage_wire_round_trip() {
        for stage in [
            StartupStage::Theme,
            StartupStage::Sdk,
            StartupStage::View,
            StartupStage::Ready,
            StartupStage::Failed,
        ] {
            let value = serde_json::to_string(&stage).unwrap();
            assert_eq!(serde_json::from_str::<StartupStage>(&value).unwrap(), stage);
        }
        let mirror = include_str!("../../src/types/startup.ts");
        for stage in [
            StartupStage::Starting,
            StartupStage::Config,
            StartupStage::Runtime,
            StartupStage::Services,
            StartupStage::Backend,
            StartupStage::Theme,
            StartupStage::Sdk,
            StartupStage::View,
            StartupStage::Ready,
            StartupStage::Failed,
        ] {
            let wire = serde_json::to_value(stage).unwrap();
            assert!(mirror.contains(&format!("'{}'", wire.as_str().unwrap())));
        }
        assert_eq!(
            serde_json::to_string(&StartupStage::Ready).unwrap(),
            "\"ready\""
        );
    }

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn watchdog_without_progress_expires_at_budget() {
        let start = Instant::now();
        let mut watchdog = FrontendWatchdog::new(start, secs(45), StartupStage::Backend);
        assert!(!watchdog.expired(StartupStage::Backend, start + secs(44)));
        assert!(watchdog.expired(StartupStage::Backend, start + secs(45)));
    }

    #[test]
    fn watchdog_progress_resets_budget() {
        let start = Instant::now();
        let mut watchdog = FrontendWatchdog::new(start, secs(45), StartupStage::Backend);
        // View 在 44s 才上报：原预算 45s 已不够，但这个前端显然还活着。
        assert!(!watchdog.expired(StartupStage::View, start + secs(44)));
        assert!(!watchdog.expired(StartupStage::View, start + secs(60)));
        assert!(watchdog.expired(StartupStage::View, start + secs(89)));
    }

    #[test]
    fn watchdog_each_stage_advance_grants_one_more_budget() {
        let start = Instant::now();
        let mut watchdog = FrontendWatchdog::new(start, secs(45), StartupStage::Backend);
        assert!(!watchdog.expired(StartupStage::Theme, start + secs(44)));
        assert!(!watchdog.expired(StartupStage::Sdk, start + secs(88)));
        assert!(!watchdog.expired(StartupStage::View, start + secs(132)));
        // View→Ready 之间的沉默满一个预算仍要判挂起。
        assert!(watchdog.expired(StartupStage::View, start + secs(177)));
    }

    #[test]
    fn watchdog_duplicate_stage_does_not_extend() {
        let start = Instant::now();
        let mut watchdog = FrontendWatchdog::new(start, secs(45), StartupStage::Backend);
        assert!(!watchdog.expired(StartupStage::Backend, start + secs(44)));
        assert!(watchdog.expired(StartupStage::Backend, start + secs(45)));
    }

    /// 判超时日志的「卡了多久」读数：silence 从最近一次进展（或看门狗启动）
    /// 起算，阶段续期后归零重计。
    #[test]
    fn watchdog_silence_reports_time_since_last_progress() {
        let start = Instant::now();
        let mut watchdog = FrontendWatchdog::new(start, secs(45), StartupStage::Backend);
        assert_eq!(watchdog.silence(start + secs(10)), secs(10));
        // View 在 44s 续期：沉默从 44s 重新起算，而不是从 start 累计。
        assert!(!watchdog.expired(StartupStage::View, start + secs(44)));
        assert_eq!(watchdog.silence(start + secs(50)), secs(6));
    }

    /// 看门狗超时的重载路径：重建的 watchdog（spawn_frontend_watchdog 在
    /// reload 分支做的事）必须拿到全新预算，重载后 hub 的重报（Theme）才算
    /// 前进；否则重载即立即二次超时，重试路径形同虚设。
    #[test]
    fn watchdog_rebuild_after_reload_grants_a_fresh_budget() {
        let start = Instant::now();
        let mut watchdog = FrontendWatchdog::new(start, secs(45), StartupStage::View);
        assert!(watchdog.expired(StartupStage::View, start + secs(45)));
        // reload 分支：last_stage 回到 Backend（页面从零引导，Theme 是第一个
        // 前进阶段），deadline 重置为满预算。
        let mut rebuilt = FrontendWatchdog::new(start + secs(45), secs(45), StartupStage::Backend);
        assert!(!rebuilt.expired(StartupStage::Backend, start + secs(46)));
        // 重载后的前端重报 Theme：必须算前进并续期。
        assert!(!rebuilt.expired(StartupStage::Theme, start + secs(80)));
        // 重载后仍沉默 ⇒ 满一个预算后照样判死（重试不许变成无限等待）。
        assert!(rebuilt.expired(StartupStage::Theme, start + secs(125)));
    }
}
