// CUA UIA 真实实现 — 整个 embodiment 里**唯一**使用 windows crate 的文件
//（IUIAutomation COM 主路，设计 §4.1；其余文件只经 provider.rs 的 trait 抽象）。
//
// 结构：
//   - COM 单元初始化守卫（每次调用独立 init/uninit，跨线程安全，零全局状态）
//   - find_target_window：EnumWindows + 进程名/标题匹配（走 windows-sys）
//   - UiaSession：ElementFromHandle + FindAll(Descendants) 取树 / rect+name 定位
//   - WindowsUiProvider：capture_tree / read_back（trait 实现）
//   - WindowsActionExecutor：Invoke/Value Pattern 优先，SendInput 坐标兜底
//     （兜底前过 safety::validate_coordinate + 急停检查；产物 CoordinateFallback=低可靠度）
//
// Phase 0 未实现：Scroll、LaunchApp（返回显式错误，不静默降级）。
// Hotkey 已实现（缺陷 E，realtest3）：见 execute() 的 Hotkey 分支 + action::send_hotkey。

use std::sync::Arc;

use super::action;
use super::model::{
    GuiAction, GuiActionKind, ReadExpectation, Readback, Rect, TargetSpec, UiNode, UiTree,
};
use super::provider::{ActionExecutor, CuaError, IdleProbe, ReadbackSelector, UiProvider};
use super::refs::ElementBinding;
use super::safety;
use super::step::EmergencyStop;

// ──────────────────────────────────────────────
// COM 初始化守卫（成对 init/uninit；RAII）
// ──────────────────────────────────────────────

struct ComApartment {
    /// true = 本次 CoInitializeEx 成功（含 S_FALSE 已初始化），需要 uninit
    owned: bool,
}

impl ComApartment {
    unsafe fn init() -> Result<Self, CuaError> {
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        // S_OK / S_FALSE(已初始化) 都要配对 CoUninitialize；RPC_E_CHANGED_MODE
        // （线程已按其它模式初始化）时沿用现有单元——不 uninit。
        if hr.is_ok() {
            Ok(Self { owned: true })
        } else if hr.0 == -2147417850 {
            // RPC_E_CHANGED_MODE：线程已是 MTA——UIA 跨单元可用，继续
            Ok(Self { owned: false })
        } else {
            Err(CuaError::Com(format!("CoInitializeEx 失败: {hr}")))
        }
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.owned {
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
    }
}

/// 在已初始化的 COM 单元里创建 CUIAutomation 实例。
unsafe fn create_automation() -> Result<windows::Win32::UI::Accessibility::IUIAutomation, CuaError>
{
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
    use windows::Win32::UI::Accessibility::{CUIAutomation, IUIAutomation};
    CoCreateInstance::<_, IUIAutomation>(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
        .map_err(|e| CuaError::Com(format!("CoCreateInstance(CUIAutomation) 失败: {e}")))
}

// ──────────────────────────────────────────────
// 窗口定位（windows-sys）
// ──────────────────────────────────────────────

/// 目标窗口命中信息。
#[derive(Debug)]
struct WindowHit {
    hwnd: u64,
    pid: u32,
    process_name: String,
    title: String,
}

/// EnumWindows 上下文（回调闭包替代：裸指针 + extern "system"）。
struct EnumCtx<'a> {
    target: &'a TargetSpec,
    best: Option<WindowHit>,
}

unsafe extern "system" fn enum_proc(
    hwnd: windows_sys::Win32::Foundation::HWND,
    lparam: isize,
) -> i32 {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindowTextLengthW, GetWindowTextW, IsWindowVisible,
    };
    let ctx = unsafe { &mut *(lparam as *mut EnumCtx) };
    if unsafe { IsWindowVisible(hwnd) } == 0 {
        return 1; // 继续枚举
    }
    let title_len = unsafe { GetWindowTextLengthW(hwnd) };
    if title_len <= 0 && ctx.target.process_name.is_none() {
        // 无标题且没给进程名——无匹配依据
        return 1;
    }
    let mut buf = vec![0u16; (title_len as usize) + 1];
    let n = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    let title = String::from_utf16_lossy(&buf[..n.max(0) as usize]);

