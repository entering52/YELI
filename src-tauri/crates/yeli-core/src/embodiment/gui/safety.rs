// CUA 安全纯函数层 — 拒绝面 / 白名单 / 预算（零 Win32 依赖，CI 可跑）
//
// 拒绝面**写死**（不可配置收窄，设计 §2.2 非目标 + §7.3 强制接管场景）：
// UAC/安全桌面、密码框、全屏应用、系统设置/凭据界面一律拒绝；
// 应用白名单默认空 = 即使总开关打开也拒绝一切动作目标。

use super::model::{GuiAction, RefusalReason, UiTree};
use super::refs::ElementBinding;

/// 内置拒绝进程清单（小写精确匹配 exe 名；扩展黑名单走配置
/// embodiment.gui.blocked_apps）。清单口径：系统设置/凭据/密码管理器/
/// 安全桌面宿主。银行支付客户端无法穷举——由用户黑名单补（文档已注明）。
pub const BUILTIN_REFUSED_APPS: &[&str] = &[
    // UAC / 安全桌面 / 锁屏宿主（截不到也注入不了，出现即拒）
    "consent.exe",
    "logonui.exe",
    // 系统设置 / 控制面板 / 系统管理
    "systemsettings.exe",
    "control.exe",
    "taskmgr.exe",
    "regedit.exe",
    "mmc.exe",
    // 凭据与密码管理器
    "cmdkey.exe",
    "keepass.exe",
    "keepassxc.exe",
    "1password.exe",
    "bitwarden.exe",
    "lastpass.exe",
    "enpass.exe",
];

/// 安全策略（从配置装配；全部字段有保守默认值）。
#[derive(Clone, Debug)]
pub struct GuiPolicy {
    /// 应用白名单（进程 exe 名，小写）。**默认空 = 拒绝一切动作目标**——
    /// 必须显式配置（用户要求：白名单默认空、必须显式配置）。
    pub allowed_apps: Vec<String>,
    /// 用户扩展黑名单（叠加 BUILTIN_REFUSED_APPS 之上）
    pub blocked_apps: Vec<String>,
    /// ref 有效期（秒），默认 120（设计 §4.2）
    pub ref_ttl_secs: u64,
    /// 单任务动作数上限，默认 20（设计 §9 max_actions_per_turn）
    pub max_actions_per_task: usize,
    /// 接管门阈值：用户输入空闲 < 该秒数 = 用户正在操作 → 挂起（设计 §7.1 门 3）
    pub takeover_idle_threshold_secs: f64,
}

