// CUA 键鼠兜底 + 急停热键 — 全部走既有 windows-sys 依赖（不碰 windows crate）
//
// 兜底定位：UIA Pattern 不可用（自定义控件/Canvas）时的坐标/键序注入。
// **低可靠度**（ActionPath::CoordinateFallback）：受前台锁/焦点/IME 影响，
// 可能发进错误窗口——因此只允许在 uia.rs 的 Pattern 失败后调用，且产物
// 必须带 Reliability::Low 标记（设计 §5.1）。
//
// 坐标规则（设计 §5.2）：内部唯一基准是 UIA 物理像素；SendInput 前归一化到
// 0-65535 虚拟桌面坐标（MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK，
// 多屏正确）。禁止出现第三套坐标。

use std::sync::Arc;
use std::thread::JoinHandle;

use super::model::Rect;
use super::provider::CuaError;
use super::step::EmergencyStop;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_CONTROL, VK_LWIN, VK_MENU, VK_SHIFT};

/// 物理像素 → SendInput 0-65535 虚拟桌面坐标（纯函数，可测）。
/// 越界钳制到 [0, 65535]（调用方应先过 safety::validate_coordinate）。
pub fn normalize_to_virtual_desktop(
    x: i32,
    y: i32,
    vx: i32,
    vy: i32,
    vw: i32,
    vh: i32,
) -> (i32, i32) {
    if vw <= 0 || vh <= 0 {
        return (0, 0);
    }
    let nx = ((x - vx) as i64 * 65535 / vw as i64).clamp(0, 65535) as i32;
    let ny = ((y - vy) as i64 * 65535 / vh as i64).clamp(0, 65535) as i32;
    (nx, ny)
}

/// 虚拟桌面几何（SM_XVIRTUALSCREEN 等）。
pub fn virtual_desktop_geometry() -> (i32, i32, i32, i32) {
    unsafe {
        let vx = windows_sys::Win32::UI::WindowsAndMessaging::GetSystemMetrics(
            windows_sys::Win32::UI::WindowsAndMessaging::SM_XVIRTUALSCREEN,
        );
        let vy = windows_sys::Win32::UI::WindowsAndMessaging::GetSystemMetrics(
            windows_sys::Win32::UI::WindowsAndMessaging::SM_YVIRTUALSCREEN,
        );
        let vw = windows_sys::Win32::UI::WindowsAndMessaging::GetSystemMetrics(
            windows_sys::Win32::UI::WindowsAndMessaging::SM_CXVIRTUALSCREEN,
        );
        let vh = windows_sys::Win32::UI::WindowsAndMessaging::GetSystemMetrics(
            windows_sys::Win32::UI::WindowsAndMessaging::SM_CYVIRTUALSCREEN,
        );
        (vx, vy, vw, vh)
    }
}

/// 鼠标按键。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
}

/// 在物理像素坐标点击（SetCursorPos + SendInput down/up）。
/// ⚠️ 仅作为 UIA Pattern 失败后的兜底；调用前必须：
///   ① 通过目标/动作拒绝面；② safety::validate_coordinate；③ 急停/接管复核。
pub fn send_click_at(
    x: i32,
    y: i32,
    button: MouseButton,
    emergency: &EmergencyStop,
) -> Result<(), CuaError> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_MOUSE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN,
        MOUSEEVENTF_LEFTUP, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK,
    };
    unsafe {
        if windows_sys::Win32::UI::WindowsAndMessaging::SetCursorPos(x, y) == 0 {
            return Err(CuaError::Injection(format!("SetCursorPos({x},{y}) 失败")));
        }
        let (vx, vy, vw, vh) = virtual_desktop_geometry();
        let (nx, ny) = normalize_to_virtual_desktop(x, y, vx, vy, vw, vh);
        let (down, up) = match button {
            MouseButton::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
            MouseButton::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
        };
        let mk = |flags: u32| INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: windows_sys::Win32::UI::Input::KeyboardAndMouse::INPUT_0 {
                mi: windows_sys::Win32::UI::Input::KeyboardAndMouse::MOUSEINPUT {
                    dx: nx,
                    dy: ny,
                    mouseData: 0,
                    dwFlags: flags | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        // 注入前后都检查急停（单步动作要短：down 与 up 之间无睡眠）
        if emergency.is_triggered() {
            return Err(CuaError::Injection("急停：注入中止（down 之前）".into()));
        }
        let inputs = [mk(down), mk(up)];
        let sent = SendInput(2, inputs.as_ptr(), std::mem::size_of::<INPUT>() as i32);
        if sent != 2 {
            return Err(CuaError::Injection(format!("SendInput 仅发送 {sent}/2")));
        }
        if emergency.is_triggered() {
            return Err(CuaError::Injection("急停：注入中止（up 之后）".into()));
        }
        Ok(())
    }
}

/// 输入文本（KEYEVENTF_UNICODE 逐字符，中文安全；不经过键盘布局）。
pub fn send_type_text(text: &str, emergency: &EmergencyStop) -> Result<(), CuaError> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE,
    };
    unsafe {
        let mut sent_total = 0usize;
        for ch in text.chars() {
            if emergency.is_triggered() {
                return Err(CuaError::Injection(format!(
                    "急停：文本注入在第 {sent_total} 字符处中止"
                )));
            }
            let mut inputs = [
                make_unicode_input(ch, KEYEVENTF_UNICODE),
                make_unicode_input(ch, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP),
            ];
            let sent = SendInput(2, inputs.as_mut_ptr(), std::mem::size_of::<INPUT>() as i32);
            sent_total += sent as usize;
            if sent != 2 {
                return Err(CuaError::Injection(format!(
                    "SendInput(unicode) 仅发送 {sent}/2（字符 '{ch}'，已发 {sent_total} 字符）"
                )));
            }
        }
        Ok(())
    }
}