    let mut pid: u32 = 0;
    unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(hwnd, &mut pid)
    };
    let process = process_name_of(pid).unwrap_or_default();

    let proc_match = ctx
        .target
        .process_name
        .as_deref()
        .map_or(true, |p| p.eq_ignore_ascii_case(&process));
    let title_match = ctx
        .target
        .title_contains
        .as_deref()
        .map_or(true, |t| title.contains(t));
    if proc_match
        && title_match
        && (ctx.target.process_name.is_some() || ctx.target.title_contains.is_some())
    {
        ctx.best = Some(WindowHit {
            hwnd: hwnd as u64,
            pid,
            process_name: process,
            title,
        });
        return 0; // 命中即停（EnumWindows z 序靠前优先）
    }
    1
}

/// 进程名（exe 文件名，小写化由 safety 层做；这里保留原样）。
fn process_name_of(pid: u32) -> Option<String> {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    if pid == 0 {
        return None;
    }
    unsafe {
        let h: HANDLE = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let mut buf = [0u16; 512];
        let mut len: u32 = buf.len() as u32;
        let mut name = None;
        if QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len) != 0 {
            let full = String::from_utf16_lossy(&buf[..len as usize]);
            name = full.rsplit(['\\', '/']).next().map(|s| s.to_string());
        }
        CloseHandle(h);
        name
    }
}

/// 按定位规格找顶层可见窗口（进程名优先；无匹配 → TargetNotFound）。
fn find_target_window(target: &TargetSpec) -> Result<WindowHit, CuaError> {
    if target.process_name.is_none() && target.title_contains.is_none() {
        return Err(CuaError::TargetNotFound(target.clone()));
    }
    let mut ctx = EnumCtx { target, best: None };
    unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::EnumWindows(
            Some(enum_proc),
            &mut ctx as *mut EnumCtx as isize,
        );
    }
    ctx.best
        .ok_or_else(|| CuaError::TargetNotFound(target.clone()))
}

/// 窗口所在监视器矩形（全屏判定基准）。
fn monitor_rect_of(hwnd: u64) -> Rect {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    unsafe {
        let mon = MonitorFromWindow(hwnd as *mut core::ffi::c_void, MONITOR_DEFAULTTONEAREST);
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if mon.is_null() || GetMonitorInfoW(mon, &mut mi) == 0 {
            return Rect::default();
        }
        let rc: RECT = mi.rcMonitor;
        Rect {
            left: rc.left,
            top: rc.top,
            right: rc.right,
            bottom: rc.bottom,
        }
    }
}

// ──────────────────────────────────────────────
// UIA 会话（一次取树/定位的共享上下文）
// ──────────────────────────────────────────────

/// 控件类型 id → 角色文本（UIA_CONTROLTYPE_ID 的直译表；Phase 0 常用面）。
fn control_type_to_role(ct: i32) -> &'static str {
    match ct {
        50000 => "Button",
        50001 => "Calendar",
        50002 => "CheckBox",
        50003 => "ComboBox",
        50004 => "Edit",
        50005 => "Hyperlink",
        50006 => "Image",
        50007 => "ListItem",
        50008 => "List",
        50009 => "Menu",
        50010 => "MenuBar",
        50011 => "MenuItem",
        50012 => "ProgressBar",
        50013 => "RadioButton",
        50014 => "ScrollBar",
        50015 => "Slider",
        50016 => "Spinner",
        50017 => "StatusBar",
        50018 => "Tab",
        50019 => "TabItem",
        50020 => "Text",
        50021 => "ToolBar",
        50022 => "ToolTip",
        50023 => "Tree",
        50024 => "TreeItem",
        50025 => "Custom",
        50026 => "Group",
        50028 => "DataGrid",
        50029 => "DataItem",
        50030 => "Document",
        50031 => "SplitButton",
        50032 => "Window",
        50033 => "Pane",
        50034 => "Header",
        50035 => "HeaderItem",
        50036 => "Table",
        50037 => "TitleBar",
        50038 => "Separator",
        _ => "Unknown",
    }
}

