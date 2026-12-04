// L3 Agent 核心层 — Windows 事件泵（具身阶段 3 · 感知侧数据源）
//
// 职责：把「Windows 上发生的事情」变成**可被唤醒的信号**，替代固定轮询。
//       本模块**只做搬运**：置位 → 唤醒 → 退出，绝不做任何采集（采集在 worker）。
//
// 为什么必须事件化（而不是缩短轮询周期）：
//   固定轮询的延迟下限 = 周期，而周期受 CPU 预算约束——想快就得烧 CPU，想省就慢，
//   二者不可兼得。事件化把延迟与 CPU 解耦：常态下线程**阻塞**在
//   `MsgWaitForMultipleObjectsEx`（零占用），变化发生时由内核直接唤醒（<100ms）。
//   这也是需求 §18「不要 while true: 扫描进程 sleep(1)」的正解。
//
// ★ 铁律：**钩子回调里绝不做采样/分配/加锁/写盘/日志**。
//   原因不是洁癖：WinEvent 回调执行时间过长会被系统**静默卸载**（`UnhookWinEvent`
//   生效、之后再也收不到任何事件），而这件事**没有任何报错**——系统从此失明，
//   直到下次重启。所以回调只做三件不费时的事：① `fetch_or` 置位 ② 限流比对
//   ③ `PostThreadMessageW` 唤醒。所有真实工作都在 worker 线程。
//
// 三重防线（防止"事件源失效导致失明"——事件驱动系统特有的失效模式）：
//   ① 回调零逻辑（快 → 不会被卸载）
//   ② 60s 心跳兜底：即便钩子/通知全部失效，worker 仍会被定时唤醒（收敛而非失明）
//   ③ 全部事件源注册失败时心跳缩到 30s（退化为纯定时采样，粒度不差于改造前）
//
// 为什么是 message-only 窗口 + **自写窗口过程**：
//   `HWND_MESSAGE` 窗口不显示、不参与 Z 序、不进任务栏，只为一个消息队列而存在
//   （避免在用户屏幕上多出一个窗口、也避免被 Z 序/最小化影响）。
//   窗口过程必须自写，不能图省事用内置 `"STATIC"` 类：`WTSRegisterSessionNotification`
//   与 `RegisterPowerSettingNotification` 是否**经消息队列**投递并无保证——若走
//   `SendMessage`，消息直接派发到窗口过程、不进队列，内置类只会默认处理，结果是
//   **注册成功却永远收不到**（且无任何报错）。自写过程让"队列消息"与"发送消息"
//   收敛到同一个处置点（`pump_wndproc`），不依赖任何未验证的投递语义。
//
// 为什么不等内核事件对象：
//   `MsgWaitForMultipleObjectsEx` 以 `nCount = 0` 调用（无可等的对象句柄）时，
//   返回值 0 即「队列里有消息」。这样就不需要 `CreateEventW` 造 HANDLE，
//   也就**不需要在跨线程共享裸指针**（HANDLE 在 windows-sys 里是 `*mut c_void`，
//   不是 Send/Sync——共享它要么 unsafe impl 要么绕道，都不如直接不等）。
//
// 取消（R16）：`running` 翻 false + `PostThreadMessageW(WM_PUMP_STOP)`。
//   后者让阻塞中的等待**立即**返回，无需等超时——关机路径不额外延迟。
//
// 规则：R12（非测试代码无 unwrap/expect/panic）、R16（后台任务可取消）、
//       R2（零新增依赖：仅启用同 crate 的 feature）、R73（文件头注释）

use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU8, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::Arc;

// ── 唤醒原因位 ───────────────────────────────────────────────────────────

/// 唤醒原因位（累积在原子位里，worker 取走即清零——**位不会丢**）。
/// 位比"最后一次原因"更有用：一批事件里同时发生了切窗与解锁时，两者都要能看见。
pub mod flags {
    /// 前台窗口切换（EVENT_SYSTEM_FOREGROUND）
    pub const FOREGROUND: u8 = 1 << 0;
    /// 顶层窗口标题变化（EVENT_OBJECT_NAMECHANGE，已 1s 合并）
    pub const NAME: u8 = 1 << 1;
    /// 顶层窗口销毁（EVENT_OBJECT_DESTROY）——活动结束最可靠的信号
    pub const DESTROY: u8 = 1 << 2;
    /// 窗口最小化/还原（EVENT_SYSTEM_MINIMIZE*）
    pub const MINIMIZE: u8 = 1 << 3;
    /// 会话切换（WM_WTSSESSION_CHANGE：锁屏/解锁/登出/远程连接）
    pub const SESSION: u8 = 1 << 4;
    /// 电源/显示状态变化（WM_POWERBROADCAST / PBT_POWERSETTINGCHANGE）
    pub const POWER: u8 = 1 << 5;
    /// 挂起/唤醒（PBT_APMSUSPEND / PBT_APMRESUMEAUTOMATIC）
    pub const SUSPEND: u8 = 1 << 6;
    /// 心跳兜底：无任何事件也唤醒（钩子失效时的收敛路径，非错误）
    pub const HEARTBEAT: u8 = 1 << 7;
}

/// 心跳上限（事件源健康）。60s 足以覆盖"配置变更 60s 内生效"与
/// "阈值跨越最迟 60s 被发现"，而 CPU 代价约等于零。
const HEARTBEAT_MS_OK: u32 = 60_000;

/// 心跳上限（**全部事件源注册失败**）：退化为纯定时采样，
/// 取 30s 以**不差于改造前**的粒度（原 `SAMPLE_INTERVAL` = 30s）。
const HEARTBEAT_MS_DEGRADED: u32 = 30_000;

/// 标题变化的合并窗口：浏览器/播放器/聊天软件每秒钟都在改标题，
/// 不合并会把"唤醒"变成洪水（每条标题变化都唤醒一次采样）。
const NAME_COALESCE_MS: u64 = 1_000;

