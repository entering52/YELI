// show_float Agent Tool — 屏幕浮窗（LLM 主动提醒/确认/状态展示）
// 架构：LLM（是否值得显示+内容+样式+偏好位置）→ Rust（安全裁决 + 最终位置 + 频率限制）
//       → 透明置顶不抢焦窗口（float-overlay）→ Vue 浮窗 UI/动画。
// 安全规则（优先于 LLM 决策）：
//   - 窗口 focusable(false) + set_ignore_cursor_events(true)：永不抢焦点、永不挡鼠标
//   - **交互权限门**（`perception::gate::evaluate`，唯一出口）→ 硬否决（全屏游戏 /
//     全屏 / 演示放映 / 会议中 / 影音全屏）与"无人在屏幕前"一律 blocked。
//     门是纯函数、编译期常量表、无配置键、LLM 无权覆盖；判据在 `perception::blockers`
//     （QUNS + 几何 + 类别调制 + 注册表会议检测），本文件不自带判据。
//   - 频率限制：最小间隔 5s，60s 内最多 3 次，超出 blocked（投递层防洪水位，
//     与门的"关怀通道节流"是两件事，两者都不能少）
//   - position 仅是偏好：Rust 依据鼠标位置/屏幕边缘计算最终坐标（避开鼠标 ±80px）

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use tauri::Manager;

use super::live2d_act::CANONICAL_EMOTIONS;
use super::sticker::{self, Sticker};
use crate::ai_chat::types::{DangerLevel, ToolDefinition};
use crate::events::EVENT_FLOAT_SHOW;
use crate::session_loop::perception::blockers;
use crate::session_loop::perception::gate::{self, DenyReason, GateInput, GateVerdict, Purpose};
use crate::session_loop::perception::snapshot::EnvSnapshotCache;

/// TOOL_CATALOG 登记项（定义放本文件：mod.rs 受文件行数棘轮约束只许变小）
pub(super) const META: super::ToolMeta = super::ToolMeta {
    name: "show_float",
    danger: DangerLevel::Safe,
    concurrent: false,
    report_safe: false,
    minimal: false,
    builtin: true,
    timeout_secs: super::TOOL_TIMEOUT_FAST_SECS,
    retry_on_timeout: false,
    irreversible: false,
};

/// 模型看见的 schema（builtin_tool_definitions 引用）
pub fn tool_definition() -> ToolDefinition {
    ToolDefinition { name: "show_float".into(), description: "在屏幕安全位置显示一个不抢焦点的临时浮窗，用于需要用户注意、确认或展示任务状态时。不可滥用：仅在用户确实需要立即注意时调用（如长任务进度、待确认事项、任务完成），用户正在专注时不因不重要的信息打断；全屏应用运行中会被拒绝、频繁调用会被抑制，返回 blocked 时不要重试或换方式再弹。style: notice 微型提醒 / conversation 对话气泡 / workspace 任务面板 / presence 极简存在；notice 与 conversation 默认自带一张猫娘表情（左图右文），可用 emotion / sticker 指定表情，不传则温和日常向轮换；position 是偏好而非强制，系统按鼠标位置自动避让；返回 shown 或 blocked 及原因".into(),
        input_schema: serde_json::json!({"type":"object","properties":{"content":{"type":"string","description":"显示内容（简洁，notice 建议 50 字内）"},"style":{"type":"string","enum":["notice","conversation","workspace","presence"]},"position":{"type":"string","enum":["top_right","bottom_right","near_cursor","left","right","center","auto"]},"duration":{"type":"number","description":"显示秒数（默认按样式：notice 6 / conversation 25 / workspace 40 / presence 5）"},"emotion":{"type":"string","enum":CANONICAL_EMOTIONS,"description":"按情绪选配图表情（可选；notice/conversation 不传时自动配一张温和日常表情）"},"sticker":{"type":"string","description":"指定表情 id 或关键词（可选，如 s17、晚安；找不到则回退到 emotion/默认表情）"}},"required":["content"]}),
        output_schema: None, danger_level: DangerLevel::Safe }
}

/// 浮窗窗口 label（windowLabels.ts / window_manager.rs 镜像）
pub const FLOAT_WINDOW_LABEL: &str = "float-overlay";

/// 频率限制参数
const MIN_GAP_MS: u64 = 5_000;
const RATE_WINDOW_MS: u64 = 60_000;
const MAX_PER_WINDOW: usize = 3;
/// 鼠标保护区半径（逻辑 px）
const CURSOR_GUARD: f64 = 80.0;
/// 屏幕边距 + 底部任务栏预留（逻辑 px）
const MARGIN: f64 = 16.0;
const TASKBAR_RESERVE: f64 = 64.0;

