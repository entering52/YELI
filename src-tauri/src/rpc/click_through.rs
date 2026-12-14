//! 桌宠点击穿透状态机（2026-12-10 P2：修 Windows 上「穿透后再也收不到鼠标」的死锁）。
//!
//! 背景：`set_ignore_cursor_events(true)` 在 Windows（WebView2）上让整个窗口不再收到任何鼠标事件，
//! 前端靠 mousemove 做命中测试的那条路随之断掉 ⇒ 一旦穿透就永远关不回来（指针移回模型上也没人知道）。
//!
//! 解法：穿透开启期间由 Rust 以 ~90ms 轻量轮询光标（物理像素口径：`cursor_position` 与窗口
//! `outer_position` / `outer_size` 同为物理像素，多屏与 DPI 缩放无需换算）。
//! - 光标**从窗外进入**窗口矩形 ⇒ 立即 `set_ignore_cursor_events(false)`、状态置 false、停止轮询，
//!   并向 deskpet 发 `deskpet://click-through`（clickThrough=false）让前端闸门同步，前后端不会错位；
//! - 穿透开启那一刻光标**已在窗内**（前端是因为指针停在透明区才开的穿透）⇒ 不恢复（否则会在
//!   「恢复 → 前端判透明区 → 再开」之间来回震荡），改为把窗口内坐标以 clickThrough=true 发给前端，
//!   由前端用模型命中测试决定要不要关穿透 —— 指针从透明区移回模型上也能被接住；
//! - 窗口隐藏、最小化、销毁，或穿透被关掉（含被新一次设置取代）⇒ 立即停止轮询。
//!
//! 判定全部是纯函数（[`cursor_inside`] / [`decide`]），无桌面环境也能单测。

use serde::Serialize;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;
use tauri::{Emitter, Manager};

const DESKPET: &str = "deskpet";
/// 轮询间隔：够跟手（< 一次眨眼），又不至于空转（一次读光标 + 读窗口几何）
pub(super) const POLL_INTERVAL: Duration = Duration::from_millis(90);

/// 当前是否处于穿透（Rust 侧唯一真相；前端闸门的 applied 通过事件与它对齐）
static ENABLED: AtomicBool = AtomicBool::new(false);
/// 每次设置都换代：旧一代的轮询任务看到代数变了就自行退出，不会两个任务同时改窗口
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// 窗口外框（物理像素）
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct WindowRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// 一次轮询读到的窗口状态
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct WindowProbe {
    pub visible: bool,
    pub minimized: bool,
    pub rect: WindowRect,
}

/// 一次轮询的结论
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum PollStep {
    /// 穿透已关 / 窗口没了 / 隐藏 / 最小化：结束轮询
    Stop,
    /// 光标在窗外（或这次读不到光标）：继续等
    Wait,
    /// 光标从窗外进入：恢复接收鼠标并结束轮询（坐标为窗口内物理像素）
    Restore { x: f64, y: f64 },
    /// 光标停在窗内：把窗口内坐标交给前端命中测试
    Probe { x: f64, y: f64 },
}

/// 光标是否落在窗口矩形内（左上闭、右下开，与像素格对齐）
pub(super) fn cursor_inside(cx: f64, cy: f64, r: WindowRect) -> bool {
    let (left, top) = (f64::from(r.x), f64::from(r.y));
    cx >= left && cy >= top && cx < left + f64::from(r.width) && cy < top + f64::from(r.height)
}

/// 轮询判定。`was_inside`：上一次的结论（None = 本轮第一次采样）。返回本次结论与新的 was_inside。
pub(super) fn decide(
    enabled: bool,
    window: Option<WindowProbe>,
    cursor: Option<(f64, f64)>,
    was_inside: Option<bool>,
) -> (PollStep, Option<bool>) {
    let Some(win) = window else {
        return (PollStep::Stop, was_inside);
    };
    if !enabled || !win.visible || win.minimized {
        return (PollStep::Stop, was_inside);
    }
    let Some((cx, cy)) = cursor else {
        return (PollStep::Wait, was_inside);
    };
    if !cursor_inside(cx, cy, win.rect) {
        return (PollStep::Wait, Some(false));
    }
    let (x, y) = (cx - f64::from(win.rect.x), cy - f64::from(win.rect.y));
    match was_inside {
        Some(false) => (PollStep::Restore { x, y }, Some(true)),
        _ => (PollStep::Probe { x, y }, Some(true)),
    }
}

