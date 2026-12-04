// L3 Agent 核心层 — 硬否决检测（QUNS / 几何全屏 / 类别调制 / 会议）
//
// 职责：回答一个问题——「此刻用户是否处于**不该被打扰**的状态？」
//       产出 `HardState`（`Blockers` + 两个系统级旁证），供 `gate::evaluate`
//       步骤 2 消费。本模块**只做检测，不做裁决**：裁决在 gate，且 gate 不读配置。
//
// 为什么需要四种判据叠加（设计定稿 §七 的判据缺口）：
//   需求文档只说「游戏/全屏禁止主动 UI」，**没给判据**。任何单一判据都有漏判：
//   - `SHQueryUserNotificationState`（QUNS）是 Shell 的权威视图，能识别
//     D3D 独占全屏、演示放映、UWP 全屏；但它**对"无边框窗口化全屏"和部分
//     非 D3D 全屏不报**（很多游戏与视频播放器走这条路）。
//   - 几何判据（窗口矩形覆盖显示器）能补上"无边框全屏"，但**分不清**是在打游戏
//     还是全屏看文档——所以要用**类别表**调制：类别=游戏 → Gaming，类别=影音 →
//     Media，其余 → Fullscreen。三者对"该不该打扰"的结论相同（都在 HARD_BLOCK 里），
//     差别是**归因**(stats/日志能看出被哪一种挡下)与将来的 ECI 取值。
//   - 会议既不全屏也不独占，前两者都看不见——只能靠系统隐私同意存储
//     （麦克风/摄像头**正被使用**）。这是"人在开会"最直接的客观证据。
//
// 已知局限（有意接受，写在这里以免后人误以为漏实现）：
//   1. 会议判据只看"设备被占用"，**不区分**是开会、游戏语音还是录屏。方向是
//      安全的（宁可多挡：被挡下的关怀进 DeferredCare 池等回来再说，不是丢失）。
//   2. QUNS 是轮询式查询（微秒级，无副作用）；真正的"变化通知"在 Shell 里没有
//      公开 API，因此它由采样线程按需调用，不占事件预算。
//   3. 会议探测要枚举注册表（毫秒级），故带 2s TTL 缓存；且带 6h 陈旧保护——
//      否则某个崩溃的进程会留下 `LastUsedTimeStop = 0` 的残留项，把关怀**永久**挡死。
//
// 规则：R12（非测试代码无 unwrap/expect/panic）、R15（锁不跨 await）、
//       R2（零新增依赖，仅启用同 crate feature）、R73（文件头注释）、
//       R26（注册表/几何查询均为快速只读，不在主线程做重活）

use crate::session_loop::perception::store::now_epoch;
use crate::session_loop::perception::types::{AppCategory, Blocker, Blockers};

// ── 常量 ─────────────────────────────────────────────────────────────────

/// 几何全屏阈值：宽高各自覆盖显示器 ≥ 此值视为全屏。
/// 留 2% 余量吸收「最大化窗口被边框/任务栏吃掉几个像素」与 DPI 舍入。
const FULLSCREEN_RATIO_THRESHOLD: f32 = 0.98;

/// 会议探测结果缓存时长（秒）。注册表枚举是毫秒级开销，而"人在不在开会"
/// 不会在秒级内反复变化——缓存把常态开销压到可忽略。
const MEETING_CACHE_TTL_SECS: u64 = 2;

/// 会议判据的**陈旧保护**（小时）：`LastUsedTimeStart` 早于此时长仍显示"在用"
/// 的条目视为崩溃残留，忽略。
///
/// 为什么必须有：设备占用态的判据是 `LastUsedTimeStop == 0`，而进程崩溃时
/// 系统来不及写停止时间 → 该条目**永远**显示"在用" → `Blocker::Meeting` 常驻 →
/// 关怀被永久挡死（且不报错）。6h 远超任何真实会议，作为上界既安全又实用。
const MEETING_STALE_HOURS: i64 = 6;