#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FloatShowPayload {
    pub content: String,
    pub style: String,
    pub duration_secs: u64,
    /// 当前全局主题（仅 dark/light；旧值由前端归一化为 dark）：float-overlay 窗口跳过 initTheme
    /// （capability 无 rpc 权限），主题类由前端依据本字段补挂到 documentElement，
    /// 使黏土卡片颜色经全局 token（--clr-*/--yeli-*）跟随主题联动
    pub theme: String,
    /// 表情图片的前端路径：内置 = `/stickers/s17.png`（webview 同源），用户表情 = app_data 绝对路径。
    /// 来源只有两处，均经 sticker 清单解析得出（LLM 无权直接传入路径，show_float 参数解析不读 `image`）：
    ///   ① send_sticker 传入（style=sticker 纯大图）；
    ///   ② show_float 按 `emotion` / `sticker` 参数解析，或 notice / conversation 的默认配图。
    /// workspace / presence 未显式指定时恒为 None；None 不序列化，保持旧载荷线格式不变。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
}

/// notice / conversation 未指定表情时的默认配图情绪（温和、日常向，按序号轮换）
const DEFAULT_FLOAT_EMOTIONS: [&str; 2] = ["neutral", "happy"];

/// 各样式默认窗口尺寸（逻辑 px）与显示时长（秒）。
/// 2026-08-24 Claymorphism 改版加大尺寸：前端卡片四周留 20px 阴影呼吸区，
/// 外阴影（≈28px 外扩）不再被透明窗口边缘裁出硬边。
/// `with_image`：带表情的 notice 放宽到 420×124（左图 56 + 右文，阴影呼吸区不裁切）；
/// 其它样式的尺寸已能容纳左图右文，不随配图变化。
fn style_geometry(style: &str, with_image: bool) -> ((f64, f64), u64) {
    match style {
        "conversation" => ((500.0, 300.0), 25),
        "workspace" => ((620.0, 420.0), 40),
        "presence" => ((72.0, 72.0), 5),
        "sticker" => ((240.0, 240.0), 6), // 仅 send_sticker 内部使用
        _ if with_image => ((420.0, 124.0), 6), // notice + 表情
        _ => ((380.0, 112.0), 6),         // notice
    }
}

static SHOW_HISTORY: LazyLock<Mutex<VecDeque<u64>>> = LazyLock::new(|| Mutex::new(VecDeque::new()));

/// 待显示载荷暂存（首建窗口竞态修复，2026-08-24）：
/// 浮窗首次创建时 webview 尚未加载，`float://show` 事件在 Vue 挂载监听前
/// 发出即丢失。工具执行时先暂存载荷；FloatOverlayView 挂载后经
/// `get_pending_float` 命令拉取（拉取即取走，避免双渲染）。
/// 附暂存时间戳：拉取时超过 PENDING_FRESH_MS 的陈旧载荷直接丢弃
/// （防 webview 异常重载后弹出早已过期的幽灵通知）。
static PENDING_FLOAT: LazyLock<Mutex<Option<(FloatShowPayload, u64)>>> =
    LazyLock::new(|| Mutex::new(None));

/// 暂存载荷保鲜期（ms）：正常 webview 首载远短于此；超期视为幽灵载荷
const PENDING_FRESH_MS: u64 = 120_000;

/// 兜底隐藏代数：每次重新武装自增，旧任务醒来发现代数已变则放弃隐藏
/// （拉取路径会重新武装，避免 webview 加载耗时吃掉显示时长）。
static HIDE_EPOCH: AtomicU64 = AtomicU64::new(0);

/// 兜底隐藏宽限（秒）：前端从「真正显示」起算 duration 再淡出，兜底在 duration + 宽限 后才隐藏，不切断淡出。
const FALLBACK_HIDE_GRACE_SECS: u64 = 2;

/// 兜底自动隐藏：duration 秒后仍无人接管（Vue 侧到点隐藏 + 拉取时重排）
/// 才隐藏窗口，防止 webview 加载失败时透明窗口永久滞留。
fn arm_fallback_hide<R: tauri::Runtime>(app: &tauri::AppHandle<R>, duration_secs: u64) {
    let epoch = HIDE_EPOCH.fetch_add(1, Ordering::SeqCst) + 1;
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(
            duration_secs.max(1) + FALLBACK_HIDE_GRACE_SECS,
        ))
        .await;
        if HIDE_EPOCH.load(Ordering::SeqCst) == epoch {
            if let Some(w) = app.get_webview_window(FLOAT_WINDOW_LABEL) {
                let _ = w.hide();
            }
        }
    });
}

/// 浮窗前端已完成挂载握手（已订阅 `float://show` 后调过 `get_pending_float`）。
/// true = 窗口常驻且监听已就绪：后续弹窗直接发事件，由前端提交新卡片后自己 `show()`（不再先露出旧内容）；
/// false = 窗口刚创建/预热中，webview 尚未就绪，走 PENDING_FLOAT + get_pending_float 兜底。
/// 窗口每次重建都会把它置回 false（见 `ensure_float_window`）。
static FLOAT_READY: AtomicBool = AtomicBool::new(false);