/// `deskpet://click-through` 载荷：x / y 为窗口内物理像素（前端除以 devicePixelRatio 得 CSS 像素）
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ClickThroughSync {
    click_through: bool,
    x: f64,
    y: f64,
}

fn probe_window<R: tauri::Runtime>(w: &tauri::WebviewWindow<R>) -> Option<WindowProbe> {
    let pos = w.outer_position().ok()?;
    let size = w.outer_size().ok()?;
    Some(WindowProbe {
        visible: w.is_visible().ok()?,
        minimized: w.is_minimized().ok()?,
        rect: WindowRect {
            x: pos.x,
            y: pos.y,
            width: size.width,
            height: size.height,
        },
    })
}

/// 前端 `setClickThrough` 入口：只作用于 deskpet 自身（见 rpc/system.rs 的 L3-1 注释）
pub(super) fn set<R: tauri::Runtime>(app: &tauri::AppHandle<R>, enabled: bool) {
    let generation = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    let Some(w) = app.get_webview_window(DESKPET) else {
        ENABLED.store(false, Ordering::SeqCst);
        return;
    };
    if let Err(e) = w.set_ignore_cursor_events(enabled) {
        tracing::warn!(target: "deskpet", "点击穿透切换失败（enabled={enabled}）: {e}");
        return;
    }
    ENABLED.store(enabled, Ordering::SeqCst);
    if enabled {
        let app = app.clone();
        tauri::async_runtime::spawn(async move { poll(app, generation).await });
    }
}

async fn poll<R: tauri::Runtime>(app: tauri::AppHandle<R>, generation: u64) {
    let mut was_inside: Option<bool> = None;
    let mut last_probe: Option<(f64, f64)> = None;
    loop {
        tokio::time::sleep(POLL_INTERVAL).await;
        if GENERATION.load(Ordering::SeqCst) != generation {
            return;
        }
        let w = app.get_webview_window(DESKPET);
        let window = w.as_ref().and_then(probe_window);
        let cursor = app.cursor_position().ok().map(|p| (p.x, p.y));
        let (step, inside) = decide(ENABLED.load(Ordering::SeqCst), window, cursor, was_inside);
        was_inside = inside;
        match step {
            PollStep::Stop => return,
            PollStep::Wait => last_probe = None,
            PollStep::Probe { x, y } => {
                // 光标没动就不重复发（≥ 1 物理像素才算动）
                if last_probe.is_some_and(|(px, py)| (px - x).abs() < 1.0 && (py - y).abs() < 1.0) {
                    continue;
                }
                last_probe = Some((x, y));
                emit_sync(
                    &app,
                    ClickThroughSync {
                        click_through: true,
                        x,
                        y,
                    },
                );
            }
            PollStep::Restore { x, y } => {
                // 只在本代仍有效时动手：前端刚好同时改了设置 ⇒ 交给新一代处理
                if GENERATION
                    .compare_exchange(
                        generation,
                        generation + 1,
                        Ordering::SeqCst,
                        Ordering::SeqCst,
                    )
                    .is_err()
                {
                    return;
                }
                if let Some(w) = w {
                    if let Err(e) = w.set_ignore_cursor_events(false) {
                        tracing::warn!(target: "deskpet", "光标进入后恢复接收鼠标失败: {e}");
                    }
                }
                ENABLED.store(false, Ordering::SeqCst);
                emit_sync(
                    &app,
                    ClickThroughSync {
                        click_through: false,
                        x,
                        y,
                    },
                );
                return;
            }
        }
    }
}