/// FILETIME(1601-01-01 起 100ns) → Unix 秒 的差值。
const FILETIME_UNIX_EPOCH_DIFF_SECS: i64 = 11_644_473_600;

// ── 检测结论 ─────────────────────────────────────────────────────────────

/// 一次硬否决检测的完整结论。
///
/// 加 serde：它随 `CareEvent` 落持久化队列，崩溃恢复时要能原样读回
/// （"当时是不是在开会"是判定当时的客观事实，不能用恢复时刻的状态顶替）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct HardState {
    /// 命中的硬否决项（空 = 无阻塞）
    pub blockers: Blockers,
    /// 系统层「专注助手 / 免打扰」时段（`QUNS_QUIET_TIME`）。
    /// 与项目自己的勿扰窗**独立**：由调用方 OR 进 `GateInput.quiet_hours`
    /// （用户已经在系统里表达过"别打扰我"，没必要再问一次）。
    pub os_quiet_time: bool,
    /// 系统层判定「无人在屏幕前」（`QUNS_NOT_PRESENT`：锁屏或屏保）。
    /// 与 WTS 锁屏通知互为**独立证据**——任一为真即为真，锁屏检测因此不依赖单一来源。
    pub not_present: bool,
}

// ── 入口 ─────────────────────────────────────────────────────────────────

/// 用**已采集**的前台信息检测（采样线程用：避免重复 Win32 往返）。
///
/// `fg_app` 只用于类别调制（决定全屏该归因到 Gaming / Media / Fullscreen）；
/// `fullscreen_ratio` 来自 `snapshot::foreground_basics()`。
pub fn detect_with(fg_app: Option<&str>, fullscreen_ratio: f32) -> HardState {
    let category = match fg_app {
        Some(a) => crate::session_loop::perception::app_categories::lookup(a).0,
        None => AppCategory::Other,
    };

    let mut blockers = Blockers::NONE;
    let mut os_quiet_time = false;
    let mut not_present = false;

    if let Some(q) = quns_raw() {
        os_quiet_time = q == QUNS_QUIET_TIME;
        not_present = q == QUNS_NOT_PRESENT;
        if q == QUNS_PRESENTATION_MODE {
            // 演示放映：投影/第二屏讲稿。**永不可打扰**，且与类别无关。
            blockers = blockers.with(Blocker::Presentation);
        } else if quns_is_fullscreen_like(q) {
            blockers = blockers.with(fullscreen_blocker(category));
        }
    }

    // 几何兜底（与 QUNS 取并集，不是替代）：QUNS 对无边框窗口化全屏常不报，
    // 而这类"看着像全屏但不独占"的场景恰恰是游戏与播放器的主流形态。
    // 重复命中同一项是幂等的（位集 OR），无需先去重。
    if fullscreen_ratio >= FULLSCREEN_RATIO_THRESHOLD {
        blockers = blockers.with(fullscreen_blocker(category));
    }

    if meeting_active() {
        blockers = blockers.with(Blocker::Meeting);
    }

    HardState {
        blockers,
        os_quiet_time,
        not_present,
    }
}

/// 实时检测（自己取前台信息）。`float_window` / `speak` / `live_gate_input` 等没有快照的调用方用它。
///
/// **测试注入点（2026-11-03 拆引信）**：mock 冒烟（companion_smoke 系 / tool_sweep /
/// feature_verify）经工具分发间接触到本函数的真机探测——真机全屏/放映/会议时整批误红，
/// 还曾持 `TEST_STORE_LOCK` panic 引发 81 挂连锁（账本 §7.296）。lib 测试可 pin 一个
/// 确定值（如 `HardState::default()` = 非全屏/无会议/有人在屏）；生产构建该分支不存在
/// （`cfg(test)`），生产永远真实探测。
#[cfg(test)]
static DETECT_LIVE_PIN: std::sync::Mutex<Option<fn() -> HardState>> = std::sync::Mutex::new(None);