/// 上次设置的浮窗逻辑尺寸。目标尺寸不变时不再 `set_size`：每次 resize 都会触发 WebView2 重排。
static LAST_FLOAT_SIZE: Mutex<Option<(f64, f64)>> = Mutex::new(None);

/// 建窗互斥：预热与首次弹窗可能同时创建同 label 窗口，后到者会因 label 已存在报错。
static FLOAT_CREATE_LOCK: Mutex<()> = Mutex::new(());

/// Rust 侧 show() 的唯一入口。测试构建下计数：mock 窗口的 is_visible 恒为 true，只能靠计数钉「就绪路径不由 Rust 显示」。
#[cfg(test)]
static RUST_SHOWS: AtomicU64 = AtomicU64::new(0);
fn rust_show<R: tauri::Runtime>(w: &tauri::WebviewWindow<R>) {
    #[cfg(test)]
    RUST_SHOWS.fetch_add(1, Ordering::SeqCst);
    let _ = w.show();
}

/// 目标尺寸与上次不同（或从未记录）才需要 `set_size`。纯函数，便于测试。
fn needs_resize(last: Option<(f64, f64)>, target: (f64, f64)) -> bool {
    last != Some(target)
}

/// 浮窗挂载后拉取暂存载荷（前端 `get_pending_float` 命令）。
/// 前端只在「已订阅 float://show」之后调用它，所以调用本身即握手：置 FLOAT_READY。
/// 取走载荷并重新武装兜底隐藏 + 重新显示窗口（webview 加载慢于兜底计时的
/// 场景：窗口已被兜底隐藏，此处拉起并从实际显示时刻重排时长）。
#[tauri::command]
pub async fn get_pending_float<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
) -> Option<FloatShowPayload> {
    FLOAT_READY.store(true, Ordering::SeqCst);
    let pending = PENDING_FLOAT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
        .filter(|(_, ts)| {
            chrono::Utc::now().timestamp_millis().max(0) as u64 - ts < PENDING_FRESH_MS
        });
    if let Some((p, _)) = &pending {
        arm_fallback_hide(&app, p.duration_secs);
        if let Some(w) = app.get_webview_window(FLOAT_WINDOW_LABEL) {
            rust_show(&w);
        }
    }
    pending.map(|(p, _)| p)
}

/// 调用方须持 test_store_lock，与所有浮窗测试隔离共享历史。
#[cfg(test)]
pub(crate) fn reset_rate_limit_for_test() {
    SHOW_HISTORY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    *PENDING_FLOAT.lock().unwrap_or_else(|e| e.into_inner()) = None;
    FLOAT_READY.store(false, Ordering::SeqCst);
    *LAST_FLOAT_SIZE.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// 频率检查：通过则记录本次时间并返回 Ok，否则返回 Err(原因)
fn rate_limit_check(now_ms: u64) -> Result<(), String> {
    let mut hist = SHOW_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    while let Some(&oldest) = hist.front() {
        if now_ms.saturating_sub(oldest) > RATE_WINDOW_MS {
            hist.pop_front();
        } else {
            break;
        }
    }
    if let Some(&last) = hist.back() {
        if now_ms.saturating_sub(last) < MIN_GAP_MS {
            return Err(format!(
                "距上次弹出不足 {}s（防骚扰最小间隔）",
                MIN_GAP_MS / 1000
            ));
        }
    }
    if hist.len() >= MAX_PER_WINDOW {
        return Err(format!(
            "最近 {}s 内已弹出 {} 次（上限 {} 次）",
            RATE_WINDOW_MS / 1000,
            hist.len(),
            MAX_PER_WINDOW
        ));
    }
    hist.push_back(now_ms);
    Ok(())
}

// 全屏/演示/会议判据已收敛到 `session_loop::perception::blockers`（单一真相源），
// 本文件不再自带一份——两份判据必然漂移，而漂移的后果是"某一处仍能在全屏下弹窗"。

/// 拒绝原因 → 面向 LLM 的中文说明（让模型知道"为什么没弹"以及可以怎么办）
fn deny_hint(reason: DenyReason) -> &'static str {
    match reason {
        DenyReason::HardBlock(_) => "检测到沉浸状态（全屏游戏 / 演示放映 / 会议中 / 影音全屏）",
        DenyReason::NoViewer(_) => "用户不在电脑前（已锁屏或离开）",
        DenyReason::Disabled => "该通道已关闭",
        DenyReason::FailClosed => "环境状态不可判定（保守拒绝）",
        DenyReason::UserChatting => "用户正在与你对话中",
        DenyReason::QuietHours => "当前处于勿扰时段",
        DenyReason::Cooldown => "距上次弹出过近",
        DenyReason::DailyLimit => "该通道今日次数已达上限",
        DenyReason::Budget => "今日主动打扰总预算已用尽",
    }
}

