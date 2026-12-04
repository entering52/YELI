//! L2 截图、实时授权与可取消 VLM 流水线；不改变授权默认值。

use super::*;

/// 轻量身份复核：不读标题、不打开进程，覆盖查询途中发生的真实切窗。
#[cfg(windows)]
pub(super) fn current_screen_context() -> Option<ScreenContext> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId,
    };
    // SAFETY: 只读查询；失效句柄/查询失败返回 None（fail-closed）。
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return None;
        }
        let mut pid = 0;
        if GetWindowThreadProcessId(hwnd, &mut pid) == 0 || pid == 0 {
            return None;
        }
        Some(ScreenContext {
            hwnd: hwnd as isize,
            pid,
        })
    }
}

#[cfg(not(windows))]
pub(super) fn current_screen_context() -> Option<ScreenContext> {
    None
}

/// L2 独立于 L1 开关做本地隐私检查；未知窗口/标题/锁屏状态均不允许截图。
/// 标题仅用于 blocklist，不作为身份，不返回或保存原文。
pub(super) fn authorized_screen_context(
    cfg: &PerceptionConfig,
    basics: &ForegroundBasics,
    raw_title: Option<&str>,
    locked: Option<bool>,
    hard: blockers::HardState,
) -> Option<ScreenContext> {
    if !cfg.enabled
        || !cfg.screen_enabled
        || locked != Some(false)
        || hard.not_present
        || !hard.blockers.is_empty()
        || basics.hwnd == 0
        || basics.pid == 0
        || basics.app.is_none()
        || raw_title.is_none()
        || apply_privacy(
            basics.app.as_deref(),
            raw_title,
            TitleMode::AppOnly,
            &cfg.blocklist,
        )
        .1
    {
        return None;
    }
    Some(ScreenContext {
        hwnd: basics.hwnd,
        pid: basics.pid,
    })
}

/// 三个副作用边界共用：截图前、provider 出站前、结果回写前。
/// 每次先读开关再做 OS 查询，最后在缓存锁内核验代次；同步锁不跨 await。
/// 这里只保证观测到的授权/上下文时效，不声称能冻结桌面或验证视觉帧稳定性。
pub(super) fn screen_summary_authorized<R: tauri::Runtime>(
    app: &AppHandle<R>,
    cache: &EnvSnapshotCache,
    ticket: &ScreenSummaryTicket,
) -> bool {
    if !cache.running.load(std::sync::atomic::Ordering::Relaxed)
        || !cache.screen_ticket_current(ticket, Instant::now())
    {
        return false;
    }
    let cfg = read_config(app);
    if !cfg.enabled || !cfg.screen_enabled {
        cache.invalidate_screen();
        return false;
    }
    let basics = foreground_basics();
    let raw_title = read_foreground_title(basics.hwnd);
    let hard = blockers::detect_with(basics.app.as_deref(), basics.fullscreen_ratio);
    let context =
        authorized_screen_context(&cfg, &basics, raw_title.as_deref(), sample_locked(), hard);
    // blockers/WTS/标题查询期间也可能切窗；不得拿查询开始时的 HWND 继续放行。
    let context = context.filter(|c| Some(*c) == current_screen_context());
    cache.validate_screen_context(ticket, context, Instant::now())
}

pub(super) struct ScreenSummaryFlightGuard(pub(super) Arc<std::sync::atomic::AtomicBool>);

/// 不只检查调用入口：provider 内部退避后会再次发送。
/// 每次 poll 前重新核验，避免 worker 忙碌/泵漏报时重试沿用旧的桌面授权。
/// 不持锁跨 poll，不另起轮询定时器；失效通知与 TTL 同样主动唤醒取消。
pub(super) async fn while_screen_authorized<T>(
    cache: &EnvSnapshotCache,
    ticket: &ScreenSummaryTicket,
    mut authorized: impl FnMut() -> bool,
    work: impl std::future::Future<Output = T>,
) -> Option<T> {
    let invalidated = cache
        .snapshot
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .invalidated
        .clone();
    let cancelled = invalidated.notified();
    tokio::pin!(cancelled);
    cancelled.as_mut().enable();
    tokio::pin!(work);
    let checked = std::future::poll_fn(|cx| {
        if !cache.screen_ticket_current(ticket, Instant::now()) || !authorized() {
            return std::task::Poll::Ready(None);
        }
        work.as_mut().poll(cx).map(Some)
    });
    let deadline = tokio::time::Instant::from_std(ticket.sampled_at + SCREEN_SUMMARY_TTL);
    tokio::select! {
        biased;
        _ = &mut cancelled => None,
        _ = tokio::time::sleep_until(deadline) => None,
        result = checked => result,
    }
}

impl Drop for ScreenSummaryFlightGuard {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::Relaxed);
    }
}

/// L2 摘要任务（sampler spawn；完成时复位 inflight）。
/// 截屏经 `execute_screenshot_tool`（复用 GDI + PNG 编码 + 临时落盘），
/// 再 read 供 admit 规范化。全链路失败均静默（warn 日志一次）。
pub(super) fn spawn_screen_summary<R: tauri::Runtime>(
    app: &AppHandle<R>,
    cache: EnvSnapshotCache,
    inflight: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ticket: ScreenSummaryTicket,
) {
    let app = app.clone();
    let flight_guard = ScreenSummaryFlightGuard(inflight);
    tauri::async_runtime::spawn(async move {
        let _flight_guard = flight_guard;
        let result = while_screen_authorized(
            &cache,
            &ticket,
            || screen_summary_authorized(&app, &cache, &ticket),
            run_screen_summary(&app, &cache, &ticket),
        )
        .await
        .unwrap_or(Ok(None));
        match result {
            Ok(Some(summary)) => {
                cache.merge_screen_summary(&app, &ticket, summary);
            }
            Ok(None) => {} // 正常撤权/过期/切窗，不新增遥测或失败日志。
            Err(e) => {
                // 失败不清旧摘要（快照维持上次内容）。日志去重（code review #3）：
                // 同失败原因只 warn 首次，后续降 debug——VLM 不支持图片等持续性
                // 故障原先每 5 分钟刷一条 warn。
                warn_summary_failure_once(&app, e);
            }
        }
    });
}

/// 摘要失败日志去重：与上次失败原因相同 → debug；不同/首次 → warn。
/// 进程级内存态（重启重置无妨——重启后一条新 warn 提醒用户是合理的）。
fn warn_summary_failure_once<R: tauri::Runtime>(app: &AppHandle<R>, err: String) {
    use std::sync::Mutex;
    static LAST_ERR: Mutex<Option<String>> = Mutex::new(None);
    let mut last = LAST_ERR.lock().unwrap_or_else(|e| e.into_inner());
    let same = last.as_deref() == Some(err.as_str());
    *last = Some(err.clone());
    if same {
        crate::emit_log(
            app,
            "debug",
            "Perception",
            &format!("屏幕摘要失败（重复）: {err}"),
        );
    } else {
        crate::emit_log(app, "warn", "Perception", &format!("屏幕摘要失败: {err}"));
    }
}