fn make_unicode_input(
    ch: char,
    flags: u32,
) -> windows_sys::Win32::UI::Input::KeyboardAndMouse::INPUT {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{INPUT_KEYBOARD, KEYBDINPUT};
    windows_sys::Win32::UI::Input::KeyboardAndMouse::INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: windows_sys::Win32::UI::Input::KeyboardAndMouse::INPUT_0 {
            ki: KEYBDINPUT {
                wVk: 0,
                wScan: ch as u16,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

// ──────────────────────────────────────────────
// 缺陷 E（realtest3）：组合键注入。决策器输出契约里允许 hotkey，
// 但执行器一直没实现——真机上「Ctrl+Home」步骤执行报错整轮失败。
// 现在补齐：解析组合键（纯函数，可测）→ 修饰键按下 → 主键 → 依次抬起。
// ⚠️ 与 send_click_at 相同的前置约束：拒绝面 + 越界校验 + 急停/接管复核
// 都在 step.rs 完成之后；键击只发给**当前前台窗口**（目标窗口必须已聚焦）。
// ──────────────────────────────────────────────

/// 解析组合键（如 "ctrl+home"、"ctrl+shift+end"、"alt+f4"）。
/// 返回 (修饰键 VK 列表[按下顺序], 主键 VK, 主键是否扩展键)。纯函数。
pub fn parse_hotkey_combo(combo: &str) -> Result<(Vec<u16>, u16, bool), CuaError> {
    let mut modifiers: Vec<u16> = Vec::new();
    let mut main_key: Option<(u16, bool)> = None;
    let parts: Vec<String> = combo.split('+').map(|s| s.trim().to_lowercase()).collect();
    if parts.is_empty() || parts.iter().any(|p| p.is_empty()) {
        return Err(CuaError::Injection(format!(
            "组合键「{combo}」格式不合法（空段）"
        )));
    }
    for (i, part) in parts.iter().enumerate() {
        let is_last = i + 1 == parts.len();
        match part.as_str() {
            "ctrl" | "control" => {
                if is_last {
                    return Err(CuaError::Injection(format!(
                        "组合键「{combo}」缺少主键（只有修饰键）"
                    )));
                }
                if !modifiers.contains(&VK_CONTROL) {
                    modifiers.push(VK_CONTROL);
                }
            }
            "alt" | "option" => {
                if is_last {
                    return Err(CuaError::Injection(format!(
                        "组合键「{combo}」缺少主键（只有修饰键）"
                    )));
                }
                if !modifiers.contains(&VK_MENU) {
                    modifiers.push(VK_MENU);
                }
            }
            "shift" => {
                if is_last {
                    return Err(CuaError::Injection(format!(
                        "组合键「{combo}」缺少主键（只有修饰键）"
                    )));
                }
                if !modifiers.contains(&VK_SHIFT) {
                    modifiers.push(VK_SHIFT);
                }
            }
            "win" | "meta" | "cmd" => {
                if is_last {
                    return Err(CuaError::Injection(format!(
                        "组合键「{combo}」缺少主键（只有修饰键）"
                    )));
                }
                if !modifiers.contains(&VK_LWIN) {
                    modifiers.push(VK_LWIN);
                }
            }
            other => {
                if !is_last {
                    return Err(CuaError::Injection(format!(
                        "组合键「{combo}」的第 {} 段「{other}」不是合法修饰键（ctrl/alt/shift/win）",
                        i + 1
                    )));
                }
                let vk = key_name_to_vk(other).ok_or_else(|| {
                    CuaError::Injection(format!(
                        "组合键「{combo}」的主键「{other}」不认识（支持 a-z 0-9 f1-f12 home end pgup pgdn enter esc tab backspace delete space up down left right insert）"
                    ))
                })?;
                main_key = Some(vk);
            }
        }
    }
    let (main, main_ext) =
        main_key.ok_or_else(|| CuaError::Injection(format!("组合键「{combo}」缺少主键")))?;
    Ok((modifiers, main, main_ext))
}

/// 键名 → (虚拟键码, 是否扩展键)。纯函数，可测。
/// 扩展键（方向/Home/End/PgUp/PgDn/Ins/Del）注入时必须带
/// KEYEVENTF_EXTENDEDKEY，否则前台应用会当成小键盘键处理（真机风险）。
fn key_name_to_vk(name: &str) -> Option<(u16, bool)> {
    const EXTENDED: bool = true;
    const PLAIN: bool = false;
    Some(match name {
        "home" => (0x24, EXTENDED),
        "end" => (0x23, EXTENDED),
        "pgup" | "pageup" => (0x21, EXTENDED),
        "pgdn" | "pagedown" => (0x22, EXTENDED),
        "enter" | "return" => (0x0D, PLAIN),
        "esc" | "escape" => (0x1B, PLAIN),
        "tab" => (0x09, PLAIN),
        "backspace" => (0x08, PLAIN),
        "delete" | "del" => (0x2E, EXTENDED),
        "space" => (0x20, PLAIN),
        "insert" | "ins" => (0x2D, EXTENDED),
        "up" => (0x26, EXTENDED),
        "down" => (0x28, EXTENDED),
        "left" => (0x25, EXTENDED),
        "right" => (0x27, EXTENDED),
        _ if name.len() == 1 && name.chars().all(|c| c.is_ascii_alphanumeric()) => {
            let c = name.chars().next().unwrap().to_ascii_uppercase();
            // '0'-'9' = 0x30-0x39；'A'-'Z' = 0x41-0x5A
            (c as u16, PLAIN)
        }
        _ if name.len() >= 2 && name.starts_with('f') => {
            let n: u32 = name[1..].parse().ok()?;
            if (1..=24).contains(&n) {
                ((0x6F + n) as u16, PLAIN) // F1=0x70 .. F24=0x87
            } else {
                return None;
            }
        }
        _ => return None,
    })
}

/// 注入组合键（SendInput）：修饰键按下 → 主键 down/up → 修饰键逆序抬起。
/// 急停检查贯穿注入全程（与 send_click_at 同模式）。
pub fn send_hotkey(combo: &str, emergency: &EmergencyStop) -> Result<(), CuaError> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP,
    };
    let (modifiers, main, main_ext) = parse_hotkey_combo(combo)?;
    let mk = |vk: u16, flags: u32| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: windows_sys::Win32::UI::Input::KeyboardAndMouse::INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    // 扩展键（方向/Home 等）必须带 KEYEVENTF_EXTENDEDKEY，否则被当前台应用
    // 当成小键盘键处理（真机上「Ctrl+Home」就白按了）
    let main_flags = if main_ext { KEYEVENTF_EXTENDEDKEY } else { 0 };
    unsafe {
        // 修饰键按下（顺序稳定）
        for &m in &modifiers {
            if emergency.is_triggered() {
                return Err(CuaError::Injection(
                    "急停：组合键注入中止（修饰键按下前）".into(),
                ));
            }
            let inputs = [mk(m, 0)];
            let sent = SendInput(1, inputs.as_ptr(), std::mem::size_of::<INPUT>() as i32);
            if sent != 1 {
                return Err(CuaError::Injection(format!(
                    "SendInput(修饰键 0x{m:X}) 仅发送 {sent}/1——修饰键状态可能不干净，已中止"
                )));
            }
        }
        // 主键 down + up（一个批次内原子发送，避免中间被打断留下卡键）
        if emergency.is_triggered() {
            // 急停：把已按下的修饰键尽力抬起，不留卡键
            let _ = release_modifiers(&modifiers);
            return Err(CuaError::Injection("急停：组合键注入中止（主键前）".into()));
        }
        let mut inputs = [mk(main, main_flags), mk(main, main_flags | KEYEVENTF_KEYUP)];
        let sent = SendInput(2, inputs.as_mut_ptr(), std::mem::size_of::<INPUT>() as i32);
        if sent != 2 {
            let _ = release_modifiers(&modifiers);
            return Err(CuaError::Injection(format!(
                "SendInput(主键 0x{main:X}) 仅发送 {sent}/2——已中止并抬起修饰键"
            )));
        }
        // 修饰键抬起（逆序）
        for &m in modifiers.iter().rev() {
            let inputs = [mk(m, KEYEVENTF_KEYUP)];
            let sent = SendInput(1, inputs.as_ptr(), std::mem::size_of::<INPUT>() as i32);
            if sent != 1 {
                return Err(CuaError::Injection(format!(
                    "修饰键 0x{m:X} 抬起失败（{sent}/1）——键盘状态可能残留，已在尽力恢复"
                )));
            }
        }
        if emergency.is_triggered() {
            return Err(CuaError::Injection(
                "急停：注入后检查触发（键已发出，停止后续动作）".into(),
            ));
        }
        Ok(())
    }
}

/// 尽力恢复修饰键状态（异常路径兜底，避免卡键）。
fn release_modifiers(modifiers: &[u16]) -> Result<(), CuaError> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
    };
    unsafe {
        for &m in modifiers.iter().rev() {
            let inputs = [INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: windows_sys::Win32::UI::Input::KeyboardAndMouse::INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: m,
                        wScan: 0,
                        dwFlags: KEYEVENTF_KEYUP,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            }];
            let _ = SendInput(1, inputs.as_ptr(), std::mem::size_of::<INPUT>() as i32);
        }
        Ok(())
    }
}

