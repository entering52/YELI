// 沙箱 B（CUA Phase 0，设计文档 §10）—— 验证前台锁时序
//（批准弹窗 → SetForegroundWindow 是否成功；失败不静默降级）
//
// ⚠️ 需要真实桌面会话 + 先手动打开记事本。默认**只打印观察信息不执行任何动作**；
// 必须显式传 `--i-consent` 才会真正尝试激活记事本窗口（激活失败会打印原因——
// 这正是要验证的前台锁行为）。无人值守时段禁止带 consent 运行。
//
// Phase 0 结束后可删除（设计文档注明沙箱为临时产物）。

use yeli_core::embodiment::gui::action;

fn main() {
    let consent = std::env::args().any(|a| a == "--i-consent");

    // ① 观察面（只读，任何环境安全）：当前前台窗口标题
    unsafe {
        let fg = windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow();
        if fg.is_null() {
            println!("当前前台窗口：<无>");
        } else {
            let mut buf = [0u16; 256];
            let n = windows_sys::Win32::UI::WindowsAndMessaging::GetWindowTextW(
                fg,
                buf.as_mut_ptr(),
                buf.len() as i32,
            );
            let title = String::from_utf16_lossy(&buf[..n.max(0) as usize]);
            println!("当前前台窗口：{title:?}");
        }
    }

    // ② 定位记事本（FindWindowW 按窗口类；只读查询）
    let notepad: windows_sys::Win32::Foundation::HWND = unsafe {
        let class: Vec<u16> = "Notepad".encode_utf16().chain(std::iter::once(0)).collect();
        windows_sys::Win32::UI::WindowsAndMessaging::FindWindowW(class.as_ptr(), std::ptr::null())
    };
    if notepad.is_null() {
        println!("未找到记事本窗口（类 Notepad）——请先打开记事本再运行本沙箱");
        return;
    }
    println!("找到记事本窗口：0x{:X}", notepad as usize);

    // ③ 前台锁验证（consent 门）
    if !consent {
        println!(
            "未收到 --i-consent：跳过 SetForegroundWindow 实验（无人值守时段请勿带 consent 运行）。\n\
             要验证前台锁时序，请在有人值守时执行：cargo run -p yeli-core --bin cua_focus_sandbox -- --i-consent"
        );
        return;
    }
    match action::focus_window(notepad as u64) {
        Ok(()) => println!("SetForegroundWindow 成功且前台已切换到记事本（无前台锁阻碍）"),
        Err(e) => println!("SetForegroundWindow 失败（前台锁生效中——这正是要观察的行为）：{e}"),
    }
}
