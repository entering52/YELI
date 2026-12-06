//! L1 系统层 — 窗口管理
//! 职责: 窗口位置保存/恢复; 窗口状态管理
//! 规则: R1.3, R1.4, R8.6.4

use crate::config::ConfigManager;
use crate::error::AppError;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use tauri::{AppHandle, Emitter, Manager, PhysicalPosition};

/// All window labels in the app, used for save/restore loops.
const ALL_WINDOW_LABELS: &[&str] = &[
    "hub",
    "deskpet",
    "settings",
    "chat-room",
    "console-room",
    "agent-space",
    "anima-starmap",
];

/// Position config keys for a window label.
/// NOTE: deskpet positions are managed by the frontend (`deskpet.x/y`, see
/// useDeskPet.ts / DeskPetView.vue) — Rust save/restore must use the same keys,
/// otherwise the shutdown-save would write dead `window.deskpet.*` data.
fn pos_key(label: &str, suffix: &str) -> String {
    if label == "deskpet" {
        format!("deskpet.{suffix}")
    } else {
        format!("window.{label}.{suffix}")
    }
}

pub struct WindowManager;

/// `restore_position` 的四种结局（判定与执行分离：判定可单测，执行必须有日志）。
#[derive(Debug, PartialEq)]
enum RestoreDecision {
    /// 存档完整 → 用存档坐标
    Saved(f64, f64),
    /// 无存档但有默认值 → 用默认值
    Default(f64, f64),
    /// 只存到一个轴 → 视为无效，整体不动
    HalfSaved,
    /// 无存档也无默认 → 保持创建期行为（如 `center: true`）
    KeepCreation,
}

impl WindowManager {
    /// Save a single window's outer position to config as `window.<label>.x` / `window.<label>.y`.
    /// 最小化/隐藏时 Windows `outer_position()` 返回 (-32000, -32000) 占位坐标——
    /// 无条件保存会污染配置（窗口之后恢复在屏幕外，任务栏可见但点击不弹窗）。
    /// 异常坐标（任一轴 < -10000）跳过本次保存。
    pub fn save_position(app: &AppHandle, label: &str) -> Result<(), AppError> {
        if let Some(win) = app.get_webview_window(label) {
            if let Ok(pos) = win.outer_position() {
                if pos.x < -10000 || pos.y < -10000 {
                    return Ok(());
                }
                if let Some(config) = app.try_state::<ConfigManager>() {
                    config.set_raw(&pos_key(label, "x"), serde_json::json!(pos.x))?;
                    config.set_raw(&pos_key(label, "y"), serde_json::json!(pos.y))?;
                }
            }
        }
        Ok(())
    }

    /// Save positions of all known window labels (best-effort — missing windows are skipped).
    pub fn save_all_positions(app: &AppHandle) -> Result<(), AppError> {
        for label in ALL_WINDOW_LABELS {
            if let Err(e) = Self::save_position(app, label) {
                crate::emit_log(
                    app,
                    "error",
                    "WindowManager",
                    &format!("save position failed: {e}"),
                );
            }
        }
        Ok(())
    }

