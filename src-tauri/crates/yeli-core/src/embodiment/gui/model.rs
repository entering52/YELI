// CUA 数据模型 — 控件树 / 动作 / 结果
// 全部为纯数据（无 Win32 依赖），坐标一律以 UIA 物理像素为内部唯一基准（设计 §5.2）。

use std::time::Instant;

/// 物理像素矩形（UIA CurrentBoundingRectangle 的直译）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub fn width(&self) -> i32 {
        self.right.saturating_sub(self.left)
    }

    pub fn height(&self) -> i32 {
        self.bottom.saturating_sub(self.top)
    }

    pub fn center(&self) -> (i32, i32) {
        (
            self.left.saturating_add(self.width() / 2),
            self.top.saturating_add(self.height() / 2),
        )
    }

    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }

    /// 与另一矩形的并集判定（坐标越界校验基准：窗口矩形 ∪ 控件包围盒，设计 §7.1 门 6）
    pub fn union_contains(&self, other: &Rect, x: i32, y: i32) -> bool {
        self.contains(x, y) || other.contains(x, y)
    }
}

/// 控件树节点（取树产物；ref_id 由 RefTable 分配）。
#[derive(Clone, Debug)]
pub struct UiNode {
    pub ref_id: String,
    /// 控件角色（Button/Edit/MenuItem/…，UIA ControlType 的文本化）
    pub role: String,
    /// 可访问名称（含中文）
    pub name: String,
    /// 密码框（UIA IsPassword）——命中即拒绝面（设计 §7.3 强制接管场景）
    pub is_password: bool,
    pub enabled: bool,
    pub focused: bool,
    pub rect: Rect,
}

/// 目标窗口定位（按标题子串 / 进程名匹配；二者均可选但至少其一）。
#[derive(Clone, Debug, Default)]
pub struct TargetSpec {
    pub title_contains: Option<String>,
    pub process_name: Option<String>,
}

/// 一次取树的结果快照。
#[derive(Clone, Debug)]
pub struct UiTree {
    pub window_title: String,
    /// 如 notepad.exe（小写）
    pub process_name: String,
    pub hwnd: u64,
    pub pid: u32,
    /// 目标窗口全屏（窗口矩形覆盖整个监视器）→ 拒绝面
    pub is_fullscreen: bool,
    /// 窗口矩形（坐标越界校验的并集基准之一；物理像素）
    pub window_rect: Rect,
    /// UAC/安全桌面/锁屏（consent.exe / LogonUI.exe 或安全桌面）→ 拒绝面
    pub secure_desktop: bool,
    pub nodes: Vec<UiNode>,
    /// 超过 max_nodes 截断（模型必须知道它看到的是局部，设计 §4.2）
    pub truncated: bool,
    pub total_nodes: usize,
    pub generated_at: Instant,
}

impl UiTree {
    /// 控件树文本化（8KB 工具结果预算的限量表示；设计 §4.2 契约）。
    pub fn to_display(&self) -> String {
        let mut out = format!(
            "窗口: {}  [{} #0x{:X}]{}\n",
            self.window_title,
            self.process_name,
            self.hwnd,
            if self.is_fullscreen { "  [全屏]" } else { "" }
        );
        for n in &self.nodes {
            let state = if !n.enabled {
                "disabled"
            } else if n.focused {
                "focused"
            } else {
                "enabled"
            };
            let pw = if n.is_password { " 🔒password" } else { "" };
            out.push_str(&format!(
                "{}  {}  \"{}\"{}  ({},{},{},{})  {}\n",
                n.ref_id,
                n.role,
                n.name,
                pw,
                n.rect.left,
                n.rect.top,
                n.rect.width(),
                n.rect.height(),
                state
            ));
        }
        if self.truncated {
            out.push_str(&format!(
                "── 已截断（{}/{}），请缩小范围（name_filter / 更深限定）\n",
                self.nodes.len(),
                self.total_nodes
            ));
        } else {
            out.push_str(&format!("── 共 {} 项（未截断）\n", self.nodes.len()));
        }
        out
    }
}

/// 动作原语（设计 §5.1；统一入口收敛在一个枚举，不拆成多个工具）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GuiActionKind {
    Click,
    DoubleClick,
    RightClick,
    /// 输入文本（UIA ValuePattern 优先；SendInput KEYEVENTF_UNICODE 兜底，中文安全）
    Type,
    /// 组合键序列（结算/提交类风险高 → 每次过无条件门）
    Hotkey,
    Scroll,
    /// 把目标窗口带到前台（SetForegroundWindow；失败必须报错不静默降级）
    FocusWindow,
    /// 启动应用（白名单内）
    LaunchApp,
}