/// 取一个 UIA 元素的信息（属性读取失败按缺省处理——单个控件不整个树失败）。
unsafe fn element_info(
    elem: &windows::Win32::UI::Accessibility::IUIAutomationElement,
    ref_id: String,
) -> UiNode {
    unsafe {
        let role = elem
            .CurrentControlType()
            .map(|ct| control_type_to_role(ct.0))
            .unwrap_or("Unknown");
        let name = elem
            .CurrentName()
            .map(|s| s.to_string())
            .unwrap_or_default();
        let is_password = elem
            .CurrentIsPassword()
            .map(|b| b.as_bool())
            .unwrap_or(false);
        let enabled = elem
            .CurrentIsEnabled()
            .map(|b| b.as_bool())
            .unwrap_or(false);
        let focused = elem
            .CurrentHasKeyboardFocus()
            .map(|b| b.as_bool())
            .unwrap_or(false);
        let rect = elem
            .CurrentBoundingRectangle()
            .map(|r| Rect {
                left: r.left,
                top: r.top,
                right: r.right,
                bottom: r.bottom,
            })
            .unwrap_or_default();
        UiNode {
            ref_id,
            role: role.to_string(),
            name,
            is_password,
            enabled,
            focused,
            rect,
        }
    }
}

/// UIA 会话：一个窗口根元素的 COM 上下文（COM 已由调用方初始化）。
///
/// ⚠️ 字段顺序即 Drop 顺序：`_com` 必须声明在**最后**——接口（automation/root）
/// 先 Release，然后才 CoUninitialize；反过来会让 Release 落在已注销的 COM 单元
/// 上，进程退出时 STATUS_ACCESS_VIOLATION（沙箱 A 实测踩过）。
struct UiaSession {
    automation: windows::Win32::UI::Accessibility::IUIAutomation,
    root: windows::Win32::UI::Accessibility::IUIAutomationElement,
    _com: ComApartment, // 持有以保证会话期间 COM 存活；最后 drop
}

impl UiaSession {
    /// 打开目标窗口的 UIA 会话（ElementFromHandle）。
    unsafe fn open(hit: &WindowHit) -> Result<Self, CuaError> {
        use windows::Win32::Foundation::HWND;
        unsafe {
            let com = ComApartment::init()?;
            let automation = create_automation()?;
            let root = automation
                .ElementFromHandle(HWND(hit.hwnd as *mut core::ffi::c_void))
                .map_err(|e| {
                    CuaError::Uia(format!("ElementFromHandle(0x{:X}) 失败: {e}", hit.hwnd))
                })?;
            Ok(Self {
                automation,
                root,
                _com: com,
            })
        }
    }

    /// 收集后代元素（TrueCondition 全量；超过 max 截断）。
    unsafe fn descendants(
        &self,
        max: usize,
    ) -> Result<
        (
            Vec<windows::Win32::UI::Accessibility::IUIAutomationElement>,
            usize,
        ),
        CuaError,
    > {
        use windows::Win32::UI::Accessibility::TreeScope_Descendants;
        unsafe {
            let cond = self
                .automation
                .CreateTrueCondition()
                .map_err(|e| CuaError::Uia(format!("CreateTrueCondition 失败: {e}")))?;
            let all = self
                .root
                .FindAll(TreeScope_Descendants, &cond)
                .map_err(|e| CuaError::Uia(format!("FindAll(Descendants) 失败: {e}")))?;
            let total = all.Length().unwrap_or(0).max(0) as usize;
            let take = total.min(max);
            let mut elems = Vec::with_capacity(take);
            for i in 0..take {
                match all.GetElement(i as i32) {
                    Ok(e) => elems.push(e),
                    Err(_) => break, // 窗口关闭等竞态：拿到多少算多少
                }
            }
            Ok((elems, total))
        }
    }