/// 本程序是否可见（任一主窗口可见且未最小化）
fn app_visible<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> bool {
    for label in ["hub", "chat-room", "agent-space"] {
        if let Some(w) = app.get_webview_window(label) {
            let vis = w.is_visible().unwrap_or(false);
            let mini = w.is_minimized().unwrap_or(false);
            if vis && !mini {
                return true;
            }
        }
    }
    false
}

/// 主显示器几何（逻辑坐标）。生产（Wry）走真实显示器查询；
/// 测试（MockRuntime 未实现 primary_monitor —— unimplemented! panic）直接用默认几何。
fn primary_monitor_geo<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> (ScreenGeo, f64) {
    #[cfg(test)]
    {
        let _ = app;
        (
            ScreenGeo {
                w: 1920.0,
                h: 1080.0,
            },
            1.0,
        )
    }
    #[cfg(not(test))]
    {
        match app.primary_monitor() {
            Ok(Some(mon)) => {
                let scale = mon.scale_factor();
                let phys = mon.size();
                (
                    ScreenGeo {
                        w: phys.width as f64 / scale,
                        h: phys.height as f64 / scale,
                    },
                    scale,
                )
            }
            _ => (
                ScreenGeo {
                    w: 1920.0,
                    h: 1080.0,
                },
                1.0,
            ),
        }
    }
}

/// 候选位置计算（屏幕逻辑坐标，左上原点）
struct ScreenGeo {
    w: f64,
    h: f64,
}

fn candidate_positions(geo: &ScreenGeo, win_w: f64, win_h: f64) -> Vec<(&'static str, f64, f64)> {
    vec![
        ("top_right", geo.w - win_w - MARGIN, MARGIN),
        (
            "bottom_right",
            geo.w - win_w - MARGIN,
            geo.h - win_h - TASKBAR_RESERVE,
        ),
        ("top_left", MARGIN, MARGIN),
        ("bottom_left", MARGIN, geo.h - win_h - TASKBAR_RESERVE),
        ("right", geo.w - win_w - MARGIN, (geo.h - win_h) / 2.0),
        ("left", MARGIN, (geo.h - win_h) / 2.0),
        ("center", (geo.w - win_w) / 2.0, (geo.h - win_h) / 2.0),
    ]
}

/// 判断候选位置是否贴近鼠标
fn near_cursor(x: f64, y: f64, win_w: f64, win_h: f64, cx: f64, cy: f64) -> bool {
    // 矩形与鼠标保护盒相交
    let ix = cx + CURSOR_GUARD > x && cx - CURSOR_GUARD < x + win_w;
    let iy = cy + CURSOR_GUARD > y && cy - CURSOR_GUARD < y + win_h;
    ix && iy
}

/// 最终位置裁决：偏好优先，冲突则按 候补（远离鼠标优先）→ 中心 兜底，全部钳制屏幕内
fn resolve_position(
    preference: &str,
    geo: &ScreenGeo,
    win_w: f64,
    win_h: f64,
    cursor: (f64, f64),
) -> (f64, f64) {
    let candidates = candidate_positions(geo, win_w, win_h);
    let (cx, cy) = cursor;
    let clamp = |x: f64, y: f64| -> (f64, f64) {
        (
            x.clamp(MARGIN, (geo.w - win_w - MARGIN).max(MARGIN)),
            y.clamp(MARGIN, (geo.h - win_h - MARGIN).max(MARGIN)),
        )
    };
    // 1. 偏好位置（near_cursor 特殊：鼠标右下方偏移）
    if preference == "near_cursor" {
        let x = cx + 24.0;
        let y = cy + 24.0;
        // 超右下边缘则翻转到左上
        let x = if x + win_w > geo.w - MARGIN {
            cx - win_w - 24.0
        } else {
            x
        };
        let y = if y + win_h > geo.h - MARGIN {
            cy - win_h - 24.0
        } else {
            y
        };
        return clamp(x, y);
    }
    if let Some((_, x, y)) = candidates.iter().find(|(name, _, _)| *name == preference) {
        let (x, y) = clamp(*x, *y);
        if !near_cursor(x, y, win_w, win_h, cx, cy) {
            return (x, y);
        }
    }
    // 2. auto / 偏好位置被鼠标占用：选离鼠标最远的角落候选
    let mut best: Option<(f64, &str, f64, f64)> = None;
    for (name, x, y) in &candidates {
        if *name == "center" {
            continue;
        }
        let (x, y) = clamp(*x, *y);
        if near_cursor(x, y, win_w, win_h, cx, cy) {
            continue;
        }
        // 屏幕四角到鼠标的距离（矩形中心近似）
        let dist = ((x + win_w / 2.0 - cx).powi(2) + (y + win_h / 2.0 - cy).powi(2)).sqrt();
        if best.as_ref().map(|(d, ..)| dist > *d).unwrap_or(true) {
            best = Some((dist, name, x, y));
        }
    }
    if let Some((_, _, x, y)) = best {
        return (x, y);
    }
    // 3. 全部冲突 → center
    clamp((geo.w - win_w) / 2.0, (geo.h - win_h) / 2.0)
}

