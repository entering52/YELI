// L3 Agent 核心 — `yeli_window` 自主窗口控制与屏幕定位工具（Safe / 日常集）
// 职责: 控制夜璃自身的 7 个应用窗口（list/open/close/focus/move）；位置计算与边界钳制为纯函数。
// 注意: 仅用于夜璃自身应用面板，操作外部 Windows 桌面应用窗口请用 `desktop_task`。
// 约束: 未创建的窗口经 `yeli://window-control` 事件通知 hub 统一建窗入口；已存在窗口由 Rust 直接操作。

use serde_json::Value;
use tauri::{Emitter, Manager, PhysicalPosition};

use super::{ToolMeta, TOOL_TIMEOUT_FAST_SECS};
use crate::ai_chat::types::{DangerLevel, ToolDefinition};
use crate::events::EVENT_YELI_WINDOW_CONTROL;

/// 可控制的 7 个夜璃窗口 label（与前端 `windowLabels.ts` 对齐）。
pub(crate) const TARGETS: &[&str] = &[
    "hub",
    "settings",
    "chat-room",
    "console-room",
    "agent-space",
    "anima-starmap",
    "deskpet",
];

const ACTIONS: &[&str] = &["list", "open", "close", "focus", "move"];
const PRESETS: &[&str] = &[
    "center",
    "left",
    "right",
    "top_left",
    "top_right",
    "bottom_left",
    "bottom_right",
];