    /// 按 rect+name 跨树定位元素（ref_id 本地方编号不稳定，设计 §5.1）。
    /// 优先 rect 精确相等 + name 相等；退而求其次 name 相等 + rect 有交集。
    unsafe fn locate(
        &self,
        descendants: &[windows::Win32::UI::Accessibility::IUIAutomationElement],
        selector: &ReadbackSelector,
    ) -> Option<windows::Win32::UI::Accessibility::IUIAutomationElement> {
        let name_eq = |n: &str| !selector.name.is_empty() && n == selector.name;
        let rect_eq = |r: &Rect| *r == selector.rect;
        let rect_overlap = |r: &Rect| {
            r.left < selector.rect.right
                && r.right > selector.rect.left
                && r.top < selector.rect.bottom
                && r.bottom > selector.rect.top
        };
        let mut by_both = None;
        let mut by_name_overlap = None;
        for e in descendants {
            let name = unsafe { e.CurrentName().map(|s| s.to_string()).unwrap_or_default() };
            let rect = unsafe {
                e.CurrentBoundingRectangle()
                    .map(|r| Rect {
                        left: r.left,
                        top: r.top,
                        right: r.right,
                        bottom: r.bottom,
                    })
                    .unwrap_or_default()
            };
            if name_eq(&name) && rect_eq(&rect) {
                by_both = Some(e.clone());
                break;
            }
            if name_eq(&name) && rect_overlap(&rect) && by_name_overlap.is_none() {
                by_name_overlap = Some(e.clone());
            }
        }
        by_both.or(by_name_overlap)
    }

    /// 读元素当前值（ValuePattern；无 pattern = None——调用方按 fail-closed 处理）。
    unsafe fn value_of(
        &self,
        elem: &windows::Win32::UI::Accessibility::IUIAutomationElement,
    ) -> Option<String> {
        use windows::Win32::UI::Accessibility::{IUIAutomationValuePattern, UIA_ValuePatternId};
        unsafe {
            let vp: IUIAutomationValuePattern =
                elem.GetCurrentPatternAs(UIA_ValuePatternId).ok()?;
            vp.CurrentValue().ok().map(|s| s.to_string())
        }
    }
}

// ──────────────────────────────────────────────
// WindowsUiProvider（感知通道：取树 + 回读）
// ──────────────────────────────────────────────

/// 真实 UIA 感知实现（trait 见 provider.rs；测试用假实现替换）。
pub struct WindowsUiProvider;

impl UiProvider for WindowsUiProvider {
    fn capture_tree(&self, target: &TargetSpec, max_nodes: usize) -> Result<UiTree, CuaError> {
        let hit = find_target_window(target)?;
        unsafe {
            let session = UiaSession::open(&hit)?;
            let (elems, total) = session.descendants(max_nodes)?;
            let mut nodes = Vec::with_capacity(elems.len());
            for (i, e) in elems.iter().enumerate() {
                nodes.push(element_info(e, format!("e{}", i + 1)));
            }
            let win_rect = action::window_rect(hit.hwnd)?;
            let monitor = monitor_rect_of(hit.hwnd);
            let secure = matches!(
                hit.process_name.to_ascii_lowercase().as_str(),
                "consent.exe" | "logonui.exe"
            );
            Ok(UiTree {
                window_title: hit.title,
                process_name: hit.process_name,
                hwnd: hit.hwnd,
                pid: hit.pid,
                is_fullscreen: action::is_fullscreen_rect(&win_rect, &monitor),
                window_rect: win_rect,
                secure_desktop: secure,
                truncated: nodes.len() < total,
                total_nodes: total,
                nodes,
                generated_at: std::time::Instant::now(),
            })
        }
    }