    /// Restore a window position from config, falling back to the provided defaults.
    /// Must be called after the window is created and ConfigManager is in Tauri state.
    /// `default_x`/`default_y` = `None` → no saved position means *do not move*
    /// (window keeps its creation defaults, e.g. `center: true`).
    ///
    /// 屏幕边界钳制：保存的位置可能失效（最小化占位 -32000、外接屏拔出、分辨率变化），
    /// 恢复到屏幕外会表现为「任务栏有图标但点击不弹窗」。钳制保证窗口至少
    /// 100×60 像素落在主屏工作区内；多屏布局变化时宁可回主屏也不可不可见。
    ///
    /// ⚠️ 每种结局都写一行日志（评审 §7.48）：本函数原先静默返回 `()`，于是
    /// "没有存档"与"存档读到了但 set_position 失败"在外部看起来一模一样 ——
    /// 而"窗口到底回位没有"是只有这里能回答的问题。判定抽成纯函数 `decide_restore`。
    pub fn restore_position(
        app: &AppHandle,
        label: &str,
        default_x: Option<f64>,
        default_y: Option<f64>,
    ) {
        if let Some(win) = app.get_webview_window(label) {
            if let Some(config) = app.try_state::<ConfigManager>() {
                let saved_x: Option<f64> = config.get(&pos_key(label, "x"));
                let saved_y: Option<f64> = config.get(&pos_key(label, "y"));
                match Self::decide_restore(saved_x, saved_y, default_x, default_y) {
                    RestoreDecision::Saved(x, y) => {
                        let (cx, cy) = Self::clamp_to_primary(app, label, x, y);
                        Self::move_to(app, label, win, cx, cy, "saved");
                    }
                    RestoreDecision::Default(x, y) => {
                        let (cx, cy) = Self::clamp_to_primary(app, label, x, y);
                        Self::move_to(app, label, win, cx, cy, "default");
                    }
                    RestoreDecision::HalfSaved => crate::emit_log(
                        app,
                        "warn",
                        "WindowManager",
                        &format!("position for {label} is half-saved (only one axis) → 不恢复"),
                    ),
                    RestoreDecision::KeepCreation => crate::emit_log(
                        app,
                        "info",
                        "WindowManager",
                        &format!("no saved position for {label} → 保持创建默认位置"),
                    ),
                }
            } else {
                crate::emit_log(
                    app,
                    "warn",
                    "WindowManager",
                    &format!("restore {label}: ConfigManager 不在 state，位置未恢复"),
                );
            }
        } else {
            crate::emit_log(
                app,
                "warn",
                "WindowManager",
                &format!("restore {label}: 窗口不存在（调用过早或 label 拼错）"),
            );
        }
    }

    /// 存档 / 默认值 → 该做哪一种恢复（纯判定，便于在无 AppHandle 的环境里测）。
    fn decide_restore(
        saved_x: Option<f64>,
        saved_y: Option<f64>,
        default_x: Option<f64>,
        default_y: Option<f64>,
    ) -> RestoreDecision {
        match (saved_x, saved_y) {
            (Some(x), Some(y)) => RestoreDecision::Saved(x, y),
            (None, None) => match (default_x, default_y) {
                (Some(x), Some(y)) => RestoreDecision::Default(x, y),
                _ => RestoreDecision::KeepCreation,
            },
            _ => RestoreDecision::HalfSaved,
        }
    }

    /// 真去挪窗口；失败必须出声（原来 `let _ =` 会把"读到了存档但没挪成"吞掉）。
    fn move_to(
        app: &AppHandle,
        label: &str,
        win: tauri::WebviewWindow,
        cx: f64,
        cy: f64,
        kind: &str,
    ) {
        match win.set_position(PhysicalPosition::new(cx as i32, cy as i32)) {
            Ok(()) => crate::emit_log(
                app,
                "info",
                "WindowManager",
                &format!("restored {label} position from {kind} to ({cx:.0}, {cy:.0})"),
            ),
            Err(e) => crate::emit_log(
                app,
                "warn",
                "WindowManager",
                &format!("set_position failed for {label} ({kind}): {e}"),
            ),
        }
    }