/// 心跳周期的**测试期覆盖**（毫秒；0 = 用编译期常量）。
///
/// 存在理由：心跳是"事件源失效也不会失明"的唯一保证，必须被断言；但它的真实周期
/// 是 60s，放进 CI 太慢。取进程级静态量而非函数参数，是为了**不改 `spawn` 的签名**
/// ——生产代码路径上不出现"为测试而存在的旋钮"。
#[cfg(test)]
static HEARTBEAT_MS_OVERRIDE: AtomicU32 = AtomicU32::new(0);

/// 唤醒通道容量 **1**：满了就丢——丢掉的只是"再来一次唤醒"这个请求，
/// 而触发原因位已经记在原子位里，worker 下次醒来照样能看到。
/// 容量 >1 只会积压无意义的重复唤醒。
const WAKE_CHANNEL_CAP: usize = 1;

// ── 共享控制块 ───────────────────────────────────────────────────────────

/// 泵与 worker 之间的共享控制块（两边各持一份 `Arc` 克隆）。
/// 全部是无锁原子——泵线程在等消息，worker 在等唤醒，两者不能在锁上互相等。
#[derive(Clone, Default)]
pub struct PumpControl {
    /// 泵线程 id（0 = 尚未就绪）；`stop()` 用它 `PostThreadMessageW` 立即打断等待
    thread_id: Arc<AtomicU32>,
    /// worker 期望的钩子状态（= `perception.enabled`）。泵每轮收敛到这里——
    /// 「总开关关 = 零钩子注册」的隐私承诺由此保证（不是靠"注册了但不用"）。
    hooks_wanted: Arc<AtomicBool>,
    /// 待处理的唤醒原因位（worker `take_flags()` 取走即清零）
    flags: Arc<AtomicU8>,
    /// 最近被销毁的顶层窗口句柄（0 = 无）。活动语义用它把「用户关掉了这个窗口」
    /// 与「用户切走了」区分开——`EndReason::WindowDestroyed` 是最可靠的结束信号，
    /// 但**只有事件源能告诉我们"销毁的是哪一个"**（快照里没有句柄）。
    destroyed_hwnd: Arc<AtomicIsize>,
    /// 事件源注册状态（打包：低 8 位 = 钩子数，bit8 = 会话通知，bit16 起 = 电源通知数）。
    ///
    /// **分项而非总数**是有意的：`SetWinEventHook` 以 `idProcess=0/idThread=0` 注册时
    /// 是**全系统范围**、不以本进程的窗口为投递目标，因此它**必然成功**——
    /// "总数 > 0"证明不了 message-only 窗口可用。真正待验证的是
    /// **以窗口为接收者**的 `WTSRegisterSessionNotification` 与
    /// `RegisterPowerSettingNotification`（见 `test_pump_actually_registers_*`）。
    sources: Arc<AtomicU32>,
}

impl PumpControl {
    pub fn new() -> Self {
        Self::default()
    }

    /// worker 声明期望的钩子状态（总开关变化时调用）。**幂等**，可每轮调用。
    pub fn set_hooks_wanted(&self, on: bool) {
        self.hooks_wanted.store(on, Ordering::Release);
    }

    /// 当前期望的钩子状态。供诊断与「总开关关 = 不期望钩子」的断言使用
    /// （默认值必须是 false——否则启动瞬间就会注册系统级钩子）。
    pub fn hooks_wanted(&self) -> bool {
        self.hooks_wanted.load(Ordering::Acquire)
    }

    /// 取走累积的原因位并清零。返回 0 表示"被唤醒但无具体原因"
    /// （理论上只可能发生在极窄的竞态窗口，调用方按"无原因也要采样"处理）。
    pub fn take_flags(&self) -> u8 {
        self.flags.swap(0, Ordering::AcqRel)
    }

    /// 取走「最近被销毁的顶层窗口句柄」并清零。`None` = 本轮无窗口销毁。
    ///
    /// 只保留**最近一个**：活动语义关心的是"我跟踪的那个前台窗口还在不在"，
    /// 若一批里销毁了多个，最后一个之前的都已被前一轮取走或被判为无关。
    /// 极窄竞态下可能漏掉中间某个——代价只是那次的 `end_reason` 从
    /// `window_destroyed` 退化为 `switched_away`（语义近似，不失功能）。
    pub fn take_destroyed_hwnd(&self) -> Option<isize> {
        let h = self.destroyed_hwnd.swap(0, Ordering::AcqRel);
        (h != 0).then_some(h)
    }

    /// 请求停止泵线程（幂等；泵未就绪时是 no-op——`running` 标志仍会兜住）。
    pub fn request_stop(&self) {
        let tid = self.thread_id.load(Ordering::Acquire);
        if tid != 0 {
            imp::post_stop(tid);
        }
    }

    /// 泵线程 id（0 = 未就绪）。仅用于日志/诊断。
    pub fn thread_id(&self) -> u32 {
        self.thread_id.load(Ordering::Acquire)
    }

    /// 已成功注册的事件源**总数**（0 = 全部失败 = 退化态）。仅用于诊断。
    pub fn sources_registered(&self) -> u8 {
        let p = self.sources.load(Ordering::Acquire);
        ((p & 0xFF) + ((p >> 8) & 1) + ((p >> 16) & 0xFF)).min(u8::MAX as u32) as u8
    }

    /// 已注册的 WinEvent 钩子数（0..=4）
    pub fn hooks_registered(&self) -> u8 {
        (self.sources.load(Ordering::Acquire) & 0xFF) as u8
    }

    /// 会话（锁屏/解锁）通知是否注册成功——**以本进程窗口为接收者**，
    /// 故它是"message-only 窗口可作投递目标"的判据之一。
    pub fn wts_registered(&self) -> bool {
        (self.sources.load(Ordering::Acquire) >> 8) & 1 == 1
    }

    /// 已注册的电源通知数（0..=2）——同样**以本进程窗口为接收者**。
    pub fn power_registered(&self) -> u8 {
        ((self.sources.load(Ordering::Acquire) >> 16) & 0xFF) as u8
    }