    fn read_back(
        &self,
        target: &TargetSpec,
        selector: &ReadbackSelector,
        expectation: &ReadExpectation,
    ) -> Result<Readback, CuaError> {
        let hit = find_target_window(target)?;
        unsafe {
            let session = UiaSession::open(&hit)?;
            let (elems, _) = session.descendants(600)?;
            let Some(elem) = session.locate(&elems, selector) else {
                // 元素消失（窗口关闭/界面变化）——matched=false，调用方决定重试
                return Ok(Readback {
                    ref_id: String::new(),
                    name: selector.name.clone(),
                    value: None,
                    focused: false,
                    enabled: false,
                    matched: false,
                });
            };
            let name = elem
                .CurrentName()
                .map(|s| s.to_string())
                .unwrap_or_default();
            let focused = elem
                .CurrentHasKeyboardFocus()
                .map(|b| b.as_bool())
                .unwrap_or(false);
            let enabled = elem
                .CurrentIsEnabled()
                .map(|b| b.as_bool())
                .unwrap_or(false);
            let value = session.value_of(&elem);
            // 缺陷 Q/P（realtest5）：判定走 model::evaluate_readback 统一逻辑——
            // 插入语义要求「期望文本在实际内容中」且「注入前快照仍是实际内容
            // 的子序列」（既有内容没被动过）；读不到值一律 fail-closed 判失败。
            // 期望文本绝不能单独构成"通过"。
            let matched = super::model::evaluate_readback(expectation, value.as_deref()).matched;
            Ok(Readback {
                ref_id: String::new(),
                name,
                value,
                focused,
                enabled,
                matched,
            })
        }
    }
}

// ──────────────────────────────────────────────
// WindowsActionExecutor（执行通道：Pattern 主路 / 坐标兜底）
// ──────────────────────────────────────────────

/// 真实执行器。emergency 急停标志共享（注入前后都检查——设计 §6.4）。
pub struct WindowsActionExecutor {
    pub emergency: Arc<EmergencyStop>,
}

impl WindowsActionExecutor {
    /// 执行前急停复核（step.rs 已查一次，这里再查）。
    fn guard(&self) -> Result<(), CuaError> {
        if self.emergency.is_triggered() {
            return Err(CuaError::Injection("急停：注入中止（执行器入口）".into()));
        }
        Ok(())
    }

    /// 坐标兜底点击（validate_coordinate + 前置 focus + 急停检查全齐才允许）。
    fn coordinate_click(
        &self,
        binding: &ElementBinding,
        window_rect: &Rect,
        button: action::MouseButton,
        double: bool,
    ) -> Result<(), CuaError> {
        let (cx, cy) = binding.rect.center();
        safety::validate_coordinate(cx, cy, binding, window_rect)
            .map_err(|r| CuaError::Injection(r.message()))?;
        action::focus_window(binding.hwnd)?;
        action::send_click_at(cx, cy, button, &self.emergency)?;
        if double {
            action::send_click_at(cx, cy, button, &self.emergency)?;
        }
        Ok(())
    }
}