/// 前台切换稳定窗口（缺陷 J，realtest4）：SetForegroundWindow 返回成功≠切换
/// 已完成——前台刚切换时，前台/z 序仍在异步收敛，立即
/// 校验会读到**旧前台**而误判失败（整步作废，注入没发生）。
/// 最多 20 次 × 50ms = 1s。
const FG_SETTLE_MAX_POLLS: usize = 20;
const FG_SETTLE_INTERVAL_MS: u64 = 50;

/// 有界轮询直至谓词为真（纯函数，测试注入计数探针；无 sleep——sleep 由调用方节奏控制）。
/// 返回 true = 谓词在预算内变真；false = 超预算（fail-closed 由调用方处理，绝不无限等）。
fn poll_until_true(max_attempts: usize, mut probe: impl FnMut() -> bool) -> bool {
    for _ in 0..max_attempts {
        if probe() {
            return true;
        }
    }
    false
}

/// 把目标窗口带到前台。失败必须报错，不静默降级（设计 §5.1——
/// 静默降级成"往错误窗口发键击"是最危险的失败模式）。
///
/// 缺陷 F（realtest3）加固：真机观察到 SetForegroundWindow「返回成功但前台
/// 未切换」（Windows 前台锁竞态：目标进程尚未取得前台权）。
/// 加固路径：验证失败 → AttachThreadInput 附着到当前前台线程重试一次 →
/// 仍失败则显式报错（绝不静默降级，也绝不假装成功）。
///
/// 缺陷 J（realtest4）：校验不再「一次定生死」——切换是异步的，前台刚切换的
/// 瞬间必然读到旧前台。改为有界轮询（≤1s）等 GetForegroundWindow 稳定到
/// 目标窗口；轮询期间成功即通过。轮空后再走 AttachThreadInput 兜底，仍失败
/// 才报错——既不许无限等，也不许拿旧读数掐死待执行的动作。
pub fn focus_window(hwnd: u64) -> Result<(), CuaError> {
    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, SetForegroundWindow};
    unsafe {
        let h: HWND = hwnd as HWND;
        if SetForegroundWindow(h) == 0 {
            if attach_and_retry_foreground(h) {
                return Ok(());
            }
            return Err(CuaError::Injection(format!(
                "SetForegroundWindow(0x{hwnd:X}) 失败（前台锁？重试后仍未生效）——不降级，请用户手动切换"
            )));
        }
        // 缺陷 J：立即校验会撞上「前台刚切换、z 序未稳」读到旧前台——
        // 有界轮询等切换收敛（中途读到目标即成功），绝不无限等。
        let settled = poll_until_true(FG_SETTLE_MAX_POLLS, || {
            if GetForegroundWindow() as u64 == hwnd {
                true
            } else {
                std::thread::sleep(std::time::Duration::from_millis(FG_SETTLE_INTERVAL_MS));
                false
            }
        });
        if settled {
            return Ok(());
        }
        // 轮空（1s 内前台仍未稳定到目标）——重试一次再判定（缺陷 F 兜底）
        if attach_and_retry_foreground(h) {
            return Ok(());
        }
        return Err(CuaError::Injection(
            "SetForegroundWindow 返回成功但前台窗口未变（前台锁竞态，重试仍未生效）——不降级".into(),
        ));
    }
}