/// 预设贴边/四角统一边距（物理像素）。
pub const EDGE_MARGIN: i32 = 16;
/// 边界钳制保证的最小可见宽度/高度（物理像素）。
pub const MIN_VISIBLE_WIDTH: i32 = 100;
pub const MIN_VISIBLE_HEIGHT: i32 = 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkArea {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl WorkArea {
    pub fn right(&self) -> i32 {
        self.x.saturating_add(self.width as i32)
    }

    pub fn bottom(&self) -> i32 {
        self.y.saturating_add(self.height as i32)
    }

    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    List,
    Open,
    Close,
    Focus,
    Move,
}

impl Action {
    fn as_str(self) -> &'static str {
        match self {
            Action::List => "list",
            Action::Open => "open",
            Action::Close => "close",
            Action::Focus => "focus",
            Action::Move => "move",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Args {
    action: Action,
    target: Option<String>,
    position: Option<String>,
    x: Option<i32>,
    y: Option<i32>,
}

impl Args {
    fn has_position_spec(&self) -> bool {
        self.position.is_some() || self.x.is_some() || self.y.is_some()
    }
}

fn parse_i32_arg(v: &Value, name: &str) -> Result<Option<i32>, String> {
    match v.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(val) => {
            let n = val.as_i64().ok_or_else(|| format!("{name} 必须是整数"))?;
            i32::try_from(n)
                .map(Some)
                .map_err(|_| format!("{name} 超出整数范围"))
        }
    }
}

fn parse_args(raw: &str) -> Result<Args, String> {
    let v: Value = serde_json::from_str(raw).map_err(|e| format!("参数解析失败: {e}"))?;
    let action_str = v
        .get("action")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("缺少 action 参数（支持 {}）", ACTIONS.join("/")))?;
    let action = match action_str {
        "list" => Action::List,
        "open" => Action::Open,
        "close" => Action::Close,
        "focus" => Action::Focus,
        "move" => Action::Move,
        other => {
            return Err(format!(
                "未知 action: {other}（支持 {}）",
                ACTIONS.join("/")
            ))
        }
    };
    let target = v
        .get("target")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    if action != Action::List {
        let t = target
            .as_deref()
            .ok_or("缺少 target 参数（除 list 外必填）")?;
        if !TARGETS.contains(&t) {
            return Err(format!("未知 target: {t}（支持 {}）", TARGETS.join(" | ")));
        }
    }
    let position = v
        .get("position")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    if let Some(p) = &position {
        if !PRESETS.contains(&p.as_str()) {
            return Err(format!(
                "未知 position 预设: {p}（支持 {}）",
                PRESETS.join(" | ")
            ));
        }
    }
    let x = parse_i32_arg(&v, "x")?;
    let y = parse_i32_arg(&v, "y")?;
    if !matches!(action, Action::Open | Action::Move)
        && (position.is_some() || x.is_some() || y.is_some())
    {
        return Err("仅 open/move 支持 position 或 x/y 参数".into());
    }
    if action == Action::Move && position.is_none() && x.is_none() && y.is_none() {
        return Err("move 必须提供 position 或 x/y".into());
    }
    Ok(Args {
        action,
        target,
        position,
        x,
        y,
    })
}

/// 预设方位坐标（以 work_area 为基准，避让任务栏，带 16px 边距）。
pub fn preset_position(
    preset: &str,
    work: &WorkArea,
    win_width: u32,
    win_height: u32,
) -> Result<(i32, i32), String> {
    let ww = win_width as i32;
    let wh = win_height as i32;
    let center_x = work.x + (work.width as i32 - ww) / 2;
    let center_y = work.y + (work.height as i32 - wh) / 2;
    let left_x = work.x + EDGE_MARGIN;
    let right_x = work.right() - ww - EDGE_MARGIN;
    let top_y = work.y + EDGE_MARGIN;
    let bottom_y = work.bottom() - wh - EDGE_MARGIN;
    let pos = match preset {
        "center" => (center_x, center_y),
        "left" => (left_x, center_y),
        "right" => (right_x, center_y),
        "top_left" => (left_x, top_y),
        "top_right" => (right_x, top_y),
        "bottom_left" => (left_x, bottom_y),
        "bottom_right" => (right_x, bottom_y),
        other => {
            return Err(format!(
                "未知 position 预设: {other}（支持 {}）",
                PRESETS.join(" | ")
            ))
        }
    };
    Ok(pos)
}

/// 边界钳制：保证窗口至少 `MIN_VISIBLE_WIDTH × MIN_VISIBLE_HEIGHT`
/// （或窗口自身更小的整窗）落在 `work` 可视工作区内。
pub fn clamp_to_work_area(
    x: i32,
    y: i32,
    win_width: u32,
    win_height: u32,
    work: &WorkArea,
) -> (i32, i32) {
    let ww = win_width as i32;
    let wh = win_height as i32;
    let vis_w = MIN_VISIBLE_WIDTH.min(ww.max(1));
    let vis_h = MIN_VISIBLE_HEIGHT.min(wh.max(1));
    let min_x = work.x - (ww - vis_w);
    let max_x = work.right() - vis_w;
    let min_y = work.y - (wh - vis_h);
    let max_y = work.bottom() - vis_h;
    let cx = if min_x > max_x {
        work.x
    } else {
        x.clamp(min_x, max_x)
    };
    let cy = if min_y > max_y {
        work.y
    } else {
        y.clamp(min_y, max_y)
    };
    (cx, cy)
}

/// 统一解析最终坐标：精确 x/y 优先于 position 预设；两者都经边界钳制。
fn resolve_position(
    args: &Args,
    work: &WorkArea,
    win_width: u32,
    win_height: u32,
    fallback: (i32, i32),
) -> Result<Option<(i32, i32)>, String> {
    if args.x.is_some() || args.y.is_some() {
        let rx = args.x.unwrap_or(fallback.0);
        let ry = args.y.unwrap_or(fallback.1);
        return Ok(Some(clamp_to_work_area(
            rx, ry, win_width, win_height, work,
        )));
    }
    if let Some(preset) = &args.position {
        let (px, py) = preset_position(preset, work, win_width, win_height)?;
        return Ok(Some(clamp_to_work_area(
            px, py, win_width, win_height, work,
        )));
    }
    Ok(None)
}

pub(super) const META: ToolMeta = ToolMeta {
    name: "yeli_window",
    danger: DangerLevel::Safe,
    concurrent: false,
    report_safe: false,
    minimal: true,
    builtin: true,
    timeout_secs: TOOL_TIMEOUT_FAST_SECS,
    retry_on_timeout: false,
    irreversible: false,
};

pub fn tool_definition() -> ToolDefinition {
    ToolDefinition {
        name: "yeli_window".into(),
        description: "控制夜璃自身应用窗口（不是外部 Windows 桌面应用——操作外部应用请用 desktop_task）。action=list 列出 7 个夜璃窗口（hub/settings/chat-room/console-room/agent-space/anima-starmap/deskpet）的存在/可见/最小化与位置尺寸；open 打开并聚焦（不存在时通知 hub 建窗）；close 隐藏面板窗口或关闭桌宠窗口；focus 显示并聚焦；move 移动窗口（不改变显隐）。target 除 list 外必填。仅 open/move 支持位置参数：position 语义预设（center/left/right/top_left/top_right/bottom_left/bottom_right，带 16px 边距）或精确屏幕坐标 x/y（与 position 同时传时精确坐标优先，自动钳制到显示器工作区，保证至少 100×60px 可见）；其他 action 传位置参数会被拒绝。".into(),
        input_schema: serde_json::json!({"type":"object","properties":{
            "action":{"type":"string","enum":ACTIONS,"description":"list=列出窗口；open=打开并聚焦；close=隐藏/关闭；focus=显示并聚焦；move=移动"},
            "target":{"type":"string","enum":TARGETS,"description":"目标夜璃窗口 label（list 时可省略）"},
            "position":{"type":"string","enum":PRESETS,"description":"open/move 可选语义预设位置"},
            "x":{"type":"integer","description":"open/move 可选精确屏幕 X 坐标（优先于 position）"},
            "y":{"type":"integer","description":"open/move 可选精确屏幕 Y 坐标（优先于 position）"}
        },"required":["action"]}),
        output_schema: None,
        danger_level: DangerLevel::Safe,
    }
}

fn work_area_of(rect: &tauri::PhysicalRect<i32, u32>) -> WorkArea {
    WorkArea {
        x: rect.position.x,
        y: rect.position.y,
        width: rect.size.width,
        height: rect.size.height,
    }
}

fn pick_work_area<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    win: &tauri::WebviewWindow<R>,
    exact_point: Option<(i32, i32)>,
) -> Result<WorkArea, String> {
    if let Some((px, py)) = exact_point {
        if let Ok(monitors) = app.available_monitors() {
            for m in &monitors {
                let wa = work_area_of(m.work_area());
                if wa.contains(px, py) {
                    return Ok(wa);
                }
            }
        }
    }
    if let Ok(Some(m)) = win.current_monitor() {
        return Ok(work_area_of(m.work_area()));
    }
    if let Ok(Some(m)) = win.primary_monitor() {
        return Ok(work_area_of(m.work_area()));
    }
    if let Ok(Some(m)) = app.primary_monitor() {
        return Ok(work_area_of(m.work_area()));
    }
    Err("无法获取显示器工作区".into())
}