    /// 把目标坐标钳制到主屏可视区：保证窗口至少 100×60 像素可见。
    /// 无主屏信息（异常环境）时原样返回（set_position 失败由调用方忽略）。
    ///
    /// ⚠️ 判"要不要钳"用**全部**在线屏幕，只有真要钳时才回主屏：多屏用户的存档坐标
    ///    常常就在副屏上（主屏 1920 宽时 x≈2500），只按主屏钳会每次开机把窗口拽回主屏 ——
    ///    那是丢布局，不是修布局（原来就是这个行为）。
    fn clamp_to_primary(app: &AppHandle, label: &str, x: f64, y: f64) -> (f64, f64) {
        // 窗口当前外尺寸（未移动前即创建尺寸；取不到时按常见尺寸兜底）
        let (win_w, win_h) = app
            .get_webview_window(label)
            .and_then(|w| w.outer_size().ok())
            .map(|s| (s.width as f64, s.height as f64))
            .unwrap_or((400.0, 600.0));
        let monitors: Vec<(i32, i32, u32, u32)> = app
            .available_monitors()
            .unwrap_or_default()
            .iter()
            .map(|m| {
                (
                    m.position().x,
                    m.position().y,
                    m.size().width,
                    m.size().height,
                )
            })
            .collect();
        if visible_on_any(&monitors, x, y, win_w, win_h) {
            return (x, y);
        }
        let Some(monitor) = app.primary_monitor().ok().flatten() else {
            return (x, y);
        };
        let area = monitor.position();
        let size = monitor.size();
        let min_x = area.x as f64 - win_w + 100.0;
        let min_y = area.y as f64 - win_h + 60.0;
        let max_x = area.x as f64 + size.width as f64 - 100.0;
        let max_y = area.y as f64 + size.height as f64 - 60.0;
        (x.clamp(min_x, max_x), y.clamp(min_y, max_y))
    }
}

// ── Tauri commands (called from TS after programmatic window creation) ──

/// 坐标是否至少在某个在线屏幕里露出 100×60 像素（与钳制用的余量同一套数）。
/// 参数摊平成 `(x, y, width, height)` 元组，这样判定不依赖 tauri 的 Monitor 就能测。
fn visible_on_any(
    monitors: &[(i32, i32, u32, u32)],
    x: f64,
    y: f64,
    win_w: f64,
    win_h: f64,
) -> bool {
    monitors.iter().any(|(mx, my, mw, mh)| {
        let (mx, my) = (*mx as f64, *my as f64);
        let (mw, mh) = (*mw as f64, *mh as f64);
        x >= mx - win_w + 100.0
            && x <= mx + mw - 100.0
            && y >= my - win_h + 60.0
            && y <= my + mh - 60.0
    })
}

#[cfg(test)]
mod visible_tests {
    use super::visible_on_any;

    /// 主屏 0..1920 + 副屏 1920..3840：副屏上的存档坐标必须原样保留，
    /// 否则多屏用户每次开机都被拽回主屏（这是丢布局，不是修布局）。
    #[test]
    fn secondary_monitor_position_counts_as_visible() {
        let mons = [(0, 0, 1920, 1080), (1920, 0, 1920, 1080)];
        assert!(visible_on_any(&mons, 2500.0, 120.0, 400.0, 600.0));
    }