/// 前台锁兜底：AttachThreadInput 附着到当前前台线程后再 SetForegroundWindow。
/// 只做窗口管理调用，不注入合成输入（不影响 GetLastInputInfo / 接管门基线）。
fn attach_and_retry_foreground(h: windows_sys::Win32::Foundation::HWND) -> bool {
    use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId, SetForegroundWindow,
    };
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_null() {
            return false;
        }
        let fg_tid = GetWindowThreadProcessId(fg, std::ptr::null_mut());
        let our_tid = GetCurrentThreadId();
        if fg_tid == 0 || fg_tid == our_tid {
            return false;
        }
        if AttachThreadInput(our_tid, fg_tid, 1) == 0 {
            return false;
        }
        let ok = SetForegroundWindow(h);
        let _ = AttachThreadInput(our_tid, fg_tid, 0); // 立即分离，不长期占用
                                                       // 缺陷 J：attach 后同样不等立即校验——有界轮询等前台稳定
        ok != 0
            && poll_until_true(FG_SETTLE_MAX_POLLS, || {
                if GetForegroundWindow() == h {
                    true
                } else {
                    std::thread::sleep(std::time::Duration::from_millis(FG_SETTLE_INTERVAL_MS));
                    false
                }
            })
    }
}

/// 急停热键（默认 Ctrl+Alt+F12；RegisterHotKey + 专用消息泵线程）。
///
/// 生命周期：start_emergency_hotkey 返回守卫；Drop 时向线程投递 WM_QUIT 并 join，
/// 热键随之注销——"立即中止并释放"。
pub struct EmergencyHotkey {
    thread_id: u32,
    handle: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for EmergencyHotkey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EmergencyHotkey")
            .field("thread_id", &self.thread_id)
            .finish()
    }
}

#[allow(non_snake_case)]
const WM_QUIT: u32 = 0x0012;

/// 热键线程启动结果（缺陷 I：注册失败必须回传真实 Win32 错误码——
/// 旧实现先回 thread_id 再注册，失败被吞成 Ok，真机上急停形同虚设且无日志可查）。
enum HotkeyStart {
    Started(u32),
    /// RegisterHotKey 失败 + GetLastError 错误码
    Failed(u32),
}

/// 启动急停热键线程（生产组合 Ctrl+Alt+F12，id 0xCA01）。
/// `on_trigger`：热键真正触发时的通知回调（发事件/落日志用；消息泵不退出，
/// 急停可重复触发——标志幂等）。
/// 返回 Err = 注册失败（含 Win32 错误码与人话解释）——按可忽略降级
/// （急停标志仍可由外部触发），但调用方必须落日志并向前端暴露「急停不可用」。
pub fn start_emergency_hotkey(
    emergency: Arc<EmergencyStop>,
    hotkey_name: &str,
    on_trigger: impl Fn() + Send + 'static,
) -> Result<EmergencyHotkey, String> {
    // RegisterHotKey/MOD_* 在 KeyboardAndMouse 而非 WindowsAndMessaging（0.59 实测）
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{MOD_ALT, MOD_CONTROL, VK_F12};
    start_hotkey_thread(
        emergency,
        hotkey_name,
        on_trigger,
        MOD_ALT | MOD_CONTROL,
        VK_F12 as u32,
        0xCA01,
    )
}

