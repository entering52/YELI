// CUA 安全纯函数层 — 拒绝面 / 动作预算 / 接管门（零 Win32 依赖，CI 可跑）
//
// 权限放开后的拒绝面（2026-12-14）：
// - 仅保留 Windows 物理层不可注入的安全桌面判定（UAC/锁屏，防死循环重试）
//   与用户显式配置的 `embodiment.gui.blocked_apps`；
// - 白名单、内置拒绝进程、全屏、密码框拦截均不再存在；
// - 保留物理键鼠抢权（`takeover_idle_threshold_secs`）与 `EmergencyStop`（Ctrl+Alt+F12）。

use super::model::{GuiAction, RefusalReason, UiTree};
use super::refs::ElementBinding;

/// 安全策略（从配置装配；全部字段有保守默认值）。
#[derive(Clone, Debug)]
pub struct GuiPolicy {
    /// 用户显式黑名单（默认空；命中即拒）
    pub blocked_apps: Vec<String>,
    /// ref 有效期（秒），默认 120（设计 §4.2）
    pub ref_ttl_secs: u64,
    /// 单任务动作数上限，默认 200（仅防死循环，不再于 20 步掐断复杂任务）
    pub max_actions_per_task: usize,
    /// 接管门阈值：用户输入空闲 < 该秒数 = 用户正在操作 → 挂起（设计 §7.1 门 3）
    pub takeover_idle_threshold_secs: f64,
}

impl Default for GuiPolicy {
    fn default() -> Self {
        Self {
            blocked_apps: Vec::new(),
            ref_ttl_secs: 120,
            max_actions_per_task: 200,
            takeover_idle_threshold_secs: 0.3,
        }
    }
}

fn norm(s: &str) -> String {
    s.trim().to_ascii_lowercase()
}

fn contains_ignore_case(list: &[String], process: &str) -> bool {
    let p = norm(process);
    list.iter().any(|x| norm(x) == p)
}

/// 目标级拒绝面判定（取树之后、任何动作之前）：
/// 仅保留安全桌面（物理层不可注入）与用户显式 `blocked_apps`。
pub fn evaluate_target(tree: &UiTree, policy: &GuiPolicy) -> Result<(), RefusalReason> {
    if tree.secure_desktop {
        return Err(RefusalReason::SecureDesktop);
    }
    if contains_ignore_case(&policy.blocked_apps, &tree.process_name) {
        return Err(RefusalReason::UserBlocked {
            process: tree.process_name.clone(),
        });
    }
    Ok(())
}

/// 动作级判定（目标级通过后）：权限全面放开，不再拦截密码框，直接放行。
pub fn evaluate_action(
    _tree: &UiTree,
    _action: &GuiAction,
    _binding: Option<&ElementBinding>,
) -> Result<(), RefusalReason> {
    Ok(())
}

/// 坐标越界校验（坐标兜底路径专用）：点击落点必须在
/// 控件包围盒 ∪ 窗口客户区矩形内（设计 §5.2 规则 4：防模型幻觉坐标）。
pub fn validate_coordinate(
    x: i32,
    y: i32,
    binding: &ElementBinding,
    window_rect: &super::model::Rect,
) -> Result<(), RefusalReason> {
    if binding.rect.union_contains(window_rect, x, y) {
        Ok(())
    } else {
        Err(RefusalReason::CoordinateOutOfBounds { x, y })
    }
}

/// 动作预算（硬性生效：超限即停，设计 §6.2）。
#[derive(Clone, Debug)]
pub struct ActionBudget {
    pub max_actions: usize,
    pub used: usize,
}

impl ActionBudget {
    pub fn new(max_actions: usize) -> Self {
        Self {
            max_actions,
            used: 0,
        }
    }

    pub fn remaining(&self) -> usize {
        self.max_actions.saturating_sub(self.used)
    }

    /// 消费一次动作额度；超限返回 false（调用方必须停手）。
    pub fn try_consume(&mut self) -> bool {
        if self.used >= self.max_actions {
            return false;
        }
        self.used += 1;
        true
    }
}