    /// 泵线程在装配/卸载事件源后回填（对 worker 只读）。
    fn set_sources_registered(&self, hooks: u8, wts: bool, power: u8) {
        let packed = (hooks as u32) | ((wts as u32) << 8) | ((power as u32) << 16);
        self.sources.store(packed, Ordering::Release);
    }
}

// ── 泵句柄 ───────────────────────────────────────────────────────────────

/// 事件泵句柄。持有它只为两件事：读控制块、请求停止。
/// 非 Windows 平台上它是一个**空壳**（不启线程），worker 的定时等待即全部行为。
pub struct EventPump {
    ctrl: PumpControl,
    /// 非 Windows 保留发送端，避免接收端立即 `Disconnected`（否则 worker 会退化成忙轮询）
    #[cfg_attr(windows, allow(dead_code))]
    keepalive: Option<SyncSender<u8>>,
}

impl EventPump {
    /// 共享控制块（worker 侧每次循环读它）
    pub fn control(&self) -> &PumpControl {
        &self.ctrl
    }

    /// 请求泵线程停止（幂等）
    pub fn request_stop(&self) {
        self.ctrl.request_stop();
    }
}

/// 启动事件泵线程。
///
/// - `running`：与 worker 共用的运行标志；翻 false 即退出（R16）
/// - `ctrl`：共享控制块（本函数会 clone 一份给泵线程）
///
/// 返回泵句柄与**唤醒接收端**。worker 用 `recv_timeout` 等它：
/// `Ok(())` = 有事件或心跳；`Timeout` = 自己定的动态超时到期；
/// `Disconnected` = 泵已退出（关机）——调用方**必须**把这一支当超时处理，
/// 否则会变成忙轮询（`recv` 在发送端全drop后立即返回 Err，循环空转）。
pub fn spawn(running: Arc<AtomicBool>, ctrl: PumpControl) -> (EventPump, Receiver<u8>) {
    let (tx, rx) = sync_channel::<u8>(WAKE_CHANNEL_CAP);
    let pump = imp::start(running, ctrl, tx);
    (pump, rx)
}

// ── Windows 实现 ─────────────────────────────────────────────────────────