fn emit_control<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    target: &str,
    action: &str,
    position: &Option<String>,
    x: Option<i32>,
    y: Option<i32>,
) -> Result<(), String> {
    let payload = serde_json::json!({
        "target": target,
        "action": action,
        "position": position,
        "x": x,
        "y": y,
    });
    app.emit(EVENT_YELI_WINDOW_CONTROL, payload)
        .map_err(|e| format!("通知 hub 窗口控制失败: {e}"))
}

fn notify_refresh<R: tauri::Runtime>(app: &tauri::AppHandle<R>, target: &str) {
    if let Err(e) = emit_control(app, target, "refresh", &None, None, None) {
        tracing::warn!(target: "yeli_window", "刷新可见态事件发送失败（{target}）: {e}");
    }
}

fn compute_and_set_position<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    win: &tauri::WebviewWindow<R>,
    args: &Args,
) -> Result<Option<(i32, i32)>, String> {
    if !args.has_position_spec() {
        return Ok(None);
    }
    let size = win
        .outer_size()
        .map_err(|e| format!("获取窗口尺寸失败: {e}"))?;
    let current = win
        .outer_position()
        .ok()
        .map(|p| (p.x, p.y))
        .unwrap_or((0, 0));
    let exact_point = args.x.map(|x| (x, args.y.unwrap_or(current.1)));
    let work = pick_work_area(app, win, exact_point)?;
    let resolved = resolve_position(args, &work, size.width, size.height, current)?;
    if let Some((x, y)) = resolved {
        win.set_position(PhysicalPosition::new(x, y))
            .map_err(|e| format!("设置窗口位置失败: {e}"))?;
    }
    Ok(resolved)
}

async fn list_windows<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> String {
    let mut lines = vec!["夜璃窗口状态：".to_string()];
    let mut opened = 0usize;
    for label in TARGETS {
        match app.get_webview_window(label) {
            None => lines.push(format!("- {label}: 未创建")),
            Some(win) => {
                opened += 1;
                let visible = win.is_visible().unwrap_or(false);
                let minimized = win.is_minimized().unwrap_or(false);
                let state = if minimized {
                    "已最小化"
                } else if visible {
                    "可见"
                } else {
                    "已隐藏"
                };
                let pos = win
                    .outer_position()
                    .map(|p| format!("({},{})", p.x, p.y))
                    .unwrap_or_else(|_| "(未知)".into());
                let size = win
                    .outer_size()
                    .map(|s| format!("{}×{}", s.width, s.height))
                    .unwrap_or_else(|_| "(未知)".into());
                lines.push(format!("- {label}: {} | 位置 {pos} | 尺寸 {size}", state));
            }
        }
    }
    lines.push(format!(
        "共 {} 个窗口，其中已创建 {opened} 个",
        TARGETS.len()
    ));
    lines.join("\n")
}

