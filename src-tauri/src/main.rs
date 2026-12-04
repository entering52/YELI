// 隐藏 Windows 下的控制台黑框
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
// 见 lib.rs：压掉 link.exe"正在创建库"信息性 stdout 的 linker_messages 告警
#![allow(linker_messages)]

// R2.1.1: main.rs 仅作二进制入口，应用装配与启动逻辑集中在 yeli_lib::run()
fn main() {
    yeli_lib::run();
}