/// 核心装配（测试可用不同组合键，避免与正在运行的壳层实例冲突）。
fn start_hotkey_thread(
    emergency: Arc<EmergencyStop>,
    hotkey_name: &str,
    on_trigger: impl Fn() + Send + 'static,
    modifiers: u32,
    vk: u32,
    hotkey_id: i32,
) -> Result<EmergencyHotkey, String> {
    let name = hotkey_name.to_string();
    let builder = std::thread::Builder::new().name("cua-emergency-hotkey".into());
    let (tx, rx) = std::sync::mpsc::channel::<HotkeyStart>();
    let handle = builder
        .spawn(move || unsafe {
            use windows_sys::Win32::UI::Input::KeyboardAndMouse::RegisterHotKey;
            use windows_sys::Win32::UI::WindowsAndMessaging::{GetMessageW, MSG, WM_HOTKEY};
            let thread_id = windows_sys::Win32::System::Threading::GetCurrentThreadId();
            let ok = RegisterHotKey(0 as _, hotkey_id, modifiers, vk);
            if ok == 0 {
                // 缺陷 I：真实错误码必须回传（旧实现只 tracing 一下就吞了）
                let code = windows_sys::Win32::Foundation::GetLastError();
                let _ = tx.send(HotkeyStart::Failed(code));
                return;
            }
            if tx.send(HotkeyStart::Started(thread_id)).is_err() {
                // 主线程已放弃（不在了）——直接注销退出
                windows_sys::Win32::UI::Input::KeyboardAndMouse::UnregisterHotKey(
                    0 as _, hotkey_id,
                );
                return;
            }
            let mut msg: MSG = std::mem::zeroed();
            loop {
                let r = GetMessageW(&mut msg, 0 as _, 0, 0);
                if r <= 0 {
                    break; // WM_QUIT 或错误
                }
                if msg.message == WM_HOTKEY {
                    // 不 break：热键持续可用（旧实现触发一次后线程退出、
                    // 注册随消息队列销毁——真机上第二次急停就没了）。
                    // EmergencyStop::trigger 幂等，多按几次无害。
                    emergency.trigger(format!("急停热键触发（{name}）"));
                    on_trigger();
                }
            }
            windows_sys::Win32::UI::Input::KeyboardAndMouse::UnregisterHotKey(0 as _, hotkey_id);
        })
        .map_err(|e| format!("急停热键线程启动失败: {e}"))?;
    match rx.recv() {
        Ok(HotkeyStart::Started(thread_id)) => Ok(EmergencyHotkey {
            thread_id,
            handle: Some(handle),
        }),
        Ok(HotkeyStart::Failed(code)) => {
            let _ = handle.join(); // 失败线程已自行退出，回收句柄
            Err(format!(
                "RegisterHotKey(Ctrl+Alt+F12) 失败：Win32 错误 {code}（{}）",
                explain_hotkey_error(code)
            ))
        }
        Err(_) => {
            let _ = handle.join();
            Err("急停热键线程未回报启动结果（线程启动即失败）".into())
        }
    }
}

/// Win32 错误码 → 人话解释（急停热键）。
fn explain_hotkey_error(code: u32) -> &'static str {
    match code {
        1409 => {
            "ERROR_HOTKEY_ALREADY_REGISTERED：组合键已被其他程序或残留的应用实例占用\
                 （真机复现要点：dev 反复重启时旧实例未退干净就会这样）"
        }
        1410 => "ERROR_HOTKEY_NOT_REGISTERED",
        _ => "未知错误——请用「急停可用性探针」复现并记录错误码",
    }
}

