// CUA 生产装配（Phase 1）——把真实通道组装成 CuaRuntimeDeps：
//   感知：WindowsUiProvider（IUIAutomation 主路，设计 §4）
//   执行：WindowsActionExecutor（Pattern 主路 / SendInput 兜底，急停前后双检查）
//   授权：ConfigAuthorizationProbe（embodiment.gui.enabled 每周期重读——默认开启，显式关闭/可撤销）
//   策略：policy_from_config（仅保留用户 blocked_apps；动作预算默认 200）
//   决策器：LlmStepDecider（Phase 1 第二批接入）——非流式 LLM 产出下一步动作；
//           连续失败守卫先于模型调用（两次失败 → Takeover，不无限重试）。
//           决策只产出"意图"：动作仍须过安全桌面/用户黑名单/物理抢权/急停。
// 电脑控制不弹确认窗：默认开启，保留物理键鼠抢回与 Ctrl+Alt+F12 急停。
// 假实现（Fake*/Scripted*）仍留在 step::tests，供单测复用（设计 §10 测试范式）。

use super::decider::LlmStepDecider;
use super::goal_hook::{policy_from_config, ConfigAuthorizationProbe};
use super::provider::CuaRuntimeDeps;
use super::step::EmergencyStop;
use super::uia::{WinIdleProbe, WindowsActionExecutor, WindowsUiProvider};
use std::sync::Arc;

/// 生产依赖束（真实 Windows 通道 + LLM 决策器）。
/// emergency 与驱动器共享（回合被抢占/取消时触发；热键急停在注册计划时另接）。
pub fn production_deps<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    emergency: &Arc<EmergencyStop>,
    step_context: &str,
) -> CuaRuntimeDeps {
    CuaRuntimeDeps {
        provider: Box::new(WindowsUiProvider),
        decider: Box::new(LlmStepDecider::new(app, step_context.to_string())),
        executor: Box::new(WindowsActionExecutor {
            emergency: emergency.clone(),
        }),
        idle: Box::new(WinIdleProbe),
        auth: Box::new(ConfigAuthorizationProbe { app: app.clone() }),
        policy: policy_from_config(app),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 生产装配在 Mock 运行时上可构造且各通道齐备（COM/UIA 构造是惰性的，
    /// 构造本身不碰 Win32 注入面——真正动手要等 decide/execute 被调用）。
    /// 决策器装配断言：LlmStepDecider 就位（Phase 1 第二批起）。
    #[tokio::test(flavor = "multi_thread")]
    async fn production_deps_assemble_on_mock_app() {
        let app = tauri::test::mock_app();
        let handle: tauri::AppHandle<tauri::test::MockRuntime> = app.handle().clone();
        let emergency = EmergencyStop::shared();
        let deps = production_deps(&handle, &emergency, "测试步骤");
        // 决策器装配断言（行为级）：Mock app 无 ConfigManager → provider 解析失败
        // → LLM 决策器 GiveUp（含"决策器 LLM 调用失败"）。占位决策器（已退役）
        // 的行为是 Takeover——两者可区分，退回占位会被本断言当场抓住。
        let tree = crate::embodiment::gui::model::UiTree {
            window_title: "记事本".into(),
            process_name: "notepad.exe".into(),
            hwnd: 1,
            pid: 2,
            is_fullscreen: false,
            window_rect: crate::embodiment::gui::model::Rect::default(),
            secure_desktop: false,
            truncated: false,
            total_nodes: 0,
            nodes: vec![],
            generated_at: std::time::Instant::now(),
        };
        match deps.decider.decide(&tree, &[]) {
            super::super::provider::Decision::GiveUp { reason } => assert!(
                reason.contains("决策器 LLM 调用失败"),
                "应是 LLM 决策器的 provider 缺失失败，实际 {reason}"
            ),
            other => panic!("无 provider 的 mock 上 LLM 决策器只许 GiveUp，得到 {other:?}"),
        }
        // 授权探测：Mock app 无 ConfigManager → fail-closed 拒绝
        assert!(!deps.auth.is_authorized(), "无配置管理器时必须未授权");
    }
}
