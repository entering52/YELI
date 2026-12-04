// 沙箱 A（CUA Phase 0，设计文档 §10）—— 验证 UIA COM 主路可用性
//
// 历史结论（设计 §1.4 / §11 风险 #1）：windows-sys 0.59 的 Win32_UI_Accessibility
// 只导出 oleacc/MSAA 的 C 函数与 UIA 常量，IUIAutomation COM 接口定义数 = 0
// （编译期事实：本文件若尝试 `use windows_sys::...::IUIAutomation` 直接编译失败），
// 控件树主路必须走 windows crate。
//
// 本测试做运行时验证：CoInitializeEx + CoCreateInstance(CUIAutomation) 在本机
// 可用（纯 COM 实例化，不触碰任何窗口，无人值守时段可安全运行）。
// Phase 0 结束后可删除（设计文档注明沙箱为临时产物）。

#![cfg(windows)]

use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::Accessibility::{CUIAutomation, IUIAutomation};

#[test]
fn uia_com_master_path_available() {
    unsafe {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        assert!(hr.is_ok(), "CoInitializeEx 失败: {hr}");
        // 注意作用域：所有 COM 接口必须在 CoUninitialize **之前** Drop，
        // 否则 Release 落在已注销的 COM 单元上 → 退出时 STATUS_ACCESS_VIOLATION
        //（实测踩过：沙箱进程 0xC0000005）。
        {
            let automation: IUIAutomation =
                CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
                    .expect("CoCreateInstance(CUIAutomation) 失败——UIA 主路在本机不可用");
            // 实例可用性冒烟：创建 TrueCondition（不碰任何窗口）
            let cond = automation
                .CreateTrueCondition()
                .expect("CreateTrueCondition 失败");
            drop(cond);
            drop(automation);
        }
        CoUninitialize();
        println!("UIA COM 主路可用：CoCreateInstance(CUIAutomation) + CreateTrueCondition 均成功");
        println!("（旁证：windows-sys 0.59 无 IUIAutomation 接口定义，主路必须走 windows crate）");
    }
}