/// 确保 float-overlay 窗口存在（首次惰性创建，常驻复用；不抢焦 + 点击穿透）。
/// 返回 `(窗口, 是否本次新建)`。新建时：尺寸已由 `inner_size` 定下（记入 LAST_FLOAT_SIZE），
/// 握手标记置回 false（新 webview 尚未挂载）。建窗全程持 FLOAT_CREATE_LOCK。
fn ensure_float_window<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    w: f64,
    h: f64,
) -> Result<(tauri::WebviewWindow<R>, bool), String> {
    let _guard = FLOAT_CREATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(win) = app.get_webview_window(FLOAT_WINDOW_LABEL) {
        return Ok((win, false));
    }
    let win = tauri::WebviewWindowBuilder::new(
        app,
        FLOAT_WINDOW_LABEL,
        tauri::WebviewUrl::App("/".into()),
    )
    .title("夜璃 浮窗")
    .decorations(false)
    .transparent(true)
    .shadow(false)
    .always_on_top(true)
    .skip_taskbar(true)
    .resizable(false)
    .minimizable(false)
    .maximizable(false)
    .closable(false)
    .visible(false)
    .focused(false)
    .focusable(false)
    .inner_size(w, h)
    .build()
    .map_err(|e| format!("创建浮窗失败: {}", e))?;
    // 永不拦截鼠标（不挡用户当前交互）
    let _ = win.set_ignore_cursor_events(true);
    *LAST_FLOAT_SIZE.lock().unwrap_or_else(|e| e.into_inner()) = Some((w, h));
    FLOAT_READY.store(false, Ordering::SeqCst);
    Ok((win, true))
}

/// 空闲预热：后台把 float-overlay 的 WebView2 与 Vue 挂载提前跑完，首次弹窗不再承担冷启动卡顿。
/// 只在窗口尚不存在时以 `visible(false)` 创建（返回 true），已存在则什么都不做（返回 false）。
/// 绝不 `show()`、不写 PENDING_FLOAT、不走安全门、不占 `rate_limit_check` 额度（它不显示任何东西）。
/// 前端入口：`prewarmAuxWindows()` 末尾（hub 窗口，ACL 见 capabilities/hub.json）。
#[tauri::command]
pub async fn prewarm_float_window<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
) -> Result<bool, String> {
    if app.get_webview_window(FLOAT_WINDOW_LABEL).is_some() {
        return Ok(false);
    }
    let (w, h) = style_geometry("notice", true).0;
    let (_win, created) = ensure_float_window(&app, w, h)?;
    Ok(created)
}

/// show_float 的**尽力而为**入口（第一百八十七批，闭 #22 里那两处静默丢弃）。
/// 两个自发路径（`anima/spontaneous.rs` 的 Float 路由、`session_loop/perception/snapshot.rs` 的
/// 关怀浮窗提示）原本写的是 `let _ = execute_show_float_tool(…).await;` ——
/// 后果：气泡没弹出来，而**这条内容不会重试**（不像队列那样有下一次），事后无从查证弹过没弹过。
/// 收成一份包装而不是在两处各写一行 `if let Err` ⇒ 同一个动作的留痕只有一种写法。
/// 返回 `bool` = **真的弹出了**（`shown`）：被门 / 5s·3 次限流拦下的 `Ok("blocked…")` 与 `Err` 都是 false
/// （关怀投递据此决定「已送达」，不再把被拦下的渠道计为送达）；旧调用点忽略返回值，行为不变。
pub(crate) async fn show_float_tool_best_effort<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    args: &str,
) -> bool {
    match execute_show_float_tool(app, args).await {
        Ok(r) if r.starts_with("shown") => true,
        Ok(r) => {
            tracing::warn!("show_float 被拦下（这条内容不会重试）：{r}");
            false
        }
        Err(e) => {
            tracing::warn!("show_float 没弹出来（这条内容不会重试）：{e}");
            false
        }
    }
}