/// `yeli_window` 工具入口。
pub(crate) async fn execute<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    raw_args: &str,
) -> Result<String, String> {
    let args = parse_args(raw_args)?;
    if args.action == Action::List {
        return Ok(list_windows(app).await);
    }
    let target = args.target.clone().unwrap_or_default();
    let Some(win) = app.get_webview_window(&target) else {
        return match args.action {
            Action::Close => Ok(format!("窗口 {target} 当前未打开（无需关闭）")),
            Action::Move => Err(format!("窗口 {target} 尚未打开，请先 open")),
            Action::Open | Action::Focus => {
                emit_control(
                    app,
                    &target,
                    args.action.as_str(),
                    &args.position,
                    args.x,
                    args.y,
                )?;
                Ok(format!(
                    "窗口 {target} 尚未创建，已通知 hub 执行 {}（如带位置参数将同时落位）",
                    args.action.as_str()
                ))
            }
            Action::List => unreachable!(),
        };
    };

    match args.action {
        Action::Close => {
            let visible = win.is_visible().unwrap_or(false);
            if !visible {
                return Ok(format!("窗口 {target} 当前已隐藏，无需关闭"));
            }
            if target == "deskpet" {
                win.close().map_err(|e| format!("关闭桌宠窗口失败: {e}"))?;
                notify_refresh(app, &target);
                Ok(format!("已关闭桌宠窗口 {target}"))
            } else {
                win.hide()
                    .map_err(|e| format!("隐藏窗口 {target} 失败: {e}"))?;
                notify_refresh(app, &target);
                Ok(format!("已隐藏窗口 {target}"))
            }
        }
        Action::Move => {
            let Some((x, y)) = compute_and_set_position(app, &win, &args)? else {
                return Err("move 必须提供 position 或 x/y".into());
            };
            notify_refresh(app, &target);
            Ok(format!("已移动窗口 {target} 到 ({x},{y})"))
        }
        Action::Open => {
            let positioned = compute_and_set_position(app, &win, &args)?;
            if let Err(e) = win.unminimize() {
                tracing::warn!(target: "yeli_window", "unminimize 失败（{target}），继续 show/focus: {e}");
            }
            win.show()
                .map_err(|e| format!("显示窗口 {target} 失败: {e}"))?;
            win.set_focus()
                .map_err(|e| format!("聚焦窗口 {target} 失败: {e}"))?;
            notify_refresh(app, &target);
            Ok(match positioned {
                Some((x, y)) => format!("已打开并聚焦窗口 {target}，位置 ({x},{y})"),
                None => format!("已打开并聚焦窗口 {target}"),
            })
        }
        Action::Focus => {
            if let Err(e) = win.unminimize() {
                tracing::warn!(target: "yeli_window", "unminimize 失败（{target}），继续 show/focus: {e}");
            }
            win.show()
                .map_err(|e| format!("显示窗口 {target} 失败: {e}"))?;
            win.set_focus()
                .map_err(|e| format!("聚焦窗口 {target} 失败: {e}"))?;
            notify_refresh(app, &target);
            Ok(format!("已聚焦窗口 {target}"))
        }
        Action::List => unreachable!(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wa(x: i32, y: i32, width: u32, height: u32) -> WorkArea {
        WorkArea {
            x,
            y,
            width,
            height,
        }
    }

    fn args(
        action: &str,
        target: Option<&str>,
        position: Option<&str>,
        x: Option<i32>,
        y: Option<i32>,
    ) -> Args {
        Args {
            action: match action {
                "list" => Action::List,
                "open" => Action::Open,
                "close" => Action::Close,
                "focus" => Action::Focus,
                "move" => Action::Move,
                _ => unreachable!(),
            },
            target: target.map(String::from),
            position: position.map(String::from),
            x,
            y,
        }
    }

    #[test]
    fn preset_positions_cover_all_seven_layouts() {
        let work = wa(0, 0, 1920, 1040);
        let cases = [
            ("center", (560, 220)),
            ("left", (16, 220)),
            ("right", (1104, 220)),
            ("top_left", (16, 16)),
            ("top_right", (1104, 16)),
            ("bottom_left", (16, 424)),
            ("bottom_right", (1104, 424)),
        ];
        for (preset, want) in cases {
            assert_eq!(
                preset_position(preset, &work, 800, 600).unwrap(),
                want,
                "{preset}"
            );
        }
    }

    #[test]
    fn preset_uses_offset_work_area() {
        let work = wa(1920, -100, 1600, 900);
        assert_eq!(
            preset_position("center", &work, 800, 600).unwrap(),
            (2320, 50)
        );
        assert_eq!(
            preset_position("bottom_right", &work, 800, 600).unwrap(),
            (1920 + 1600 - 800 - 16, -100 + 900 - 600 - 16)
        );
    }

    #[test]
    fn clamp_keeps_minimum_visible_region() {
        let work = wa(0, 0, 1920, 1040);
        // 彻底在左上方 / 右下方 —— 至少保留 100×60 可见
        assert_eq!(
            clamp_to_work_area(-5000, -5000, 800, 600, &work),
            (-700, -540)
        );
        assert_eq!(clamp_to_work_area(5000, 5000, 800, 600, &work), (1820, 980));
        // 区内位置不动
        assert_eq!(clamp_to_work_area(50, 60, 800, 600, &work), (50, 60));
        // 验证守住的可见像素
        let (cx, cy) = clamp_to_work_area(-5000, -5000, 800, 600, &work);
        assert_eq!((cx + 800 - work.x).max(0), MIN_VISIBLE_WIDTH);
        assert_eq!((cy + 600 - work.y).max(0), MIN_VISIBLE_HEIGHT);
    }

    #[test]
    fn resolve_position_prefers_exact_over_preset() {
        let work = wa(0, 0, 1920, 1040);
        let exact = args(
            "move",
            Some("settings"),
            Some("center"),
            Some(9000),
            Some(-9000),
        );
        assert_eq!(
            resolve_position(&exact, &work, 800, 600, (0, 0)).unwrap(),
            Some((1820, -540))
        );
        let partial = args("move", Some("settings"), None, Some(100), None);
        assert_eq!(
            resolve_position(&partial, &work, 800, 600, (0, 300)).unwrap(),
            Some((100, 300))
        );
        let preset = args("move", Some("settings"), Some("top_left"), None, None);
        assert_eq!(
            resolve_position(&preset, &work, 800, 600, (0, 0)).unwrap(),
            Some((16, 16))
        );
        let none = args("open", Some("settings"), None, None, None);
        assert_eq!(
            resolve_position(&none, &work, 800, 600, (0, 0)).unwrap(),
            None
        );
    }

    #[test]
    fn parse_args_validates_action_target_and_position() {
        assert!(parse_args("{}").unwrap_err().contains("action"));
        assert!(parse_args(r#"{"action":"bogus"}"#)
            .unwrap_err()
            .contains("action"));
        assert!(parse_args(r#"{"action":"open"}"#)
            .unwrap_err()
            .contains("target"));
        assert!(parse_args(r#"{"action":"open","target":"notepad.exe"}"#)
            .unwrap_err()
            .contains("target"));
        assert!(parse_args(r#"{"action":"move","target":"settings"}"#)
            .unwrap_err()
            .contains("move"));
        assert!(
            parse_args(r#"{"action":"move","target":"settings","position":"middle"}"#)
                .unwrap_err()
                .contains("position")
        );
        assert!(
            parse_args(r#"{"action":"open","target":"settings","x":"10"}"#)
                .unwrap_err()
                .contains("x")
        );
        assert!(
            parse_args(r#"{"action":"focus","target":"settings","position":"center"}"#)
                .unwrap_err()
                .contains("仅 open/move")
        );
        assert!(
            parse_args(r#"{"action":"close","target":"settings","x":10}"#)
                .unwrap_err()
                .contains("仅 open/move")
        );
        let ok =
            parse_args(r#"{"action":"open","target":"chat-room","position":"center"}"#).unwrap();
        assert_eq!(ok.action, Action::Open);
        assert_eq!(ok.target.as_deref(), Some("chat-room"));
        let list = parse_args(r#"{"action":"list"}"#).unwrap();
        assert_eq!(list.action, Action::List);
        assert_eq!(list.target, None);
    }

    #[test]
    fn schema_lists_actions_targets_and_presets() {
        let def = tool_definition();
        assert_eq!(def.name, "yeli_window");
        assert_eq!(def.danger_level, DangerLevel::Safe);
        assert_eq!(
            def.input_schema["properties"]["action"]["enum"],
            serde_json::json!(ACTIONS)
        );
        assert_eq!(
            def.input_schema["properties"]["target"]["enum"],
            serde_json::json!(TARGETS)
        );
        assert_eq!(
            def.input_schema["properties"]["position"]["enum"],
            serde_json::json!(PRESETS)
        );
    }
}