    /// 真正要钳的两种情况：最小化占位 (-32000) 与拔屏后落在所有屏幕之外。
    #[test]
    fn off_screen_and_minimized_placeholder_are_not_visible() {
        let mons = [(0, 0, 1920, 1080), (1920, 0, 1920, 1080)];
        assert!(!visible_on_any(&mons, -32000.0, -32000.0, 400.0, 600.0));
        assert!(!visible_on_any(
            &[(0, 0, 1920, 1080)],
            2500.0,
            120.0,
            400.0,
            600.0
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::{RestoreDecision, WindowManager};

    fn d(sx: Option<f64>, sy: Option<f64>, dx: Option<f64>, dy: Option<f64>) -> RestoreDecision {
        WindowManager::decide_restore(sx, sy, dx, dy)
    }

    #[test]
    fn restore_decision_prefers_full_saved_pair_over_defaults() {
        assert_eq!(
            d(Some(1.0), Some(2.0), Some(900.0), Some(900.0)),
            RestoreDecision::Saved(1.0, 2.0)
        );
    }

    #[test]
    fn restore_decision_falls_back_to_default_only_when_both_axes_absent() {
        assert_eq!(
            d(None, None, Some(10.0), Some(20.0)),
            RestoreDecision::Default(10.0, 20.0)
        );
        // 前端 restoreWindowPosition 默认不传 defaultX/Y ⇒ 保持创建期行为，不许乱挪
        assert_eq!(d(None, None, None, None), RestoreDecision::KeepCreation);
        assert_eq!(
            d(None, None, Some(10.0), None),
            RestoreDecision::KeepCreation
        );
    }

    /// 半套存档（历史上写坏过一轴）必须整体不恢复：只挪一个轴会把窗口推到屏幕外，
    /// 表现成"任务栏有图标但点不出来"。
    #[test]
    fn restore_decision_treats_half_saved_as_invalid() {
        assert_eq!(
            d(Some(1.0), None, Some(5.0), Some(5.0)),
            RestoreDecision::HalfSaved
        );
        assert_eq!(d(None, Some(2.0), None, None), RestoreDecision::HalfSaved);
    }
}

/// Restore a window's position from config. Called from TS after programmatic window creation.
/// `default_x`/`default_y` = `None` → window keeps its creation defaults when no saved position.
#[tauri::command]
pub fn window_restore_position(
    app: AppHandle,
    label: String,
    default_x: Option<f64>,
    default_y: Option<f64>,
) -> Result<(), String> {
    WindowManager::restore_position(&app, &label, default_x, default_y);
    Ok(())
}

/// 幂等同步鼠标 poller 运行态到目标值（不落盘、不广播）。
/// toggle 命令与 config://changed 监听共用：任意写路径（设置页开关 / agent
/// config action=set）都经此收敛运行态，消除「配置与 poller 漂移」。
pub fn apply_mouse_tracking_runtime(app: &AppHandle, enabled: bool) {
    let running = app.state::<Arc<AtomicBool>>().inner().clone();
    let handle_state = app
        .state::<Arc<Mutex<Option<JoinHandle<()>>>>>()
        .inner()
        .clone();

    if enabled {
        // 仅在未运行时拉起；已运行则跳过 spawn（幂等）
        if !running.load(Ordering::Relaxed) {
            running.store(true, Ordering::Relaxed);
            let handle = crate::spawn_mouse_poller(app.clone(), running.clone());
            if let Ok(mut guard) = handle_state.lock() {
                *guard = Some(handle);
            }
        }
    } else if running.load(Ordering::Relaxed) {
        // 仅在运行时停止（幂等）
        running.store(false, Ordering::Relaxed);
        if let Ok(mut guard) = handle_state.lock() {
            if let Some(handle) = guard.take() {
                let _ = handle.join();
            }
        }
    }
}

/// Toggle global mouse tracking on/off at runtime.
/// Persists preference to config so it survives restarts.
#[tauri::command]
pub fn toggle_mouse_tracking(app: AppHandle, enabled: bool) -> Result<(), String> {
    // Persist to config — 无条件落盘：即使运行态恰好一致也写入，
    // 自愈 running 标志与配置的漂移（如 agent 经 config action=set 直改本 key）
    if let Some(config) = app.try_state::<ConfigManager>() {
        config
            .set_raw("mouse_tracking.enabled", serde_json::json!(enabled))
            .map_err(|e| e.to_payload().message)?;
    }

    apply_mouse_tracking_runtime(&app, enabled);
    let _ = app.emit(crate::events::EVENT_MOUSE_MOVE_TOGGLE, enabled);

    Ok(())
}

/// R9 的**退出兜底**：`RunEvent::Exit` 是"用户注销/关机"（Windows `WM_ENDSESSION` → tao `loop_destroyed()`）
/// 也保证会到的那一个事件；tauri 在跑完回调**之后**才 `cleanup_before_exit()`（tauri 2.10.3 `app.rs:1304-1307`）
/// ⇒ 这里 managed state 还活着，`save_all_positions` 读得到 ConfigManager。
/// 再写一次窗口位置是**幂等**的：`save_position` 有 -32000 占位护栏、窗口不存在静默跳过、逐窗口 emit_log；
/// 正常退出路径已经在 `ordered_shutdown` 写过一次，这里只是给"没走到那条收口"的退出补上。
pub fn on_run_event(app: &AppHandle, event: tauri::RunEvent) {
    if let tauri::RunEvent::Exit = event {
        if let Err(e) = WindowManager::save_all_positions(app) {
            tracing::warn!("退出兜底：save_all_positions 没写进去：{e}");
        }
    }
}