/// 浮窗配图裁决（纯函数：目录与轮换序号由调用方注入）。notice / conversation 默认必配一张：
/// 显式 `sticker`（先 id 后关键词）> 显式 `emotion` > 默认情绪（neutral / happy 轮换），找不到就回退下一级（浮窗
/// 文字是主体，不存在的表情 id 不该让不会重试的提醒整条丢掉）。workspace / presence 仅显式指定且解析得到时才配图，
/// 否则 None。目录里没有匹配时也返回 None（纯文字卡片），绝不因配图失败而拒绝弹窗。
fn pick_float_sticker<'a>(
    cat: &'a [Sticker],
    style: &str,
    emotion: Option<&str>,
    sticker_arg: Option<&str>,
    rot: usize,
) -> Option<&'a Sticker> {
    let emotion = emotion
        .map(|e| e.trim().to_lowercase())
        .filter(|e| CANONICAL_EMOTIONS.contains(&e.as_str()));
    let gentle_default = matches!(style, "notice" | "conversation");
    if emotion.is_none() && sticker_arg.is_none() && !gentle_default {
        return None;
    }
    if let Some(s) = sticker_arg {
        let hit = sticker::resolve_in(cat, Some(s), None, None, rot)
            .or_else(|_| sticker::resolve_in(cat, None, emotion.as_deref(), Some(s), rot));
        if let Ok(st) = hit {
            return Some(st);
        }
    }
    if let Some(e) = emotion.as_deref() {
        return sticker::resolve_in(cat, None, Some(e), None, rot).ok();
    }
    if !gentle_default {
        return None;
    }
    let default = DEFAULT_FLOAT_EMOTIONS[rot % DEFAULT_FLOAT_EMOTIONS.len()];
    let tie = rot / DEFAULT_FLOAT_EMOTIONS.len();
    sticker::resolve_in(cat, None, Some(default), None, tie).ok()
}

/// show_float 工具入口：
/// `{content, style?, position?, duration?, emotion?, sticker?}` → shown / blocked + 简短原因与环境摘要
pub(crate) async fn execute_show_float_tool<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    args: &str,
) -> Result<String, String> {
    execute_show_float_inner(app, args, None).await
}