impl ActionExecutor for WindowsActionExecutor {
    fn execute(
        &self,
        action: &GuiAction,
        target: &UiTree,
        binding: Option<&ElementBinding>,
    ) -> Result<super::model::ActionPath, CuaError> {
        use super::model::ActionPath;
        use windows::Win32::UI::Accessibility::{
            IUIAutomationInvokePattern, IUIAutomationValuePattern, UIA_InvokePatternId,
            UIA_ValuePatternId,
        };
        self.guard()?;

        // FocusWindow：非注入系统调用（SetForegroundWindow 双重校验，失败显式报错）
        if matches!(action.kind, GuiActionKind::FocusWindow) {
            action::focus_window(target.hwnd)?;
            return Ok(ActionPath::SystemApi);
        }

        // 缺陷 E（realtest3）：Hotkey 组合键注入已实现（action::send_hotkey，
        // 修饰键按下→主键→逆序抬起，急停检查贯穿全程）。
        // 键击发给**当前前台窗口**——目标窗口必须已在前台；这里先聚焦目标窗口，
        // 保证键不落进别的窗口（不静默发进错误目标）。
        if matches!(action.kind, GuiActionKind::Hotkey) {
            action::focus_window(target.hwnd)?;
            let combo = action.payload.as_deref().unwrap_or("");
            action::send_hotkey(combo, &self.emergency)?;
            return Ok(ActionPath::CoordinateFallback);
        }

        // Phase 0 未实现面：显式错误（不静默降级，不猜测）
        if matches!(action.kind, GuiActionKind::Scroll) {
            return Err(CuaError::Injection("Scroll 未实现（Phase 1）".into()));
        }
        if matches!(action.kind, GuiActionKind::LaunchApp) {
            return Err(CuaError::Injection("LaunchApp 未实现（Phase 1）".into()));
        }

        let Some(binding) = binding else {
            return Err(CuaError::Injection(format!(
                "动作 {} 需要有效 ref（binding 缺失）",
                action.describe()
            )));
        };
        let hit = find_target_window(&TargetSpec {
            title_contains: Some(target.window_title.clone()),
            process_name: Some(target.process_name.clone()),
        })?;
        unsafe {
            let session = UiaSession::open(&hit)?;
            let (elems, _) = session.descendants(600)?;
            let selector = ReadbackSelector {
                rect: binding.rect,
                name: binding.name.clone(),
            };
            let elem = session.locate(&elems, &selector).ok_or_else(|| {
                CuaError::Uia(format!(
                    "元素定位失败（rect={:?} name={}）：界面已变化，请重新取树",
                    binding.rect, binding.name
                ))
            })?;

            match action.kind {
                GuiActionKind::Click | GuiActionKind::DoubleClick | GuiActionKind::RightClick => {
                    // 主路：InvokePattern（免焦点、不受 IME 影响）
                    if let Ok(inv) =
                        elem.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                    {
                        inv.Invoke()
                            .map_err(|e| CuaError::Uia(format!("Invoke 失败: {e}")))?;
                        return Ok(ActionPath::UiaPattern);
                    }
                    // 兜底：坐标点击（低可靠度——由返回值 CoordinateFallback 标记）
                    let button = if matches!(action.kind, GuiActionKind::RightClick) {
                        action::MouseButton::Right
                    } else {
                        action::MouseButton::Left
                    };
                    let double = matches!(action.kind, GuiActionKind::DoubleClick);
                    self.coordinate_click(binding, &target.window_rect, button, double)?;
                    Ok(ActionPath::CoordinateFallback)
                }
                GuiActionKind::Type => {
                    let text = action.payload.as_deref().unwrap_or("");
                    // 缺陷 P（realtest5）：区分「替换全文」与「在指定位置写入」。
                    // 旧路无条件走 ValuePattern.SetValue——它的语义是**整字段替换**，
                    // 「第三行写入 g1」会把既有 hello 整体覆盖（真机铁证）。
                    // 新语义：SetValue 只在显式 replace_all 或当前值可读且为空时
                    // 使用；已有内容（或读不到内容）一律走插入路
                    // （SetFocus + SendInput 在光标处插入，保留既有内容）。
                    let cur = session.value_of(&elem);
                    if type_prefers_value_pattern(cur.as_deref(), action.replace_all) {
                        if let Ok(vp) = elem
                            .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                        {
                            let b = windows::core::BSTR::from(text);
                            vp.SetValue(&b).map_err(|e| {
                                CuaError::Uia(format!("ValuePattern.SetValue 失败: {e}"))
                            })?;
                            return Ok(ActionPath::UiaPattern);
                        }
                    }
                    // 兜底：UIA SetFocus（高可靠）+ SendInput UNICODE 逐字符注入
                    elem.SetFocus()
                        .map_err(|e| CuaError::Uia(format!("SetFocus 失败: {e}")))?;
                    action::send_type_text(text, &self.emergency)?;
                    Ok(ActionPath::CoordinateFallback)
                }
                // 上面已拦截的三个变体在这里不可达（保守起见显式报错）
                _ => Err(CuaError::Injection(format!(
                    "动作 {} 未实现（Phase 0）",
                    action.kind.as_str()
                ))),
            }
        }
    }
}