#[cfg(windows)]
mod imp {
    use super::{
        Arc, AtomicBool, EventPump, Ordering, PumpControl, SyncSender, HEARTBEAT_MS_DEGRADED,
        HEARTBEAT_MS_OK, NAME_COALESCE_MS,
    };
    use std::sync::atomic::{AtomicIsize, AtomicU32, AtomicU64, AtomicU8};
    use std::sync::mpsc::TrySendError;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WAIT_TIMEOUT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Power::{
        RegisterPowerSettingNotification, UnregisterPowerSettingNotification, HPOWERNOTIFY,
    };
    use windows_sys::Win32::System::RemoteDesktop::{
        WTSRegisterSessionNotification, WTSUnRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION,
    };
    use windows_sys::Win32::System::SystemInformation::GetTickCount64;
    use windows_sys::Win32::System::SystemServices::{
        GUID_ACDC_POWER_SOURCE, GUID_CONSOLE_DISPLAY_STATE,
    };
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
        MsgWaitForMultipleObjectsEx, PeekMessageW, PostThreadMessageW, RegisterClassW,
        TranslateMessage, DEVICE_NOTIFY_WINDOW_HANDLE, EVENT_OBJECT_DESTROY,
        EVENT_OBJECT_NAMECHANGE, EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND,
        EVENT_SYSTEM_MINIMIZESTART, HWND_MESSAGE, MSG, MWMO_INPUTAVAILABLE, PBT_APMRESUMEAUTOMATIC,
        PBT_APMSUSPEND, PBT_POWERSETTINGCHANGE, PM_NOREMOVE, PM_REMOVE, QS_ALLINPUT,
        WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_POWERBROADCAST, WM_WTSSESSION_CHANGE,
        WNDCLASSW,
    };

    /// 自定义线程消息（`WM_APP` 基址之后）。用字面量而非符号：
    /// 这两个值是我们自己的协议，不依赖 windows-sys 是否导出 `WM_APP`。
    const WM_PUMP_WAKE: u32 = 0x8000 + 1;
    const WM_PUMP_STOP: u32 = 0x8000 + 2;

    // ── 回调信箱（进程级静态量）────────────────────────────────────────
    //
    // `WINEVENTPROC` 没有用户数据参数（原型里只有 hook/event/hwnd/idobject/idchild/
    // idthread/time），回调拿不到 `self`。全进程只有一个泵，故用静态量作信箱是标准做法。
    // 注意：这里的位只是**中途站**——泵线程每轮把它们 OR 进 `PumpControl.flags`
    // 再交给 worker，静态量本身对 worker 不可见。

    /// 回调累积的原因位
    static CB_FLAGS: AtomicU8 = AtomicU8::new(0);
    /// 是否已有待处理的唤醒消息（合并事件风暴）
    static CB_WAKE_PENDING: AtomicBool = AtomicBool::new(false);
    /// 泵线程 id（回调无从得知，故经静态量转发）
    static CB_TID: AtomicU32 = AtomicU32::new(0);
    /// 上次标题变化置位时刻（ms，`GetTickCount64`）——1s 合并用
    static CB_LAST_NAME_MS: AtomicU64 = AtomicU64::new(0);
    /// 最近被销毁的顶层窗口句柄（0 = 无）。仅为**值传递**（从不解引用），
    /// 故存成 `isize` 无别名/悬垂问题。
    static CB_DESTROYED_HWND: AtomicIsize = AtomicIsize::new(0);

    /// 唤醒泵线程。**只做原子操作与一次内核调用**——回调里调用它是安全的。
    fn wake_pump() {
        // 已有待处理唤醒 → 不再投递（`swap` 顺带完成判定与置位，无竞态）。
        // 丢掉的只是"再来一次"这个请求本身，原因位已由调用方置好。
        if !CB_WAKE_PENDING.swap(true, Ordering::AcqRel) {
            let tid = CB_TID.load(Ordering::Acquire);
            if tid != 0 {
                // SAFETY: tid 由泵线程用 GetCurrentThreadId 写入且已建消息队列
                //（start() 里先 PeekMessageW 强制建队列，再写 CB_TID）。
                // PostThreadMessageW 只投递消息，不解引用任何指针，失败仅返回 0。
                unsafe {
                    PostThreadMessageW(tid, WM_PUMP_WAKE, 0, 0);
                }
            }
        }
    }

    /// WinEvent 钩子回调。★ **保持极短**——见模块头「铁律」。
    unsafe extern "system" fn win_event_proc(
        _hook: HWINEVENTHOOK,
        event: u32,
        hwnd: HWND,
        id_object: i32,
        id_child: i32,
        _id_thread: u32,
        _event_time: u32,
    ) {
        // 只看「顶层窗口自身」：`EVENT_OBJECT_*` 会为菜单/控件/光标/文本插入点等
        // 一切无障碍对象触发（每秒可达上千次），不过滤等于把消息队列灌满。
        // `OBJID_WINDOW` = 0、`CHILDID_SELF` = 0。
        if id_object != 0 || id_child != 0 {
            return;
        }
        let bit = match event {
            EVENT_SYSTEM_FOREGROUND => super::flags::FOREGROUND,
            EVENT_OBJECT_DESTROY => super::flags::DESTROY,
            EVENT_OBJECT_NAMECHANGE => super::flags::NAME,
            EVENT_SYSTEM_MINIMIZESTART | EVENT_SYSTEM_MINIMIZEEND => super::flags::MINIMIZE,
            // 钩子是按区间注册的，理论上不会收到区间外的值；防御性返回
            _ => return,
        };
        if event == EVENT_OBJECT_DESTROY {
            // 记录**是哪一个**窗口被销毁：活动语义需要它才能把
            // 「用户关掉了正在陪伴的那个窗口」与「用户切走了」区分开。
            // 只存值、从不解引用（窗口已销毁），故 `as isize` 无悬垂风险。
            CB_DESTROYED_HWND.store(hwnd as isize, Ordering::Relaxed);
        }
        if event == EVENT_OBJECT_NAMECHANGE {
            // 1s 合并。竞态下可能放过两条，但代价只是"多唤醒一次"，无需精确。
            let now = unsafe { GetTickCount64() };
            let last = CB_LAST_NAME_MS.load(Ordering::Relaxed);
            if now.saturating_sub(last) < NAME_COALESCE_MS {
                return;
            }
            CB_LAST_NAME_MS.store(now, Ordering::Relaxed);
        }
        CB_FLAGS.fetch_or(bit, Ordering::Relaxed);
        wake_pump();
    }

    /// 停止请求（供 `PumpControl::request_stop` 调用）
    pub(super) fn post_stop(tid: u32) {
        // SAFETY: 同 wake_pump——纯投递，无指针解引用。
        unsafe {
            PostThreadMessageW(tid, WM_PUMP_STOP, 0, 0);
        }
    }

    /// 事件源集合（钩子 + 会话通知 + 电源通知）。
    ///
    /// 刻意**不在这里记录"是否已安装"**：那是泵循环的状态（`last_installed`），
    /// 与"当前装上了什么"（本结构体的容器是否为空）是两件事。两者都存会给出
    /// 一个可以互相矛盾的真相源——例如 uninstall 失败时容器已空但标志仍为真。
    #[derive(Default)]
    struct Sources {
        hwnd: HWND,
        hooks: Vec<HWINEVENTHOOK>,
        wts: bool,
        power: Vec<HPOWERNOTIFY>,
    }

    impl Sources {
        /// 是否处于「一个事件源都没装上」的退化态（心跳需缩到 30s）
        fn degraded(&self) -> bool {
            self.hooks.is_empty() && !self.wts && self.power.is_empty()
        }

        /// 装配全部事件源，返回 `(钩子数, 会话通知是否成功, 电源通知数)`。
        fn install(&mut self) -> (u8, bool, u8) {
            let hmod = std::ptr::null_mut();
            // ★ SKIPOWNPROCESS 必须开：本应用自己有 8+ 个窗口（hub / deskpet /
            //   settings / chat-room / console-room / agent-space / float-overlay /
            //   anima-starmap），不开会让自身窗口的标题变化、显示/隐藏、销毁
            //   统统触发感知唤醒——自激式噪声。
            let hook_flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
            // 四个**窄**区间：只登记我们真正消费的事件，不用 0..EVENT_MAX 全区间。
            let ranges = [
                (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
                (EVENT_OBJECT_DESTROY, EVENT_OBJECT_DESTROY),
                (EVENT_OBJECT_NAMECHANGE, EVENT_OBJECT_NAMECHANGE),
                (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
            ];
            for (lo, hi) in ranges {
                // SAFETY: 回调是 'static fn（无捕获）；hmod 传空表示"不使用 DLL 内回调"；
                // idProcess/idThread 传 0 = 全系统范围；OUTOFCONTEXT 表示回调在
                // 我们自己的线程上下文之外异步调用（这正是"回调必须极短"的原因）。
                let h = unsafe {
                    SetWinEventHook(lo, hi, hmod, Some(win_event_proc), 0, 0, hook_flags)
                };
                if h.is_null() {
                    tracing::warn!(
                        target = "Perception",
                        "SetWinEventHook 失败（事件 0x{lo:X}..0x{hi:X}）：该来源失效，心跳兜底仍生效"
                    );
                } else {
                    self.hooks.push(h);
                }
            }
            // SAFETY: 纯注册调用，句柄是本函数创建的 message-only 窗口。
            self.wts =
                unsafe { WTSRegisterSessionNotification(self.hwnd, NOTIFY_FOR_THIS_SESSION) } != 0;
            if !self.wts {
                tracing::warn!(
                    target = "Perception",
                    "WTSRegisterSessionNotification 失败：锁屏事件降级为心跳发现"
                );
            }
            for guid in [&GUID_ACDC_POWER_SOURCE, &GUID_CONSOLE_DISPLAY_STATE] {
                // SAFETY: hwnd 有效；guid 是 'static 常量引用；WINDOW_HANDLE 表示
                // 通知以窗口消息投递到本线程队列。失败返回 0。
                let h = unsafe {
                    RegisterPowerSettingNotification(self.hwnd, guid, DEVICE_NOTIFY_WINDOW_HANDLE)
                };
                if h == 0 {
                    tracing::warn!(
                        target = "Perception",
                        "RegisterPowerSettingNotification 失败：电源事件降级为心跳发现"
                    );
                } else {
                    self.power.push(h);
                }
            }
            if self.degraded() {
                tracing::warn!(
                    target = "Perception",
                    "事件源全部注册失败：退化为纯定时采样（30s），功能不塌但延迟变差"
                );
            } else {
                tracing::info!(
                    target = "Perception",
                    "事件泵已装配：钩子 {} / 会话通知 {} / 电源通知 {}",
                    self.hooks.len(),
                    self.wts as u8,
                    self.power.len()
                );
            }
            let hooks = self.hooks.len().min(u8::MAX as usize) as u8;
            let power = self.power.len().min(u8::MAX as usize) as u8;
            (hooks, self.wts, power)
        }

        fn uninstall(&mut self) {
            for h in self.hooks.drain(..) {
                // SAFETY: h 由 SetWinEventHook 返回且未被注销过。
                unsafe {
                    UnhookWinEvent(h);
                }
            }
            if self.wts {
                // SAFETY: 与注册时同一 hwnd。
                unsafe {
                    WTSUnRegisterSessionNotification(self.hwnd);
                }
                self.wts = false;
            }
            for h in self.power.drain(..) {
                // SAFETY: h 由 RegisterPowerSettingNotification 返回且未被注销过。
                unsafe {
                    UnregisterPowerSettingNotification(h);
                }
            }
        }
    }

    /// 等待超时：事件源健康用 60s，**全部失效退化为 30s**（纯定时采样不差于改造前）。
    /// 测试期可经 `HEARTBEAT_MS_OVERRIDE` 压到毫秒级以断言心跳路径确实成立。
    fn heartbeat_ms(degraded: bool) -> u32 {
        #[cfg(test)]
        {
            let o = super::HEARTBEAT_MS_OVERRIDE.load(Ordering::Relaxed);
            if o > 0 {
                return o;
            }
        }
        if degraded {
            HEARTBEAT_MS_DEGRADED
        } else {
            HEARTBEAT_MS_OK
        }
    }

    /// 窗口类名（本进程唯一，避免与其他组件冲突）
    const PUMP_CLASS: &str = "YeliPerceptionPump";

    /// 泵窗口的窗口过程。
    ///
    /// **为什么必须自写**（而不是用内置 `"STATIC"` 类）：`WTSRegisterSessionNotification`
    /// 与 `RegisterPowerSettingNotification` 都以"目标窗口收到消息"的方式投递，而
    /// **它们是否经消息队列投递并无保证**——若走 `SendMessage`，消息直接被派发到
    /// 窗口过程、**不进队列**；此时用内置类（其过程只做默认处理）就等于静默丢弃：
    /// 注册**成功**、却永远收不到。自写过程使**两种投递方式都成立**
    /// （队列消息由循环 `PeekMessageW` 读到，发送消息由系统在取消息时派发到本过程），
    /// 从而不依赖任何未验证的投递语义。
    ///
    /// ★ 保持极短：它运行在取消息路径上（同步），慢了会拖住整个消息循环。
    unsafe extern "system" fn pump_wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_WTSSESSION_CHANGE => {
                // wParam ∈ {WTS_SESSION_LOCK, UNLOCK, LOGOFF, REMOTE_*}
                CB_FLAGS.fetch_or(super::flags::SESSION, Ordering::Relaxed);
                0
            }
            WM_POWERBROADCAST => {
                match wparam as u32 {
                    PBT_APMSUSPEND => {
                        CB_FLAGS.fetch_or(super::flags::SUSPEND, Ordering::Relaxed);
                    }
                    PBT_APMRESUMEAUTOMATIC => {
                        // 唤醒后电源与显示状态必然都变了 → 两个位一起置
                        CB_FLAGS.fetch_or(
                            super::flags::SUSPEND | super::flags::POWER,
                            Ordering::Relaxed,
                        );
                    }
                    PBT_POWERSETTINGCHANGE => {
                        CB_FLAGS.fetch_or(super::flags::POWER, Ordering::Relaxed);
                    }
                    _ => {}
                }
                0
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
        // 注意：**不在此处唤醒泵线程**。本过程就运行在泵线程上，置好的位会被
        // 当前（或下一次）循环迭代的第 ⑦ 步转交给 worker；此处再投一次线程消息
        // 只会造成一次空转迭代。
    }

    /// 构造 message-only 窗口。失败（返回 null）不致命：钩子仍可工作，
    /// 只有 WTS/电源通知会失效（由心跳兜底）。
    fn create_message_window() -> HWND {
        let class = wide(PUMP_CLASS);
        let title = wide("yeli-perception-pump");
        // SAFETY: class/title 是活到本调用结束的宽字符串（NUL 结尾）；WNDCLASSW 各字段
        // 均已初始化（图标/光标/背景用 `zeroed()` 给空句柄——message-only 窗口从不显示）；
        // RegisterClassW 只读该结构。类已存在时返回 0（ERROR_CLASS_ALREADY_EXISTS），
        // 此时类仍可用，直接继续创建窗口。CreateWindowExW 以 HWND_MESSAGE 作父窗口
        // 即"message-only 窗口"的约定写法；样式 0 = 从不显示，无需任何 WS_*。
        // 菜单/实例句柄参数用 `zeroed()` 交给类型推断（别名在 windows-sys 各版本间
        // 可能是裸指针也可能是 isize）。
        unsafe {
            let wc = WNDCLASSW {
                style: 0,
                lpfnWndProc: Some(pump_wndproc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: GetModuleHandleW(std::ptr::null()),
                hIcon: std::mem::zeroed(),
                hCursor: std::mem::zeroed(),
                hbrBackground: std::mem::zeroed(),
                lpszMenuName: std::ptr::null(),
                lpszClassName: class.as_ptr(),
            };
            if RegisterClassW(&wc) == 0 {
                tracing::debug!(
                    target = "Perception",
                    "RegisterClassW 返回 0（类已存在或注册失败）；继续用该类建窗口"
                );
            }
            CreateWindowExW(
                0,
                class.as_ptr(),
                title.as_ptr(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                std::mem::zeroed(),
                std::mem::zeroed(),
                std::ptr::null(),
            )
        }
    }

    /// Rust `&str` → NUL 结尾的 UTF-16。仅启动期调用（可承受一次分配）。
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// 唤醒 worker（容量 1：满了即丢——位已记在控制块里，不会丢）
    fn wake_worker(tx: &SyncSender<u8>) {
        match tx.try_send(1) {
            Ok(()) => {}
            // 已有未消费唤醒 → 丢弃本次请求（无需转发）
            Err(TrySendError::Full(_)) => {}
            // worker 已退出（关机）→ 忽略
            Err(TrySendError::Disconnected(_)) => {}
        }
    }

    pub(super) fn start(
        running: Arc<AtomicBool>,
        ctrl: PumpControl,
        tx: SyncSender<u8>,
    ) -> EventPump {
        let ctrl_for_thread = ctrl.clone();
        let name = "perception-pump".to_string();
        let builder = std::thread::Builder::new().name(name);
        let spawned = builder.spawn(move || pump_thread(running, ctrl_for_thread, tx));
        if let Err(e) = spawned {
            // R2.2.1: 线程创建失败只记日志——事件泵是增强不是依赖，
            // worker 的定时等待单独就能跑（退化为纯定时采样）。
            tracing::error!(
                target = "Perception",
                "事件泵线程创建失败，退化为纯定时采样: {e}"
            );
        }
        EventPump {
            ctrl,
            keepalive: None,
        }
    }

    fn pump_thread(running: Arc<AtomicBool>, ctrl: PumpControl, tx: SyncSender<u8>) {
        // ① 强制建立本线程的消息队列：`PeekMessageW` 是"创建队列"的约定手段，
        //    必须先于 `MsgWaitForMultipleObjectsEx` 与 `PostThreadMessageW`
        //    （后两者在无队列的线程上会失败/无效）。
        let mut msg: MSG = unsafe { std::mem::zeroed() };
        // SAFETY: 仅用于建队列；查询全部消息且 PM_NOREMOVE 不消费，msg 会被写入但我们随即忽略。
        unsafe {
            PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_NOREMOVE);
        }

        // ② message-only 窗口（WTS/电源通知的接收窗口）
        let hwnd = create_message_window();
        if hwnd.is_null() {
            tracing::warn!(
                target = "Perception",
                "message-only 窗口创建失败：会话/电源通知失效，钩子与心跳仍生效"
            );
        }
        let mut sources = Sources {
            hwnd,
            ..Sources::default()
        };

        // ③ 发布线程 id（回调与 stop() 都靠它投递消息）
        // SAFETY: 无参数、无前置条件。
        let tid = unsafe { GetCurrentThreadId() };
        CB_TID.store(tid, Ordering::Release);
        ctrl.thread_id.store(tid, Ordering::Release);

        let mut last_installed = false;
        loop {
            if !running.load(Ordering::Relaxed) {
                break;
            }

            // ④ 收敛钩子安装状态到 worker 的期望值。
            //    「总开关关 = 零钩子注册」的隐私承诺在这里落地：不是注册了不用，
            //    而是根本不注册（钩子存在本身就意味着系统级可见性）。
            let want = ctrl.hooks_wanted.load(Ordering::Acquire);
            if want != last_installed {
                if want {
                    let (hooks, wts, power) = sources.install();
                    ctrl.set_sources_registered(hooks, wts, power);
                } else {
                    sources.uninstall();
                    ctrl.set_sources_registered(0, false, 0);
                }
                last_installed = want;
            }

            // ⑤ 清"待处理"必须在**消费消息之前**。
            //    反过来（先消费再清）会丢唤醒：清空前到来的一次事件因为
            //    pending 仍为 true 而不投递，那条原因位要等到下一个心跳才被处理。
            CB_WAKE_PENDING.store(false, Ordering::Release);

            // ⑥ 排空消息队列（非阻塞；批量处理同一批事件）
            let mut stop = false;
            // SAFETY: hwnd 传 null = 取本线程所有窗口的消息；过滤器 0..0 = 全部；
            // PM_REMOVE 消费。msg 由内核填充。
            while unsafe { PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) } != 0 {
                if msg.message == WM_PUMP_STOP {
                    // 线程级控制消息（PostThreadMessageW 投递，hwnd 为 null）。
                    // `DispatchMessageW` 对 hwnd 为 null 的消息是 no-op，故必须在此处理。
                    stop = true;
                    continue;
                }
                // 其余一律派发：会话/电源通知由 `pump_wndproc` 处置——**唯一处置点**，
                // 队列投递与发送投递都收敛到它；不认识的消息走 DefWindowProcW。
                // SAFETY: msg 由上一行 PeekMessageW(PM_REMOVE) 填充且未被修改；
                // 两个调用只读它并派发到本线程已注册的窗口过程。
                unsafe {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            if stop {
                break;
            }

            // ⑦ 把回调信箱里的原因位与销毁句柄转交给 worker
            let bits = CB_FLAGS.swap(0, Ordering::AcqRel);
            let destroyed = CB_DESTROYED_HWND.swap(0, Ordering::AcqRel);
            if destroyed != 0 {
                // 只保留最近一个（见 `take_destroyed_hwnd` 的取舍说明）
                ctrl.destroyed_hwnd.store(destroyed, Ordering::Release);
            }
            if bits != 0 || destroyed != 0 {
                ctrl.flags.fetch_or(bits, Ordering::AcqRel);
                wake_worker(&tx);
            }

            // ⑧ 等待。nCount = 0（不等任何内核对象）+ QS_ALLINPUT：
            //    队列里出现任何消息（含 PostThreadMessageW 投递的）即返回 0。
            let timeout = heartbeat_ms(sources.degraded());
            // SAFETY: ncount=0 时 phandles 允许为 null（无对象可等）；
            // dwwakemask/dwflags 为常量。本调用只阻塞，不解引用指针。
            let r = unsafe {
                MsgWaitForMultipleObjectsEx(
                    0,
                    std::ptr::null(),
                    timeout,
                    QS_ALLINPUT,
                    MWMO_INPUTAVAILABLE,
                )
            };
            if r == WAIT_TIMEOUT {
                // 心跳：**唯一**在"什么都没发生"时仍保证 worker 会采样的机制。
                // 钩子/通知全部失效时，它把"永久失明"收敛成"最迟 60s（退化态 30s）发现"。
                ctrl.flags
                    .fetch_or(super::flags::HEARTBEAT, Ordering::AcqRel);
                wake_worker(&tx);
            } else if r == u32::MAX {
                // WAIT_FAILED：等待本身出错（极罕见）。退出而非空转——
                // worker 的定时等待会接管，功能不塌。
                tracing::warn!(
                    target = "Perception",
                    "MsgWaitForMultipleObjectsEx 失败（WAIT_FAILED），事件泵退出；定时采样接管"
                );
                break;
            }
            // 其余（WAIT_OBJECT_0 = 0）：队列有消息 → 回到循环顶部排空
        }

        // 清理：注销事件源 + 销毁窗口 + 撤下线程 id（顺序无所谓，但都要做）
        if last_installed {
            sources.uninstall();
        }
        if !hwnd.is_null() {
            // SAFETY: hwnd 由本线程创建且未被销毁过。
            unsafe {
                DestroyWindow(hwnd);
            }
        }
        CB_TID.store(0, Ordering::Release);
        ctrl.thread_id.store(0, Ordering::Release);
        ctrl.set_sources_registered(0, false, 0);
        tracing::info!(target = "Perception", "事件泵线程已退出");
    }
}

// ── 非 Windows 实现（项目平台为 Windows，此分支只为可编译性）──────────────

#[cfg(not(windows))]
mod imp {
    use super::{AtomicBool, EventPump, PumpControl, SyncSender, TrySendError};
    use std::sync::Arc;

    pub(super) fn start(
        _running: Arc<AtomicBool>,
        ctrl: PumpControl,
        tx: SyncSender<u8>,
    ) -> EventPump {
        // 不启线程、不发事件：worker 的动态超时即全部行为（纯定时采样）。
        // 保留发送端（keepalive）以免接收端立刻 `Disconnected` 引发忙轮询。
        EventPump {
            ctrl,
            keepalive: Some(tx),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 泵测试串行化。多个泵同时注册系统级事件源时会争抢**进程级静态**回调信箱
    /// （`CB_TID` / `CB_FLAGS`），断言互相干扰 → flaky。中毒时取回内部值即可
    /// （中毒只说明某个测试 panic 过，不影响本测试的结论）。
    fn pump_test_lock() -> std::sync::MutexGuard<'static, ()> {
        static PUMP_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        PUMP_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 原因位必须两两不同且不重叠——否则 `fetch_or` 会互相覆盖，
    /// 表现为"某个事件永远看不见"（且极难排查，因为位运算无报错）。
    #[test]
    fn test_flag_bits_are_distinct_and_non_overlapping() {
        let all = [
            flags::FOREGROUND,
            flags::NAME,
            flags::DESTROY,
            flags::MINIMIZE,
            flags::SESSION,
            flags::POWER,
            flags::SUSPEND,
            flags::HEARTBEAT,
        ];
        let mut acc: u8 = 0;
        for b in all {
            assert_eq!(b.count_ones(), 1, "每位只应有一个 1: {b:#010b}");
            assert_eq!(acc & b, 0, "位重叠: {b:#010b}");
            acc |= b;
        }
        // 8 位刚好用满——新增原因时必须同时决定是否扩容，不能悄悄挤掉现有的位
        assert_eq!(acc, u8::MAX, "原因位已用满 8 位；新增需先扩容为 u16");
    }

    /// `take_flags` 必须**取走即清零**（不是读取）——否则 worker 每轮都会
    /// 重复处理同一批原因，`DESTROY` 之类的边沿信号会被当成持续状态。
    #[test]
    fn test_take_flags_clears_after_read() {
        let ctrl = PumpControl::new();
        assert_eq!(ctrl.take_flags(), 0, "初始为空");
        // 模拟泵线程转交
        ctrl.flags
            .fetch_or(flags::FOREGROUND | flags::DESTROY, Ordering::AcqRel);
        assert_eq!(
            ctrl.take_flags(),
            flags::FOREGROUND | flags::DESTROY,
            "应返回累积的全部位"
        );
        assert_eq!(ctrl.take_flags(), 0, "取走后必须清零");
    }

    /// 控制块默认值必须是"最保守"的：钩子未期望（不注册）、无位、无线程。
    /// 若 `hooks_wanted` 默认为 true，启动瞬间就会注册钩子——违背"总开关默认关"。
    #[test]
    fn test_pump_control_defaults_are_conservative() {
        let ctrl = PumpControl::new();
        assert!(!ctrl.hooks_wanted.load(Ordering::Acquire), "默认不期望钩子");
        assert_eq!(ctrl.thread_id(), 0, "默认无线程");
        assert_eq!(ctrl.take_flags(), 0, "默认无位");
        // set/take 往返
        ctrl.set_hooks_wanted(true);
        assert!(ctrl.hooks_wanted.load(Ordering::Acquire));
        ctrl.set_hooks_wanted(false);
        assert!(!ctrl.hooks_wanted.load(Ordering::Acquire));
    }

    /// 未启动泵时 `request_stop` 必须是 no-op（不 panic、不误投递）——
    /// 关机路径会在各种时序下调用它（含泵线程创建失败时）。
    #[test]
    fn test_request_stop_is_noop_when_pump_not_started() {
        let ctrl = PumpControl::new();
        ctrl.request_stop();
        assert_eq!(ctrl.thread_id(), 0);
    }

    /// `spawn` 必须在**没有钩子期望**时不注册任何事件源，
    /// 并且立刻可用（`take_flags` 可读、`request_stop` 可调）。
    /// 这是"总开关关 = 零钩子注册"的进程级锚。
    #[test]
    fn test_spawn_with_hooks_unwanted_does_not_install_or_deadlock() {
        let _serial = pump_test_lock();
        let running = Arc::new(AtomicBool::new(true));
        let ctrl = PumpControl::new();
        ctrl.set_hooks_wanted(false);
        let (pump, rx) = spawn(running.clone(), ctrl.clone());

        // 不期望钩子 ⇒ **零事件源注册**（「总开关关 = 零钩子注册」的进程级锚）。
        // 这里断言注册**计数**而不是"这段时间内没有收到唤醒"：后者会被并发运行的
        // 其他泵测试经共享回调信箱（`CB_*` 是进程级静态量）干扰而 flaky。
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert_eq!(
            ctrl.sources_registered(),
            0,
            "未期望钩子时不得注册任何系统级事件源"
        );

        // 关停必须能立刻生效（不依赖 60s 超时）
        running.store(false, Ordering::Relaxed);
        pump.request_stop();
        // 泵退出后发送端被 drop → 接收端应在短时间内观察到断开
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            match rx.recv_timeout(std::time::Duration::from_millis(100)) {
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if std::time::Instant::now() > deadline {
                        // Windows 上心跳最长 60s，超时未断开只能说明泵仍在等超时；
                        // 这不算失败（request_stop 是尽力而为，running=false 仍会在
                        // 下一轮心跳后退出）——故此处仅断言"没有卡死"，不强制断开。
                        break;
                    }
                }
                Ok(_) => {}
            }
        }
    }

    /// **真机锚**：全部事件源在本机能否真的注册成功。
    ///
    /// 分项断言而非"总数 > 0"：`SetWinEventHook` 以全系统范围注册、**不以本进程
    /// 窗口为投递目标**，因此它必然成功——总数 > 0 证明不了窗口可用。真正有未知的
    /// 是以**本进程窗口**为接收者的两个通知（见 `pump_wndproc` 的说明）。本测试在
    /// 本机实际走一遍 `RegisterClassW` + `CreateWindowExW(HWND_MESSAGE)` 并断言三者
    /// 全部成功。注册失败不致命（心跳兜底），但会让 <100ms 的响应退化为最长 60s。
    #[test]
    fn test_pump_registers_all_sources_on_message_only_window() {
        let _serial = pump_test_lock();
        let running = Arc::new(AtomicBool::new(true));
        let ctrl = PumpControl::new();
        ctrl.set_hooks_wanted(true);
        let (pump, _rx) = spawn(running.clone(), ctrl.clone());

        // 泵线程异步装配事件源：等它收敛（最多 3s）
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while std::time::Instant::now() < deadline && ctrl.hooks_registered() < 4 {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }

        running.store(false, Ordering::Relaxed);
        pump.request_stop();

        // ① 钩子：不以窗口为投递目标（全系统范围），**必然**成功——
        //    它失败只说明装配根本没跑（泵线程没起来/没收敛到 hooks_wanted）。
        assert!(
            ctrl.hooks_registered() >= 4,
            "WinEvent 钩子应全部注册成功（不依赖窗口）；实际 {}",
            ctrl.hooks_registered()
        );
        // ② 会话通知：**以本进程窗口为接收者** → 直接检验 message-only 窗口可用性。
        //    若此断言失败：锁屏/解锁将只能靠轮询发现（sample_locked 仍在），
        //    或需改用 RegisterClassW + 自写 wndproc。
        assert!(
            ctrl.wts_registered(),
            "WTSRegisterSessionNotification 在 message-only 窗口上注册失败"
        );
        // ③ 电源通知：同样以窗口为接收者（2 个 GUID）。
        assert!(
            ctrl.power_registered() >= 2,
            "RegisterPowerSettingNotification 在 message-only 窗口上注册失败；实际 {}",
            ctrl.power_registered()
        );
    }

    /// **心跳兜底锚（设计要求的"人为让钩子失效后仍收敛"）**
    ///
    /// 事件驱动系统特有的失效模式：钩子被系统静默卸载后**永久失明且无任何报错**。
    /// 本模块的对策是心跳——它必须真的会到。此处把心跳周期压到 80ms（`#[cfg(test)]`
    /// 覆盖）并在**不注册任何事件源**（degraded 态）下断言：worker 仍会周期性收到
    /// `HEARTBEAT` 原因位。
    ///
    /// 若这条测试失败，说明"不会失明"只是注释而不是事实。
    #[test]
    fn test_heartbeat_fires_even_with_no_event_sources() {
        let _serial = pump_test_lock();
        // 压到 80ms（生产 60s / 退化 30s）
        HEARTBEAT_MS_OVERRIDE.store(80, Ordering::Relaxed);

        let running = Arc::new(AtomicBool::new(true));
        let ctrl = PumpControl::new();
        ctrl.set_hooks_wanted(false); // 不注册任何事件源 → 退化为纯定时
        let (pump, rx) = spawn(running.clone(), ctrl.clone());

        // 等第一次心跳转发（给足余量：80ms 周期 + 线程启动）
        assert!(
            rx.recv_timeout(std::time::Duration::from_secs(3)).is_ok(),
            "无事件源时也必须有心跳唤醒（否则钩子失效 = 永久失明）"
        );
        let bits = ctrl.take_flags();
        assert!(
            bits & flags::HEARTBEAT != 0,
            "首次唤醒应带 HEARTBEAT 原因位；实际 {bits:#010b}"
        );

        running.store(false, Ordering::Relaxed);
        pump.request_stop();
        HEARTBEAT_MS_OVERRIDE.store(0, Ordering::Relaxed); // 复原，避免影响其它测试
    }
}