fn emit_sync<R: tauri::Runtime>(app: &tauri::AppHandle<R>, payload: ClickThroughSync) {
    if let Err(e) = app.emit_to(DESKPET, crate::events::EVENT_DESKPET_CLICK_THROUGH, payload) {
        tracing::warn!(target: "deskpet", "点击穿透状态同步发送失败: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RECT: WindowRect = WindowRect {
        x: 100,
        y: 200,
        width: 400,
        height: 647,
    };

    fn shown() -> Option<WindowProbe> {
        Some(WindowProbe {
            visible: true,
            minimized: false,
            rect: RECT,
        })
    }

    #[test]
    fn cursor_inside_is_half_open_physical_rect() {
        assert!(cursor_inside(100.0, 200.0, RECT), "左上角像素算窗内");
        assert!(cursor_inside(499.9, 846.9, RECT));
        assert!(!cursor_inside(500.0, 300.0, RECT), "右边界开区间");
        assert!(!cursor_inside(300.0, 847.0, RECT), "下边界开区间");
        assert!(!cursor_inside(99.9, 300.0, RECT));
    }

    #[test]
    fn negative_origin_second_monitor_is_supported() {
        // 主屏左侧的副屏：窗口原点为负的物理坐标
        let r = WindowRect {
            x: -1920,
            y: -120,
            width: 600,
            height: 970,
        };
        assert!(cursor_inside(-1500.0, 0.0, r));
        assert!(!cursor_inside(-1000.0, 0.0, r));
    }

    #[test]
    fn stops_when_disabled_hidden_minimized_or_gone() {
        let c = Some((150.0, 250.0));
        assert_eq!(decide(false, shown(), c, Some(false)).0, PollStep::Stop);
        assert_eq!(
            decide(true, None, c, Some(false)).0,
            PollStep::Stop,
            "窗口已销毁"
        );
        let hidden = Some(WindowProbe {
            visible: false,
            ..shown().unwrap()
        });
        assert_eq!(decide(true, hidden, c, Some(false)).0, PollStep::Stop);
        let minimized = Some(WindowProbe {
            minimized: true,
            ..shown().unwrap()
        });
        assert_eq!(decide(true, minimized, c, Some(false)).0, PollStep::Stop);
    }

    #[test]
    fn entering_from_outside_restores_with_window_relative_coords() {
        let (step, inside) = decide(true, shown(), Some((50.0, 50.0)), None);
        assert_eq!((step, inside), (PollStep::Wait, Some(false)));
        let (step, inside) = decide(true, shown(), Some((130.0, 260.0)), inside);
        assert_eq!(step, PollStep::Restore { x: 30.0, y: 60.0 });
        assert_eq!(inside, Some(true));
    }

    #[test]
    fn already_inside_when_enabled_probes_instead_of_restoring() {
        // 前端因为指针停在透明区才开穿透：此时恢复会造成「恢复 ↔ 再开」震荡
        let (step, inside) = decide(true, shown(), Some((300.0, 400.0)), None);
        assert_eq!(step, PollStep::Probe { x: 200.0, y: 200.0 });
        let (step, _) = decide(true, shown(), Some((310.0, 410.0)), inside);
        assert_eq!(
            step,
            PollStep::Probe { x: 210.0, y: 210.0 },
            "停留在窗内持续探测，不恢复"
        );
    }

    #[test]
    fn leaving_then_reentering_restores() {
        let (_, inside) = decide(true, shown(), Some((300.0, 400.0)), None);
        let (step, inside) = decide(true, shown(), Some((5.0, 5.0)), inside);
        assert_eq!(step, PollStep::Wait);
        let (step, _) = decide(true, shown(), Some((101.0, 201.0)), inside);
        assert_eq!(step, PollStep::Restore { x: 1.0, y: 1.0 });
    }

    #[test]
    fn unreadable_cursor_waits_without_forgetting_history() {
        let (step, inside) = decide(true, shown(), None, Some(false));
        assert_eq!((step, inside), (PollStep::Wait, Some(false)));
    }

    #[test]
    fn sync_payload_is_camel_case() {
        let v = serde_json::to_value(ClickThroughSync {
            click_through: false,
            x: 1.5,
            y: 2.0,
        })
        .unwrap();
        assert_eq!(
            v,
            serde_json::json!({ "clickThrough": false, "x": 1.5, "y": 2.0 })
        );
    }
}