impl GuiActionKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            GuiActionKind::Click => "click",
            GuiActionKind::DoubleClick => "double_click",
            GuiActionKind::RightClick => "right_click",
            GuiActionKind::Type => "type",
            GuiActionKind::Hotkey => "hotkey",
            GuiActionKind::Scroll => "scroll",
            GuiActionKind::FocusWindow => "focus_window",
            GuiActionKind::LaunchApp => "launch_app",
        }
    }
}

/// 执行路径（坐标兜底必须显式标记低可靠度——本类型的唯一存在理由）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionPath {
    /// UIA Pattern（Invoke/Value/…）：免焦点、不受 IME 影响
    UiaPattern,
    /// 系统窗口 API（SetForegroundWindow 等）：非注入类，失败显式报错
    SystemApi,
    /// SendInput 坐标/键序兜底：控件树不可用或 Pattern 缺失时才允许，
    /// **低可靠度**（受前台锁/焦点/IME 影响，可能发进错误窗口）
    CoordinateFallback,
}

impl ActionPath {
    /// 可靠度标记：设计 §5.1——兜底路径的产物必须自报低可靠度。
    pub fn reliability(&self) -> Reliability {
        match self {
            ActionPath::UiaPattern | ActionPath::SystemApi => Reliability::High,
            ActionPath::CoordinateFallback => Reliability::Low,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reliability {
    High,
    Low,
}

/// 一次待执行动作。
#[derive(Clone, Debug)]
pub struct GuiAction {
    pub kind: GuiActionKind,
    /// 目标 ref（e12 之类；FocusWindow/LaunchApp 可为 None）
    pub ref_id: Option<String>,
    /// Type 的文本 / Hotkey 的键序（如 "ctrl+s"）/ LaunchApp 的程序名 / Scroll 的方向描述
    pub payload: Option<String>,
    /// Type 专用（缺陷 P，realtest5）：true = 清空并替换整个字段（ValuePattern
    /// SetValue 语义）；false（默认）= 在光标处插入，必须保留既有内容。
    /// 「第 N 行写入」类指令绝不允许整体覆盖——覆盖性变更必须显式声明。
    pub replace_all: bool,
}

impl GuiAction {
    pub fn describe(&self) -> String {
        match (&self.ref_id, &self.payload) {
            (Some(r), Some(p)) => format!("{}({r}, {p})", self.kind.as_str()),
            (Some(r), None) => format!("{}({r})", self.kind.as_str()),
            (None, Some(p)) => format!("{}({p})", self.kind.as_str()),
            (None, None) => self.kind.as_str().to_string(),
        }
    }
}

/// 回读期望（执行后校验，防幻觉完成——设计 §6.3）。
/// 缺陷 Q/P（realtest5）扩展：期望文本绝不能单独构成"通过"——
/// 校验必须比对从目标窗口实际取回的内容，并证明既有内容仍在。
#[derive(Clone, Debug, Default)]
pub struct ReadExpectation {
    /// Type 后期望读回的文本
    pub expect_text: Option<String>,
    /// 期望焦点状态
    pub expect_focused: Option<bool>,
    /// 注入前**实际读回**的内容快照（insert 语义的保留性证据）。
    /// None = 没读到（或动作不需要保留性校验）。
    pub preserve: Option<String>,
    /// true = 替换全文语义（实际值应整体等于期望文本）
    pub replace_all: bool,
}

/// 回读校验判定（含人话失败原因——写进失败记录，决策器据此纠正）。
#[derive(Clone, Debug)]
pub struct ReadbackCheck {
    pub matched: bool,
    pub reason: Option<String>,
}

/// 回读校验（纯函数，测试锚；uia.rs read_back 与 step.rs 失败明细共用——
/// 判定逻辑只有这一份，防两处漂移）。
///
/// 语义（缺陷 Q，realtest5）：
/// - 期望文本缺失 → 恒通过（Click 等不强校验，Phase 0 语义）；
/// - 读不到实际值 → **必失败**（fail-closed：取不到内容 = 不得推断"应该写好了"）；
/// - replace_all → 实际全文 == 期望文本（替换语义的完整证明）；
/// - 插入语义（默认）→ 实际内容**包含**期望文本，且注入前快照是实际内容的
///   子序列（插入不删除任何既有字符；整体覆盖会在这里现形）。
pub fn evaluate_readback(expectation: &ReadExpectation, value: Option<&str>) -> ReadbackCheck {
    let Some(expect) = expectation.expect_text.as_deref() else {
        return ReadbackCheck {
            matched: true,
            reason: None,
        };
    };
    let Some(actual) = value else {
        return ReadbackCheck {
            matched: false,
            reason: Some("回读取不到控件实际内容（读不到 = 未通过，不推断成功）".into()),
        };
    };
    if expectation.replace_all {
        if actual == expect {
            return ReadbackCheck {
                matched: true,
                reason: None,
            };
        }
        return ReadbackCheck {
            matched: false,
            reason: Some(format!(
                "替换语义未达成：期望全文 {expect:?}，实际读回 {actual:?}"
            )),
        };
    }
    if !actual.contains(expect) {
        return ReadbackCheck {
            matched: false,
            reason: Some(format!(
                "期望插入的文本 {expect:?} 不在实际读回内容 {actual:?} 中"
            )),
        };
    }
    if let Some(pre) = expectation.preserve.as_deref() {
        let pre = pre.trim();
        if !pre.is_empty() && !is_subsequence(pre, actual) {
            return ReadbackCheck {
                matched: false,
                reason: Some(format!(
                    "注入前已有内容 {pre:?} 在实际读回 {actual:?} 中已丢失（疑似被整体覆盖）"
                )),
            };
        }
    }
    ReadbackCheck {
        matched: true,
        reason: None,
    }
}

/// 子序列判定（纯函数）：needle 的每个字符按序出现在 haystack 中 =
/// "只插入、未删除"。整体覆盖/清空会让既有内容不再是子序列。
fn is_subsequence(needle: &str, haystack: &str) -> bool {
    let mut hi = haystack.chars();
    'outer: for nc in needle.chars() {
        loop {
            let Some(hc) = hi.next() else {
                return false;
            };
            if nc == hc {
                continue 'outer;
            }
        }
    }
    true
}

/// 回读结果。
#[derive(Clone, Debug)]
pub struct Readback {
    pub ref_id: String,
    pub name: String,
    pub value: Option<String>,
    pub focused: bool,
    pub enabled: bool,
    pub matched: bool,
}

/// 动作历史记录（决策上下文 + 留证；文本形式留在上下文——设计 §6.1 纪律）。
#[derive(Clone, Debug)]
pub struct ActionRecord {
    pub action: GuiAction,
    pub path: ActionPath,
    pub reliability: Reliability,
    pub ok: bool,
    pub detail: String,
    pub at: Instant,
}

/// 拒绝面命中原因（写死的拒绝面，见 safety.rs；永不因任务授权被覆盖）。
#[derive(Clone, Debug, PartialEq)]
pub enum RefusalReason {
    /// 总开关未开（embodiment.gui.enabled=false / 授权被撤销）
    MasterSwitchOff,
    /// 应用白名单为空或未含目标进程（默认空 = 拒绝一切）
    NotWhitelisted { process: String },
    /// 内置拒绝面：UAC/安全桌面/锁屏/系统设置/凭据/密码管理器等
    BuiltInRefused { process: String },
    /// 用户扩展黑名单命中
    UserBlocked { process: String },
    /// 目标在安全桌面（consent.exe / LogonUI.exe）——截不到也注入不了，直接拒绝
    SecureDesktop,
    /// 目标窗口含密码框（IsPassword）——密码/PIN 一律接管，不代输
    PasswordField { ref_id: String },
    /// 全屏应用（游戏/播放器全屏）——不做游戏自动化，防误触
    FullscreenWindow,
    /// ref 失效（未知/过期/窗口切换）——绝不猜测性点击
    RefInvalid { detail: String },
    /// 坐标越界（不在窗口矩形 ∪ 控件包围盒内）——防模型幻觉坐标
    CoordinateOutOfBounds { x: i32, y: i32 },
}

impl RefusalReason {
    pub fn message(&self) -> String {
        match self {
            RefusalReason::MasterSwitchOff => "CUA 能力未启用或授权已撤销".into(),
            RefusalReason::NotWhitelisted { process } => {
                format!("目标进程 {process} 不在应用白名单（默认为空，需显式配置）")
            }
            RefusalReason::BuiltInRefused { process } => {
                format!("目标进程 {process} 命中内置拒绝面（系统设置/凭据/密码管理器等）")
            }
            RefusalReason::UserBlocked { process } => {
                format!("目标进程 {process} 在用户黑名单中")
            }
            RefusalReason::SecureDesktop => "目标在安全桌面（UAC/锁屏），不可操作".into(),
            RefusalReason::PasswordField { ref_id } => {
                format!("目标控件 {ref_id} 是密码框，密码输入必须由用户手动完成")
            }
            RefusalReason::FullscreenWindow => "目标窗口处于全屏状态，拒绝操作".into(),
            RefusalReason::RefInvalid { detail } => {
                format!("元素引用已失效（{detail}），请重新取控件树，绝不猜测性点击")
            }
            RefusalReason::CoordinateOutOfBounds { x, y } => {
                format!("坐标 ({x},{y}) 越出目标窗口与控件包围盒，拒绝执行")
            }
        }
    }
}