impl Drop for EmergencyHotkey {
    fn drop(&mut self) {
        unsafe {
            // 投递 WM_QUIT 让消息泵退出 → 线程内注销热键 → join 释放
            if windows_sys::Win32::UI::WindowsAndMessaging::PostThreadMessageW(
                self.thread_id,
                WM_QUIT,
                0,
                0,
            ) == 0
            {
                tracing::warn!(target: "AI_Cua", "急停热键线程 WM_QUIT 投递失败（线程可能已退出）");
            }
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// 急停可用性探针（缺陷 I：真机报告旁证 Ctrl+Alt+F12 实际未注册成功）。
/// 尝试注册生产组合键并立即注销——返回 Ok(()) = 组合键当前空闲可注册；
/// Err = 被占用（附错误码）。壳层启动与设置面可用它做健康检查。
pub fn probe_emergency_hotkey_free() -> Result<(), String> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, VK_F12,
    };
    unsafe {
        let ok = RegisterHotKey(0 as _, 0xCA01, MOD_ALT | MOD_CONTROL, VK_F12 as u32);
        if ok == 0 {
            let code = windows_sys::Win32::Foundation::GetLastError();
            return Err(format!(
                "Ctrl+Alt+F12 当前不可注册：Win32 错误 {code}（{}）",
                explain_hotkey_error(code)
            ));
        }
        UnregisterHotKey(0 as _, 0xCA01);
        Ok(())
    }
}

impl EmergencyHotkey {
    /// 仅供测试：消息泵线程 id（PostThreadMessageW 注入 WM_HOTKEY 验证泵回路）。
    #[cfg(test)]
    pub(crate) fn test_thread_id(&self) -> u32 {
        self.thread_id
    }
}

/// 窗口矩形（GetWindowRect 包装；越界校验与全屏判定共用）。
pub fn window_rect(hwnd: u64) -> Result<Rect, CuaError> {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowRect;
    unsafe {
        let mut rc: RECT = std::mem::zeroed();
        if GetWindowRect(hwnd as *mut core::ffi::c_void, &mut rc) == 0 {
            return Err(CuaError::Uia(format!("GetWindowRect(0x{hwnd:X}) 失败")));
        }
        Ok(Rect {
            left: rc.left,
            top: rc.top,
            right: rc.right,
            bottom: rc.bottom,
        })
    }
}

/// 全屏判定：窗口矩形覆盖其所在监视器（纯函数部分抽出便于测试）。
pub fn is_fullscreen_rect(win: &Rect, monitor: &Rect) -> bool {
    win.left <= monitor.left
        && win.top <= monitor.top
        && win.right >= monitor.right
        && win.bottom >= monitor.bottom
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_maps_origin_to_zero() {
        // 虚拟桌面 (0,0,1920,1080)：左上角 → (0,0)
        assert_eq!(normalize_to_virtual_desktop(0, 0, 0, 0, 1920, 1080), (0, 0));
    }

    #[test]
    fn normalize_maps_center_and_far_side() {
        // 右下角 → (65535, 65535)
        assert_eq!(
            normalize_to_virtual_desktop(1920, 1080, 0, 0, 1920, 1080),
            (65535, 65535)
        );
        // 中心 → 约 (32767, 32767)
        let (x, y) = normalize_to_virtual_desktop(960, 540, 0, 0, 1920, 1080);
        assert!((x - 32767).abs() < 2 && (y - 32767).abs() < 2, "({x},{y})");
    }

    #[test]
    fn normalize_handles_negative_origin_multi_monitor() {
        // 副屏在左侧：虚拟屏幕 (-1920,0,3840,1080)，主屏原点 (0,0) → 中心
        let (x, _) = normalize_to_virtual_desktop(0, 0, -1920, 0, 3840, 1080);
        assert!((x - 32767).abs() < 2, "多屏负原点归一化 {x}");
    }

    #[test]
    fn normalize_clamps_out_of_range() {
        let (x, y) = normalize_to_virtual_desktop(99999, 99999, 0, 0, 1920, 1080);
        assert_eq!((x, y), (65535, 65535));
        let (x, y) = normalize_to_virtual_desktop(-500, -500, 0, 0, 1920, 1080);
        assert_eq!((x, y), (0, 0));
    }

    #[test]
    fn normalize_zero_size_degenerate() {
        assert_eq!(normalize_to_virtual_desktop(100, 100, 0, 0, 0, 0), (0, 0));
    }

    #[test]
    fn fullscreen_detection() {
        let monitor = Rect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let full = Rect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let partial = Rect {
            left: 0,
            top: 0,
            right: 800,
            bottom: 600,
        };
        assert!(is_fullscreen_rect(&full, &monitor));
        assert!(!is_fullscreen_rect(&partial, &monitor));
    }

    // ── 缺陷 I：急停热键真机探针（RegisterHotKey 真注册、真错误码回传、消息泵真回路） ──
    // 测试组合键刻意避开生产 Ctrl+Alt+F12（壳层实例可能正在运行并占用它）——
    // 生产组合键的可用性由 probe_emergency_hotkey_free 单独验证。

    /// 真实注册成功 + 消息泵真的能收到 WM_HOTKEY → 急停标志置位 + 回调触发。
    /// 这是「急停到底能不能用」的端到端最小闭环（不碰真实键鼠：用
    /// PostThreadMessageW 直接投递 WM_HOTKEY 等价模拟系统投递）。
    #[test]
    fn hotkey_registers_and_message_loop_latches_stop() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{MOD_ALT, MOD_CONTROL, VK_F11};
        let stop = EmergencyStop::shared();
        let fired = std::sync::Arc::new(AtomicUsize::new(0));
        let fired2 = fired.clone();
        let hk = start_hotkey_thread(
            stop.clone(),
            "测试急停(Ctrl+Alt+F11)",
            move || {
                fired2.fetch_add(1, Ordering::SeqCst);
            },
            MOD_ALT | MOD_CONTROL,
            VK_F11 as u32,
            0x7E11,
        )
        .expect("注册测试热键失败（Ctrl+Alt+F11 被谁占了？本机环境异常）");
        unsafe {
            // 等价于系统投递热键消息（RegisterHotKey(hwnd=NULL) 走线程队列）
            let ok = windows_sys::Win32::UI::WindowsAndMessaging::PostThreadMessageW(
                hk.test_thread_id(),
                windows_sys::Win32::UI::WindowsAndMessaging::WM_HOTKEY,
                0,
                0,
            );
            assert_ne!(ok, 0, "PostThreadMessageW(WM_HOTKEY) 失败");
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while fired.load(Ordering::SeqCst) == 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "2s 内消息泵未消费 WM_HOTKEY——急停回路断了"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(stop.is_triggered(), "热键触发后急停标志必须置位");
        assert!(
            stop.reason().unwrap_or_default().contains("测试急停"),
            "触发原因要带审计信息"
        );
        drop(hk); // Drop：投 WM_QUIT → 泵退出 → 注销热键 → join
    }

    /// 注册失败必须把 Win32 错误码带回来（缺陷 I 的核心：旧实现吞错误返回 Ok）。
    /// 方法：先在测试线程占住同款组合键，再启动热键线程 → 必须收到
    /// ERROR_HOTKEY_ALREADY_REGISTERED(1409)。
    #[test]
    fn hotkey_occupied_returns_error_with_win32_code() {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
            RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, VK_F10,
        };
        const OCCUPIED_ID: i32 = 0x7E10;
        unsafe {
            let ok = RegisterHotKey(0 as _, OCCUPIED_ID, MOD_ALT | MOD_CONTROL, VK_F10 as u32);
            assert_ne!(ok, 0, "预占组合键失败——测试前提不成立");
        }
        let stop = EmergencyStop::shared();
        let err = start_hotkey_thread(
            stop,
            "被占用测试",
            || unreachable!("占用失败路径不应触发回调"),
            MOD_ALT | MOD_CONTROL,
            VK_F10 as u32,
            0x7E99,
        )
        .expect_err("组合键被占用时必须返回 Err（旧实现会错误地返回 Ok）");
        assert!(
            err.contains("1409"),
            "错误信息必须带真实 Win32 错误码 1409: {err}"
        );
        unsafe {
            UnregisterHotKey(0 as _, OCCUPIED_ID);
        }
    }

    // ── 缺陷 E（realtest3）：组合键解析（纯函数；执行器实现的前置） ──