/// 真实空闲探测（GetLastInputInfo；接管门数据源）。
pub struct WinIdleProbe;

impl IdleProbe for WinIdleProbe {
    fn idle_secs(&self) -> f64 {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
        unsafe {
            let mut li: LASTINPUTINFO = std::mem::zeroed();
            li.cbSize = std::mem::size_of::<LASTINPUTINFO>() as u32;
            if GetLastInputInfo(&mut li) == 0 {
                return f64::INFINITY; // 取不到 = 视为一直空闲（不误触接管）
            }
            let now = windows_sys::Win32::System::SystemInformation::GetTickCount();
            let idle_ms = now.wrapping_sub(li.dwTime);
            idle_ms as f64 / 1000.0
        }
    }
}

/// Type 动作是否走 ValuePattern.SetValue 主路（纯函数，测试锚——缺陷 P，realtest5）。
/// SetValue 语义是**整字段替换**，只允许两种情况：
/// - 显式 replace_all（模型声明"替换全文"）；
/// - 当前值可读且为空（此时 SetValue 等价于插入，零破坏面）。
/// 已有内容 / 读不到内容（可能是 XAML 新式控件）一律 false → 走
/// SetFocus+SendInput 插入路，保留既有内容。
fn type_prefers_value_pattern(cur: Option<&str>, replace_all: bool) -> bool {
    if replace_all {
        return true;
    }
    matches!(cur, Some(v) if v.is_empty())
}

// ──────────────────────────────────────────────
// 纯函数测试（COM 相关只能真机验证——沙箱测试见 tests/cua_uia_sandbox.rs）
// ──────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_type_mapping_common_roles() {
        assert_eq!(control_type_to_role(50000), "Button");
        assert_eq!(control_type_to_role(50004), "Edit");
        assert_eq!(control_type_to_role(50011), "MenuItem");
        assert_eq!(control_type_to_role(50032), "Window");
        assert_eq!(control_type_to_role(99999), "Unknown");
    }

    #[test]
    fn target_spec_requires_at_least_one_criterion() {
        let err = find_target_window(&TargetSpec::default()).unwrap_err();
        assert!(matches!(err, CuaError::TargetNotFound(_)));
    }

    // ── 缺陷 P（realtest5）：SetValue 主路准入（纯函数） ──

    #[test]
    fn type_setvalue_gate_blocks_destructive_replace() {
        // 已有内容 + 未声明替换 → 禁走 SetValue（真机场景：hello 在场，
        // SetValue 会把全文洗成 g1——缺陷 P 的执行层根因）
        assert!(
            !type_prefers_value_pattern(Some("hello"), false),
            "既有内容未声明替换时禁止 SetValue 整体覆盖"
        );
        // 多行内容同理
        assert!(!type_prefers_value_pattern(Some("hello\n\n"), false));
        // 显式替换 → 放行（语义由模型声明，回读层仍验全文相等）
        assert!(type_prefers_value_pattern(Some("hello"), true));
        // 空字段 → SetValue 等价插入，放行（免焦点、中文安全）
        assert!(type_prefers_value_pattern(Some(""), false));
        // 读不到当前值（XAML 控件常见）→ 不赌 SetValue，走插入路
        assert!(
            !type_prefers_value_pattern(None, false),
            "读不到当前值时 SetValue 可能覆盖不可见内容，必须走插入"
        );
        // 读不到值但显式替换 → 放行（声明覆盖）
        assert!(type_prefers_value_pattern(None, true));
    }
}
