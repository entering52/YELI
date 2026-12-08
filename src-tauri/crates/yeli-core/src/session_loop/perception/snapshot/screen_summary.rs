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

/// 切窗 settle 防抖：静候 `settle`（生产为 `SCREEN_SETTLE`）后再复核授权。
/// 它只能在 `while_screen_authorized` 里跑：等待期间再次切窗 / 撤权 / 停机 / TTL 到点都会立即丢弃这个 future（不等满）；
/// 等满后返回最新的授权结论——`false` 表示过渡期内上下文已变，调用方不得截屏。
pub(super) async fn settle_then_recheck(
    settle: Duration,
    mut authorized: impl FnMut() -> bool,
) -> bool {
    tokio::time::sleep(settle).await;
    authorized()
}

/// L2 截屏前半段：settle 防抖 → 内存截屏（前台窗口所在显示器）+ dHash → 静止跳过 → 内存 PNG 编码。
/// 每一步之后都复核授权；`Ok(None)` = 撤权/过期/切窗/画面静止（调用方不得继续，也不调 VLM）。
/// 整段在 `while_screen_authorized` 内跑，再次切窗/撤权/停机/TTL 到点会直接丢弃这个 future。
pub(super) async fn capture_screen_png<R: tauri::Runtime>(
    app: &AppHandle<R>,
    cache: &EnvSnapshotCache,
    ticket: &ScreenSummaryTicket,
) -> Result<Option<(Vec<u8>, ScreenFingerprint)>, String> {
    use crate::ai_chat::tools::vision::{capture_monitor_rgba_for_hwnd, encode_png};

    if !screen_summary_authorized(app, cache, ticket) {
        return Ok(None);
    }
    // 1) 切窗 settle：刚切窗时过渡动画未稳，截到的可能是半帧；等待可被撤权/再次切窗取消。
    if !settle_then_recheck(SCREEN_SETTLE, || {
        screen_summary_authorized(app, cache, ticket)
    })
    .await
    {
        return Ok(None);
    }
    // 2) 内存截屏 + 指纹。GDI 与像素遍历都是同步慢段，放 blocking 线程，不占 async worker；
    //    future 被取消时线程跑完即丢结果（select 无法抢占同步段）。
    let hwnd = ticket.context.hwnd;
    let (rgba, width, height, fp) = tokio::task::spawn_blocking(move || {
        let (rgba, w, h) = capture_monitor_rgba_for_hwnd(hwnd)?;
        let fp = ScreenFingerprint::of_rgba(&rgba, w, h).ok_or("画面指纹计算失败")?;
        Ok::<_, String>((rgba, w, h, fp))
    })
    .await
    .map_err(|e| format!("截屏任务: {e}"))?
    .map_err(|e| format!("截屏: {e}"))?;
    if !screen_summary_authorized(app, cache, ticket) {
        return Ok(None);
    }
    // 3) 静止跳过：只读判定，不续期摘要与 TTL；摘要过期后下一轮必然重新调用。
    if cache.should_skip_static_shot(ticket, &fp, Instant::now()) {
        return Ok(None);
    }
    // 4) 内存 PNG 编码（同样是同步慢段）；编码完成后先撤权检查，再允许 admit 落附件库。
    let bytes = tokio::task::spawn_blocking(move || encode_png(&rgba, width, height))
        .await
        .map_err(|e| format!("PNG 编码任务: {e}"))?
        .map_err(|e| format!("PNG 编码: {e}"))?;
    if !screen_summary_authorized(app, cache, ticket) {
        return Ok(None);
    }
    Ok(Some((bytes, fp)))
}

/// L2 摘要任务（sampler spawn；完成时复位 inflight）。
/// 截屏走内存路径（`capture_monitor_rgba_for_hwnd`：前台窗口所在显示器），不再落盘；
/// 编码前先做 dHash 差分，静止画面跳过 PNG/admit/VLM（见 `screen_diff`）。全链路失败均静默（warn 日志一次）。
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
            Ok(Some(out)) => {
                cache.merge_screen_summary(&app, &ticket, out);
            }
            Ok(None) => {} // 正常撤权/过期/切窗/静止跳过，不新增遥测或失败日志。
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