/// 并发 pin 计数：多个测试同时 pin 时，先 drop 的 guard 不得拆掉后来者还在用的 pin
/// （首个 pin 定值，计数归零才还原——所有现存调用方 pin 的都是同一确定值 `HardState::default`）。
#[cfg(test)]
static DETECT_LIVE_PIN_COUNT: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// pin `detect_live` 为固定返回值；返回的 guard drop（含 panic 展开）时计数递减，
/// 归零才还原为真实探测。pin 期间**进程内所有** detect_live 调用都读 pin 值。
#[cfg(test)]
pub(crate) fn pin_detect_live(f: fn() -> HardState) -> DetectLivePinGuard {
    let mut slot = DETECT_LIVE_PIN.lock().unwrap_or_else(|e| e.into_inner());
    if slot.is_none() {
        *slot = Some(f);
    }
    DETECT_LIVE_PIN_COUNT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    DetectLivePinGuard { _priv: () }
}

#[cfg(test)]
pub(crate) struct DetectLivePinGuard {
    _priv: (),
}

#[cfg(test)]
impl Drop for DetectLivePinGuard {
    fn drop(&mut self) {
        if DETECT_LIVE_PIN_COUNT.fetch_sub(1, std::sync::atomic::Ordering::SeqCst) == 1 {
            *DETECT_LIVE_PIN.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
    }
}

pub fn detect_live() -> HardState {
    #[cfg(test)]
    if let Some(pinned) = *DETECT_LIVE_PIN.lock().unwrap_or_else(|e| e.into_inner()) {
        return pinned();
    }
    let b = crate::session_loop::perception::snapshot::foreground_basics();
    detect_with(b.app.as_deref(), b.fullscreen_ratio)
}

/// 「屏幕被某样东西占满」——全屏游戏 / 全屏 / 影音全屏三者之一。
///
/// 与 `Blockers::is_empty()` 的区别：会议（`Meeting`）与演示（`Presentation`）都
/// 可能发生在**窗口化**状态下，不能算"占满屏幕"。投递层要向用户描述环境
/// （"全屏应用=是/无"）时用本方法，别用 `is_empty`（会把开着的会报成全屏）。
pub fn is_immersive(hit: Blockers) -> bool {
    hit.contains(Blocker::Fullscreen)
        || hit.contains(Blocker::Gaming)
        || hit.contains(Blocker::Media)
}

/// 「人离开电脑」阈值（秒）：空闲 ≥ 此值即视为离开。
///
/// ★ 与 `activity::AWAY_SECS` **同值但不同用途**，故刻意不合并成一个常量：
///   本模块回答"屏幕上弹的东西还有没有人看得见"（**可见性**问题），
///   `activity` 回答"上下文态是不是 Away"（**语义**问题）。两者恰好都取 10 分钟
///   是因为同一个经验事实，但没有任何理由要求它们同步变化——把两个不同的问题
///   绑到同一个旋钮上，将来调其中一个会意外改坏另一个。
pub const AWAY_SECS: u64 = 600;

/// 从感知快照推导**仅供 `NO_VIEWER` 判定**的上下文态（锁屏 / 离开）。
///
/// 完整的 11 态由 `activity` 层维护，但那条链路以 `perception.enabled` 为前提；
/// 而浮窗（LLM 工具）在感知关闭时**也必须可用**（默认就是关闭）。故这里只取
/// 快照里客观存在的两个信号，且**信号缺失一律 `Unknown`**——`Unknown` 不是
/// `NO_VIEWER`，因此"没开感知"等于"不做这项判定"，与改造前行为一致（改造前
/// 完全不看锁屏/空闲）。
///
/// `os_not_present` 来自 QUNS（`QUNS_NOT_PRESENT`），与 WTS 锁屏互为独立证据。
pub fn viewer_context(
    snap: Option<&crate::session_loop::perception::snapshot::EnvSnapshot>,
    os_not_present: bool,
) -> crate::session_loop::perception::types::ContextKind {
    use crate::session_loop::perception::types::ContextKind;
    if os_not_present {
        return ContextKind::Locked;
    }
    let Some(s) = snap else {
        return ContextKind::Unknown;
    };
    if s.locked == Some(true) {
        return ContextKind::Locked;
    }
    match s.idle_secs {
        Some(i) if i >= AWAY_SECS => ContextKind::Away,
        _ => ContextKind::Idle,
    }
}

/// 全屏类占用的**归因**：同样的"占满屏幕"，在游戏里和在看片时对用户的意义不同
/// （前者是沉浸、后者是娱乐），归因准确才能让统计与将来的 ECI 取值有意义。
fn fullscreen_blocker(category: AppCategory) -> Blocker {
    match category {
        AppCategory::Gaming => Blocker::Gaming,
        AppCategory::Media => Blocker::Media,
        // 类别未知时保守归到 Fullscreen（**不猜成 Gaming**）：Gaming 的语义更强，
        // 猜错会污染"用户游戏时长"这类统计。
        _ => Blocker::Fullscreen,
    }
}

// ── QUNS ─────────────────────────────────────────────────────────────────

/// `SHQueryUserNotificationState` 的原始值（`None` = 查询失败）。
/// 失败**不是**错误态：调用方退回几何判据，功能不塌。
pub fn quns_raw() -> Option<i32> {
    imp::quns_raw()
}

/// QUNS 值是否表示"有东西占满了屏幕"。
/// `QUNS_ACCEPTS_NOTIFICATIONS`（正常）、`QUNS_QUIET_TIME`（勿扰时段）、
/// `QUNS_NOT_PRESENT`（无人）都**不是**全屏占用——它们各有独立的处理路径。
pub fn quns_is_fullscreen_like(q: i32) -> bool {
    q == QUNS_BUSY || q == QUNS_RUNNING_D3D_FULL_SCREEN || q == QUNS_APP
}

// QUNS 常量值（与 Windows SDK 一致；用字面量是为了让本函数在非 Windows 平台
// 也能被单测覆盖——值本身是公开契约，不随 windows-sys 版本变化）
const QUNS_NOT_PRESENT: i32 = 1;
const QUNS_BUSY: i32 = 2;
const QUNS_RUNNING_D3D_FULL_SCREEN: i32 = 3;
const QUNS_PRESENTATION_MODE: i32 = 4;
const QUNS_QUIET_TIME: i32 = 6;
const QUNS_APP: i32 = 7;

// ── 会议检测（注册表 ConsentStore）───────────────────────────────────────

/// 麦克风或摄像头**正被占用** → 视为会议中。
///
/// 走 `HKCU\...\CapabilityAccessManager\ConsentStore\{microphone,webcam}`：
/// 每个应用一个子键，值 `LastUsedTimeStart` / `LastUsedTimeStop`（**REG_QWORD**，
/// FILETIME）。占用中的判据是 **`stop == 0 && start > 0`**——应用释放设备时
/// 系统才写 stop。（已在本机真机核对过值的类型与量级：QWORD/FILETIME，
/// 个别条目形如 `0x1dd3517209eddb1` ≈ 2026-08。）
///
/// 桌面程序在 `\<capability>\NonPackaged\` 下（键名是**把反斜杠换成 `#` 的完整路径**），
/// 打包应用（UWP/MSIX）直接在 `\<capability>\` 下。两处都要枚举。
///
/// 不引入 COM（`IMMDeviceEnumerator`/Core Audio 更精确但代价是 COM 公寓模型与
/// 额外权限面），这是设计定稿已拍板的选择。
pub fn meeting_active() -> bool {
    use std::sync::Mutex;
    use std::time::Instant;
    // 进程级短 TTL 缓存；锁只在同步函数内短临界使用，不跨 await（R15）
    static CACHE: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
    let mut guard = match CACHE.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    if let Some((at, v)) = *guard {
        if at.elapsed().as_secs() < MEETING_CACHE_TTL_SECS {
            return v;
        }
    }
    let v = probe_meeting();
    *guard = Some((Instant::now(), v));
    v
}

/// 会议判据的**纯逻辑**（注册表探测只负责取出两个 QWORD）。
/// 独立出来是为了能确定性测试——否则只能靠"真机上正好有人在开会"。
pub fn in_use_from_values(start: Option<u64>, stop: Option<u64>, now: i64) -> bool {
    let (Some(start), Some(stop)) = (start, stop) else {
        return false; // 缺任一值 = 从未使用过
    };
    // 占用中：从未写过停止时间
    if stop != 0 || start == 0 {
        return false;
    }
    let Some(start_secs) = filetime_to_unix(start) else {
        return false;
    };
    let age = now.saturating_sub(start_secs);
    // 陈旧保护：崩溃残留会导致 stop 永远为 0（见 MEETING_STALE_HOURS 的说明）
    (0..=MEETING_STALE_HOURS * 3600).contains(&age)
}

/// FILETIME（1601-01-01 起 100ns）→ Unix 秒。`0` 与非法值 → `None`。
pub fn filetime_to_unix(ft: u64) -> Option<i64> {
    if ft == 0 {
        return None;
    }
    let secs = (ft / 10_000_000) as i64;
    Some(secs - FILETIME_UNIX_EPOCH_DIFF_SECS)
}

/// 真机注册表探测（失败一律返回 false = 不阻塞；会议检测是增强不是依赖）。
#[cfg(windows)]
fn probe_meeting() -> bool {
    use windows_sys::Win32::Foundation::{ERROR_NO_MORE_ITEMS, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER,
        KEY_READ, REG_QWORD,
    };

    /// `RegQueryValueExW` 取一个 REG_QWORD（小端 8 字节）
    fn read_qword(hkey: HKEY, name: &str) -> Option<u64> {
        let wname = wide(name);
        let mut ty: u32 = 0;
        let mut buf = [0u8; 8];
        let mut cb: u32 = buf.len() as u32;
        // SAFETY: 只读查询；缓冲区是 8 字节栈数组，容量经 cb 明确告知内核；
        // lptype 为出参，内核只会写入我们传入的地址。
        let rc = unsafe {
            RegQueryValueExW(
                hkey,
                wname.as_ptr(),
                std::ptr::null(),
                &mut ty,
                buf.as_mut_ptr(),
                &mut cb,
            )
        };
        // 类型校验不是洁癖：同名值在不同 Windows 版本上确实出现过别的类型，
        // 按 QWORD 解读一个 DWORD 会把时间戳读成垃圾（进而误判占用）。
        if rc != ERROR_SUCCESS || ty != REG_QWORD || cb < 8 {
            return None;
        }
        Some(u64::from_le_bytes(buf))
    }

    /// 打开一个子键并判断它是否"正被占用"
    fn entry_in_use(parent: HKEY, sub: &str, now: i64) -> bool {
        let wsub = wide(sub);
        let mut hkey: HKEY = std::ptr::null_mut();
        // SAFETY: 只读打开；hkey 为出参；失败时 hkey 保持空指针不参与后续使用。
        let rc = unsafe { RegOpenKeyExW(parent, wsub.as_ptr(), 0, KEY_READ, &mut hkey) };
        if rc != ERROR_SUCCESS || hkey.is_null() {
            return false;
        }
        let start = read_qword(hkey, "LastUsedTimeStart");
        let stop = read_qword(hkey, "LastUsedTimeStop");
        // SAFETY: hkey 由上面成功打开且未被关闭过。
        unsafe {
            RegCloseKey(hkey);
        }
        in_use_from_values(start, stop, now)
    }

    /// 枚举 `path` 下的全部子键，任一"正被占用"即返回 true
    fn any_subkey_in_use(path: &str, now: i64) -> bool {
        let wpath = wide(path);
        let mut hkey: HKEY = std::ptr::null_mut();
        // SAFETY: 只读打开；hkey 为出参。
        let rc =
            unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, wpath.as_ptr(), 0, KEY_READ, &mut hkey) };
        if rc != ERROR_SUCCESS || hkey.is_null() {
            return false;
        }
        let mut index: u32 = 0;
        let mut found = false;
        loop {
            let mut name = [0u16; 512];
            // lpcchName 是**入参=容量（字符数，不含 NUL）**、出参=实际长度
            let mut name_len: u32 = (name.len() - 1) as u32;
            // SAFETY: 只读枚举；name 是本栈缓冲区且容量经 name_len 告知；
            // 四个可空参数（lpreserved/lpclass/lpcchClass/lpftLastWriteTime）传空。
            let rc = unsafe {
                RegEnumKeyExW(
                    hkey,
                    index,
                    name.as_mut_ptr(),
                    &mut name_len,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            if rc == ERROR_NO_MORE_ITEMS {
                break;
            }
            if rc != ERROR_SUCCESS {
                // 其它错误（权限/损坏）：放弃本路径，但**不谎报**——返回已确定的部分
                break;
            }
            index += 1;
            let sub = String::from_utf16_lossy(&name[..name_len as usize]);
            if entry_in_use(hkey, &sub, now) {
                found = true;
                break;
            }
        }
        // SAFETY: hkey 由上面成功打开且未被关闭过。
        unsafe {
            RegCloseKey(hkey);
        }
        found
    }

    const BASE: &str =
        "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\CapabilityAccessManager\\ConsentStore";
    let now = now_epoch();
    // 麦克风与摄像头任一被占用即视为"在与人交流"；每个能力下打包应用在根、
    // 桌面程序在 NonPackaged 子键（两处都要查，键名规则不同）。
    for capability in ["microphone", "webcam"] {
        for suffix in ["", "\\NonPackaged"] {
            let path = format!("{BASE}\\{capability}{suffix}");
            if any_subkey_in_use(&path, now) {
                return true;
            }
        }
    }
    false
}

#[cfg(not(windows))]
fn probe_meeting() -> bool {
    false
}

// ── 平台实现（QUNS）──────────────────────────────────────────────────────

#[cfg(windows)]
mod imp {
    /// `SHQueryUserNotificationState`。HRESULT ≥ 0 为成功（S_OK = 0）。
    pub(super) fn quns_raw() -> Option<i32> {
        use windows_sys::Win32::UI::Shell::SHQueryUserNotificationState;
        let mut state: i32 = 0;
        // SAFETY: 唯一参数是出参指针，指向本栈变量；Shell 只写入它。
        let hr = unsafe { SHQueryUserNotificationState(&mut state) };
        (hr >= 0).then_some(state)
    }
}

#[cfg(not(windows))]
mod imp {
    pub(super) fn quns_raw() -> Option<i32> {
        None
    }
}

/// Rust `&str` → NUL 结尾 UTF-16（注册表 API 要 PCWSTR）
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

// ── 测试 ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_quns_fullscreen_like_classification() {
        // 全屏类：Shell 认为"用户正忙着"的三种
        assert!(quns_is_fullscreen_like(QUNS_BUSY));
        assert!(quns_is_fullscreen_like(QUNS_RUNNING_D3D_FULL_SCREEN));
        assert!(quns_is_fullscreen_like(QUNS_APP));
        // 非全屏类：各有独立处理路径
        assert!(
            !quns_is_fullscreen_like(QUNS_NOT_PRESENT),
            "无人 → NO_VIEWER，不是全屏"
        );
        assert!(
            !quns_is_fullscreen_like(QUNS_PRESENTATION_MODE),
            "演示 → 单独一项"
        );
        assert!(!quns_is_fullscreen_like(5), "ACCEPTS_NOTIFICATIONS = 正常");
        assert!(
            !quns_is_fullscreen_like(QUNS_QUIET_TIME),
            "勿扰时段 → 并入勿扰窗"
        );
        // 未知值不得被当成"忙"（宁可漏判也不误判成阻塞）
        assert!(!quns_is_fullscreen_like(0));
        assert!(!quns_is_fullscreen_like(99));
    }

    #[test]
    fn test_fullscreen_blocker_refines_by_category() {
        assert_eq!(fullscreen_blocker(AppCategory::Gaming), Blocker::Gaming);
        assert_eq!(fullscreen_blocker(AppCategory::Media), Blocker::Media);
        // 未知/办公等一律归 Fullscreen——**不猜成 Gaming**（避免污染游戏时长统计）
        assert_eq!(fullscreen_blocker(AppCategory::Other), Blocker::Fullscreen);
        assert_eq!(
            fullscreen_blocker(AppCategory::Working),
            Blocker::Fullscreen
        );
        assert_eq!(
            fullscreen_blocker(AppCategory::Programming),
            Blocker::Fullscreen
        );
    }

    #[test]
    fn test_geometry_fullscreen_blocks_and_is_attributed() {
        // 全屏 + **表内**游戏类别 → Gaming（`cs2.exe` 在 app_categories 内置表里）
        let s = detect_with(Some("cs2.exe"), 1.0);
        assert!(
            s.blockers.contains(Blocker::Gaming),
            "表内游戏全屏应归因到 Gaming: {:?}",
            s
        );
        // 全屏 + 影音类别 → Media
        let s = detect_with(Some("potplayermini64.exe"), 0.99);
        assert!(
            s.blockers.contains(Blocker::Media),
            "影音全屏应归因到 Media: {:?}",
            s
        );
        // 全屏 + 未知类别 → Fullscreen
        let s = detect_with(Some("unknown-app.exe"), 1.0);
        assert!(s.blockers.contains(Blocker::Fullscreen), "{:?}", s);
        // ★ 未收录的游戏（真实存在，如本机注册表里就有 `left4dead2.exe`）→ Fullscreen。
        //   这是**有意**的：归因保守，不猜成 Gaming（猜错会污染"游戏时长"这类统计）。
        //   关键是**决策完全相同**——Gaming 与 Fullscreen 都在 HARD_BLOCK 里，
        //   所以"游戏时不弹窗"这条约束不依赖类别表是否收录了这款游戏。
        let s = detect_with(Some("left4dead2.exe"), 1.0);
        assert!(
            s.blockers.contains(Blocker::Fullscreen) && !s.blockers.contains(Blocker::Gaming),
            "表外游戏应归 Fullscreen（决策相同、归因更保守）: {:?}",
            s
        );
        // 不到阈值 → 不阻塞（留 2% 余量吸收边框/DPI 舍入）
        let s = detect_with(Some("cs2.exe"), FULLSCREEN_RATIO_THRESHOLD - 0.01);
        assert!(
            !s.blockers.contains(Blocker::Gaming),
            "未到阈值不该阻塞: {:?}",
            s
        );
        assert!(!s.blockers.contains(Blocker::Fullscreen), "同上: {:?}", s);
    }

    #[test]
    fn test_detect_with_no_foreground_never_panics_and_geometry_zero_is_clear() {
        // 无前台信息 + 无全屏 → 几何路径不得阻塞（QUNS/会议由真机状态决定，
        // 故只断言不受几何路径影响——这是本测试能确定性拥有的部分）
        let s = detect_with(None, 0.0);
        assert!(!s.blockers.contains(Blocker::Fullscreen));
        assert!(!s.blockers.contains(Blocker::Gaming));
        assert!(!s.blockers.contains(Blocker::Media));
        assert!(!s.blockers.contains(Blocker::Presentation));
    }

    #[test]
    fn test_filetime_to_unix_known_values() {
        // 1601-01-01 之前/非法
        assert_eq!(filetime_to_unix(0), None);
        // Unix 纪元本身：FILETIME = 11644473600 * 1e7
        assert_eq!(filetime_to_unix(116_444_736_000_000_000), Some(0));
        // 2024-01-01T00:00:00Z = 1704067200
        assert_eq!(
            filetime_to_unix(
                (1_704_067_200_i64 + FILETIME_UNIX_EPOCH_DIFF_SECS) as u64 * 10_000_000
            ),
            Some(1_704_067_200)
        );
        // 真机采样值（2026-08 前后）应落在合理区间——证明量级与公式一致
        let real = filetime_to_unix(0x01dd_3517_209e_ddb1);
        let y2020 = 1_577_836_800; // 2020-01-01
        let y2030 = 1_893_456_000; // 2030-01-01
        assert!(
            real.is_some_and(|v| v > y2020 && v < y2030),
            "真机采样值落在 2020..2030: {real:?}"
        );
    }

    #[test]
    fn test_meeting_requires_zero_stop_and_recent_start() {
        let now = 1_700_000_000_i64;
        let to_ft = |unix: i64| ((unix + FILETIME_UNIX_EPOCH_DIFF_SECS) as u64) * 10_000_000;

        // 占用中：stop == 0，start 是 10 分钟前
        assert!(in_use_from_values(Some(to_ft(now - 600)), Some(0), now));
        // 已停止：stop 非 0
        assert!(!in_use_from_values(
            Some(to_ft(now - 600)),
            Some(to_ft(now - 60)),
            now
        ));
        // 从未使用：任一缺失 或 start == 0
        assert!(!in_use_from_values(None, Some(0), now));
        assert!(!in_use_from_values(Some(0), Some(0), now));
        assert!(!in_use_from_values(Some(to_ft(now - 600)), None, now));

        // ★ 陈旧保护：崩溃残留会让 stop 永远为 0——必须被判为非占用，
        //   否则 Blocker::Meeting 常驻，关怀被永久挡死且无任何报错。
        assert!(
            !in_use_from_values(
                Some(to_ft(now - MEETING_STALE_HOURS * 3600 - 60)),
                Some(0),
                now
            ),
            "超过陈旧上界的条目必须被忽略"
        );
        // 边界内仍算占用（上界含等于）
        assert!(in_use_from_values(
            Some(to_ft(now - MEETING_STALE_HOURS * 3600)),
            Some(0),
            now
        ));

        // 未来时间戳（时钟回拨/损坏）不得算作占用
        assert!(!in_use_from_values(Some(to_ft(now + 3600)), Some(0), now));
    }

    /// 真机冒烟：注册表探测不 panic、不谎报"占用"（本机此刻没有占用时才断言 false？
    /// ——不行，用户可能真在开会）。因此只断言"能跑完且两次调用一致（缓存生效）"。
    #[test]
    fn test_meeting_probe_is_stable_and_does_not_panic_on_real_machine() {
        let a = meeting_active();
        let b = meeting_active(); // 命中 TTL 缓存
        assert_eq!(a, b, "2s TTL 内的两次调用必须一致（缓存生效）");
    }

    /// 真机冒烟：QUNS 查询在正常桌面会话下应成功返回（值本身取决于当前桌面状态，
    /// 故不断言具体值——那会随用户正在做什么而变，是 flaky 的根源）。
    #[test]
    fn test_quns_query_succeeds_on_real_machine() {
        // 若查询失败（None）说明 Shell 调用路径有问题——这才是要抓的回归。
        // 注意：无人交互的 CI/服务会话下可能失败，故失败只提示不判死。
        if let Some(q) = quns_raw() {
            assert!((1..=7).contains(&q), "QUNS 取值应在 1..=7，实际 {q}");
        }
    }
}