    #[test]
    fn hotkey_combo_parses_modifiers_and_main_key() {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_CONTROL, VK_MENU};
        // 真机场景：Ctrl+Home（把光标移到行首）
        let (mods, main, ext) = parse_hotkey_combo("ctrl+home").unwrap();
        assert_eq!(mods, vec![VK_CONTROL]);
        assert_eq!(main, 0x24, "VK_HOME");
        assert!(ext, "Home 是扩展键，必须带 KEYEVENTF_EXTENDEDKEY");
        // 大小写与空白无关
        let (m2, k2, _) = parse_hotkey_combo(" Ctrl + Home ").unwrap();
        assert_eq!(m2, mods);
        assert_eq!(k2, main);
        // 多修饰键
        let (m3, k3, _) = parse_hotkey_combo("ctrl+shift+end").unwrap();
        assert_eq!(m3, vec![VK_CONTROL, VK_SHIFT]);
        assert_eq!(k3, 0x23, "VK_END");
        // alt+f4
        let (m4, k4, e4) = parse_hotkey_combo("alt+f4").unwrap();
        assert_eq!(m4, vec![VK_MENU]);
        assert_eq!(k4, 0x73, "VK_F4");
        assert!(!e4, "F4 不是扩展键");
        // 单字符与数字键
        let (_, ka, _) = parse_hotkey_combo("ctrl+a").unwrap();
        assert_eq!(ka, 0x41);
        let (_, k9, _) = parse_hotkey_combo("ctrl+9").unwrap();
        assert_eq!(k9, 0x39);
    }

    #[test]
    fn hotkey_combo_rejects_garbage_and_modifier_only() {
        // 只有修饰键没有主键 → 拒绝（不能瞎发单个 Ctrl）
        assert!(parse_hotkey_combo("ctrl").is_err());
        assert!(parse_hotkey_combo("ctrl+shift").is_err());
        // 主键位置出现修饰键名 → 拒绝
        assert!(parse_hotkey_combo("ctrl+ctrl").is_err());
        // 不认识的键 → 拒绝（不猜测）
        let err = parse_hotkey_combo("ctrl+nomatch").unwrap_err();
        assert!(
            format!("{err:?}").contains("不认识"),
            "未知主键要显式拒绝: {err:?}"
        );
        // 空段 / 空串
        assert!(parse_hotkey_combo("").is_err());
        assert!(parse_hotkey_combo("ctrl++a").is_err());
        assert!(parse_hotkey_combo("+a").is_err());
        // f25 越界
        assert!(parse_hotkey_combo("ctrl+f25").is_err());
        // 修饰键重复写 → 去重不报错（ctrl+ctrl 已在上面按位置规则拒绝，这里测别名重复）
        let (mods, _, _) = parse_hotkey_combo("ctrl+control+a").unwrap();
        assert_eq!(mods.len(), 1, "ctrl/control 别名去重");
    }

    // ── 缺陷 J（realtest4）：前台锁校验竞态 ──────────────────────────────
    // 真机：SetForegroundWindow 实际生效（截图证实记事本在前台），但前台刚切换、
    // z 序未稳的瞬间立即校验读到旧前台 → 判定「前台窗口未变」→ 整步作废。
    // 「看似执行了、什么都没发生」。修法：有界轮询等前台稳定（fail-closed 有超时）。

    /// 复现真机场景：前几次探测读到**旧前台**（前台刚切换、切换未收敛），
    /// 稍后稳定到目标窗口——轮询必须等到稳定而不是一次定生死。
    #[test]
    fn fg_settle_polls_survive_stale_foreground_read() {
        let mut reads = 0;
        let settled = poll_until_true(FG_SETTLE_MAX_POLLS, || {
            reads += 1;
            // 前台刚切换：前 5 次读到的还是宿主窗口（旧前台），第 6 次才稳定
            reads >= 6
        });
        assert!(settled, "轮询必须容忍前几次的旧读数并等到稳定");
        assert_eq!(reads, 6, "稳定即停，不多探");
    }

    /// 超时语义：一直读不到稳定 → 有界失败（绝不无限等，fail-closed 交给上层）。
    #[test]
    fn fg_settle_poll_times_out_bounded() {
        let mut reads = 0;
        let settled = poll_until_true(FG_SETTLE_MAX_POLLS, || {
            reads += 1;
            false
        });
        assert!(!settled, "永不稳定必须返回 false");
        assert_eq!(
            reads, FG_SETTLE_MAX_POLLS,
            "探测次数必须有界（= {FG_SETTLE_MAX_POLLS}）"
        );
    }

    /// 第一次就读到稳定（常见路径——无竞态时零额外等待）。
    #[test]
    fn fg_settle_poll_immediate_hit_has_zero_latency() {
        let mut reads = 0;
        let settled = poll_until_true(FG_SETTLE_MAX_POLLS, || {
            reads += 1;
            true
        });
        assert!(settled);
        assert_eq!(reads, 1, "无竞态时一次探测即通过，不引入额外延迟");
    }

    /// 急停触发时组合键注入必须立刻中止（首个修饰键按下前就返回错误，
    /// 不碰真实键盘）——Hotkey 执行器的安全底线，不需要真机键鼠即可验证。
    #[test]
    fn hotkey_injection_aborts_on_emergency() {
        let stop = EmergencyStop::shared();
        stop.trigger("测试：注入前急停");
        let err = send_hotkey("ctrl+home", &stop).expect_err("急停已触发，注入必须中止");
        assert!(
            format!("{err:?}").contains("急停"),
            "错误要说明是急停中止: {err:?}"
        );
        // 合法组合键 + 急停 → 同样中止（解析成功也不注入）
        let err2 = send_hotkey("alt+f4", &stop).expect_err("急停状态下任何组合键都不得注入");
        assert!(format!("{err2:?}").contains("急停"));
    }

    /// 前台切换真机最小探针（受控：只开一个记事本 + 测试自建窗口；不碰
    /// 其他窗口、不注入任何键鼠输入——纯窗口管理调用）。
    /// 验证 focus_window 从后台进程把探针窗口夺到前台，
    /// 并检查通用窗口 z 序调用。
    /// #[ignore]：会开真实记事本窗口，按需显式执行。
    #[test]
    #[ignore = "真实窗口探针（开/关一个记事本）：cargo test -p yeli-core --lib foreground_surface_probe -- --ignored --nocapture"]
    fn foreground_surface_probe_with_notepad() {
        use windows_sys::Win32::Foundation::{HWND, LPARAM, RECT};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, EnumWindows, GetForegroundWindow,
            GetWindowLongPtrW, GetWindowThreadProcessId, IsWindowVisible, RegisterClassExW,
            SetWindowPos, CS_HREDRAW, CS_VREDRAW, GWL_EXSTYLE, HWND_TOPMOST, SWP_NOACTIVATE,
            SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, WNDCLASSEXW, WS_EX_TOPMOST,
            WS_OVERLAPPEDWINDOW, WS_VISIBLE,
        };
        // EnumWindows 回调上下文：捕获闭包不能转成 fn 指针，pid 经 LPARAM 传栈结构。
        struct FindCtx {
            pid: u32,
            found: isize,
        }
        unsafe extern "system" fn find_notepad_cb(hwnd: HWND, lparam: LPARAM) -> i32 {
            let ctx = unsafe { &mut *(lparam as *mut FindCtx) };
            let mut win_pid: u32 = 0;
            unsafe { GetWindowThreadProcessId(hwnd, &mut win_pid) };
            if win_pid == ctx.pid && unsafe { IsWindowVisible(hwnd) } != 0 {
                ctx.found = hwnd as isize;
                return 0; // 停止枚举
            }
            1
        }
        unsafe {
            // ① 启动记事本（受控目标窗口；GUI 子系统进程，spawn 后自行开窗拿前台）
            let mut child = std::process::Command::new("notepad.exe")
                .spawn()
                .expect("记事本启动失败");
            let pid = child.id();
            let mut notepad_hwnd: isize = 0;
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while notepad_hwnd == 0 && std::time::Instant::now() < deadline {
                let mut ctx = FindCtx { pid, found: 0 };
                // 生命周期：EnumWindows 同步返回，栈上 ctx 在调用期间始终有效
                EnumWindows(Some(find_notepad_cb), &mut ctx as *mut FindCtx as LPARAM);
                notepad_hwnd = ctx.found;
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            assert_ne!(notepad_hwnd, 0, "5s 内没找到记事本窗口");
            let notepad = notepad_hwnd as HWND;

            // ② 建探针窗口
            let class_name: Vec<u16> = "cua_probe_wnd\0".encode_utf16().collect();
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(DefWindowProcW),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(
                    std::ptr::null(),
                ),
                hIcon: std::ptr::null_mut(),
                hCursor: std::ptr::null_mut(),
                hbrBackground: std::ptr::null_mut(),
                lpszMenuName: std::ptr::null(),
                lpszClassName: class_name.as_ptr(),
                hIconSm: std::ptr::null_mut(),
            };
            let atom = RegisterClassExW(&wc);
            assert_ne!(atom, 0, "探针窗口类注册失败");
            let title: Vec<u16> = "CUA窗口前台与层级探针\0".encode_utf16().collect();
            let own = CreateWindowExW(
                0,
                class_name.as_ptr(),
                title.as_ptr(),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                40,
                40,
                240,
                120,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                wc.hInstance,
                std::ptr::null(),
            );
            assert!(!own.is_null(), "探针窗口创建失败");

            let cleanup = |child: &mut std::process::Child| {
                let _ = SetWindowPos(
                    own,
                    windows_sys::Win32::UI::WindowsAndMessaging::HWND_NOTOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
                let _ = DestroyWindow(own);
                let _ = windows_sys::Win32::UI::WindowsAndMessaging::UnregisterClassW(
                    class_name.as_ptr(),
                    wc.hInstance,
                );
                let _ = child.kill();
                let _ = child.wait();
            };

            // 先把记事本弄成前台（新进程通常自动获得；拿不到就用同一条兜底路径）
            let mut fg_ok = GetForegroundWindow() == notepad;
            let mut tries = 0;
            while !fg_ok && tries < 10 {
                fg_ok = focus_window(notepad_hwnd as u64).is_ok();
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            // ③ 核心断言 1（缺陷 F）：后台进程的探针窗口夺到前台 + 输入焦点
            let focused = focus_window(own as u64).is_ok();
            println!(
                "[cua-probe] focus_window(探针窗口) = {focused}；前台匹配 = {}",
                GetForegroundWindow() == own
            );
            assert!(
                focused && GetForegroundWindow() == own,
                "探针窗口必须夺到前台与输入焦点"
            );

            // ④ 通用 z 序断言：TOPMOST 后探针窗口在记事本之上
            SetWindowPos(
                own,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let ex = GetWindowLongPtrW(own, GWL_EXSTYLE) as i32;
            assert_ne!(ex & WS_EX_TOPMOST as i32, 0, "置顶标记未生效");
            // 探针窗口现在盖在记事本之上
            let mut r_probe = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            let mut r_notepad = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            let _ = windows_sys::Win32::UI::WindowsAndMessaging::GetWindowRect(own, &mut r_probe);
            let _ =
                windows_sys::Win32::UI::WindowsAndMessaging::GetWindowRect(notepad, &mut r_notepad);
            println!(
                "[cua-probe] 探针窗口 rect=({},{})-({},{}) 记事本 rect=({},{})-({},{}) 前台={}",
                r_probe.left,
                r_probe.top,
                r_probe.right,
                r_probe.bottom,
                r_notepad.left,
                r_notepad.top,
                r_notepad.right,
                r_notepad.bottom,
                GetForegroundWindow() == own
            );

            cleanup(&mut child);
        }
    }

    /// 生产组合键可用性探针：无论成败都必须给出确定结果（不 panic）。
    /// Ok = 当前可注册；Err(1409) = 被占用（通常意味着有壳层实例正在运行——
    /// 探针本身照常工作）。其他错误码打印出来供人工排查。
    #[test]
    fn emergency_hotkey_probe_gives_definite_answer() {
        match probe_emergency_hotkey_free() {
            Ok(()) => { /* 生产组合键空闲：急停可以注册 */ }
            Err(e) => {
                assert!(e.contains("Win32 错误"), "探针错误必须带错误码: {e}");
                // 1409 = 有实例占用（探针工作正常）；其他码 = 需要人工排查
                eprintln!("[cua-probe] 生产组合键 Ctrl+Alt+F12 当前不可注册: {e}");
            }
        }
    }
}