/// 与 show_float 共用同一条裁决链（门 + 防洪限流 + 位置裁决）的内部入口；
/// `image` 仅由 send_sticker 传入（style 此时可为 "sticker"）。LLM 经 show_float 直传的
/// style=sticker 一律拒绝（image 为 None 时不放行）。image 为 None 时由本函数按 `emotion` / `sticker`
/// 参数或样式默认值解析配图（见 `pick_float_sticker`）；image 为 Some 时原样沿用。
pub(crate) async fn execute_show_float_inner<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    args: &str,
    image: Option<String>,
) -> Result<String, String> {
    let v: serde_json::Value =
        serde_json::from_str(args).map_err(|e| format!("参数解析失败: {}", e))?;
    let content = v["content"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("content 必须为非空字符串")?
        .chars()
        .take(2000) // 显示上限，防超长
        .collect::<String>();
    let style = v["style"].as_str().unwrap_or("notice");
    if !(matches!(style, "notice" | "conversation" | "workspace" | "presence")
        || (style == "sticker" && image.is_some()))
    {
        return Err("style 仅支持 notice/conversation/workspace/presence".into());
    }
    let position = v["position"].as_str().unwrap_or("auto");
    if !matches!(
        position,
        "auto" | "top_right" | "bottom_right" | "near_cursor" | "left" | "right" | "center"
    ) {
        return Err(
            "position 仅支持 auto/top_right/bottom_right/near_cursor/left/right/center".into(),
        );
    }
    let (_, default_dur) = style_geometry(style, false);
    let duration = v["duration"]
        .as_f64()
        .map(|d| d.clamp(1.0, 300.0) as u64)
        .unwrap_or(default_dur);
    // 配图参数：emotion 非法 fail-closed（与 send_sticker 同规则）；sticker 只是「尽力匹配」，不报错
    let emotion_arg = v["emotion"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(e) = emotion_arg {
        if !CANONICAL_EMOTIONS.contains(&e.to_lowercase().as_str()) {
            return Err(format!("emotion 仅支持 {}", CANONICAL_EMOTIONS.join("/")));
        }
    }
    let sticker_arg = v["sticker"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    // ── 安全裁决：**唯一出口** `perception::gate::evaluate` ──
    //
    // 这是全应用三条「往屏幕上放东西」的通路之一（另两条：感知轻气泡、自发想念
    // 的 Float 路由），也是**唯一的 LLM 通路**。改造前它自带一份全屏判据；
    // 现在判据全部收敛到门里——门是纯函数、可穷举测试，且 HARD_BLOCK 是编译期
    // 常量、**无配置键、无 UI 开关、LLM 无权覆盖**（不变量 I-3）。
    //
    // ★ 与改造前的行为差异（有意，且都是收紧）：
    //   ① 演示放映 / 会议中 / 影音全屏现在也会被拦（改造前只认几何全屏）
    //   ② 用户不在电脑前（锁屏/离开）会被拦——弹了也看不见，且浮窗 6s 就自动消失
    //   ③ 感知关闭时（默认）以上两项判定**自动退化为"不判定"**：快照缺失 →
    //      `ContextKind::Unknown`，而 `Unknown` 不是 `NO_VIEWER`，故默认路径行为不变
    let now = chrono::Utc::now().timestamp();
    let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
    let hard = blockers::detect_live();
    let snap = app
        .try_state::<EnvSnapshotCache>()
        .and_then(|c| c.snapshot());
    let gate_input = GateInput {
        purpose: Purpose::FloatWindow,
        now,
        // 浮窗不依赖 perception.* 配置（它是 LLM 工具，危险等级 Safe），
        // 故"配置降级"对它不构成 fail-closed 条件——降级时它照常工作（改造前如此）。
        fail_closed: false,
        // 无独立总开关：show_float 一直可用，改造前后都只由「硬否决 + 防洪水位」把关
        channel_enabled: true,
        context_kind: blockers::viewer_context(snap.as_ref(), hard.not_present),
        blockers: hard.blockers,
        // 以下四项按 `Purpose::FloatWindow` 的语义恒不适用（见 gate.rs 的谓词表）：
        // 浮窗是用户自己在会话里要的，既不算"她说话时又插一嘴"，也不受勿扰窗约束
        user_chatting: false,
        quiet_hours: false,
        quiet_hours_exempt: false,
        // 门的冷却/通道日限/全局预算是**关怀通道**的节流（防 AI 太想说话）。
        // 浮窗的节流在投递层有更严的一道（`rate_limit_check`：5s 最小间隔 +
        // 60s 内 3 次，全局共享），故这三步在此**不参与**——绝不做成两份阈值
        // 互相漂移。注意顺序：门先裁决，限流随后仍必须通过，两者都不能少。
        last_delivery_at: None,
        cooldown_secs: 0,
        delivered_today: 0,
        daily_limit: u32::MAX,
        delivered_today_total: 0,
        global_daily_limit: u32::MAX,
    };
    if let GateVerdict::Deny(reason) = gate::evaluate(&gate_input) {
        return Ok(format!(
            "blocked: {}（{}），为避免干扰已禁止弹出。可在用户结束该状态后再试，或改为在对话里直接说明。",
            deny_hint(reason),
            reason.detail()
        ));
    }
    let fullscreen = blockers::is_immersive(hard.blockers);

    if let Err(reason) = rate_limit_check(now_ms) {
        return Ok(format!(
            "blocked: 触发频率限制（{reason}）。如内容确实重要，请稍后再试或合并为一次提醒。"
        ));
    }

    // ── 配图 + 几何（裁决已过再扫表情目录：被拦下的调用不产生磁盘扫描）──
    let mut picked_id: Option<String> = None;
    let image = match image {
        Some(img) => Some(img), // send_sticker 传入：原样沿用
        None => {
            let cat = sticker::merged_catalog(app);
            pick_float_sticker(&cat, style, emotion_arg, sticker_arg, sticker::next_pick()).map(
                |st| {
                    picked_id = Some(st.id.clone());
                    sticker::display_ref(app, st)
                },
            )
        }
    };
    let ((win_w, win_h), _) = style_geometry(style, image.is_some());

    // ── 环境采集（裁决已过，仅用于位置计算 + 结果摘要）──
    let (cx, cy) = {
        let dev = device_query::DeviceState::new();
        let mouse = dev.query_pointer();
        (mouse.coords.0 as f64, mouse.coords.1 as f64)
    };
    let visible = app_visible(app);
    // 屏幕几何（逻辑坐标；主显示器）
    let (geo, scale) = primary_monitor_geo(app);

    let (x, y) = resolve_position(position, &geo, win_w, win_h, (cx, cy));

    // ── 显示 ──
    // 时序（消除「先露出旧内容/空白，再换新内容」的闪烁）：
    //   就绪（前端已握手）：窗口保持隐藏时先改尺寸/位置，只发 float://show，由前端把新卡片提交到 DOM 后自己 show()；
    //   未就绪（刚建/预热中）：载荷先暂存并发事件，webview 还没有任何旧内容可露（卡片初始透明），所以照旧先 show()；
    //   挂载后 get_pending_float 取走载荷并重排兜底隐藏（冷启动边缘竞态也不丢弹窗）。
    //   两条路径都不调用 set_focus，且窗口 focusable(false) → 不抢焦点。
    let (win, created) = ensure_float_window(app, win_w, win_h)?;
    let ready = !created && FLOAT_READY.load(Ordering::SeqCst);
    {
        // 尺寸不变就不 resize：每次 set_size 都会触发 WebView2 重排
        let mut last = LAST_FLOAT_SIZE.lock().unwrap_or_else(|e| e.into_inner());
        if needs_resize(*last, (win_w, win_h)) {
            let _ = win.set_size(tauri::LogicalSize::new(win_w, win_h));
            *last = Some((win_w, win_h));
        }
    }
    let _ = win.set_position(tauri::LogicalPosition::new(x, y));
    // 当前主题随载荷下发（try_state：mock 测试未管理 ConfigManager 时回退 dark）
    let theme = app
        .try_state::<crate::config::ConfigManager<R>>()
        .and_then(|cm| cm.get::<String>("theme"))
        .unwrap_or_else(|| "dark".to_string());
    let payload = FloatShowPayload {
        content: content.clone(),
        style: style.to_string(),
        duration_secs: duration,
        theme,
        image,
    };
    if !ready {
        // 先暂存再广播：webview 未就绪时事件丢失，挂载后经 get_pending_float 拉取
        *PENDING_FLOAT.lock().unwrap_or_else(|e| e.into_inner()) = Some((payload.clone(), now_ms));
        rust_show(&win);
    }
    use tauri::Emitter;
    let _ = app.emit(EVENT_FLOAT_SHOW, payload);
    // 兜底自动隐藏（Vue 侧 duration 到点也隐藏 + 拉取时重排，多保险）
    arm_fallback_hide(app, duration);

    let _ = scale; // scale 已并入 geo（逻辑坐标）
    let sticker_note = picked_id.map_or(String::new(), |id| format!("配图 {id}，"));
    Ok(format!(
        "shown: 浮窗已显示（style={}，{}位置 x={:.0} y={:.0}，{}s 后自动消失）。环境：全屏应用={}，鼠标=({:.0},{:.0})，本程序{}。",
        style,
        sticker_note,
        x,
        y,
        duration,
        if fullscreen { "是" } else { "无" },
        cx,
        cy,
        if visible { "可见" } else { "最小化/不可见（浮窗在安全位置显示）" },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn geo() -> ScreenGeo {
        ScreenGeo {
            w: 1920.0,
            h: 1080.0,
        }
    }

    #[test]
    fn test_rate_limit_gap() {
        let _store_lock = crate::config::test_store_lock();
        SHOW_HISTORY.lock().unwrap().clear();
        assert!(rate_limit_check(1000).is_ok());
        assert!(rate_limit_check(3000).is_err()); // <5s 间隔
        assert!(rate_limit_check(7000).is_ok());
    }

    #[test]
    fn test_rate_limit_window_cap() {
        let _store_lock = crate::config::test_store_lock();
        SHOW_HISTORY.lock().unwrap().clear();
        // 3 次成功后第 4 次被拒（时间间隔均 >5s）
        for t in [1000, 7000, 13000] {
            assert!(rate_limit_check(t).is_ok(), "t={t} 应通过");
        }
        assert!(rate_limit_check(19000).is_err());
        // 滑出 60s 窗口后恢复
        assert!(rate_limit_check(65000).is_ok());
        SHOW_HISTORY.lock().unwrap().clear();
    }

    #[test]
    fn test_position_preference_respected_when_free() {
        let g = geo();
        // 鼠标在左上角，top_right 无冲突 → 尊重偏好
        let (x, y) = resolve_position("top_right", &g, 340.0, 72.0, (50.0, 50.0));
        assert!((x - (1920.0 - 340.0 - 16.0)).abs() < 1.0 && (y - 16.0).abs() < 1.0);
    }

    #[test]
    fn test_position_conflict_falls_away_from_cursor() {
        let g = geo();
        // 鼠标正好在 top_right 区域 → auto 选远离鼠标的位置
        let (x, y) = resolve_position("auto", &g, 340.0, 72.0, (1750.0, 40.0));
        let near_top_right = near_cursor(x, y, 340.0, 72.0, 1750.0, 40.0);
        assert!(!near_top_right, "auto 不应落在鼠标保护区内");
        assert!(x >= 16.0 && x + 340.0 <= 1920.0 && y >= 16.0 && y + 72.0 <= 1080.0);
    }

    #[test]
    fn test_near_cursor_flips_at_right_edge() {
        let g = geo();
        // 鼠标贴右下 → 翻转到左上侧
        let (x, y) = resolve_position("near_cursor", &g, 340.0, 72.0, (1900.0, 1060.0));
        assert!(
            x + 340.0 <= 1920.0 && y + 72.0 <= 1080.0,
            "必须在屏幕内 ({x},{y})"
        );
    }

    #[test]
    fn test_clamp_small_screen() {
        let g = ScreenGeo { w: 400.0, h: 300.0 };
        let (x, y) = resolve_position("center", &g, 560.0, 340.0, (200.0, 150.0));
        // 窗口比屏幕大：钳制到 MARGIN 起点，不 panic
        assert!((x - 16.0).abs() < 1.0 && (y - 16.0).abs() < 1.0);
    }

    #[test]
    fn test_style_geometry_defaults() {
        assert_eq!(style_geometry("notice", false).1, 6);
        assert_eq!(style_geometry("conversation", false).1, 25);
        assert_eq!(style_geometry("workspace", false).1, 40);
        assert_eq!(style_geometry("presence", false).1, 5);
        assert_eq!(style_geometry("unknown", false).1, 6);
    }
}

// 配图 / 预热 / 就绪时序的测试（独立文件：file-size 棘轮不允许本文件破 800 行）
#[cfg(test)]
#[path = "float_window_tests.rs"]
mod sticker_and_prewarm_tests;