impl Default for GuiPolicy {
    fn default() -> Self {
        Self {
            allowed_apps: Vec::new(),
            blocked_apps: Vec::new(),
            ref_ttl_secs: 120,
            max_actions_per_task: 20,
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
/// 安全桌面 / 内置拒绝面 / 用户黑名单 / 白名单（默认空=全拒）/ 全屏窗口。
pub fn evaluate_target(tree: &UiTree, policy: &GuiPolicy) -> Result<(), RefusalReason> {
    let process = norm(&tree.process_name);
    if tree.secure_desktop || process == "consent.exe" || process == "logonui.exe" {
        return Err(RefusalReason::SecureDesktop);
    }
    if BUILTIN_REFUSED_APPS.contains(&process.as_str()) {
        return Err(RefusalReason::BuiltInRefused {
            process: tree.process_name.clone(),
        });
    }
    if contains_ignore_case(&policy.blocked_apps, &tree.process_name) {
        return Err(RefusalReason::UserBlocked {
            process: tree.process_name.clone(),
        });
    }
    // 白名单（默认空 = 拒绝一切）：CUA 与 bash 的分野不是"危不危险"，
    // 是"能不能预见"（设计 §7.0）——白名单就是用户对"可操作面"的显式预见。
    if !contains_ignore_case(&policy.allowed_apps, &tree.process_name) {
        return Err(RefusalReason::NotWhitelisted {
            process: tree.process_name.clone(),
        });
    }
    if tree.is_fullscreen {
        return Err(RefusalReason::FullscreenWindow);
    }
    Ok(())
}

/// 动作级判定（目标级通过后）：密码框目标拒绝，其余动作不弹确认窗。
pub fn evaluate_action(
    tree: &UiTree,
    action: &GuiAction,
    binding: Option<&ElementBinding>,
) -> Result<(), RefusalReason> {
    // 密码框：无论动作类型，目标绑定是密码控件即拒绝（Type 进密码框更是绝对禁止）
    if let Some(b) = binding {
        if b.is_password {
            return Err(RefusalReason::PasswordField {
                ref_id: b.ref_id.clone(),
            });
        }
    }
    // 窗口内存在密码框且动作是 Type（往含密码框的窗口输入文本风险过高）
    if matches!(action.kind, super::model::GuiActionKind::Type)
        && tree.nodes.iter().any(|n| n.is_password)
    {
        return Err(RefusalReason::PasswordField {
            ref_id: action.ref_id.clone().unwrap_or_else(|| "?".into()),
        });
    }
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
    fn default_policy_whitelist_empty_refuses_everything() {
        let t = tree("notepad.exe", false, false);
        let e = evaluate_target(&t, &GuiPolicy::default()).unwrap_err();
        assert!(matches!(e, RefusalReason::NotWhitelisted { .. }), "{e:?}");
    }

    #[test]
    fn whitelisted_app_passes() {
        let mut p = GuiPolicy::default();
        p.allowed_apps = vec!["Notepad.EXE".into()]; // 大小写不敏感
        assert!(evaluate_target(&tree("notepad.exe", false, false), &p).is_ok());
    }

    #[test]
    fn builtin_refused_surface_is_dead() {
        for proc in [
            "systemsettings.exe",
            "taskmgr.exe",
            "regedit.exe",
            "keepassxc.exe",
            "cmdkey.exe",
        ] {
            let mut p = GuiPolicy::default();
            p.allowed_apps = vec![proc.into()]; // 即使显式加白也拒
            let e = evaluate_target(&tree(proc, false, false), &p).unwrap_err();
            assert!(
                matches!(e, RefusalReason::BuiltInRefused { .. }),
                "{proc} 未被内置拒绝面拦住"
            );
        }
    }

    #[test]
    fn secure_desktop_refused_even_if_whitelisted() {
        let mut p = GuiPolicy::default();
        p.allowed_apps = vec!["consent.exe".into()];
        let mut t = tree("consent.exe", false, false);
        t.secure_desktop = true;
        assert!(matches!(
            evaluate_target(&t, &p).unwrap_err(),
            RefusalReason::SecureDesktop
        ));
    }

    #[test]
    fn fullscreen_refused() {
        let mut p = GuiPolicy::default();
        p.allowed_apps = vec!["game.exe".into()];
        let e = evaluate_target(&tree("game.exe", false, true), &p).unwrap_err();
        assert!(matches!(e, RefusalReason::FullscreenWindow));
    }

    #[test]
    fn user_blocked_list_extends_builtin() {
        let mut p = GuiPolicy::default();
        p.allowed_apps = vec!["myapp.exe".into()];
        p.blocked_apps = vec!["MyApp.exe".into()];
        let e = evaluate_target(&tree("myapp.exe", false, false), &p).unwrap_err();
        assert!(matches!(e, RefusalReason::UserBlocked { .. }));
    }

    #[test]
    fn password_binding_refuses_any_action() {
        let t = tree("notepad.exe", false, false);
        let b = binding(true);
        let e = evaluate_action(&t, &click_action(), Some(&b)).unwrap_err();
        assert!(matches!(e, RefusalReason::PasswordField { .. }));
    }

    #[test]
    fn typing_into_window_with_password_field_refused() {
        let t = tree("notepad.exe", true, false); // 窗口内含密码框
        let a = GuiAction {
            kind: GuiActionKind::Type,
            ref_id: Some("e2".into()),
            payload: Some("hi".into()),
            replace_all: false,
        };
        let e = evaluate_action(&t, &a, None).unwrap_err();
        assert!(matches!(e, RefusalReason::PasswordField { .. }));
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