/// 接管判定：用户输入空闲小于阈值 = 用户正在操作，注入前必须独立判定。
pub fn takeover_triggered(idle_secs: f64, policy: &GuiPolicy) -> bool {
    idle_secs < policy.takeover_idle_threshold_secs
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::embodiment::gui::model::{GuiAction, GuiActionKind, Rect, UiNode, UiTree};
    use std::time::Instant;

    fn tree(process: &str, password: bool, fullscreen: bool) -> UiTree {
        UiTree {
            window_title: "测试窗口".into(),
            process_name: process.into(),
            hwnd: 1,
            pid: 100,
            is_fullscreen: fullscreen,
            window_rect: Rect {
                left: 0,
                top: 0,
                right: 800,
                bottom: 600,
            },
            secure_desktop: false,
            nodes: vec![UiNode {
                ref_id: "e1".into(),
                role: "Edit".into(),
                name: "密码".into(),
                is_password: password,
                enabled: true,
                focused: false,
                rect: Rect {
                    left: 0,
                    top: 0,
                    right: 50,
                    bottom: 20,
                },
            }],
            truncated: false,
            total_nodes: 1,
            generated_at: Instant::now(),
        }
    }

    fn binding(password: bool) -> ElementBinding {
        ElementBinding {
            ref_id: "e1".into(),
            hwnd: 1,
            pid: 100,
            born_at: Instant::now(),
            rect: Rect {
                left: 0,
                top: 0,
                right: 50,
                bottom: 20,
            },
            role: "Edit".into(),
            name: "密码".into(),
            is_password: password,
        }
    }

    fn click_action() -> GuiAction {
        GuiAction {
            kind: GuiActionKind::Click,
            ref_id: Some("e1".into()),
            payload: None,
            replace_all: false,
        }
    }

    #[test]
    fn default_policy_allows_targets_without_whitelist() {
        let p = GuiPolicy::default();
        for t in [
            tree("notepad.exe", false, false),
            tree("systemsettings.exe", false, true),
            tree("keepassxc.exe", false, false),
            tree("game.exe", false, true),
        ] {
            assert!(
                evaluate_target(&t, &p).is_ok(),
                "{} 应默认放行",
                t.process_name
            );
        }
        assert_eq!(p.max_actions_per_task, 200, "动作预算放宽到 200");
    }

    #[test]
    fn secure_desktop_refused() {
        let p = GuiPolicy::default();
        let mut t = tree("consent.exe", false, false);
        t.secure_desktop = true;
        assert!(matches!(
            evaluate_target(&t, &p).unwrap_err(),
            RefusalReason::SecureDesktop
        ));
    }

    #[test]
    fn user_blocked_list_refuses() {
        let mut p = GuiPolicy::default();
        p.blocked_apps = vec!["MyApp.exe".into()];
        let e = evaluate_target(&tree("myapp.exe", false, false), &p).unwrap_err();
        assert!(matches!(e, RefusalReason::UserBlocked { .. }));
    }

    #[test]
    fn password_binding_is_allowed() {
        let t = tree("notepad.exe", false, false);
        let b = binding(true);
        assert!(evaluate_action(&t, &click_action(), Some(&b)).is_ok());
    }

    #[test]
    fn typing_into_window_with_password_field_is_allowed() {
        let t = tree("notepad.exe", true, false); // 窗口内含密码框
        let a = GuiAction {
            kind: GuiActionKind::Type,
            ref_id: Some("e2".into()),
            payload: Some("hi".into()),
            replace_all: false,
        };
        assert!(evaluate_action(&t, &a, None).is_ok());
    }

    #[test]
    fn normal_action_passes_without_confirmation() {
        let t = tree("notepad.exe", false, false);
        assert!(evaluate_action(&t, &click_action(), Some(&binding(false))).is_ok());
    }

    #[test]
    fn coordinate_bounds() {
        let b = binding(false);
        let win = Rect {
            left: 0,
            top: 0,
            right: 800,
            bottom: 600,
        };
        assert!(validate_coordinate(25, 10, &b, &win).is_ok()); // 控件盒内
        assert!(validate_coordinate(400, 300, &b, &win).is_ok()); // 窗口内（并集）
        assert!(validate_coordinate(5000, 5000, &b, &win).is_err()); // 幻觉坐标
    }

    #[test]
    fn budget_hard_stops() {
        let mut budget = ActionBudget::new(2);
        assert!(budget.try_consume());
        assert!(budget.try_consume());
        assert!(!budget.try_consume(), "超限必须硬停");
        assert_eq!(budget.remaining(), 0);
    }

    #[test]
    fn takeover_threshold() {
        let p = GuiPolicy::default(); // 0.3s
        assert!(takeover_triggered(0.1, &p), "用户正在输入 → 接管");
        assert!(!takeover_triggered(2.0, &p));
    }
}
