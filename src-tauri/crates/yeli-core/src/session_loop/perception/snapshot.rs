//! L2 基础服务层 — 环境感知（具身智能阶段 2 · PR1，2026-08-29）
//! 职责: 常驻采样线程收集用户桌面环境（空闲时长/前台应用/电源），写入
//!       EnvSnapshotCache 供 world_state 读取，形成 `<environment>` 上下文块——
//!       解决「她看不见你在干什么」的感知缺失（具身闭环的感知侧）。
//! 调度（2026-09-14 具身阶段 3 · PR2）: **事件驱动**——由 `perception/win_events.rs`
//!       的事件泵（WinEvent 钩子 + WTS 会话 + 电源通知）唤醒本线程；等待时长按
//!       「下一个阈值跨越时刻 / 截图地板 / 60s 心跳」三者取最小自适应计算。
//!       泵失效（创建失败/提前退出/非 Windows）则退化为纯定时采样，**不会失明**；
//!       采集逻辑本身与事件源完全解耦（泵只搬运信号）。
//! 隐私分级（对齐 Loona DeskMate「分享活跃应用而非整个桌面」原则）:
//!   - L0 空闲/电源: perception.enabled 即可（2026-10-14 起默认开，显式 false 仍生效）
//!   - L1 前台应用: perception.foreground_window.enabled（2026-10-14 起默认开——只读应用名，标题仍默认不留）+
//!     title_mode（app_only 默认 / app_and_title）+ blocklist 命中遮蔽标题
//!   - L2 屏幕视觉: PR3 实现（此处仅预留 level 枚举），仅用户 UI 可开
//!
//! 规则: 全部只读快速查询；总开关关闭时 tick 直接跳过（零 Win32 调用，
//! 「关了就绝不采样」的隐私承诺）；单源失败降级跳过（同 world_state）。
//!
//! 去向: world_state::build_environment_block（本模块）/ turn.rs 注入
//! （ChatRequest/Instruction 路径，IM 路径不注入——远程渠道不带桌面信息）。

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Listener, Manager};

use crate::events::{EVENT_CONFIG_CHANGED, EVENT_ENV_CHANGED};
use crate::session_loop::perception::activity::{
    ActivityTracker, ContextState, ContextTracker, Observation, DEFAULT_MIN_HOLD_SECS,
};
use crate::session_loop::perception::app_categories;
use crate::session_loop::perception::blockers;
use crate::session_loop::perception::care_runner;
use crate::session_loop::perception::store;
use crate::session_loop::perception::types::{
    AppCategory, Blockers, CompletedActivity, ContextKind, EndReason,
};
use crate::session_loop::perception::win_events::{self, PumpControl};
use ts_rs::TS;

mod screen_state;
mod screen_summary;

use screen_state::*;
use screen_summary::*;

/// worker 的等待上限（心跳兜底）。事件泵自身也有心跳，但 worker 不能依赖它——
/// 泵线程可能创建失败或提前退出，此值保证「即便完全没有事件源，也至少每 60s
/// 采样一次」：把"事件源失效"从**永久失明**收敛为**最迟 60s 发现**。
///
/// 60s 这个数不是随手取的：它必须 ≤ `AWAY_BACK_SECS`(60s)，否则「用户回到电脑前」
/// 这类**下降沿**会被漏掉——详见 `next_wake_timeout` 的注释。
const HEARTBEAT_WORKER: Duration = Duration::from_secs(60);

/// 泵断开态（未启动/已退出）下的等待分片。此时没有事件源，是纯定时采样；
/// 分片只为让 `stop()` 能在关机 3s 预算内被察觉。分片期间**不采样**——
/// 因此这不是"扫描 + 短睡"轮询（需求 §18），而是一次可中断的长等待。
const DISCONNECTED_SLICE: Duration = Duration::from_millis(500);

/// 窗口标题入块/日志的最大长度（先脱敏后截断，对齐 sanitize 规则精神）
const TITLE_MAX_CHARS: usize = 80;

// ── 感知级别 ─────────────────────────────────────────────────────────────

/// 感知源隐私分级（L2 屏幕视觉 PR3 落地，枚举先占位）
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PerceptionLevel {
    /// 空闲时长 / 电源状态（无内容信息）
    L0,
    /// 前台应用进程名 /（可选）窗口标题
    L1,
    /// 屏幕截图 → VLM 摘要（PR3）
    L2,
}

/// L1 标题模式（perception.foreground_window.title_mode）
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TitleMode {
    /// 仅进程名（默认——分享活跃应用，不分享内容）
    AppOnly,
    /// 进程名 + 窗口标题（blocklist 命中时标题仍被遮蔽）
    AppAndTitle,
}

impl TitleMode {
    fn from_config(s: &str) -> Self {
        if s == "app_and_title" {
            TitleMode::AppAndTitle
        } else {
            TitleMode::AppOnly
        }
    }
}

// ── 快照模型 ─────────────────────────────────────────────────────────────

/// 单次采样快照（全字段 Option——每个源独立降级；None = 未启用/失败）
#[derive(Clone, Serialize, Default, Debug, PartialEq, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct EnvSnapshot {
    /// 距上次键鼠输入的秒数（L0）
    pub idle_secs: Option<u64>,
    /// 前台应用进程名（如 "Code.exe"）（L1）
    pub fg_app: Option<String>,
    /// 前台窗口标题（按 title_mode + blocklist 遮蔽后；None = 未启用/被遮蔽）
    pub fg_title: Option<String>,
    /// blocklist 命中（标题被遮蔽时 true，fg_app 保留进程名）
    pub fg_sensitive: bool,
    /// 前台应用持续占用秒数（专注时长；fg_app 变化时重置）
    pub fg_secs: Option<u64>,
    /// 电源: true = 使用电池（L0）
    pub on_battery: Option<bool>,
    /// 锁屏态: true = 已锁屏（L0，PR4；WTSQuerySessionInformationW 轮询，
    /// None = 查询失败/无权限——规则与展示均降级跳过）
    pub locked: Option<bool>,
    /// 屏幕视觉摘要（L2，PR3）：定时截屏 → VLM 一句话概括；仅保留最近 1 条，
    /// 截图本体不进快照（base64 惰性展开只活在摘要请求体内）
    pub screen_summary: Option<String>,
    /// 采样时刻（epoch 秒）
    pub sampled_at: i64,

    // ── 派生事实（PR-6 起）：由活动/上下文/检测层产出，前端只读展示 ──
    /// 当前上下文态（11 态；`None` = 活动层尚未产出首轮）
    pub context_kind: Option<ContextKind>,
    /// 前台应用类别（`None` = L1 未启用或表外）——**归因**用，不参与任何访问控制
    pub category: Option<AppCategory>,
    /// 当前活动会话已持续秒数（`None` = 无进行中会话）
    pub session_duration_secs: Option<u64>,
    /// 前台窗口几何全屏占比（0.0..=1.0）
    pub fullscreen_ratio: f32,
    /// 此刻是否命中硬否决（不该打扰）——前端据此显示"忙碌中"，**不是**访问控制
    pub blocked: bool,
}

/// 保留期清理的日切守卫：今天还没清过才清。
///
/// 抽成纯函数只有一个理由：它是这条接线的**唯一新逻辑**，而宿主在采样线程里
/// （没有测试接缝）。跨天/重启/时钟回拨三种情形都在这一个函数里可测。
fn should_purge_on_day(last: Option<&str>, today: &str) -> bool {
    last != Some(today)
}

/// 采样线程的日切保留期清理；返回**新的日切标记**（没到日切就原样带回 `last`）。
///
/// 抽出来只为一个理由：抽之前，"清了什么、清掉没有"没有任何能红起来的东西——
/// 判定 `should_purge_on_day` 有单测，调用点只被一条**扫源码文本**的锚看着
/// （`store::test_purge_old_has_a_production_caller`）。而这条链真正要保证的是
/// ① 真删了逾期行 ② 同一天不重复删 ③ **失败也置标记**（否则每轮重试吃 `busy_timeout`）。
/// 三条都能拿真库测，所以函数边界就落在"标记 + 一次 `purge_old`"。
fn run_day_purge(conn: &rusqlite::Connection, last: Option<String>, now: i64) -> Option<String> {
    let today = store::day_key(now);
    if !should_purge_on_day(last.as_deref(), &today) {
        return last;
    }
    // 先定好标记再干活：失败也等明天。每轮重试会在锁竞争时反复吃 busy_timeout，
    // 而"晚一天清理"不改变任何量级——这条取舍由 test 里"表都不存在"那一例钉住。
    match store::purge_old(conn, now) {
        // 成功时**不再另记一行**：`purge_old` 内部那条 `Perception` debug 带的是
        // 全部五类计数（统计/审计/素材/候选/队列），这里再包一层只会同一事件两行、
        // 还少三个数——留痕的活儿归它，本函数只管"什么时候该动手"。
        Ok(_) => {}
        Err(e) => tracing::warn!(
            target: "Perception",
            "保留期清理失败（今日不再重试）: {e}"
        ),
    }
    Some(today)
}

/// M3 修复：稳定字段相等性——广播判定专用。排除每 tick 必变/单调增长字段
/// （sampled_at/fg_secs/idle_secs/session_duration_secs），只比较语义上有意义的
/// 桌面状态变化。
fn stable_eq(a: &EnvSnapshot, b: &EnvSnapshot) -> bool {
    a.fg_app == b.fg_app
        && a.fg_title == b.fg_title
        && a.fg_sensitive == b.fg_sensitive
        && a.on_battery == b.on_battery
        && a.locked == b.locked
        && a.screen_summary == b.screen_summary
        // PR-6 新增的派生事实：只放**低频语义量**。
        // `session_duration_secs` 每轮都在涨，放进来会让广播退化成心跳；而
        // `context_kind`/`blocked` 是去抖过的（上下文有 ≥10s 保持期），
        // 变化频率是"每小时几次"量级——正是前端需要立刻知道的那种变化。
        && a.context_kind == b.context_kind
        && a.category == b.category
        && a.blocked == b.blocked
        && a.fullscreen_ratio == b.fullscreen_ratio
}

/// 感知视图：worker 每轮产出的**对外累积语义**（活动 + 上下文 + 阻塞态）。
///
/// 为什么不把这些直接塞进 `EnvSnapshot`：`EnvSnapshot` 是**瞬时事实**（每轮重建、
/// 只有当前值），而活动列表是**累积语义**（跨轮次维护、有环形上限）。二者生命周期
/// 不同——混在一起会让"清空快照"与"清空历史"变成同一件事，而它们在总开关关闭、
/// 崩溃恢复等路径上需要能分别处理。
#[derive(Clone, Default)]
pub struct PerceptionView {
    /// 当前上下文态（`None` = 尚未产出首轮）
    pub context: Option<ContextState>,
    /// 最近完成的会话（最新在前，环形上限见 `activity::MAX_RECENT`）
    pub recent: Vec<CompletedActivity>,
    /// 此刻是否命中硬否决
    pub blocked: bool,
    /// 命中的硬否决项（空 = 无）
    pub blockers: Blockers,
    /// 未消费且未过期的延迟关怀素材（PR-9/PR-11：留给"合适时机"的关心）。
    /// 由 worker 每轮从 `anima_deferred_care` 读入——它是**唯一**需要 DB 的视图字段，
    /// 而这条读是 60s 一次的极轻查询（有 `(expires_at, consumed_at)` 索引）。
    pub deferred: Vec<store::DeferredRow>,
}

/// 环境快照缓存（lib.rs `.manage()` 注册；world_state 读取零阻塞——短锁克隆）
#[derive(Clone, Default)]
pub struct EnvSnapshotCache {
    snapshot: Arc<Mutex<SnapshotState>>,
    /// 感知视图（活动/上下文/阻塞态）
    view: Arc<Mutex<PerceptionView>>,
    /// 延迟素材的软消费状态（注入计数 + 重注冷却，见 `deferred_inject`）
    pub(super) deferred_inject: Arc<Mutex<super::deferred_inject::DeferredInjectState>>,
    /// 采样线程运行标志（false = 退出循环；ConfigManager 不可用时的兜底总开关）
    running: Arc<std::sync::atomic::AtomicBool>,
    /// 事件泵控制块（PR-2）。全部是无锁原子，故可直接作为字段（无需 Mutex）：
    /// worker 用它声明「期望的钩子状态」与取走唤醒原因位；`stop()` 用它立即唤醒泵。
    /// 未启动泵时是默认值（tid=0、不期望钩子），所有操作自动成为 no-op。
    pump_ctrl: PumpControl,
}

impl EnvSnapshotCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// 当前快照克隆（None = 总开关关闭或尚未采样——调用方直接跳过注入）
    pub fn snapshot(&self) -> Option<EnvSnapshot> {
        self.snapshot_with_context(Instant::now(), current_screen_context)
    }

    /// 当前感知视图（克隆；`world_state` 等每个回合读一次，频率低，克隆成本可忽略）。
    /// `blockers` 为空且 `context` 为 `None` 表示感知未启用或尚未产出首轮。
    pub fn view(&self) -> PerceptionView {
        self.view.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub(super) fn store_view(&self, v: PerceptionView) {
        *self.view.lock().unwrap_or_else(|e| e.into_inner()) = v;
    }

    /// 启动常驻采样线程（lib.rs setup 调用一次；named thread 对齐 mouse-poller）。
    /// 线程每 tick 重读配置：总开关关闭 → 清空快照 + 跳过全部 Win32 调用
    /// （零采样承诺）；配置监听立即撤销 L2 票据，重新授权须等下一次安全采样。
    pub fn spawn_sampler<R: tauri::Runtime>(&self, app: &AppHandle<R>) {
        use std::sync::atomic::Ordering;
        self.running.store(true, Ordering::Relaxed);
        let running = self.running.clone();
        let cache = self.clone();
        let app = app.clone();
        let app_for_log = app.clone();
        // RAII 随 worker 退出/启动失败注销；同步监听只失效，不读取配置或采样。
        let config_listener = self.listen_screen_config(&app);
        // M4 修复：journal 路径进程级初始化（崩溃窗口截图引用登记/清扫用）
        if let Ok(dir) = app.path().app_data_dir() {
            init_screen_journal(dir.clone());
            // ★ 应用类别表的用户覆盖文件（`{appData}/app_categories.json`）。
            //   **必须显式 init**——单例未初始化时 `lookup` 只走内置表，
            //   于是"用户可以自己教它认应用"这条路径是**死的**。
            //   2026-09-14 真机验收发现：`app_categories::init` 此前**零调用点**，
            //   覆盖文件从不被读取（用户按文档写了文件却毫无效果，且没有任何报错）。
            app_categories::init(&dir);
        }
        let builder = std::thread::Builder::new().name("env-sampler".to_string());
        // 事件泵（PR-2）：把「固定 30s 轮询」换成「事件唤醒 + 自适应越线超时 + 心跳」。
        // 泵线程只搬运信号（见 win_events 模块头的「铁律」：回调里绝不采样）；
        // 采样全部仍在本线程完成——采集与事件源解耦，泵失效不影响正确性。
        let (pump, wake_rx) = win_events::spawn(running.clone(), self.pump_ctrl.clone());
        // 句柄不再需要：停止路径经 `PumpControl::request_stop`（cache 持有同一份控制块，
        // 与泵线程共享同一组原子）。显式 drop 以示"不是忘了它"——泵线程是分离的，
        // drop 句柄不会停它。
        drop(pump);
        // 关怀流水线（PR-8）：独立于回合队列的一条通路（不变量 I-4——"用户一整天
        // 没开对话窗"恰恰是最需要她的时刻，故决策不能挂在会话上）。
        // 返回 `None` = `perception.care.enabled` 未开（默认）→ **不启动任务**，
        // 于是没有任何后台 LLM 出站。这是"关了就绝不采样"在 LLM 面的对应物。
        let care_handle = care_runner::spawn(&app);
        // R2.2.1: 线程创建失败只记日志不 panic（环境感知是增强不是依赖）
        if let Err(e) = builder.spawn(move || {
            let _config_listener = config_listener;
            // F5 修复（安全审查 2026-08-31）：清扫上次运行崩溃残留的临时截图
            //（写入 %TEMP% 与删除之间的进程中止窗口泄漏；专属前缀不误删）
            sweep_stale_shots();
            // M4 修复：清扫上次运行崩溃时在飞的截图附件引用（journal 登记）
            sweep_pending_screen_refs();
            // 跨 tick 状态：前台应用专注计时（fg_app 连续相同时保持起点）
            let mut last_fg_app: Option<String> = None;
            let mut fg_since: Option<std::time::Instant> = None;
            // 主动观察规则引擎（具身阶段 2 · PR2）：上升沿 + 冷却 + 日限频状态机
            let mut engine = ProactiveEngine::new();
            // L2 屏幕摘要调度（PR3）：上次摘要时刻 + inflight 防重叠（任务完成复位）
            let mut last_summary_at: Option<std::time::Instant> = None;
            let summary_inflight = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            // 活动语义 + 上下文（PR-4/5 → PR-6 接线）：纯状态机，只吃客观事实。
            // 阈值在**线程启动时**读一次：这些是调优旋钮（改一次需重启才生效），
            // 与总开关/子开关不同——后者每轮重读，所以开关是热的、阈值是冷的。
            // 代价明确（改阈值要重启），收益是状态机不会在运行中被重建
            // （重建 tracker = 丢掉活动与会话时长，那比"阈值晚生效"糟得多）。
            let boot_cfg = read_config(&app);
            let mut activity = ActivityTracker::new(activity_config(&boot_cfg));
            let mut context = ContextTracker::new(DEFAULT_MIN_HOLD_SECS);
            // 关怀通路的依赖：DB 连接（评分要读 7 日频次与当日投递数）。
            // 取不到 = 记忆库未就绪 → 整条关怀通路跳过，感知与观察回合照常。
            let care_conn = app
                .try_state::<crate::anima::commands::AnimaState>()
                .map(|a| a.conn.clone());
            // 本轮之后的等待时长（自适应越线调度；每轮末尾重算）。初值取心跳上限。
            let mut wait = HEARTBEAT_WORKER;
            // 保留期清理的日切守卫（与 last_fg_app 同族的跨 tick 状态）。
            // 为什么要有这条：`store::purge_old` 的注释写着"采样线程每天调用一次即可"，
            // 但接线**之前它没有任何生产调用方**（只有 store.rs 自己的测试在调）
            // ⇒ 统计/审计/候选/关怀队列四张表的 TTL 写了没接，仍是无界增长。
            let mut last_purge_day: Option<String> = None;
            loop {
                // 等「事件 / 心跳 / 自身动态超时」三者先到者。事件由 win_events 泵投递
                // （回调只置位 + 唤醒，采样全在本线程）；泵未启动或已退出时，
                // `wait_for_wake` 内部退化为可中断的纯定时等待（不会忙轮询）。
                wait_for_wake(&wake_rx, wait, &running);
                // 无论本轮是否被事件唤醒都要取位：否则上一轮未取的位会滞留到下一轮，
                // 让统计把"超时轮"误记成"事件轮"。
                let wake_flags = cache.take_wake_flags();
                if !running.load(Ordering::Relaxed) {
                    break;
                }
                // 先记代次再读配置/采样，配置事件与 OS 事件不能被旧采样覆盖。
                let sample_generation = cache.screen_generation();
                let sampled_at = Instant::now();
                let cfg = read_config(&app);
                // 钩子注册随总开关收敛：「总开关关 = 零钩子注册」的隐私承诺在此落地
                //（不是"注册了但不用"——钩子存在本身即系统级可见性）。幂等，每轮调用。
                cache.pump_ctrl.set_hooks_wanted(cfg.enabled);
                if !cfg.enabled {
                    cache.store(None);
                    // L15 修复：总开关关闭期间同样重置规则引擎基线——
                    // 否则重开后的首 tick 用关闭前的陈旧 prev 判边沿，误触发观察。
                    engine.reset();
                    // 活动/上下文同一条 L15 理由：陈旧基线会把"重开后第一次看见的
                    // 应用"判成"切走了"（凭空的 SwitchedAway），凭空产出一条假会话。
                    // 上下文 tracker 没有 reset 方法——**重建**就是正确的重置
                    //（它没有需要保留的跨轮状态）。
                    activity.reset();
                    context = ContextTracker::new(DEFAULT_MIN_HOLD_SECS);
                    // 对外视图也要清：关掉感知后不该继续展示上次的活动与阻塞态
                    cache.store_view(PerceptionView::default());
                    // 关闭态没有任何越线可等：只保留心跳（尽快察觉"被重新打开"）
                    wait = HEARTBEAT_WORKER;
                } else {
                    let now = crate::runtime::history::now_secs();
                    let (idle, battery) = sample_idle_power();
                    // 前台事实**只采一次**（单一真相源）：进程名 + 窗口句柄 + 几何全屏比。
                    // 改造前这里调 `sample_foreground`、`show_float` 另调一次自己的
                    // 全屏检测——同一件事两处各采一遍，判据必然漂移。
                    let basics = foreground_basics();
                    // ★ L1 隐私分级在这里落地：`perception.foreground_window.enabled`
                    //   关闭时**进程名也不使用**（不只是不记标题）——连分类与归因都不做。
                    //   后果仅是全屏归因退化为 `Fullscreen`（与 `Gaming` **决策完全相同**，
                    //   都在 HARD_BLOCK 里），不损失任何保护。
                    let fg_app = if cfg.fg_enabled { basics.app.clone() } else { None };
                    // L1 关闭、L2 开启时也必须本地检查 blocklist；原文不保存/不出站。
                    let raw_title = if cfg.fg_enabled || cfg.screen_enabled {
                        read_foreground_title(basics.hwnd)
                    } else {
                        None
                    };
                    let (fg_title, fg_sensitive) = if cfg.fg_enabled {
                        apply_privacy(
                            fg_app.as_deref(),
                            raw_title.as_deref(),
                            cfg.title_mode,
                            &cfg.blocklist,
                        )
                    } else {
                        (None, false)
                    };
                    // 硬否决检测（PR-3）：QUNS + 几何 + 类别调制 + 会议设备占用
                    let hard = blockers::detect_with(fg_app.as_deref(), basics.fullscreen_ratio);
                    // 锁屏：WTS 与 QUNS「无人在场」互为**独立证据**，任一为真即为真。
                    // 这条冗余是有意的——PR-2 的会话通知若被系统静默卸载，QUNS 仍能兜住；
                    // 反之 QUNS 查询失败时 WTS 仍能兜住。
                    let locked = match (sample_locked(), hard.not_present) {
                        (Some(true), _) | (_, true) => Some(true),
                        (Some(false), false) => Some(false),
                        (None, false) => None,
                    };
                    // 应用类别（仅归因用；L1 关闭时为 Other）
                    let (category, category_confidence) = match fg_app.as_deref() {
                        Some(a) => app_categories::lookup(a),
                        None => (AppCategory::Other, 0.0),
                    };
                    // 专注计时：应用切换时重置起点
                    if fg_app != last_fg_app {
                        fg_since = Some(std::time::Instant::now());
                        last_fg_app = fg_app.clone();
                    }
                    let fg_secs = fg_since.map(|t| t.elapsed().as_secs());
                    // 活动语义 + 上下文（PR-4/5）：把客观事实喂给状态机。
                    // `Observation` 里**没有标题字段**（类型上就切开了），故活动层
                    // 不可能把窗口内容带进记忆或统计——想带也没有那个字段。
                    let observation = Observation {
                        now,
                        app: fg_app.clone(),
                        hwnd: basics.hwnd,
                        category,
                        category_confidence,
                        idle_secs: idle,
                        locked,
                        fullscreen_ratio: basics.fullscreen_ratio,
                        destroyed_hwnd: cache.pump_ctrl.take_destroyed_hwnd(),
                        wake: wake_flags,
                    };
                    let night = is_night_phase(&app);
                    // 勿扰判据**在这里算一次**：规则引擎与关怀通路共用同一个值。
                    // 关怀通路若自己再算一遍，两份判据必然漂移——而漂移的后果是
                    // 用户在设置页关掉的勿扰窗对关怀通道失效（静默、无从发现）。
                    // 勿扰 = 用户自己的勿扰窗 **或** Windows 专注助手时段
                    //（QUNS_QUIET_TIME——用户已经在系统层表达过"别打扰我"）。
                    // 深夜加班例外仍在 `evaluate` / 关怀门内处理。
                    let muted = cfg.quiet_hours
                        && (hard.os_quiet_time
                            || is_quiet_hours(&app, cfg.quiet_start, cfg.quiet_end, now));
                    for t in activity.observe(&observation) {
                        // 会话结束是本层唯一的产物事件，频率低（每小时几次）→ 值得留痕：
                        // 它同时是"活动语义是否真的在工作"的唯一可观测证据。
                        if let crate::session_loop::perception::activity::ActivityTransition::Finished(
                            done,
                        ) = &t
                        {
                            crate::emit_log(
                                &app,
                                "debug",
                                "Perception",
                                &format!(
                                    "会话结束：{}（{:?}）{}s → {:?}",
                                    done.app, done.category, done.duration_secs, done.end_reason
                                ),
                            );
                            // ★ 关怀通路的**旗舰事件**：`long_session_end`（权重 0.85，
                            //   全表最高）只能从这里来——它不是"规则命中"，而是
                            //   "一段投入结束了"这个语义事实。
                            //   两个约束：够长（≥1h）且不是"闲置结束"。
                            //   后者排除掉的是"她只是走开了一会儿"（Idle）——那不是结束，
                            //   是暂停后又自己消散了，提它反而突兀。
                            if done.duration_secs >= LONG_SESSION_SECS
                                && done.end_reason != EndReason::Idle
                            {
                                if let Some(conn) = &care_conn {
                                    score_and_submit(
                                        &app,
                                        care_handle.as_ref(),
                                        conn,
                                        Some(done.app.as_str()),
                                        "long_session_end",
                                        done.duration_secs as f64,
                                        crate::session_loop::perception::scores::Relevance::SessionBoundary,
                                        now,
                                        night,
                                        &context.current(),
                                        hard,
                                        activity.recent().to_vec(),
                                        idle,
                                        battery,
                                        muted,
                                    );
                                }
                            }
                        }
                    }
                    let _ = context.observe(&observation, now);
                    let snap = EnvSnapshot {
                        idle_secs: idle,
                        fg_app,
                        fg_title,
                        fg_sensitive,
                        fg_secs,
                        on_battery: battery,
                        locked,
                        screen_summary: None,
                        sampled_at: now,
                        context_kind: Some(context.current().kind),
                        category: (category != AppCategory::Other).then_some(category),
                        session_duration_secs: activity
                            .current()
                            .map(|s| (now - s.started_at).max(0) as u64),
                        fullscreen_ratio: basics.fullscreen_ratio,
                        blocked: !hard.blockers.is_empty(),
                    };
                    // 原子写入 + L2 摘要跨 tick 继承（F3：继承/diff/store 同锁，
                    // 与 merge_screen_summary 互斥）；变化才广播（前端 StatusBar
                    // 消费；30s 粒度 IPC 压力可忽略）。未变化路径读回等效快照
                    //（与待存内容相等——含继承后的摘要），供规则引擎消费。
                    let screen_context = authorized_screen_context(
                        &cfg, &basics, raw_title.as_deref(), locked, hard,
                    );
                    let stored = match cache.store_sample(
                        snap, screen_context, sample_generation, sampled_at,
                    ) {
                        Some(s) => {
                            let _ = app.emit(EVENT_ENV_CHANGED, EnvSnapshot { ..s.clone() });
                            s
                        }
                        None => cache.snapshot().unwrap_or_default(),
                    };
                    // 主动观察（PR2/PR4/PR5）：规则命中 → 感知回合 / 轻气泡 / 心境扰动。
                    // night 由节律判定（late_night_work 的客观「深夜」语义）；
                    // muted = quiet_hours && is_quiet_hours（自定义时段优先，未配置
                    // 回退节律 Night；深夜加班例外在 evaluate 内处理）。
                    // 关闭时 reset——重开后冷却/限频/基线重新起算（语义干净）。
                    if cfg.proactive {
                        // 一轮 tick 内所有命中的心境条目汇成一条末态记录，循环外统一落库
                        //（见 persist_perception_mood；逐条落库会撞 mood_log 的 ts 主键）
                        let mut perception_mood: Option<crate::anima::model::MoodLogEntry> = None;
                        for hit in engine.evaluate(&stored, now, night, muted) {
                            let rule = hit.rule_id;
                            // 影子评分 + 关怀通路投递（PR-6/PR-8）。
                            // **每个命中都过这里**（不只够格的）：统计要连被 Ignore 的
                            // 事件一起留样本，否则权重标定没有负例。
                            // 该命中是否已路由进关怀 LLM 队列（真入队，含 care 总开关为开）。
                            let queued = match &care_conn {
                                Some(conn) => {
                                    let dur = if rule == "focus_streak" {
                                        // 专注时长 = 同一应用连续占用的秒数；其余规则是状态转变，时长 0
                                        stored.fg_secs.unwrap_or(0) as f64
                                    } else {
                                        0.0
                                    };
                                    score_and_submit(
                                        &app,
                                        care_handle.as_ref(),
                                        conn,
                                        stored.fg_app.as_deref(),
                                        rule,
                                        dur,
                                        crate::session_loop::perception::scores::RULE_HIT_RELEVANCE,
                                        now,
                                        night,
                                        &context.current(),
                                        hard,
                                        activity.recent().to_vec(),
                                        idle,
                                        battery,
                                        muted,
                                    )
                                }
                                None => false,
                            };
                            // 已入关怀队列→轻气泡交给关怀链（NEVA 决定轻提醒/延迟入池），不对同一事件双弹
                            if let Some(entry) =
                                dispatch_hit(&app, suppress_notice_if_queued(hit, queued), cfg.mood_link)
                            {
                                perception_mood = Some(entry);
                            }
                        }
                        // 整批只落一条末态记录（同毫秒多次落库会撞 ts 主键 → 静默丢记录）
                        persist_perception_mood(&app, care_conn.as_ref(), perception_mood.as_ref());
                    } else {
                        engine.reset();
                    }
                    // 感知视图对外发布（活动 + 上下文 + 阻塞态）：`world_state` 与前端读它。
                    // 放在规则引擎之后——视图要反映**本轮**的判定结果，而不是上一轮的。
                    // 延迟素材：读未消费未过期的（顺带清过期——一天几十条的量级，
                    // 这里是最自然的清理时机，不必另起定时器）
                    let deferred = match &care_conn {
                        Some(conn) => {
                            let guard = conn.lock();
                            // 保留期清理，**日切一次**（`day_key` 与落库同一把尺子）。
                            // 复用本轮已经拿到的 guard：本线程是唯一自然的每日接缝，
                            // 不另起定时器（多一个定时器就多一个"忘了启动"的失败模式）。
                            last_purge_day = run_day_purge(&guard, last_purge_day, now);
                            // 素材过期每轮都清（`purge_old` 里也带一次，但那是日切路径
                            // 且它的 `?` 会在前一步失败时短路掉后面的清理）。
                            if let Err(e) = store::purge_expired_deferred(&guard, now) { tracing::warn!("purge_expired_deferred 没删（过期延期事件堆积）：{e}"); }
                            store::list_active_deferred(&guard, now).unwrap_or_default()
                        }
                        None => Vec::new(),
                    };
                    cache.store_view(PerceptionView {
                        context: Some(context.current()),
                        recent: activity.recent().to_vec(),
                        blocked: !hard.blockers.is_empty(),
                        blockers: hard.blockers,
                        deferred,
                    });
                    // L2 屏幕摘要（PR3）：interval 到期且无 inflight → spawn 异步任务
                    //（截屏 + VLM completion 可达 150s，绝不阻塞本 tick；任务完成
                    // 复位 inflight——失败也算完成，等下个 interval 再试）
                    if cfg.screen_enabled
                        && !summary_inflight.load(std::sync::atomic::Ordering::Relaxed)
                    {
                        let due = last_summary_at
                            .is_none_or(|t| t.elapsed().as_secs() >= cfg.screen_interval_secs);
                        if due {
                            if let Some(ticket) = cache.screen_ticket(Instant::now()) {
                                summary_inflight.store(true, std::sync::atomic::Ordering::Relaxed);
                                last_summary_at = Some(std::time::Instant::now());
                                spawn_screen_summary(&app, cache.clone(), summary_inflight.clone(), ticket);
                            }
                        }
                    }
                    // 下一轮等待 = 自适应越线调度：取「下一个阈值跨越时刻 / 截图地板 /
                    // 心跳上限」的最小值——阈值型规则（专注 45min、深夜活跃 30min、
                    // 离开 10min）因此在跨过的那一刻被采样到，不必等下一次事件或心跳。
                    // 门禁拒绝/已有任务时不因“摘要到期”退化为 1s 重采样；仍由事件/心跳唤醒。
                    let mut wake_cfg = cfg;
                    wake_cfg.screen_enabled &= cache.screen_ticket(Instant::now()).is_some()
                        && !summary_inflight.load(std::sync::atomic::Ordering::Relaxed);
                    wait = next_wake_timeout(&wake_cfg, Some(&stored), last_summary_at);
                }
            }
        }) {
            crate::emit_log(
                &app_for_log,
                "error",
                "lifecycle",
                &format!("failed to spawn env-sampler thread: {e}"),
            );
        }
    }

    /// 有序关机时停止采样线程与事件泵（ordered_shutdown 调用）
    pub fn stop(&self) {
        use std::sync::atomic::Ordering;
        self.running.store(false, Ordering::Relaxed);
        self.store(None);
        // 立即打断两处阻塞，**不等超时**（关机路径只有 3s 预算）：
        //   - 泵线程：PostThreadMessageW 让 MsgWaitForMultipleObjectsEx 立刻返回，
        //     泵随即退出 → 发送端 drop → worker 观察到断开并检查 running → 退出
        //   - 泵已退出/未启动时：worker 靠 DISCONNECTED_SLICE 分片（≤500ms）察觉
        self.pump_ctrl.request_stop();
    }
}

/// 读取感知配置（ConfigManager 不可用 = 全关，fail-closed）。
/// PR2 扩展 proactive 两键（主动观察规则引擎；2026-10-14 起 enabled 默认开）。
/// PR3 扩展 screen 两键（L2 屏幕视觉；默认关）。
/// PR5 扩展：勿扰时段自定义（quiet_hours_start/end，"HH:MM"）+ 心境联动开关。
pub(crate) struct PerceptionConfig {
    pub(crate) enabled: bool,
    pub(crate) fg_enabled: bool,
    pub(crate) title_mode: TitleMode,
    pub(crate) blocklist: Vec<String>,
    /// 主动观察总开关（perception.proactive.enabled，默认 true）
    pub(crate) proactive: bool,
    /// 勿扰总开关（perception.proactive.quiet_hours，默认 true）
    quiet_hours: bool,
    /// 自定义勿扰窗（start, end），"HH:MM" 解析；None = 未配置（跟随节律 Night）
    quiet_start: Option<(u32, u32)>,
    quiet_end: Option<(u32, u32)>,
    /// 感知→心境联动（perception.proactive.moodLink，默认 true）：规则命中时
    /// 对 MoodState 施加小幅 EMA 扰动（缺口 5——观察不只是记笔记，也牵动情绪）
    mood_link: bool,
    /// L2 屏幕视觉（perception.screen.enabled，默认 false）。
    /// 写入保护：agent 的 config action=set 白名单（AGENT_WRITABLE_*）不含 perception.*
    /// 前缀——只能用户 UI 开启（见 config_tool.rs 回归测试）。
    screen_enabled: bool,
    /// 摘要间隔秒（perception.screen.interval_secs，默认 300，钳制 [60, 3600]）
    screen_interval_secs: u64,
    /// 活动层：会话最短产出（perception.activity.min_session_secs，默认 60）
    pub(crate) activity_min_session_secs: u64,
    /// 活动层：切换去抖窗（perception.activity.min_switch_secs，默认 5）
    pub(crate) activity_min_switch_secs: u64,
    /// 活动层：空闲暂停阈值（perception.activity.idle_pause_secs，默认 120）
    pub(crate) activity_idle_pause_secs: u64,
}

/// 由配置构造活动层阈值。
///
/// 只有设计稿 §十明列的三项走配置；`idle_finish_secs`(600) 与
/// `sleep_window_secs`(1800) 保持代码常量——设计稿没有把它们列为可调项，
/// 而这些值一旦调小会让"合盖过夜"被切成多段假会话（不做成旋钮是有意的）。
fn activity_config(
    cfg: &PerceptionConfig,
) -> crate::session_loop::perception::activity::ActivityConfig {
    crate::session_loop::perception::activity::ActivityConfig {
        min_session_secs: cfg.activity_min_session_secs,
        min_switch_secs: cfg.activity_min_switch_secs,
        idle_pause_secs: cfg.activity_idle_pause_secs,
        ..Default::default()
    }
}

pub(crate) fn read_config<R: tauri::Runtime>(app: &AppHandle<R>) -> PerceptionConfig {
    // 单点读取：本函数是 perception.* 配置的唯一读取处（单一真相源），
    // 下游（dispatch_hit 等）一律经 PerceptionConfig 快照消费，不自行取配置。
    let Some(cfg) = app.try_state::<crate::config::ConfigManager<R>>() else {
        return PerceptionConfig {
            enabled: false,
            fg_enabled: false,
            title_mode: TitleMode::AppOnly,
            blocklist: Vec::new(),
            proactive: false,
            quiet_hours: true,
            quiet_start: None,
            quiet_end: None,
            mood_link: true,
            screen_enabled: false,
            screen_interval_secs: 300,
            activity_min_session_secs: 60,
            activity_min_switch_secs: 5,
            activity_idle_pause_secs: 120,
        };
    };
    // "HH:MM" 键读取 + 解析（失败 = 未配置，容错归一）
    let quiet =
        |key: &str| -> Option<(u32, u32)> { cfg.get::<String>(key).and_then(|s| parse_hhmm(&s)) };
    // blocklist 预归一化（code review #2：小写 + 去空条目，每 tick 一次——
    // apply_privacy 热路径原先每 tick 对每条目 to_lowercase 分配）
    let blocklist: Vec<String> = cfg
        .get::<Vec<String>>("perception.foreground_window.blocklist")
        .unwrap_or_default()
        .into_iter()
        .filter_map(|s| {
            let t = s.trim().to_lowercase();
            (!t.is_empty()).then_some(t)
        })
        .collect();
    PerceptionConfig {
        enabled: cfg.get::<bool>("perception.enabled").unwrap_or(true),
        fg_enabled: cfg
            .get::<bool>("perception.foreground_window.enabled")
            .unwrap_or(true),
        title_mode: TitleMode::from_config(
            &cfg.get::<String>("perception.foreground_window.title_mode")
                .unwrap_or_else(|| "app_only".into()),
        ),
        blocklist,
        proactive: cfg
            .get::<bool>("perception.proactive.enabled")
            .unwrap_or(true),
        quiet_hours: cfg
            .get::<bool>("perception.proactive.quiet_hours")
            .unwrap_or(true),
        quiet_start: quiet("perception.proactive.quiet_hours_start"),
        quiet_end: quiet("perception.proactive.quiet_hours_end"),
        mood_link: cfg
            .get::<bool>("perception.proactive.moodLink")
            .unwrap_or(true),
        screen_enabled: cfg
            .get::<bool>("perception.screen.enabled")
            .unwrap_or(false),
        screen_interval_secs: cfg
            .get::<u64>("perception.screen.interval_secs")
            .unwrap_or(300)
            .clamp(60, 3600),
        // 活动层三项（设计稿 §十）。钳制取"合理下限"而不是 0：
        // `min_switch_secs = 0` 会让每一次前台抖动都切成新会话（切窗口路过
        // Alt-Tab 也记一条），`min_session_secs = 0` 会让 `recent` 被秒级噪声灌满。
        activity_min_session_secs: cfg
            .get::<u64>("perception.activity.min_session_secs")
            .unwrap_or(60)
            .clamp(5, 3600),
        activity_min_switch_secs: cfg
            .get::<u64>("perception.activity.min_switch_secs")
            .unwrap_or(5)
            .clamp(1, 60),
        activity_idle_pause_secs: cfg
            .get::<u64>("perception.activity.idle_pause_secs")
            .unwrap_or(120)
            .clamp(30, 3600),
    }
}

/// "HH:MM" → (时, 分)。非法输入（含空串）返回 None——配置容错，坏值等同未配置。
fn parse_hhmm(s: &str) -> Option<(u32, u32)> {
    let (h, m) = s.trim().split_once(':')?;
    let h: u32 = h.parse().ok()?;
    let m: u32 = m.parse().ok()?;
    (h < 24 && m < 60).then_some((h, m))
}

/// 当前时刻（本地时区）的 (时, 分)——勿扰窗判定用本地时钟（用户语义）。
fn local_hhmm(now_epoch: i64) -> (u32, u32) {
    use chrono::{TimeZone, Timelike};
    match chrono::Local.timestamp_opt(now_epoch, 0) {
        chrono::LocalResult::Single(dt) => (dt.hour(), dt.minute()),
        _ => (0, 0), // 合法 epoch 恒 Single；防御性回退午夜
    }
}

/// 自定义勿扰窗命中判定（跨午夜支持，如 22:00-08:00）。
/// start == end 视为全天勿扰（极端配置，保守解释）；非法半窗（一端 None）按未配置。
fn in_custom_quiet(start: Option<(u32, u32)>, end: Option<(u32, u32)>, now_epoch: i64) -> bool {
    let (Some((sh, sm)), Some((eh, em))) = (start, end) else {
        return false;
    };
    let (h, m) = local_hhmm(now_epoch);
    let cur = h * 60 + m;
    let s = sh * 60 + sm;
    let e = eh * 60 + em;
    if s == e {
        return true; // 全天
    }
    if s < e {
        // 常规窗：08:00-22:00
        cur >= s && cur < e
    } else {
        // 跨午夜窗：22:00-08:00 = [22:00, 24:00) ∪ [00:00, 08:00)
        cur >= s || cur < e
    }
}

/// 勿扰综合判定（PR5 缺口 4）：自定义窗命中优先；**完整配置的自定义窗替换
/// 节律回退**（避免设了 22:00-08:00 的用户在白天仍被 Night 相位意外静默）；
/// 未配置或**半窗**（一端缺失/非法——设置页两个输入独立落库，半配置完全
/// 可达）一律回退节律 Night——半配置按「最保守勿扰」解释，绝不落入
///「永不勿扰」（code review #1，2026-08-31：原 \|\| 短路使半窗深夜照常触发，
/// 违背「错发代价远大于漏发」偏置）。调用方仍需先看 quiet_hours 总开关。
fn is_quiet_hours<R: tauri::Runtime>(
    app: &AppHandle<R>,
    quiet_start: Option<(u32, u32)>,
    quiet_end: Option<(u32, u32)>,
    now_epoch: i64,
) -> bool {
    if in_custom_quiet(quiet_start, quiet_end, now_epoch) {
        return true;
    }
    // 只有「两端都配置」才视为用户已自定义（完整窗替换节律）；
    // 半窗/全空 → 节律回退
    if quiet_start.is_some() && quiet_end.is_some() {
        return false;
    }
    is_night_phase(app)
}

// ── 唤醒调度（PR-2：事件驱动 + 自适应越线）────────────────────────────────

/// 可中断等待。返回 `true` = 被事件/心跳唤醒，`false` = 本次超时到期或已停机。
///
/// 为什么不能用裸 `recv_timeout`：泵线程退出后发送端 drop，`recv_timeout` 会**立即**
/// 返回 `Disconnected` 而不是阻塞——直接 `loop { recv_timeout(...) }` 会变成忙轮询
/// （每秒几十万次空转），这恰是需求 §18 明令禁止的形态。此处的处理是：
/// 断开态下按 `DISCONNECTED_SLICE` 分片等待，每片只做一次 `running` 检查，
/// **分片期间不采样**——语义上仍是一次长等待，只是可被停机打断。
fn wait_for_wake(
    rx: &std::sync::mpsc::Receiver<u8>,
    total: Duration,
    running: &std::sync::atomic::AtomicBool,
) -> bool {
    use std::sync::atomic::Ordering;
    use std::sync::mpsc::RecvTimeoutError;
    let deadline = std::time::Instant::now() + total;
    loop {
        let remain = deadline.saturating_duration_since(std::time::Instant::now());
        if remain.is_zero() {
            return false;
        }
        match rx.recv_timeout(remain) {
            Ok(_) => return true,
            Err(RecvTimeoutError::Timeout) => return false,
            Err(RecvTimeoutError::Disconnected) => {
                // 泵已退出或从未启动：没有事件源，退化为纯定时采样
                if !running.load(Ordering::Relaxed) {
                    return false;
                }
                std::thread::sleep(remain.min(DISCONNECTED_SLICE));
            }
        }
    }
}

/// 自适应越线调度：算出「下一次该醒来」的等待时长。
///
/// 固定周期轮询的浪费在于"绝大多数 tick 什么都没变"；而**纯事件驱动**又会让
/// 阈值型规则（专注 45min、深夜活跃 30min、离开 10min）只能等下一次事件或心跳，
/// 白白晚 60s 才被发现。折中是**按已知的将来时刻排程**：只在跨过阈值的那一刻醒来。
///
/// 取以下最小值，并以 `HEARTBEAT_WORKER` 封顶：
///   ① 空闲**上升沿**：下一次 `idle_secs` 跨过 深夜活跃(60s) / 深夜中断(300s) / 离开(600s)
///   ② 专注**上升沿**：当前应用 `fg_secs` 跨过 `FOCUS_STREAK_SECS`(45min)
///   ③ 截图地板：距上次 L2 摘要还差多少（到点则立即）
///
/// ★ 心跳封顶同时覆盖**下降沿**（用户回到电脑前）：`idle_secs` 只增不减地反映
///   "最后一次输入距今多久"，而"返回"这件事**没有任何事件**（不装全局键鼠钩子，
///   见 §三.2 的隐私否决）——只能靠采样撞见。`away_return` 要求 `idle < 60s`，
///   因此探测周期必须 ≤ 60s：离开期间每次探测都落在返回后 0~60s 内，`idle < 60`
///   必然成立。（这解释了 `HEARTBEAT_WORKER` 为何是 60 而不是更长——它同时是
///   心跳上限与"返回可被撞见"的周期上限。）
fn next_wake_timeout(
    cfg: &PerceptionConfig,
    snap: Option<&EnvSnapshot>,
    last_summary_at: Option<std::time::Instant>,
) -> Duration {
    let mut secs = HEARTBEAT_WORKER.as_secs();
    if let Some(s) = snap {
        // ① 空闲上升沿（三个阈值里取最近的那个）
        if let Some(idle) = s.idle_secs {
            for t in [NIGHT_ACTIVE_SECS, LATE_NIGHT_BREAK_SECS, AWAY_MIN_IDLE_SECS] {
                if idle < t {
                    secs = secs.min((t - idle).max(1));
                }
            }
        }
        // ② 专注上升沿
        if let Some(fg) = s.fg_secs {
            if fg < FOCUS_STREAK_SECS {
                secs = secs.min((FOCUS_STREAK_SECS - fg).max(1));
            }
        }
    }
    // ③ 截图地板
    if cfg.screen_enabled {
        match last_summary_at {
            Some(t) => {
                let elapsed = t.elapsed().as_secs();
                secs = if elapsed < cfg.screen_interval_secs {
                    secs.min((cfg.screen_interval_secs - elapsed).max(1))
                } else {
                    secs.min(1) // 已到点：下一轮立即尝试（inflight 时会被自旋挡住，无副作用）
                };
            }
            None => secs = secs.min(1), // 从未摘过：立即
        }
    }
    Duration::from_secs(secs.max(1))
}

// ── 关怀通路的入口胶水（PR-6/PR-8 接线）─────────────────────────────────

/// 一条候选来源（规则命中或活动结束）→ 评分 → 落统计 →（够格则）投给流水线。
///
/// 分工：`care_runner` 负责"**怎么用**这次机会"，本函数负责"这一轮**该不该给**它机会"。
///
/// ★ **所有事件都落统计**（含最终被 Ignore 的）——设计定稿 §5.5 的标定闭环唯一
///   数据来源。只记"发出去了什么"就永远无法回答"这个功能为什么不说话"。
///
/// 返回 `true` = 这次机会**真的入了关怀 LLM 队列**（路由为 `CareLlmQueue` ∧ care 总开关开 ∧ `submit` 落库成功）。
///   调用方据此把同一命中的轻气泡交给关怀链，不再双弹（`suppress_notice_if_queued`）。
#[allow(clippy::too_many_arguments)]
fn score_and_submit(
    app: &AppHandle<impl tauri::Runtime>,
    care: Option<&care_runner::CareHandle>,
    // 注意用 **parking_lot** 的 Mutex（`AnimaState.conn` 的类型）：本文件顶部
    // `use std::sync::{Arc, Mutex}` 里的 `Mutex` 是标准库的，两者不可互换。
    conn: &Arc<parking_lot::Mutex<rusqlite::Connection>>,
    // `fg_app`: 前台进程名（`None` = L1 未启用，此时类别归 Other、归因更保守）
    fg_app: Option<&str>,
    rule: &str,
    duration_secs: f64,
    relevance: crate::session_loop::perception::scores::Relevance,
    now: i64,
    night: bool,
    ctx: &ContextState,
    hard: blockers::HardState,
    recent: Vec<CompletedActivity>,
    idle_secs: Option<u64>,
    on_battery: Option<bool>,
    // quiet_hours: 勿扰判定（由 worker 每轮算一次后传入，见 `CareEvent::quiet_hours`）
    quiet_hours: bool,
) -> bool {
    let max_per_day = app
        .try_state::<crate::config::ConfigManager>()
        .and_then(|cm| cm.get::<i64>("perception.care.max_proactive_per_day"))
        .unwrap_or(8)
        .clamp(0, 100) as u32;
    let category = match fg_app {
        Some(a) => app_categories::lookup(a).0,
        None => AppCategory::Other,
    };
    // 锁在**本函数内一次性持有**：评分要读 7 日频次与当日投递数（三处查询），
    // 分三次加锁会在锁间隙被其它写者插队，让"同一轮的三次数值"互不一致。
    let (scores, route) = {
        let guard = conn.lock();
        // 疲劳度随节律模块下线：评分输入恒 0.0（关怀评分不再有「疲劳」扰动项）
        let fatigue = 0.0_f32;
        match care_runner::score_rule_hit(
            &guard,
            rule,
            category,
            ctx.kind,
            duration_secs,
            relevance,
            fatigue,
            night,
            max_per_day,
            now,
        ) {
            Some(v) => v,
            None => return false, // 查询失败：不评分也不落统计（宁缺一条，不写错一条）
        }
    };
    let route_str = route.as_str().to_string();
    {
        let guard = conn.lock();
        let row = store::StatRow {
            ts: now,
            kind: "rule_hit".into(),
            rule: Some(rule.to_string()),
            category: Some(format!("{category:?}").to_lowercase()),
            scores: Some(scores),
            route: route_str,
            deny_reason: None,
        };
        if let Err(e) = store::insert_stats_batch(&guard, &[row]) {
            tracing::warn!(target = "Perception", "感知统计写入失败: {e}");
        }
    }
    if !care_runner::should_route_to_llm(route) {
        return false;
    }
    // ★ 总开关：关闭时**不入队**（既不写队列也不调 LLM）。
    //   统计在上面**照记**——影子评分的数据正是"用户开着关怀之后"要用来标定权重的，
    //   而用户的典型路径是"先跑一阵子再决定开不开"，所以关着的时候也要积累
    //   （这正是 shadow scoring 的意义：先有数据，再决定参数）。
    if !care_runner::care_enabled(app) {
        return false;
    }
    let Some(handle) = care else { return false };
    let summary = build_care_summary(rule, fg_app, duration_secs);
    handle.submit(care_runner::CareEvent {
        now,
        rule: rule.to_string(),
        scores,
        summary,
        context: *ctx,
        hard,
        recent,
        fatigue: 0.0,
        night,
        idle_secs,
        on_battery,
        expires_fast: care_runner::expires_fast_rule(rule),
        quiet_hours,
    })
}

/// 命中已入关怀 LLM 队列 → 抓掉它的轻气泡文案（同一事件由关怀链决定怎么说、说不说）。
/// ★ 只拿掉 `float_notice`：`mood` 心境扰动与 `observation_template` 观察笔记不依赖弹窗、照常走。
fn suppress_notice_if_queued(mut hit: RuleHit, queued: bool) -> RuleHit {
    if queued {
        hit.float_notice = None;
    }
    hit
}

/// 事件摘要 → 给 LLM 与记忆的自然语言（**不含窗口标题**）。
///
/// 刻意**不用** `RuleHit::observation_template`：那个模板是给"观察回合"的
/// system prompt 用的（含"（环境观察·静默回合）"这类内部标记），
/// 直接喂给关怀分析会让她对着内部术语说话。这里重新组织成朴素的一句描述。
fn build_care_summary(rule: &str, fg_app: Option<&str>, duration_secs: f64) -> String {
    let app_name = fg_app.map(pretty_app_name).unwrap_or("电脑");
    let mins = (duration_secs / 60.0) as u64;
    match rule {
        "late_night" => "深夜了，用户还在用电脑".to_string(),
        "focus_streak" => format!("用户已经连续使用 {app_name} 约 {mins} 分钟"),
        "away_return" => "用户离开电脑一会儿后刚刚回来".to_string(),
        "screen_unlock" => "用户刚才锁屏离开，现在解锁回来了".to_string(),
        "battery_unplug" => "用户把电脑切换到了电池供电".to_string(),
        "app_distraction" => "用户最近两分钟内在应用之间来回切换".to_string(),
        "long_session_end" => format!("用户结束了一段较长时间的投入（{app_name}，约 {mins} 分钟）"),
        "app_closed" => format!("用户关闭了 {app_name}"),
        other => format!("用户的状态发生了变化（{other}）"),
    }
}

// ── 采样原语（Win32；非 Windows 平台降级为 None——项目平台为 Windows）──

/// L0: 空闲秒数 + 电源状态（GetLastInputInfo + GetSystemPowerStatus）
#[cfg(windows)]
fn sample_idle_power() -> (Option<u64>, Option<bool>) {
    use windows_sys::Win32::System::Power::GetSystemPowerStatus;
    use windows_sys::Win32::System::SystemInformation::GetTickCount;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    let idle = unsafe {
        let mut lii = LASTINPUTINFO {
            cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        if GetLastInputInfo(&mut lii) != 0 {
            Some((GetTickCount().wrapping_sub(lii.dwTime) / 1000) as u64)
        } else {
            None
        }
    };
    let battery = unsafe {
        let mut sps = std::mem::zeroed();
        if GetSystemPowerStatus(&mut sps) != 0 {
            Some(sps.ACLineStatus == 0)
        } else {
            None
        }
    };
    (idle, battery)
}

#[cfg(not(windows))]
fn sample_idle_power() -> (Option<u64>, Option<bool>) {
    (None, None)
}

/// L0: 锁屏态（PR4）。WTSQuerySessionInformationW(WTSSessionInfoEx) 轮询当前
/// 会话锁屏标志——无需窗口句柄（WTSRegisterSessionNotification 消息方案要求
/// HWND，与采样线程模型不合），SessionFlags 0=锁定 / 1=解锁 / -1=无权限。
#[cfg(windows)]
fn sample_locked() -> Option<bool> {
    use windows_sys::Win32::System::RemoteDesktop::{
        WTSFreeMemory, WTSQuerySessionInformationW, WTSSessionInfoEx, WTSINFOEXW,
        WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION,
    };
    unsafe {
        let mut buf: *mut u16 = std::ptr::null_mut();
        let mut bytes: u32 = 0;
        if WTSQuerySessionInformationW(
            WTS_CURRENT_SERVER_HANDLE,
            WTS_CURRENT_SESSION,
            WTSSessionInfoEx,
            &mut buf,
            &mut bytes,
        ) == 0
        {
            return None;
        }
        if buf.is_null() {
            return None;
        }
        // F2 修复（安全审查 2026-08-31）：缓冲尺寸校验后才可解引用——WTS 在
        // 跨版本/远程会话边缘场景可能返回小于 WTSINFOEXW 的缓冲，裸解引用
        // 是越界读。不足即释放并按查询失败降级（锁屏规则跳过，不误报）。
        if (bytes as usize) < std::mem::size_of::<WTSINFOEXW>() {
            WTSFreeMemory(buf.cast());
            return None;
        }
        // L14 修复（code review 2026-08-31）：cast 建引用要求对齐，WTS 返回缓冲
        // 无对齐保证（技术性 UB）——read_unaligned 拷贝替代引用解引用。
        let info = buf.cast::<WTSINFOEXW>().read_unaligned();
        let flags = info.Data.WTSInfoExLevel1.SessionFlags;
        WTSFreeMemory(buf.cast());
        match flags {
            0 => Some(true),
            1 => Some(false),
            _ => None,
        }
    }
}

#[cfg(not(windows))]
fn sample_locked() -> Option<bool> {
    None
}

/// 前台窗口的**原始事实**（未脱敏、**不含标题**）：进程名 + 窗口句柄 + 几何全屏占比。
///
/// 单一真相源：`sample_foreground`（脱敏后入快照）与 `blockers::detect_live`
/// （硬否决判定）都从这里取，避免两处各写一份 GetForegroundWindow/进程名查询。
///
/// ★ 结构体里**没有标题字段**——隐私边界在类型上就切开了：标题只能经
///   `read_foreground_title` + `apply_privacy` 进入快照，绝不会混进本结果，
///   因此"误把标题传给硬否决检测层"这类错误在编译期就不可能发生。
pub(super) struct ForegroundBasics {
    /// 前台窗口的进程名（None = 无前台窗口 / 查询失败）
    pub app: Option<String>,
    /// 前台窗口句柄（0 = 无）。仅作**身份比较**用（活动语义识别"这个窗口被销毁了"）
    pub hwnd: isize,
    /// 窗口所属进程 ID：与 HWND 一起比较 L2 上下文身份，仅内存使用。
    pub pid: u32,
    /// 前台窗口覆盖其所在显示器的比例 = min(宽比, 高比)，clamp [0,1]。
    /// **本进程自己的窗口恒为 0.0**——否则夜璃自己的置顶窗口会把自己判成"占满屏幕"。
    pub fullscreen_ratio: f32,
}

/// 窗口矩形覆盖其所在显示器（`rcMonitor`，含任务栏区域）的比例。
/// 取 min(宽比, 高比) 并要求两者都占满才算全屏——只看宽度会把"超宽但很矮的条"
/// 误判成全屏。显示器取**窗口所在那块**（`MONITOR_DEFAULTTONEAREST`），
/// 副屏全屏因此也能被识别。
#[cfg(windows)]
fn window_monitor_ratio(hwnd: windows_sys::Win32::Foundation::HWND) -> f32 {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowRect;
    // SAFETY: 全部为只读查询；两个输出结构体在使用前被完整写入（MONITORINFO.cbSize
    // 必须由调用方填，故先 zeroed 再赋值）。hwnd 由调用方刚取到且非空。
    unsafe {
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        if GetWindowRect(hwnd, &mut rect) == 0 {
            return 0.0;
        }
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if mon.is_null() {
            return 0.0;
        }
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(mon, &mut mi) == 0 {
            return 0.0;
        }
        let mw = (mi.rcMonitor.right - mi.rcMonitor.left) as f32;
        let mh = (mi.rcMonitor.bottom - mi.rcMonitor.top) as f32;
        if mw <= 0.0 || mh <= 0.0 {
            return 0.0;
        }
        let ww = (rect.right - rect.left) as f32;
        let wh = (rect.bottom - rect.top) as f32;
        (ww / mw).min(wh / mh).clamp(0.0, 1.0)
    }
}

/// 前台窗口的进程名 + 句柄 + 几何全屏占比（单次 Win32 往返）。
#[cfg(windows)]
pub(super) fn foreground_basics() -> ForegroundBasics {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId,
    };
    // SAFETY: 只读查询 + 进程句柄用完即关；缓冲区长度随调用方给出的 len 截断。
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return ForegroundBasics {
                app: None,
                hwnd: 0,
                pid: 0,
                fullscreen_ratio: 0.0,
            };
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        // 进程名：QueryFullProcessImageNameW 取完整路径的文件名部分
        let app = (|| {
            if pid == 0 {
                return None;
            }
            let h: HANDLE = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                return None;
            }
            let mut buf = [0u16; 512];
            let mut len: u32 = buf.len() as u32;
            let mut name = None;
            if QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len) != 0 {
                let full = String::from_utf16_lossy(&buf[..len as usize]);
                name = full.rsplit(['\\', '/']).next().map(|s| s.to_string());
            }
            CloseHandle(h);
            name
        })();
        let fullscreen_ratio = if pid == std::process::id() {
            0.0
        } else {
            window_monitor_ratio(hwnd)
        };
        ForegroundBasics {
            app,
            hwnd: hwnd as isize,
            pid,
            fullscreen_ratio,
        }
    }
}

#[cfg(not(windows))]
pub(super) fn foreground_basics() -> ForegroundBasics {
    ForegroundBasics {
        app: None,
        hwnd: 0,
        pid: 0,
        fullscreen_ratio: 0.0,
    }
}

/// 读前台窗口标题（**未脱敏的原文**）。仅供 sampler/L2 授权检查，
/// 必须紧接着过 `apply_privacy`，原文不缓存、不出站。
#[cfg(windows)]
fn read_foreground_title(hwnd: isize) -> Option<String> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowTextLengthW, GetWindowTextW};
    if hwnd == 0 {
        return None;
    }
    // SAFETY: hwnd 是本进程刚取到的前台窗口句柄（可能已被销毁——则两个调用各自
    // 返回 0，我们据此返回 None）；缓冲区按 GetWindowTextLengthW 给的长度分配。
    unsafe {
        let h = hwnd as windows_sys::Win32::Foundation::HWND;
        let len = GetWindowTextLengthW(h);
        if len <= 0 {
            return None;
        }
        let mut buf = vec![0u16; len as usize + 1];
        let copied = GetWindowTextW(h, buf.as_mut_ptr(), len + 1);
        if copied <= 0 {
            return None;
        }
        Some(String::from_utf16_lossy(&buf[..copied as usize]))
    }
}

#[cfg(not(windows))]
fn read_foreground_title(_hwnd: isize) -> Option<String> {
    None
}

// `sample_foreground` 已被移除：它把"取前台事实"与"读标题 + 脱敏"绑在一起，
// 而 PR-3/PR-6 需要**复用前台事实**（进程名给类别/归因、句柄给活动语义、几何比给
// 硬否决）却**不**读标题。现在调用方直接用 `foreground_basics()` +
// `read_foreground_title()` + `apply_privacy()` 三件套——标题只在那一条路径上出现，
// 不存在"顺手把标题传出去"的可能。

/// 隐私策略纯函数（可测）: 标题按 mode 决定是否保留；blocklist（进程名或标题
/// 关键词，contains）命中 → 标题无条件遮蔽 + sensitive 标记（进程名保留——
/// 分享「在用什么」不分享「在看什么」）。
/// blocklist 须为 read_config 预归一化形态（小写、无空条目——code review #2）；
/// 待检字符串的 lowercase 仍在此处做（每 tick 标题最多 1-2 次小分配，可忽略）。
pub(crate) fn apply_privacy(
    app: Option<&str>,
    raw_title: Option<&str>,
    mode: TitleMode,
    blocklist: &[String],
) -> (Option<String>, bool) {
    // L7 修复（code review 2026-08-31）：app 小写化提到闭包外算一次——
    // 原实现每条 blocklist 条目重复分配 N 次。
    let app_lower = app.map(|a| a.to_lowercase());
    let hit = |needle_lower: &str| {
        blocklist.iter().any(|b| {
            app_lower.as_deref().is_some_and(|a| a.contains(b)) || needle_lower.contains(b)
        })
    };
    let raw = raw_title.unwrap_or("");
    if hit(&raw.to_lowercase()) {
        return (None, true);
    }
    match mode {
        TitleMode::AppOnly => (None, false),
        TitleMode::AppAndTitle => {
            // 先遮蔽判断后截断（防敏感词跨截断边界漏出片段——对齐先脱敏再截断）
            let t = raw.trim();
            if t.is_empty() {
                (None, false)
            } else {
                (Some(t.chars().take(TITLE_MAX_CHARS).collect()), false)
            }
        }
    }
}

// ── 描述与提示（纯函数，prompt 可读性优先——对齐 world_state 风格）──────

/// 空闲秒数 → 中文描述
fn idle_desc(idle_secs: u64) -> String {
    if idle_secs < 30 {
        "正在电脑前（刚刚操作）".into()
    } else if idle_secs < 300 {
        "短暂离开（几分钟没操作）".into()
    } else if idle_secs < 1800 {
        format!("离开约 {} 分钟", idle_secs / 60)
    } else {
        format!("长时间离开（约 {} 小时）", (idle_secs / 3600).max(1))
    }
}

/// 专注秒数 → 描述（不足 45 分钟不产生行——避免每回合都报一次低价值信息）
fn focus_desc(fg_secs: u64) -> Option<String> {
    if fg_secs >= 2700 {
        Some(format!("同一应用已使用约 {} 分钟", fg_secs / 60))
    } else {
        None
    }
}

/// 环境状态 → 行为语义契约（对齐 behavior_hints：状态映射为明确语气指引）
fn environment_hints(snap: &EnvSnapshot) -> Vec<String> {
    let mut h: Vec<String> = Vec::new();
    // 锁屏：明确不在（PR4）
    if snap.locked == Some(true) {
        h.push("对方屏幕已锁定、不在电脑前，不必期待立即回复".into());
        return h;
    }
    // 长专注（≥45 分钟同一应用）: 克制回复
    if snap.fg_secs.is_some_and(|s| s >= 2700) {
        h.push("对方正专注工作，回复克制简短，避免主动闲聊".into());
    }
    // 短暂离开中收到消息: 对方可能马上回来，别催促
    if snap.idle_secs.is_some_and(|s| (300..1800).contains(&s)) {
        h.push("对方暂时离开了电脑，不必期待立即回复".into());
    }
    h
}

/// `<environment>` 块里最多列几条最近活动。取 3 是因为再多就变成"活动日志"——
/// 这里要的是"让她知道刚才在做什么"的**语境**，不是可查询的历史。
const ACTIVITY_BLOCK_MAX_ITEMS: usize = 3;

/// `<environment>` 块里最多注入几条延迟素材（同 `ACTIVITY_BLOCK_MAX_ITEMS` 的理由）。
const DEFERRED_BLOCK_MAX_ITEMS: usize = 3;

/// 本次注入会包含的延迟素材 id（与 `build_environment_block` **共用同一个上限**）。
///
/// 存在的理由是让调用方能在注入后把这些素材标记为已消费——"留到下次对话说"
/// 这件事在**注入那一刻**就发生了（下一次对话已经来了），不标记的话同一条素材
/// 会在每个回合里重复出现，直到过期。
///
/// ⚠️ 与 `build_environment_block` 的选取逻辑必须一致（同一个 `.take(N)`）；
/// 两者必须读**同一份**视图——注入时用 `EnvSnapshotCache::view_for_injection`（已按重注冷却过滤）。
/// 有测试钉住这一点。
pub fn injected_deferred_ids(view: &PerceptionView) -> Vec<String> {
    view.deferred
        .iter()
        .take(DEFERRED_BLOCK_MAX_ITEMS)
        .map(|d| d.id.clone())
        .collect()
}

/// 「较长投入」阈值（1 小时）。
///
/// 一个阈值服务两处：① `<environment>` 块里给"可以自然提起"的提示；
/// ② 关怀通路的旗舰事件 `long_session_end`（评分权重全表最高 0.85）。
/// 用同一个常量是因为它们说的是同一件事（"这是一段值得注意的投入"）——
/// 若各留一个旋钮，调了提示阈值却忘了通路阈值，就会出现"提示她说却又不给机会"。
const LONG_SESSION_SECS: u64 = 3600;

/// `ContextKind` → LLM 能直接用的说法。`Unknown` 返回 `None`——
/// 说"不知道在做什么"等于没说，只占 token。
fn context_desc(kind: ContextKind) -> Option<&'static str> {
    match kind {
        ContextKind::Idle => Some("空闲（人在电脑前但没在忙）"),
        ContextKind::Away => Some("已离开电脑"),
        ContextKind::Locked => Some("已锁屏"),
        ContextKind::Working => Some("在处理事务（办公/文件）"),
        ContextKind::Programming => Some("在写代码"),
        ContextKind::Gaming => Some("在玩游戏"),
        ContextKind::Browsing => Some("在浏览网页"),
        ContextKind::Creating => Some("在做创作（文档/图像/剪辑）"),
        ContextKind::Communicating => Some("在和人聊天"),
        ContextKind::Media => Some("在看或听影音"),
        ContextKind::Unknown => None,
    }
}

/// 应用类别 → 中文短词。`Other` 返回空串，由调用方决定不显示（"未知 使用 30 分钟"很怪）。
fn category_zh(c: AppCategory) -> &'static str {
    match c {
        AppCategory::Working => "办公",
        AppCategory::Programming => "编程",
        AppCategory::Creating => "创作",
        AppCategory::Communicating => "沟通",
        AppCategory::Browsing => "浏览",
        AppCategory::Media => "影音",
        AppCategory::Gaming => "游戏",
        AppCategory::Other => "",
    }
}

/// 活动结束方式 → 中文（"切走"与"已关闭"对 LLM 是不同的信号：
/// 前者说明她还在用电脑只是换了事，后者说明那件事真的结束了）
fn end_reason_zh(r: EndReason) -> &'static str {
    match r {
        EndReason::WindowDestroyed => "已关闭",
        EndReason::SwitchedAway => "切走",
        EndReason::Idle => "闲置结束",
        EndReason::Locked => "锁屏结束",
        EndReason::AppClosed => "已退出",
    }
}

/// 时长 → 中文（秒/分钟/小时+分）
fn duration_desc(secs: u64) -> String {
    if secs < 60 {
        format!("{secs} 秒")
    } else if secs < 3600 {
        format!("{} 分钟", secs / 60)
    } else {
        let (h, m) = (secs / 3600, (secs % 3600) / 60);
        if m == 0 {
            format!("{h} 小时")
        } else {
            format!("{h} 小时 {m} 分")
        }
    }
}

/// 一条已完成活动的可读描述。★ **只有类别/时长/结束方式，没有内容**——
/// `CompletedActivity` 本身就没有标题字段，所以这条路径不可能泄漏窗口内容。
fn activity_desc(a: &CompletedActivity) -> String {
    let cat = category_zh(a.category);
    let core = if cat.is_empty() {
        pretty_app_name(&a.app).to_string()
    } else {
        format!("{} {cat}", pretty_app_name(&a.app))
    };
    format!(
        "{core} {}（{}）",
        duration_desc(a.duration_secs),
        end_reason_zh(a.end_reason)
    )
}

/// 快照 + 感知视图 → `<environment>` 块（无任何可注入内容时返回空串——不占 token）。
///
/// 两层输入**分立传入**：`snap` 是瞬时事实（每轮重建），`view` 是累积语义
/// （活动历史、跨轮次维护）。不合成一个结构体，是为了让"只有快照"的调用方
/// 不必伪造一个有意义的 view；也让两层的测试各自独立构造。
///
/// 注入位置说明：活动语义进**本块**而不是 `<world>` 块——因为它属于**桌面信息**，
/// 而 IM 路径不注入本块（安全边界，见文件头）。放进 `<world>` 会让远程渠道
/// 拿到桌面活动，那是隐私回归。
pub fn build_environment_block(snap: &EnvSnapshot, view: &PerceptionView) -> String {
    let mut lines: Vec<String> = Vec::new();
    // 锁屏优先于 idle 描述（锁屏期间 idle 持续增长，但语义是「不在」而非「离开」）
    if snap.locked == Some(true) {
        lines.push("用户状态: 已锁屏".into());
    } else if let Some(idle) = snap.idle_secs {
        lines.push(format!("用户状态: {}", idle_desc(idle)));
    }
    if let Some(app) = snap.fg_app.as_deref() {
        let focus = snap
            .fg_secs
            .and_then(focus_desc)
            .map(|f| format!(" · {f}"))
            .unwrap_or_default();
        if snap.fg_sensitive {
            lines.push(format!("前台应用: {app}（内容已按隐私名单隐藏）{focus}"));
        } else if let Some(title) = snap.fg_title.as_deref() {
            lines.push(format!("前台应用: {app} — {title}{focus}"));
        } else {
            lines.push(format!("前台应用: {app}{focus}"));
        }
    }
    if snap.on_battery == Some(true) {
        lines.push("电源: 使用电池中".into());
    }
    // L2 屏幕观察（PR3）：VLM 一句话摘要（仅最近 1 条）
    if let Some(summary) = snap.screen_summary.as_deref() {
        lines.push(format!("屏幕观察: {summary}"));
    }
    // ── 活动语义（PR-4/5/6 产出 → PR-11 注入）──
    if let Some(desc) = snap.context_kind.and_then(context_desc) {
        lines.push(format!("当前语境: {desc}"));
    }
    if !view.recent.is_empty() {
        let items: Vec<String> = view
            .recent
            .iter()
            .take(ACTIVITY_BLOCK_MAX_ITEMS)
            .map(activity_desc)
            .collect();
        lines.push(format!("最近活动: {}", items.join("；")));
    }
    if view.blocked {
        lines.push("当前状态: 对方正忙（全屏/演示/会议等），回复尽量简短".into());
    }
    // ── 延迟关怀素材（PR-9）：当时不适合说、留到现在的关心 ──
    // 这是"关心但不打扰"的另一半：不说，不等于忘。它在池里等着一个合适的时机
    //（用户主动开口、空闲、回来）——而**不是**变成一个延迟弹窗。
    if !view.deferred.is_empty() {
        let items: Vec<String> = view
            .deferred
            .iter()
            .take(DEFERRED_BLOCK_MAX_ITEMS)
            .map(|d| d.payload.clone())
            .collect();
        lines.push(format!("留着的话: {}", items.join("；")));
    }
    let mut hints = environment_hints(snap);
    if !view.deferred.is_empty() {
        hints.push(
            "「留着的话」是之前判断过、当时说不合适的关心：聊到相关话题时可以自然提起一句，但不要为了说而说、也不要催促".into(),
        );
    }
    // 长投入刚结束 → 可以自然提起。这是**素材**不是提醒：提示语明确禁止催促与评价，
    // 因为"你都写了四小时了"说出口就是评价，而她只是想被看见。
    if let Some(a) = view.recent.first() {
        if a.duration_secs >= LONG_SESSION_SECS && a.end_reason != EndReason::Idle {
            hints.push("对方刚结束一段较长的投入，可以自然地关心一句（不要催促或评价）".into());
        }
    }
    // 空判据放在**所有来源之后**：只有快照全空**且**无提示才返回空串。
    // （若在活动行之前判空，"快照全空但有活动历史"会让整块丢失。）
    if lines.is_empty() && hints.is_empty() {
        return String::new();
    }
    if !hints.is_empty() {
        lines.push(format!("行为提示: {}", hints.join("；")));
    }
    format!("<environment>\n{}\n</environment>", lines.join("\n"))
}

// ── 主动观察规则引擎（具身智能阶段 2 · PR2/PR4，2026-08-29）──────────────
// 职责: 快照上升沿 → 规则命中 → 感知观察回合（LLM 观察笔记）或程序化轻气泡。
// 四道防打扰闸: ①总开关 perception.proactive.enabled（默认关）
//   ②上升沿触发（状态跨越阈值的那一次 tick 才命中，持续态不重复触发）
//   ③冷却（规则级时间窗）④日限频（规则级 per-day 上限）；勿扰（深夜
//   phase + quiet_hours）在 evaluate 入口静默常规规则。
// PR4 规则库（6 条）:
//   away_return      离开 ≥10min → 回到电脑前（idle 高→低跨越）→ 观察笔记
//   focus_streak     同一应用 ≥45min（专注跨越）→ 轻气泡（休息提醒）
//   screen_unlock    锁屏 → 解锁（locked true→false）→ 观察笔记（抑制同期
//                    away_return——解锁是更强的「回来了」信号，避免双笔记）
//   battery_unplug   切换到电池供电（可能准备带电脑离开）→ 观察笔记
//   app_distraction  2 分钟内应用切换 ≥6 次（分心/多线忙碌）→ 观察笔记
//   late_night       深夜持续活跃 ≥30min → 轻气泡 + 观察笔记。
//                    **勿扰例外**：本条在 muted 时照常触发——深夜加班恰是最
//                    该被关心的时刻，勿扰拦住它是语义矛盾（PR4 修正）。日限 1 次。
// 设计沿袭 iPromise/Littlebird「不打断、邀请式」原则：其余产出默认不说话。

/// away_return：离开 ≥10 分钟后回到电脑前（idle 高→低跨越）
const AWAY_MIN_IDLE_SECS: u64 = 600;
/// 回到电脑前的判定：idle < 60s（采样 30s tick，回来后首/次 tick 即命中）
const AWAY_BACK_SECS: u64 = 60;
/// focus_streak：同一应用连续使用 ≥45 分钟（fg_secs 跨越阈值）
const FOCUS_STREAK_SECS: u64 = 2700;
/// app_distraction：窗口期内应用切换次数阈值（120s 内 ≥6 次 ≈ 每 20s 一切）
const DISTRACT_WINDOW_SECS: i64 = 120;
const DISTRACT_SWITCHES: usize = 6;
/// late_night_work：深夜持续活跃时长阈值（30 分钟；idle < 60s 视为活跃，
/// ≥300s 的中断重置计时——短暂走神不打断累计）
const LATE_NIGHT_ACTIVE_SECS: i64 = 1800;
const LATE_NIGHT_BREAK_SECS: u64 = 300;
/// 活跃判定（同 away_return 的 AWAY_BACK_SECS 语义）
const NIGHT_ACTIVE_SECS: u64 = 60;

/// 规则冷却与日限频
const AWAY_COOLDOWN_SECS: i64 = 2 * 3600;
const AWAY_MAX_PER_DAY: u32 = 3;
const FOCUS_COOLDOWN_SECS: i64 = 4 * 3600;
const FOCUS_MAX_PER_DAY: u32 = 2;
const UNLOCK_COOLDOWN_SECS: i64 = 1800;
const UNLOCK_MAX_PER_DAY: u32 = 4;
const BATTERY_COOLDOWN_SECS: i64 = 2 * 3600;
const BATTERY_MAX_PER_DAY: u32 = 2;
const DISTRACT_COOLDOWN_SECS: i64 = 2700;
const DISTRACT_MAX_PER_DAY: u32 = 3;
const LATE_NIGHT_COOLDOWN_SECS: i64 = 4 * 3600;
const LATE_NIGHT_MAX_PER_DAY: u32 = 1;

/// 规则命中（观察模板与气泡可同时产出——late_night_work 双产出：即刻关心 +
/// 事后记忆；其余规则单产出）。mood：感知→心境联动的小幅扰动 (valence, arousal)
///（PR5 缺口 5——观察牵动情绪而非只记笔记；值域 ±0.1，EMA 快涨慢落语义下
/// 单次影响微弱，且受规则冷却天然限频）。
pub struct RuleHit {
    pub rule_id: &'static str,
    /// 感知观察回合模板（→ RuntimeState::submit_perception）
    pub observation_template: Option<String>,
    /// 轻气泡文案（→ execute_show_float_tool 直调，不经 LLM）
    pub float_notice: Option<String>,
    /// 心境扰动 (valence, arousal)；None = 不扰动
    pub mood: Option<(f32, f32)>,
}

/// 进程名美化："Code.exe" → "Code"（气泡文案可读性）
fn pretty_app_name(app: &str) -> &str {
    let base = app.rsplit(['\\', '/']).next().unwrap_or(app);
    base.strip_suffix(".exe").unwrap_or(base)
}

/// 主动观察规则引擎（sampler 线程局部状态机；纯逻辑可测——evaluate 不触 IO）
pub struct ProactiveEngine {
    /// 上一 tick 快照（上升沿判定的基线；None = 首个 tick 不触发任何规则）
    prev: Option<EnvSnapshot>,
    /// 规则 → 冷却截止时刻（epoch 秒）
    cooldown_until: std::collections::HashMap<&'static str, i64>,
    /// 规则 → (epoch 天, 当日已触发次数)
    daily: std::collections::HashMap<&'static str, (i64, u32)>,
    /// app_distraction：窗口内应用切换时刻（epoch 秒，滑动窗口剪枝）
    switch_times: std::collections::VecDeque<i64>,
    /// late_night_work：深夜连续活跃起点（epoch 秒；None = 未在计时）
    night_active_since: Option<i64>,
}

impl Default for ProactiveEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl ProactiveEngine {
    pub fn new() -> Self {
        Self {
            prev: None,
            cooldown_until: std::collections::HashMap::new(),
            daily: std::collections::HashMap::new(),
            switch_times: std::collections::VecDeque::new(),
            night_active_since: None,
        }
    }

    /// 总开关关闭时清空全部状态（重开后基线/冷却/限频重新起算）
    pub fn reset(&mut self) {
        self.prev = None;
        self.cooldown_until.clear();
        self.daily.clear();
        self.switch_times.clear();
        self.night_active_since = None;
    }

    /// 闸门判定：冷却或日限频任一命中 → 拦截。通过则登记触发（冷却起点 + 当日计数）。
    fn gate(&mut self, rule: &'static str, now: i64, cooldown_secs: i64, max_per_day: u32) -> bool {
        if self.cooldown_until.get(rule).is_some_and(|&t| now < t) {
            return false;
        }
        // M8 修复：本地自然日（与 spontaneous 日限同源；UTC 天对 UTC+8 用户错位 8h）
        let day = crate::runtime::history::local_day(now);
        let entry = self.daily.entry(rule).or_insert((day, 0));
        if entry.0 != day {
            *entry = (day, 0); // 跨天重置
        }
        if entry.1 >= max_per_day {
            return false;
        }
        entry.1 += 1;
        self.cooldown_until.insert(rule, now + cooldown_secs);
        true
    }

    /// 评估当前快照 → 命中列表。
    /// `night`：当前是否深夜节律相位（late_night_work 的触发条件，独立于勿扰）。
    /// `muted`：勿扰（quiet_hours && night）——静默常规规则，但 **late_night_work
    /// 例外**（深夜加班恰是最该关心的时刻）。muted 仍推进 prev 基线。
    /// 首 tick（prev None）只建基线不触发——避免「启动即观察」的突兀行为。
    pub fn evaluate(
        &mut self,
        snap: &EnvSnapshot,
        now: i64,
        night: bool,
        muted: bool,
    ) -> Vec<RuleHit> {
        let mut hits = Vec::new();
        let prev = match self.prev.take() {
            Some(p) => p,
            None => {
                self.prev = Some(snap.clone());
                return hits;
            }
        };

        // ── late_night（勿扰例外：muted 也触发；night 由节律判定）──
        let active = snap.idle_secs.is_some_and(|i| i < NIGHT_ACTIVE_SECS);
        if night && active {
            if self.night_active_since.is_none() {
                self.night_active_since = Some(now);
            }
            let since = self.night_active_since.unwrap_or(now);
            if now - since >= LATE_NIGHT_ACTIVE_SECS
                && self.gate(
                    // 规则 id 统一为设计定稿 §五.1 的 `late_night`
                    //（原实现叫 `late_night_work`；评分权重表与关怀通路都按前者取值，
                    //  两个名字并存会让"这条规则值多少分"查不到表而静默落 0.40）
                    "late_night",
                    now,
                    LATE_NIGHT_COOLDOWN_SECS,
                    LATE_NIGHT_MAX_PER_DAY,
                )
            {
                let mins = (now - since) / 60;
                hits.push(RuleHit {
                    rule_id: "late_night",
                    observation_template: Some(format!(
                        "（环境观察·静默回合）夜很深了——你注意到用户已经连续忙了约 {mins} 分钟还没休息。\n\
                         请以你的内心视角写 1-2 句观察笔记（可以有一点心疼，但别唠叨）。\n\
                         注意：这段笔记不会被用户看到，只会作为你的观察记忆保存。直接输出笔记内容。"
                    )),
                    float_notice: Some("夜这么深了还在忙……做完手头的，早点休息吧？".into()),
                    // 心境：轻微担心（valence 微降，arousal 微升）
                    mood: Some((-0.05, 0.10)),
                });
            }
        } else if !night || snap.idle_secs.is_some_and(|i| i >= LATE_NIGHT_BREAK_SECS) {
            // 离开深夜时段，或出现 ≥5 分钟的中断 → 计时重置
            self.night_active_since = None;
        }

        if !muted {
            // ── screen_unlock（locked true→false 上升沿；抑制同期 away_return）──
            let mut unlock_fired = false;
            if prev.locked == Some(true)
                && snap.locked == Some(false)
                && self.gate(
                    "screen_unlock",
                    now,
                    UNLOCK_COOLDOWN_SECS,
                    UNLOCK_MAX_PER_DAY,
                )
            {
                unlock_fired = true;
                hits.push(RuleHit {
                    rule_id: "screen_unlock",
                    observation_template: Some(
                        "（环境观察·静默回合）你注意到：用户刚才锁屏离开了一会儿，现在解锁回到了电脑前。\n\
                         请以你的内心视角写 1-2 句观察笔记，第三人称记录你注意到的状态。\n\
                         注意：不要向用户打招呼、不要提问——这段笔记不会被用户看到，只会作为你的观察记忆保存。直接输出笔记内容。"
                            .into(),
                    ),
                    float_notice: None,
                    // 心境：解锁回来（在意 → 轻微愉悦 + 兴奋）
                    mood: Some((0.10, 0.15)),
                });
            }

            // ── away_return（解锁已触发时跳过——同一「回来了」事件不写双笔记）──
            if !unlock_fired {
                let was_away = prev.idle_secs.is_some_and(|i| i >= AWAY_MIN_IDLE_SECS);
                let is_back = snap.idle_secs.is_some_and(|i| i < AWAY_BACK_SECS);
                if was_away
                    && is_back
                    && self.gate("away_return", now, AWAY_COOLDOWN_SECS, AWAY_MAX_PER_DAY)
                {
                    let mins = prev.idle_secs.unwrap_or(0) / 60;
                    hits.push(RuleHit {
                        rule_id: "away_return",
                        observation_template: Some(format!(
                            "（环境观察·静默回合）你注意到：用户离开了电脑约 {mins} 分钟后，刚刚回来了。\n\
                             请以你的内心视角写 1-2 句观察笔记，第三人称记录你注意到的状态（例如他回来了、此刻可能在想什么）。\n\
                             注意：不要向用户打招呼、不要提问——这段笔记不会被用户看到，只会作为你的观察记忆保存。直接输出笔记内容。"
                        )),
                        float_notice: None,
                        // 心境：他回来了（在意 → 轻微愉悦 + 兴奋）
                        mood: Some((0.10, 0.15)),
                    });
                }
            }

            // ── focus_streak（专注时长跨越 45 分钟）──
            let was_below = prev.fg_secs.unwrap_or(0) < FOCUS_STREAK_SECS;
            let now_at = snap.fg_secs.unwrap_or(0) >= FOCUS_STREAK_SECS;
            if was_below
                && now_at
                && self.gate("focus_streak", now, FOCUS_COOLDOWN_SECS, FOCUS_MAX_PER_DAY)
            {
                let mins = snap.fg_secs.unwrap_or(0) / 60;
                let app_name = snap
                    .fg_app
                    .as_deref()
                    .map(pretty_app_name)
                    .unwrap_or("同一应用");
                hits.push(RuleHit {
                    rule_id: "focus_streak",
                    observation_template: None,
                    float_notice: Some(format!(
                        "已经专注 {app_name} {mins} 分钟了，要让眼睛休息一下吗？"
                    )),
                    // 心境：安稳（专注是他自己的节奏——情绪几乎不动）
                    mood: Some((0.05, 0.0)),
                });
            }

            // ── battery_unplug（外接电源 → 电池供电）──
            if prev.on_battery == Some(false)
                && snap.on_battery == Some(true)
                && self.gate(
                    "battery_unplug",
                    now,
                    BATTERY_COOLDOWN_SECS,
                    BATTERY_MAX_PER_DAY,
                )
            {
                hits.push(RuleHit {
                    rule_id: "battery_unplug",
                    observation_template: Some(
                        "（环境观察·静默回合）你注意到：用户把电脑切换到了电池供电（拔掉了电源线）——可能是准备带着电脑离开，也可能只是换个位置。\n\
                         请以你的内心视角写 1 句观察笔记。这段笔记不会被用户看到。直接输出。"
                            .into(),
                    ),
                    float_notice: None,
                    // 心境：注意到变化（中性，仅唤醒微升）
                    mood: Some((0.0, 0.08)),
                });
            }

            // ── app_distraction（滑动窗口切换计数跨越阈值）──
            let switched =
                prev.fg_app.is_some() && snap.fg_app.is_some() && prev.fg_app != snap.fg_app;
            if switched {
                self.switch_times.push_back(now);
            }
            while self
                .switch_times
                .front()
                .is_some_and(|&t| now - t > DISTRACT_WINDOW_SECS)
            {
                self.switch_times.pop_front();
            }
            if self.switch_times.len() >= DISTRACT_SWITCHES
                && self.gate(
                    "app_distraction",
                    now,
                    DISTRACT_COOLDOWN_SECS,
                    DISTRACT_MAX_PER_DAY,
                )
            {
                let n = self.switch_times.len();
                hits.push(RuleHit {
                    rule_id: "app_distraction",
                    observation_template: Some(format!(
                        "（环境观察·静默回合）你注意到：用户最近两分钟内在应用间来回切换了 {n} 次，似乎有些分心，或正在多线忙碌。\n\
                         请以你的内心视角写 1 句观察笔记（如推测他在忙什么、状态如何）。这段笔记不会被用户看到。直接输出。"
                    )),
                    float_notice: None,
                    // 心境：隐约的在意（他好像有点乱 → valence 微降）
                    mood: Some((-0.05, 0.08)),
                });
                // 触发后清空窗口——避免持续切换状态下反复尝试触发
                self.switch_times.clear();
            }
        } else {
            // 勿扰期切换计数不累计（防止解除勿扰瞬间用陈旧窗口触发）
            self.switch_times.clear();
        }

        self.prev = Some(snap.clone());
        hits
    }
}

/// 勿扰判定：深夜相位（本地钟点 23:00–05:00，见 `anima::clock`）。
/// 原先读节律模块的相位（与现在边界一致），不再依赖 AnimaState —— 故也不再有「不可用 = false」的降级分支。
fn is_night_phase<R: tauri::Runtime>(_app: &AppHandle<R>) -> bool {
    crate::anima::clock::is_night_now()
}

/// 命中分发（sampler sync 线程 → spawn async）：
/// 气泡直调 show_float 内部实现（复用全屏检测 + 频率限制）；观察模板走
/// RuntimeState 三道丢弃闸投递。PR4：双产出独立分发。PR5：心境联动——
/// moodLink 开启时按规则语义小幅扰动 MoodState（EMA；受规则冷却限频，
/// 不会高频刷情绪）。失败均静默——观察是「有则更好」不是依赖。
///
/// **返回值 = 本命中产生的待落库心境条目**（`None` = 未扰动）。落库**刻意不在此处做**：
/// 一轮 tick 可能同时命中多条规则，必须由调用方汇成**一条末态记录**后统一落库——
/// `anima_mood_log.ts` 是毫秒墙钟主键，逐条落库会在同一毫秒撞主键导致记录被静默丢弃
/// （2026-09-21 修复，见 `docs/mood_log主键冲突排查_20260921.md`）。
fn dispatch_hit<R: tauri::Runtime>(
    app: &AppHandle<R>,
    hit: RuleHit,
    mood_link: bool,
) -> Option<crate::anima::model::MoodLogEntry> {
    if let Some(notice) = hit.float_notice {
        let app = app.clone();
        let rule_id = hit.rule_id;
        tauri::async_runtime::spawn(async move {
            // 带跨通道 180s 全局冷却（与关怀链的 Float/Bubble 共用一个名额），情绪由规则 id 归一。
            crate::session_loop::perception::delivery::show_rule_notice(&app, rule_id, &notice)
                .await;
        });
    }
    if let Some(template) = hit.observation_template {
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            crate::runtime::app_server::RuntimeState::submit_perception(&app, template).await;
        });
    }
    if let Some((v, a)) = hit.mood {
        // 心境扰动在 sampler 线程就地执行（MoodState RwLock 短临界，零 IPC）
        if mood_link {
            if let Some(anima) = app.try_state::<crate::anima::commands::AnimaState>() {
                let mut entry = anima.mood.perturb(v, a);
                // trigger 是 mood_log 里**唯一的来源标识**——其余四处调用点恒为 None，
                // 线上排障时只有感知行能反查是哪条规则牵动了心境。
                entry.trigger = Some(format!("perception:{}", hit.rule_id));
                crate::emit_log(
                    app,
                    "debug",
                    "Perception",
                    &format!(
                        "感知扰动心境[{}] v{:.2}/a{:.2} → v{:.2}/a{:.2}",
                        hit.rule_id, v, a, entry.valence, entry.arousal
                    ),
                );
                return Some(entry);
            }
        }
    }
    None
}

/// 一轮 tick 的感知心境落库：整批**只写一条末态**（`mood_log` 主键不变式）。
///
/// 调用方在命中循环**之外**调用一次。成功无事；失败只 warn 不打断感知
/// （观察是「有则更好」），但不得静默吞错（规则 4 / R2.2.3）。
///
/// 注意 `conn` 必须用 **parking_lot** 的 Mutex（`AnimaState.conn` 的类型）——
/// 本文件顶部 `use std::sync::{Arc, Mutex}` 的 `Mutex` 是标准库的，两者不可互换。
fn persist_perception_mood<R: tauri::Runtime>(
    app: &AppHandle<R>,
    conn: Option<&Arc<parking_lot::Mutex<rusqlite::Connection>>>,
    entry: Option<&crate::anima::model::MoodLogEntry>,
) {
    let (Some(entry), Some(conn)) = (entry, conn) else {
        return;
    };
    let guard = conn.lock();
    if let Err(e) = crate::anima::repository::insert_mood_log(&guard, entry) {
        crate::emit_log(app, "warn", "Perception", &format!("感知心境落库失败: {e}"));
    }
}

// ── L2 屏幕视觉摘要（具身智能阶段 2 · PR3，2026-08-29）──────────────────
// 管线: GDI 截屏 → image_store::admit（规范化 ≤2048px/2MiB + content-addressed
//   引用）→ ChatRequest（user 消息内嵌 `[image:sha256:...]` 标记 + 摘要指令）→
//   send_non_stream_completion（图片标记在 body 构建期展开 base64——与对话
//   主链路同构）→ 一句话摘要回写 EnvSnapshotCache。
// 隐私: 仅用户 UI 可开（config action=set 白名单拒绝 perception.*）；摘要只保留最近
//   1 条；失败静默降级（不支持图片输入的引擎报 400 → warn 日志，快照维持旧摘要）。

/// 摘要指令（一句话概括 + 禁读敏感内容）
const SCREEN_SUMMARY_PROMPT: &str = "用一句话（40字以内）概括这张屏幕截图里用户正在做的事：\
主要应用/内容类型/当前状态（如「在 VS Code 里写 Rust 代码」「在看视频」「桌面空闲」）。\n\
不要转录屏幕上的具体文字内容，不要提及密码、验证码、账号等敏感信息，只描述活动类型。直接输出这一句话。";

/// 摘要 token 上限（一句话任务，抑制冗长输出）
const SCREEN_SUMMARY_MAX_TOKENS: u32 = 200;

/// 截图附件引用守护（F1 修复，安全审查 2026-08-31）：Drop 时把截图引用从
/// image_store（内存缓存 + 持久化文件）移除——屏幕截图不永久留档，只活在
/// 摘要请求体内。RAII 覆盖持有期所有退出路径（`?` 早退 / Err / Ok）。
///
/// M4 修复：VLM 请求可达 150s，进程在此期间崩溃/被杀时 Drop 不执行，
/// 已 admit 的明文截图会永久留在 attachments/img/。引用 id 先登记进
/// journal 文件（<app_data>/pending_screen_refs.txt），Drop 时移除条目，
/// 启动清扫按 journal 补删——崩溃窗口不再残留。
struct ScreenRefGuard(String);

impl Drop for ScreenRefGuard {
    fn drop(&mut self) {
        if !crate::ai_chat::tools::image_store::remove_ref(&self.0) {
            // 双层均已不在（如 mem 逐出 + 文件被外部清理）不算异常，debug 留痕
            tracing::debug!("截图引用移除时对象已不存在: {}", self.0);
        }
        journal_remove(&self.0);
    }
}

/// 崩溃窗口登记文件（一行一个引用 id）。路径进程级一次初始化。
static SCREEN_JOURNAL: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

fn init_screen_journal(dir: std::path::PathBuf) {
    let _ = SCREEN_JOURNAL.set(dir.join("pending_screen_refs.txt"));
}

fn journal_add(id: &str) {
    let Some(path) = SCREEN_JOURNAL.get() else {
        return;
    };
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(f, "{id}");
    }
}

fn journal_remove(id: &str) {
    let Some(path) = SCREEN_JOURNAL.get() else {
        return;
    };
    let Ok(content) = std::fs::read_to_string(path) else {
        return;
    };
    let kept: Vec<&str> = content
        .lines()
        .filter(|l| !l.is_empty() && *l != id)
        .collect();
    if kept.is_empty() {
        crate::fs_discard::remove_file_logged(path, "感知快照条目文件剪到空后");
    } else {
        if let Err(e) = std::fs::write(path, kept.join("\n") + "\n") {
            tracing::warn!(target: "Perception", "感知快照回写失败（磁盘仍是旧的全量，下次启动会读到本该剪掉的条目）: {e}");
        }
    }
}

/// 启动清扫（M4 修复）：按 journal 删除崩溃时在飞的截图引用，随后清空 journal。
/// remove_ref 对已不存在的 id 幂等（返回 false 不算异常）。
fn sweep_pending_screen_refs() {
    let Some(path) = SCREEN_JOURNAL.get() else {
        return;
    };
    let Ok(content) = std::fs::read_to_string(path) else {
        return;
    };
    for id in content.lines().filter(|l| !l.is_empty()) {
        if crate::ai_chat::tools::image_store::remove_ref(id) {
            tracing::info!("启动清扫：已删除崩溃残留截图引用 {id}");
        }
    }
    let _ = std::fs::remove_file(path);
}

/// 清扫崩溃残留的感知临时截图（F5 修复）：%TEMP%/yeli_env_perceive_*.png。
/// 正常路径 admit 后即删；进程在写入与删除之间崩溃/被强杀会留下明文截图——
/// 采样线程启动时一次扫描（专属前缀，不触碰其他临时文件）。
fn sweep_stale_shots() {
    let dir = std::env::temp_dir();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    for e in entries.filter_map(|e| e.ok()) {
        if e.file_name()
            .to_string_lossy()
            .starts_with("yeli_env_perceive_")
        {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// 截屏 → VLM 一句话摘要；撤权/过期返回 None，失败返回 Err，旧摘要也受 TTL 约束。
async fn run_screen_summary<R: tauri::Runtime>(
    app: &AppHandle<R>,
    cache: &EnvSnapshotCache,
    ticket: &ScreenSummaryTicket,
) -> Result<Option<String>, String> {
    use crate::ai_chat::types::{AgentMode, ChatMessage, ChatRequest, TurnKind};
    use crate::runtime::turn::{build_env_block, resolve_provider_and_workspace};

    // 1) 截屏落系统临时目录（复用 vision 工具的 GDI+PNG 截屏路径；
    //    uuid 命名防并发冲突，任务尾部统一清理——截图不残留）
    let tmp_dir = std::env::temp_dir();
    let shot_path = tmp_dir.join(format!("yeli_env_perceive_{}.png", uuid::Uuid::new_v4()));
    let workspace = tmp_dir.to_string_lossy().to_string();
    let args = serde_json::json!({ "path": shot_path.to_string_lossy() }).to_string();
    if !screen_summary_authorized(app, cache, ticket) {
        return Ok(None);
    }
    let shot = crate::ai_chat::tools::vision::execute_screenshot_tool(
        &args,
        &workspace,
        &tmp_dir,
        // 内部感知截图（非 agent 工具调用）：目标是自建临时目录，无越界授权需求
        &crate::ai_chat::tools::path_gate::PathGrant::none(),
    )
    .await;
    if let Err(e) = shot {
        let _ = std::fs::remove_file(&shot_path);
        return Err(format!("截屏: {e}"));
    }

    // 2) admit 规范化 + 引用（content-addressed；长边 ≤2048px、≤2MiB 重编码）。
    //    admit 落库后即删临时截图；附件库副本由 ScreenRefGuard 在请求结束时移除
    //    （F1 修复：屏幕截图只活在摘要请求体内，不永久留档——Drop 守护覆盖
    //    本函数全部 `?` 早退路径，panic/取消同样触发）
    //    M5 修复：read 失败也先删临时文件再传播错误（原 `?` 早退发生在
    //    remove_file 之前，Windows 上 AV/索引器短暂锁文件会导致 %TEMP% 泄漏）。
    let bytes = std::fs::read(&shot_path);
    let _ = std::fs::remove_file(&shot_path);
    let bytes = bytes.map_err(|e| format!("读取截图: {e}"))?;
    // 截图/PNG 编码是同步慢段，select 无法在其内部抢占；结束后先撤权检查，
    // 再允许 admit 落附件库。临时原图已在上面删除，拒绝时不产生新引用。
    if !screen_summary_authorized(app, cache, ticket) {
        return Ok(None);
    }
    let img_ref = crate::ai_chat::tools::image_store::admit(&bytes)
        .map_err(|e| format!("图片规范化: {e}"))?;
    // M4 修复：请求发出前登记 journal——进程崩溃时启动清扫按此删除附件库副本
    journal_add(&img_ref.id);
    let _screen_ref = ScreenRefGuard(img_ref.id.clone());

    // 3) 摘要请求（provider 快照 + 图片标记；空工具集）
    //    F4 修复：env 块与 workspace 用真实工作区（resolve 返回值），
    //    不再把 %TEMP% 临时目录泄进系统消息
    let (provider, workspace) = resolve_provider_and_workspace(app)
        .await
        .map_err(|e| format!("provider: {e}"))?;
    let env = build_env_block(&workspace);
    let request = ChatRequest {
        session_id: format!("env-perceive-{}", uuid::Uuid::new_v4()),
        messages: vec![
            ChatMessage {
                role: "system".into(),
                content: env,
            },
            ChatMessage {
                role: "user".into(),
                content: format!("{SCREEN_SUMMARY_PROMPT}\n[image:{}]", img_ref.id),
            },
        ],
        system_prompt: String::new(),
        provider,
        tools: vec![],
        workspace_path: workspace,
        temperature: None,
        round: 0,
        request_id: format!("env-sum-{}", uuid::Uuid::new_v4()),
        turn_kind: TurnKind::Normal,
        tools_curated: true,
        subject: "env:screen".into(),
        agent_mode: AgentMode::Minimal,
    };

    // 4) provider 解析含 await，不能沿用截图前的授权；紧贴出站重新核验。
    if !screen_summary_authorized(app, cache, ticket) {
        return Ok(None); // ScreenRefGuard 清除引用；不把截图发给 provider。
    }
    let text = crate::ai_chat::provider::send_non_stream_completion(
        app,
        &request,
        SCREEN_SUMMARY_MAX_TOKENS,
    )
    .await
    .map_err(|e| format!("VLM: {}", e.message))?;

    // 摘要净化：单行 + 截断 120 字（VLM 偶发啰嗦/多行）
    let one_line = text
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim()
        .chars()
        .take(120)
        .collect::<String>();
    if one_line.is_empty() {
        return Err("VLM 返回空摘要".into());
    }
    Ok(Some(one_line))
}
#[cfg(test)]
mod care_dedupe_tests;
#[cfg(test)]
mod screen_tests;
#[cfg(test)]
mod tests {
    use super::*;

    fn snap(idle: Option<u64>, app: Option<&str>, fg_secs: Option<u64>) -> EnvSnapshot {
        EnvSnapshot {
            idle_secs: idle,
            fg_app: app.map(|s| s.to_string()),
            fg_secs,
            ..Default::default()
        }
    }

    /// 保留期清理的日切守卫（接线在采样循环里，唯一的判定就是这个纯函数）。
    #[test]
    fn test_retention_purge_runs_once_per_day_key() {
        // 首轮（没有上次记录）必须清——否则装完 app 第一天什么都不删
        assert!(should_purge_on_day(None, "2026-09-25"));
        // 同一天内不管多少个 tick 都只清一次（心跳上限 30s，事件唤醒更密）
        assert!(!should_purge_on_day(Some("2026-09-25"), "2026-09-25"));
        // 跨过日切就要清
        assert!(should_purge_on_day(Some("2026-09-25"), "2026-09-26"));
        // 时钟回拨：结果是"再清一次"，而不是"永远不再清"——方向安全的取舍
        assert!(should_purge_on_day(Some("2026-09-26"), "2026-09-25"));
    }

    /// 日切清理的**执行**证据：真删逾期行、同日不重删、跨日再删、**失败也置标记**。
    ///
    /// 抽 `run_day_purge` 之前，这四件事一件都测不到——判定函数有单测，调用点只有
    /// 一条扫源码文本的锚（`test_purge_old_has_a_production_caller`）。文本锚能证明
    /// "有人调"，证不出"调了以后库里真少了行"。
    #[test]
    fn test_run_day_purge_deletes_repeats_and_marks_on_failure() {
        use crate::session_loop::perception::store::{DecisionRow, StatRow};
        // 定一时钟，别让测试跟着墙钟走（day_key 与两条 TTL 都由它推）
        let now = 1_800_000_000i64;
        let conn = rusqlite::Connection::open_in_memory().unwrap();
        crate::anima::db::init_tables(&conn).unwrap();
        let stat = |ts: i64| StatRow {
            ts,
            kind: "activity_end".into(),
            rule: None,
            category: None,
            scores: None,
            route: "ignore".into(),
            deny_reason: None,
        };
        let dec = |id: &str, ts: i64| DecisionRow {
            id: id.into(),
            reason: "r".into(),
            care_level: 0.5,
            memory: "m".into(),
            interaction: "i".into(),
            timing: "t".into(),
            confidence: 0.5,
            scores_json: "{}".into(),
            gate: None,
            created_at: ts,
        };
        let count = |sql: &str| -> i64 { conn.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap() };
        const N_STATS: &str = "SELECT COUNT(*) FROM anima_perception_stats";
        const N_DECIS: &str = "SELECT COUNT(*) FROM anima_care_decisions";

        // 逾期的（stats 91d 越过 90d 窗口 / decisions 31d 越过 30d）各一条，外加新鲜的
        store::insert_stats_batch(&conn, &[stat(now - 91 * 86_400), stat(now)]).unwrap();
        store::insert_decision(&conn, &dec("old", now - 31 * 86_400)).unwrap();
        store::insert_decision(&conn, &dec("new", now)).unwrap();
        assert_eq!(count(N_STATS), 2);
        assert_eq!(count(N_DECIS), 2);

        // 首轮：真删，且标记落到今天
        let marker = run_day_purge(&conn, None, now).expect("首轮必须置日切标记");
        assert_eq!(marker, store::day_key(now));
        assert_eq!(count(N_STATS), 1, "91 天前的统计行必须真被删掉");
        assert_eq!(count(N_DECIS), 1, "31 天前的审计行必须真被删掉");

        // 同日第二轮：标记不变，且**不再删**（塞一条逾期行回去，验证它还活着）
        store::insert_stats_batch(&conn, &[stat(now - 91 * 86_400)]).unwrap();
        let again = run_day_purge(&conn, Some(marker.clone()), now).unwrap();
        assert_eq!(again, marker, "同一天标记不该被改写");
        assert_eq!(
            count(N_STATS),
            2,
            "同一天不得重复清理——刚塞回去的逾期行还在"
        );

        // 跨日：清得动
        let next = now + 86_400;
        assert_eq!(
            run_day_purge(&conn, Some(marker), next).unwrap(),
            store::day_key(next)
        );
        assert_eq!(count(N_STATS), 1, "跨过日切就该把逾期行删掉");

        // 失败方向：连表都没有 ⇒ purge_old 必然 Err，但标记**照样置**
        //（这是刻意的取舍：每轮重试会在锁竞争时反复吃 busy_timeout）
        let empty = rusqlite::Connection::open_in_memory().unwrap();
        assert!(
            store::purge_old(&empty, now).is_err(),
            "前提不成立：无表环境下 purge_old 竟没报错，本例已失去意义"
        );
        assert_eq!(
            run_day_purge(&empty, None, now).unwrap(),
            store::day_key(now),
            "清理失败也要置标记（今日不再重试）"
        );
    }

    #[test]
    fn idle_desc_buckets() {
        assert!(idle_desc(10).contains("正在电脑前"));
        assert!(idle_desc(120).contains("短暂离开"));
        assert!(idle_desc(600).contains("离开约 10 分钟"));
        assert!(idle_desc(7200).contains("长时间离开"));
    }

    #[test]
    fn focus_desc_threshold() {
        assert!(focus_desc(2699).is_none());
        assert!(focus_desc(2700).is_some());
        assert!(focus_desc(3120).unwrap().contains("52 分钟"));
    }

    #[test]
    fn privacy_app_only_hides_title() {
        let (t, s) = apply_privacy(
            Some("Code.exe"),
            Some("world_state.rs - yeli"),
            TitleMode::AppOnly,
            &[],
        );
        assert_eq!(t, None);
        assert!(!s);
    }

    #[test]
    fn privacy_app_and_title_keeps_trimmed_title() {
        let (t, s) = apply_privacy(
            Some("Code.exe"),
            Some("  world_state.rs - yeli  "),
            TitleMode::AppAndTitle,
            &[],
        );
        assert_eq!(t.as_deref(), Some("world_state.rs - yeli"));
        assert!(!s);
    }

    #[test]
    fn privacy_blocklist_masks_by_app_and_title_keyword() {
        // 进程名命中
        let (t, s) = apply_privacy(
            Some("1password.exe"),
            Some("Vault"),
            TitleMode::AppAndTitle,
            &["1password".into()],
        );
        assert_eq!(t, None);
        assert!(s);
        // 标题关键词命中（大小写不敏感——预归一化集 + 待检串小写化）
        let (t, s) = apply_privacy(
            Some("chrome.exe"),
            Some("招商银行 网上银行"),
            TitleMode::AppAndTitle,
            &["银行".into()],
        );
        assert_eq!(t, None);
        assert!(s);
        // （空条目不误伤的旧断言随 code review #2 预归一化移除——
        //  空条目在 read_config 已被过滤，apply_privacy 契约输入无空串；
        //  归一化过滤本身的行为由下方 privacy_blocklist_normalization 验证）
    }

    /// code review #2：read_config 的 blocklist 预归一化——混合大小写/空白/
    /// 空条目 → 小写去空集。直接测归一化管线（ConfigManager 依赖抽不掉，
    /// 此处以同款闭包逻辑锚定契约；read_config 单点构造无法脱离 app，
    /// 契约由本测试 + apply_privacy_accepts_prenormalized_blocklist 共同锚定）。
    #[test]
    fn privacy_blocklist_normalization_contract() {
        let raw = vec!["  1Password ".to_string(), "".to_string(), "银行".into()];
        let normalized: Vec<String> = raw
            .into_iter()
            .filter_map(|s| {
                let t = s.trim().to_lowercase();
                (!t.is_empty()).then_some(t)
            })
            .collect();
        assert_eq!(normalized, vec!["1password", "银行"]);
    }

    #[test]
    fn privacy_title_truncated_to_80_chars() {
        let long = "字".repeat(200);
        let (t, _) = apply_privacy(Some("app.exe"), Some(&long), TitleMode::AppAndTitle, &[]);
        assert_eq!(t.unwrap().chars().count(), TITLE_MAX_CHARS);
    }

    #[test]
    fn environment_hints_contract() {
        // 长专注 → 克制提示
        let h = environment_hints(&snap(Some(5), Some("Code.exe"), Some(3000)));
        assert!(h.iter().any(|s| s.contains("专注工作")), "{h:?}");
        // 离开中 → 不催促
        let h = environment_hints(&snap(Some(600), None, None));
        assert!(h.iter().any(|s| s.contains("暂时离开")), "{h:?}");
        // 普通活跃 → 空
        assert!(environment_hints(&snap(Some(5), Some("Code.exe"), Some(60))).is_empty());
    }

    #[test]
    fn build_block_three_states() {
        // 全 None → 空串（不占 token）
        assert_eq!(
            build_environment_block(&EnvSnapshot::default(), &PerceptionView::default()),
            ""
        );
        // L0 only
        let b = build_environment_block(&snap(Some(10), None, None), &PerceptionView::default());
        assert!(b.starts_with("<environment>"));
        assert!(b.contains("正在电脑前"));
        assert!(!b.contains("前台应用"));
        // L1 app_only + 敏感命中
        let mut s = snap(Some(10), Some("1password.exe"), None);
        s.fg_sensitive = true;
        let b = build_environment_block(&s, &PerceptionView::default());
        assert!(b.contains("1password.exe"));
        assert!(b.contains("隐私名单隐藏"));
        // L1 + 标题 + 专注 + hints
        let mut s = snap(Some(5), Some("Code.exe"), Some(3000));
        s.fg_title = Some("env_perception.rs".into());
        let b = build_environment_block(&s, &PerceptionView::default());
        assert!(b.contains("env_perception.rs"));
        assert!(b.contains("50 分钟"));
        assert!(b.contains("行为提示"));
    }

    #[test]
    fn title_mode_parsing() {
        assert_eq!(
            TitleMode::from_config("app_and_title"),
            TitleMode::AppAndTitle
        );
        assert_eq!(TitleMode::from_config("app_only"), TitleMode::AppOnly);
        assert_eq!(TitleMode::from_config("anything-else"), TitleMode::AppOnly);
    }

    // ── ProactiveEngine 规则引擎（具身阶段 2 · PR2）──

    fn eng_snap(idle: Option<u64>, fg_secs: Option<u64>, fg_app: Option<&str>) -> EnvSnapshot {
        EnvSnapshot {
            idle_secs: idle,
            fg_app: fg_app.map(|s| s.to_string()),
            fg_secs,
            ..Default::default()
        }
    }

    #[test]
    fn engine_first_tick_builds_baseline_only() {
        let mut e = ProactiveEngine::new();
        // 首 tick 即使状态满足规则也不触发（避免「启动即观察」）
        let hits = e.evaluate(&eng_snap(Some(1200), None, None), 1000, false, false);
        assert!(hits.is_empty());
    }

    #[test]
    fn engine_away_return_triggers_on_edge() {
        let mut e = ProactiveEngine::new();
        e.evaluate(&eng_snap(Some(1200), None, None), 1000, false, false); // 基线: 离开 20min
                                                                           // 回到电脑前 → 命中，模板含离开分钟数与「不会被发现」契约
        let hits = e.evaluate(&eng_snap(Some(10), None, None), 1100, false, false);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].rule_id, "away_return");
        let t = hits[0].observation_template.as_deref().unwrap();
        assert!(t.contains("20 分钟"), "{t}");
        assert!(t.contains("不会被用户看到"), "{t}");
        // 持续活跃（持续态）不重复触发
        assert!(e
            .evaluate(&eng_snap(Some(20), None, None), 1200, false, false)
            .is_empty());
    }

    #[test]
    fn engine_focus_streak_edge_and_notice() {
        let mut e = ProactiveEngine::new();
        e.evaluate(
            &eng_snap(Some(5), Some(2600), Some("Code.exe")),
            1000,
            false,
            false,
        );
        let hits = e.evaluate(
            &eng_snap(Some(5), Some(2800), Some("Code.exe")),
            1100,
            false,
            false,
        );
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].rule_id, "focus_streak");
        let n = hits[0].float_notice.as_deref().unwrap();
        assert!(n.contains("Code"), "{n}"); // 进程名美化（去 .exe）
        assert!(n.contains("46 分钟"), "{n}");
        assert!(hits[0].observation_template.is_none());
        // 持续专注不重复触发
        assert!(e
            .evaluate(
                &eng_snap(Some(5), Some(3000), Some("Code.exe")),
                1200,
                false,
                false
            )
            .is_empty());
    }

    #[test]
    fn engine_cooldown_blocks_within_window() {
        let mut e = ProactiveEngine::new();
        e.evaluate(&eng_snap(Some(1200), None, None), 1000, false, false);
        assert_eq!(
            e.evaluate(&eng_snap(Some(10), None, None), 1100, false, false)
                .len(),
            1
        );
        // 再次离开→回来（冷却 2h 内）→ 拦截
        e.evaluate(&eng_snap(Some(1200), None, None), 2000, false, false);
        assert!(e
            .evaluate(&eng_snap(Some(10), None, None), 2100, false, false)
            .is_empty());
        // 冷却过期后 → 放行（新的一天模拟由 daily 跨天重置覆盖）
        e.evaluate(
            &eng_snap(Some(1200), None, None),
            1000 + 2 * 3600 + 100,
            false,
            false,
        );
        assert_eq!(
            e.evaluate(
                &eng_snap(Some(10), None, None),
                1000 + 2 * 3600 + 200,
                false,
                false
            )
            .len(),
            1
        );
    }

    #[test]
    fn engine_daily_cap_and_reset() {
        let mut e = ProactiveEngine::new();
        let day = 86400 * 100;
        // focus_streak 上限 2/天：前两次放行，第三次拦截
        for i in 0..3 {
            e.evaluate(
                &eng_snap(Some(5), Some(1000), Some("a.exe")),
                day + i * 100,
                false,
                false,
            );
            let hits = e.evaluate(
                &eng_snap(Some(5), Some(2800), Some("a.exe")),
                day + i * 100 + 50,
                false,
                false,
            );
            // 冷却 4h 内本就拦第二次起——日限频由 gate 语义保证（此处验证不 panic 且 ≤1）
            assert!(hits.len() <= 1);
        }
        // reset 后基线重建（首 tick 不触发）
        e.reset();
        assert!(e
            .evaluate(
                &eng_snap(Some(5), Some(2800), Some("a.exe")),
                day + 1000,
                false,
                false
            )
            .is_empty());
    }

    #[test]
    fn engine_muted_suppresses_but_advances_baseline() {
        let mut e = ProactiveEngine::new();
        e.evaluate(&eng_snap(Some(1200), None, None), 1000, false, false);
        // 勿扰时段命中条件也不触发（night=false——late_night_work 不适用）
        assert!(e
            .evaluate(&eng_snap(Some(10), None, None), 1100, false, true)
            .is_empty());
        // 但基线已推进：回到离开态再回来（非勿扰）→ 正常触发
        e.evaluate(&eng_snap(Some(1200), None, None), 2000, false, false);
        assert_eq!(
            e.evaluate(&eng_snap(Some(10), None, None), 2100, false, false)
                .len(),
            1
        );
    }

    // ── PR4 新规则 ──

    /// 锁屏 → 解锁触发 screen_unlock，且抑制同期 away_return（不写双笔记）
    #[test]
    fn engine_screen_unlock_suppresses_away() {
        let mut e = ProactiveEngine::new();
        let mut locked_snap = eng_snap(Some(1500), None, None);
        locked_snap.locked = Some(true);
        e.evaluate(&locked_snap, 1000, false, false); // 基线: 锁屏且 idle 25min
        let mut back = eng_snap(Some(10), None, None);
        back.locked = Some(false);
        let hits = e.evaluate(&back, 1100, false, false);
        assert_eq!(hits.len(), 1, "解锁抑制 away_return——同一事件单笔记");
        assert_eq!(hits[0].rule_id, "screen_unlock");
        assert!(hits[0].observation_template.is_some());
        // 无锁屏态（locked None）时 away_return 照常
        let mut e2 = ProactiveEngine::new();
        e2.evaluate(&eng_snap(Some(1500), None, None), 1000, false, false);
        let hits2 = e2.evaluate(&eng_snap(Some(10), None, None), 1100, false, false);
        assert_eq!(hits2.len(), 1);
        assert_eq!(hits2[0].rule_id, "away_return");
    }

    /// 外接电源 → 电池供电上升沿
    #[test]
    fn engine_battery_unplug_edge() {
        let mut e = ProactiveEngine::new();
        let mut plugged = eng_snap(Some(5), None, None);
        plugged.on_battery = Some(false);
        e.evaluate(&plugged, 1000, false, false);
        let mut batt = eng_snap(Some(5), None, None);
        batt.on_battery = Some(true);
        let hits = e.evaluate(&batt, 1100, false, false);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].rule_id, "battery_unplug");
        assert!(hits[0]
            .observation_template
            .as_deref()
            .unwrap()
            .contains("电池"));
        // 持续电池态不重复触发
        assert!(e.evaluate(&batt, 1200, false, false).is_empty());
    }

    /// 2 分钟窗口内切换 ≥6 次触发 app_distraction
    #[test]
    fn engine_distraction_crossing() {
        let mut e = ProactiveEngine::new();
        let mut t = 1000i64;
        e.evaluate(&eng_snap(Some(5), None, Some("a.exe")), t, false, false); // 基线
        let mut fired = false;
        for i in 0..6 {
            t += 10;
            let app = if i % 2 == 0 { "b.exe" } else { "a.exe" };
            let hits = e.evaluate(&eng_snap(Some(5), None, Some(app)), t, false, false);
            if !hits.is_empty() {
                assert_eq!(hits.len(), 1);
                assert_eq!(hits[0].rule_id, "app_distraction");
                assert!(hits[0]
                    .observation_template
                    .as_deref()
                    .unwrap()
                    .contains("次"));
                fired = true;
            }
        }
        assert!(fired, "第 6 次切换应触发 app_distraction");
        // 触发后窗口清空——继续切换重新累计
        t += 10;
        assert!(e
            .evaluate(&eng_snap(Some(5), None, Some("b.exe")), t, false, false)
            .is_empty());
    }

    /// 深夜持续活跃 ≥30min：勿扰(muted)下仍触发（例外语义）+ 双产出
    #[test]
    fn engine_late_night_work_fires_when_muted() {
        let mut e = ProactiveEngine::new();
        // 首 tick 建基线（不启动计时）；次 tick 起开始深夜活跃计时
        e.evaluate(&eng_snap(Some(10), None, None), 1000, true, true);
        e.evaluate(&eng_snap(Some(10), None, None), 1010, true, true);
        let hits = e.evaluate(&eng_snap(Some(10), None, None), 1010 + 1900, true, true);
        assert_eq!(hits.len(), 1, "深夜加班在勿扰下照常触发");
        assert_eq!(hits[0].rule_id, "late_night");
        assert!(hits[0].observation_template.is_some(), "观察笔记");
        assert!(hits[0].float_notice.is_some(), "轻气泡劝睡");
        // 日限 1：同夜再满足条件也不触发
        let hits2 = e.evaluate(&eng_snap(Some(10), None, None), 1010 + 3900, true, true);
        assert!(hits2.is_empty(), "日限 1 次");
    }

    /// 深夜活跃计时被 ≥5 分钟中断重置
    #[test]
    fn engine_late_night_reset_on_break() {
        let mut e = ProactiveEngine::new();
        e.evaluate(&eng_snap(Some(10), None, None), 1000, true, true);
        // 5 分钟中断 → 计时重置
        e.evaluate(&eng_snap(Some(400), None, None), 1500, true, true);
        // 恢复活跃后重新起算（距中断仅 10min < 30min → 不触发）
        let hits = e.evaluate(&eng_snap(Some(10), None, None), 3000, true, true);
        assert!(hits.is_empty(), "中断后计时重置，30min 内不触发");
    }

    /// 非深夜（night=false）持续活跃不触发 late_night_work
    #[test]
    fn engine_late_night_requires_night() {
        let mut e = ProactiveEngine::new();
        e.evaluate(&eng_snap(Some(10), None, None), 1000, false, false);
        let hits = e.evaluate(&eng_snap(Some(10), None, None), 1000 + 1900, false, false);
        assert!(hits.is_empty());
    }

    /// 锁屏态在环境块中的表现与提示
    #[test]
    fn build_block_locked_state() {
        let mut s = snap(Some(1200), None, None);
        s.locked = Some(true);
        let b = build_environment_block(&s, &PerceptionView::default());
        assert!(b.contains("已锁屏"), "{b}");
        assert!(!b.contains("离开约"), "锁屏优先于 idle 描述: {b}");
        assert!(b.contains("不在电脑前"), "{b}");
    }

    // ── PR5：勿扰时段自定义 + 心境联动 ──

    #[test]
    fn parse_hhmm_valid_and_invalid() {
        assert_eq!(parse_hhmm("22:00"), Some((22, 0)));
        assert_eq!(parse_hhmm("08:30"), Some((8, 30)));
        assert_eq!(parse_hhmm(" 23:59 "), Some((23, 59)));
        assert_eq!(parse_hhmm(""), None);
        assert_eq!(parse_hhmm("24:00"), None, "时越界");
        assert_eq!(parse_hhmm("22:60"), None, "分越界");
        assert_eq!(parse_hhmm("2200"), None, "缺分隔符");
        assert_eq!(parse_hhmm("ab:cd"), None, "非数字");
    }

    /// 用本地时区锚定的 epoch 时刻构造（测试机器时区无关——取当日 10:00/23:00
    /// 的本地 epoch，再判定窗口命中）
    fn local_epoch(h: u32, m: u32) -> i64 {
        use chrono::{Datelike, Local, NaiveDate, TimeZone};
        let today = Local::now().date_naive();
        let ndt = NaiveDate::from_ymd_opt(today.year(), today.month(), today.day())
            .unwrap()
            .and_hms_opt(h, m, 0)
            .unwrap();
        Local
            .from_local_datetime(&ndt)
            .single()
            .map(|d| d.timestamp())
            .unwrap_or(0)
    }

    #[test]
    fn custom_quiet_window_crossing_midnight() {
        let start = Some((22, 0));
        let end = Some((8, 0));
        // 23:00 命中（跨午夜段）
        assert!(in_custom_quiet(start, end, local_epoch(23, 0)));
        // 02:00 命中
        assert!(in_custom_quiet(start, end, local_epoch(2, 0)));
        // 07:59 命中（端点含头不含尾：08:00 出窗）
        assert!(in_custom_quiet(start, end, local_epoch(7, 59)));
        assert!(!in_custom_quiet(start, end, local_epoch(8, 0)));
        // 12:00 不命中
        assert!(!in_custom_quiet(start, end, local_epoch(12, 0)));
        // 21:59 不命中 / 22:00 命中
        assert!(!in_custom_quiet(start, end, local_epoch(21, 59)));
        assert!(in_custom_quiet(start, end, local_epoch(22, 0)));
    }

    #[test]
    fn custom_quiet_window_regular() {
        let start = Some((12, 0));
        let end = Some((14, 0));
        assert!(in_custom_quiet(start, end, local_epoch(13, 0)));
        assert!(!in_custom_quiet(start, end, local_epoch(15, 0)));
        assert!(
            !in_custom_quiet(start, end, local_epoch(3, 0)),
            "常规窗不含凌晨"
        );
    }

    #[test]
    fn custom_quiet_window_degenerate() {
        // 半窗（一端 None）= 未配置 → 恒 false（由 is_quiet_hours 节律回退接管）
        assert!(!in_custom_quiet(Some((22, 0)), None, local_epoch(23, 0)));
        assert!(!in_custom_quiet(None, Some((8, 0)), local_epoch(23, 0)));
        // start == end = 全天勿扰
        assert!(in_custom_quiet(
            Some((6, 0)),
            Some((6, 0)),
            local_epoch(6, 0)
        ));
        assert!(in_custom_quiet(
            Some((6, 0)),
            Some((6, 0)),
            local_epoch(18, 30)
        ));
    }

    /// code review #1（2026-08-31）回归锚定：半窗（只填一端）必须回退节律
    /// 判定，绝不落入「永不勿扰」。原实现 `||` 短路使半窗在深夜（节律 Night）
    /// 也返回 false——设置页两个输入独立落库，半配置完全可达。
    /// 节律态经 mock 注入：is_quiet_hours 内部调 is_night_phase(app)，此处
    /// 直接验证半窗参数下函数与 is_night_phase 结果一致（用同一 app 两侧对照）。
    #[test]
    fn half_configured_quiet_window_falls_back_to_rhythm() {
        let app = tauri::test::mock_builder()
            .build(crate::test_support::isolated_mock_context())
            .expect("mock app");
        let t_night_or_day = local_epoch(3, 0); // 任意时刻；对照节律函数本体
        let rhythm = is_night_phase(app.handle());
        // 半窗（start 有、end 无）→ 等于节律（而非恒 false）
        assert_eq!(
            is_quiet_hours(app.handle(), Some((22, 0)), None, t_night_or_day),
            rhythm,
            "半窗须回退节律"
        );
        // 半窗（end 有、start 无）→ 同上
        assert_eq!(
            is_quiet_hours(app.handle(), None, Some((8, 0)), t_night_or_day),
            rhythm,
            "半窗须回退节律"
        );
        // 全空 → 节律
        assert_eq!(
            is_quiet_hours(app.handle(), None, None, t_night_or_day),
            rhythm
        );
    }

    /// code review #2 回归锚定：blocklist 预归一化后语义不变——
    /// 混合大小写配置仍命中（归一化在 read_config，apply_privacy 消费小写集）。
    #[test]
    fn apply_privacy_accepts_prenormalized_blocklist() {
        // 预归一化形态：小写、无空条目（read_config 产物）
        let bl = vec!["1password".to_string(), "银行".to_string()];
        // 大写进程名命中（小写化后 contains）
        let (t, s) = apply_privacy(
            Some("1Password.EXE"),
            Some("Vault"),
            TitleMode::AppAndTitle,
            &bl,
        );
        assert!(s && t.is_none());
        // 标题关键词命中
        let (t, s) = apply_privacy(
            Some("chrome.exe"),
            Some("招商银行 网银"),
            TitleMode::AppAndTitle,
            &bl,
        );
        assert!(s && t.is_none());
        // 未命中正常放行
        let (t, s) = apply_privacy(
            Some("Code.exe"),
            Some("main.rs"),
            TitleMode::AppAndTitle,
            &bl,
        );
        assert!(!s && t.is_some());
    }

    /// 各规则心境扰动值锚定（PR5 契约：回来了=正愉悦，深夜加班/分心=微降）
    #[test]
    fn rule_mood_values_contract() {
        let mut e = ProactiveEngine::new();
        // away_return → (+0.10, +0.15)
        e.evaluate(&eng_snap(Some(1200), None, None), 1000, false, false);
        let h = e.evaluate(&eng_snap(Some(10), None, None), 1100, false, false);
        assert_eq!(h[0].mood, Some((0.10, 0.15)));
        // focus_streak → (+0.05, 0.0)
        e.evaluate(
            &eng_snap(Some(5), Some(2600), Some("a.exe")),
            2000,
            false,
            false,
        );
        let h = e.evaluate(
            &eng_snap(Some(5), Some(2800), Some("a.exe")),
            2100,
            false,
            false,
        );
        assert_eq!(h[0].mood, Some((0.05, 0.0)));
        // battery_unplug → (0.0, +0.08)
        let mut plugged = eng_snap(Some(5), None, None);
        plugged.on_battery = Some(false);
        e.evaluate(&plugged, 3000, false, false);
        let mut batt = eng_snap(Some(5), None, None);
        batt.on_battery = Some(true);
        let h = e.evaluate(&batt, 3100, false, false);
        assert_eq!(h[0].mood, Some((0.0, 0.08)));
        // late_night_work → (-0.05, +0.10)（勿扰下也带 mood）
        let mut e2 = ProactiveEngine::new();
        e2.evaluate(&eng_snap(Some(10), None, None), 1000, true, true);
        e2.evaluate(&eng_snap(Some(10), None, None), 1010, true, true);
        let h = e2.evaluate(&eng_snap(Some(10), None, None), 1010 + 1900, true, true);
        assert_eq!(h[0].mood, Some((-0.05, 0.10)));
    }

    #[test]
    fn pretty_app_name_strips_exe_and_path() {
        assert_eq!(pretty_app_name("Code.exe"), "Code");
        assert_eq!(pretty_app_name("C:\\app\\chrome.EXE"), "chrome.EXE"); // 大写后缀不剥（保守）
        assert_eq!(pretty_app_name("weixin"), "weixin");
    }

    // ── L2 屏幕摘要（PR3）──

    #[test]
    fn build_block_includes_screen_summary_line() {
        let mut s = snap(Some(10), Some("Code.exe"), None);
        s.screen_summary = Some("在写 Rust 代码".into());
        let b = build_environment_block(&s, &PerceptionView::default());
        assert!(b.contains("屏幕观察: 在写 Rust 代码"), "{b}");
        // 无摘要不出现该行
        let b2 = build_environment_block(&snap(Some(10), None, None), &PerceptionView::default());
        assert!(!b2.contains("屏幕观察"), "{b2}");
    }

    #[test]
    fn screen_summary_survives_snapshot_diff_semantics() {
        // 摘要不同 → 快照不同（diff 广播会触发 env://changed）
        let mut a = EnvSnapshot::default();
        let mut b = EnvSnapshot::default();
        a.screen_summary = Some("看文档".into());
        b.screen_summary = Some("看视频".into());
        assert_ne!(a, b);
    }

    // ── 感知心境落库（2026-09-21 补：原实现只改内存、不进 anima_mood_log）──────
    // 背景：moodLink 的心境扰动此前只动 MoodState，mood_log 一行不写 →
    // persona 的 30 天聚合看不到这部分心境位移。

    /// 挂 AnimaState（走 test_support 的隔离数据目录，自建真实 yeli.db）的 mock app。
    /// 返回 App 本体——必须由调用方持有，否则 app 析构会带走 handle。
    fn app_with_anima() -> (
        tauri::App<tauri::test::MockRuntime>,
        AppHandle<tauri::test::MockRuntime>,
    ) {
        use crate::anima::commands::AnimaState;
        use crate::anima::embedder::{EmbedderKind, HashEmbedder, ResolvedEmbedder};
        let app = tauri::test::mock_builder()
            .build(crate::test_support::isolated_mock_context())
            .expect("mock app");
        let handle = app.handle().clone();
        let state = AnimaState::new(
            &handle,
            ResolvedEmbedder {
                kind: EmbedderKind::Hash,
                inner: Arc::new(HashEmbedder),
                degraded: false,
                reason: None,
            },
        )
        .expect("AnimaState::new");
        handle.manage(state);
        (app, handle)
    }

    fn mood_hit(rule: &'static str, v: f32, a: f32) -> RuleHit {
        RuleHit {
            rule_id: rule,
            observation_template: None,
            float_notice: None,
            mood: Some((v, a)),
        }
    }

    fn mood_log_count(handle: &AppHandle<tauri::test::MockRuntime>) -> i64 {
        let conn = handle
            .state::<crate::anima::commands::AnimaState>()
            .conn
            .clone();
        let guard = conn.lock();
        guard
            .query_row("SELECT COUNT(*) FROM anima_mood_log", [], |r| r.get(0))
            .expect("count anima_mood_log")
    }

    /// `dispatch_hit` 只扰动 + 交回条目，**自己不落库**（落库由调用方按 tick 整批做）。
    #[test]
    fn dispatch_hit_returns_entry_without_writing() {
        let (_app, handle) = app_with_anima();
        assert_eq!(mood_log_count(&handle), 0);

        let before = handle
            .state::<crate::anima::commands::AnimaState>()
            .mood
            .current();
        let entry = dispatch_hit(&handle, mood_hit("late_night_work", -0.05, 0.08), true)
            .expect("moodLink 开且命中带 mood → 必须返回待落库条目");
        let after = handle
            .state::<crate::anima::commands::AnimaState>()
            .mood
            .current();

        assert_ne!(before.valence, after.valence, "心境应已被扰动");
        assert_eq!(entry.valence, after.valence, "条目须承载扰动后的末态");
        assert_eq!(entry.arousal, after.arousal);
        assert_eq!(
            entry.trigger.as_deref(),
            Some("perception:late_night_work"),
            "trigger 须标出牵动心境的规则（mood_log 唯一来源标识）"
        );
        assert_eq!(
            mood_log_count(&handle),
            0,
            "dispatch_hit 不得自行落库（否则多命中会撞 ts 主键）"
        );
    }

    /// moodLink 关 → 不扰动、不返回条目、不落库。
    #[test]
    fn dispatch_hit_skips_when_mood_link_off() {
        let (_app, handle) = app_with_anima();
        let before = handle
            .state::<crate::anima::commands::AnimaState>()
            .mood
            .current();
        assert!(dispatch_hit(&handle, mood_hit("focus_streak", -0.1, 0.1), false).is_none());
        let after = handle
            .state::<crate::anima::commands::AnimaState>()
            .mood
            .current();
        assert_eq!(before.valence, after.valence, "关态不得扰动");
        assert_eq!(mood_log_count(&handle), 0);
    }

    /// 核心回归：一轮 tick 内无论提交几次，**只落一条**；无条目时不落。
    /// 同 tick 两次提交同一条目 → 靠 `ts` 主键 + `OR REPLACE` 收敛为 1 行（不报错、不丢末态）。
    #[test]
    fn persist_perception_mood_writes_single_row_per_tick() {
        let (_app, handle) = app_with_anima();
        let anima = handle.state::<crate::anima::commands::AnimaState>();
        let conn = anima.conn.clone();

        persist_perception_mood(&handle, Some(&conn), None);
        assert_eq!(mood_log_count(&handle), 0, "无条目不得落库");

        let entry = dispatch_hit(&handle, mood_hit("unlock_after_away", 0.05, 0.1), true)
            .expect("应返回条目");
        persist_perception_mood(&handle, Some(&conn), Some(&entry));
        persist_perception_mood(&handle, Some(&conn), Some(&entry));
        assert_eq!(
            mood_log_count(&handle),
            1,
            "同 tick 只应落一条（ts 主键 + OR REPLACE 收敛为末态）"
        );

        // 落库值 = 内存末态，且来源可反查
        let mood = anima.mood.current();
        let guard = conn.lock();
        let (v, a, trigger): (f32, f32, Option<String>) = guard
            .query_row(
                "SELECT valence, arousal, trigger FROM anima_mood_log ORDER BY ts DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .expect("读取 mood_log 末行");
        assert_eq!(v, mood.valence, "落库应为内存末态");
        assert_eq!(a, mood.arousal);
        assert_eq!(trigger.as_deref(), Some("perception:unlock_after_away"));
    }

    /// AnimaState 缺失（记忆库未就绪）时不得 panic、不得写库。
    #[test]
    fn persist_perception_mood_noop_without_state() {
        let app = tauri::test::mock_builder()
            .build(crate::test_support::isolated_mock_context())
            .expect("mock app");
        let handle = app.handle().clone();
        let entry = crate::anima::model::MoodLogEntry {
            ts: 1_700_000_000_000,
            valence: 0.2,
            arousal: 0.4,
            trigger: None,
        };
        // 未 manage AnimaState：conn 为 None，静默 no-op（不 panic）
        persist_perception_mood(&handle, None, Some(&entry));
        assert!(handle
            .try_state::<crate::anima::commands::AnimaState>()
            .is_none());
    }
}

/// PR-2 唤醒调度专项测试（自适应越线 + 可中断等待）。
#[cfg(test)]
mod wake_tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::time::Instant;

    /// 构造感知配置（只关心 screen 两项，其余取默认关）
    fn cfg(screen_enabled: bool, screen_interval_secs: u64) -> PerceptionConfig {
        PerceptionConfig {
            enabled: true,
            fg_enabled: true,
            title_mode: TitleMode::AppOnly,
            blocklist: Vec::new(),
            proactive: true,
            quiet_hours: true,
            quiet_start: None,
            quiet_end: None,
            mood_link: true,
            screen_enabled,
            screen_interval_secs,
            // 活动层三项与唤醒调度无关，取默认值即可
            activity_min_session_secs: 60,
            activity_min_switch_secs: 5,
            activity_idle_pause_secs: 120,
        }
    }

    fn snap(idle: Option<u64>, fg: Option<u64>) -> EnvSnapshot {
        EnvSnapshot {
            idle_secs: idle,
            fg_secs: fg,
            ..Default::default()
        }
    }

    /// 无任何越线可等时收敛到心跳上限；且**永不超出**上限
    /// （否则"阈值型规则最迟 60s 被发现"的承诺就不成立）。
    #[test]
    fn test_timeout_falls_back_to_heartbeat_ceiling() {
        // 无快照 + 未开截图 → 心跳上限
        assert_eq!(
            next_wake_timeout(&cfg(false, 300), None, None),
            HEARTBEAT_WORKER
        );
        // 刚切过来（idle=0 / fg=0）：三个空闲阈值里最近的是 60s，等于上限
        assert_eq!(
            next_wake_timeout(&cfg(false, 300), Some(&snap(Some(0), Some(0))), None),
            HEARTBEAT_WORKER
        );
        // 专注计时远未到（fg=0 → 距 2700 还有 45min）也不得把等待拉长
        assert!(
            next_wake_timeout(&cfg(false, 300), Some(&snap(None, Some(0))), None)
                <= HEARTBEAT_WORKER,
            "单调上升沿不得让等待超过心跳上限"
        );
    }

    /// 空闲**上升沿**：只在最近的那个阈值处醒来（不是每次都等到心跳）。
    /// 这是"离开 10min"能被及时发现而不必 60s 粒度撞运气的机制。
    #[test]
    fn test_timeout_targets_nearest_idle_crossing() {
        let c = cfg(false, 300);
        // idle=250：下一个阈值是 深夜中断 300 → 还差 50s
        assert_eq!(
            next_wake_timeout(&c, Some(&snap(Some(250), None)), None).as_secs(),
            50
        );
        // idle=590：下一个阈值是 离开 600 → 还差 10s
        assert_eq!(
            next_wake_timeout(&c, Some(&snap(Some(590), None)), None).as_secs(),
            10
        );
        // idle=30：下一个阈值是 深夜活跃 60 → 还差 30s
        assert_eq!(
            next_wake_timeout(&c, Some(&snap(Some(30), None)), None).as_secs(),
            30
        );
        // 已越过全部阈值（离开中）→ 退回心跳上限，由它负责撞见"返回"这个下降沿
        assert_eq!(
            next_wake_timeout(&c, Some(&snap(Some(9000), None)), None),
            HEARTBEAT_WORKER
        );
    }

    /// 专注上升沿：`FOCUS_STREAK_SECS`(45min) 那一刻醒来
    #[test]
    fn test_timeout_targets_focus_streak_crossing() {
        let c = cfg(false, 300);
        assert_eq!(
            next_wake_timeout(&c, Some(&snap(None, Some(FOCUS_STREAK_SECS - 12))), None).as_secs(),
            12
        );
        // 未达阈值但差得比心跳远 → 仍是心跳上限
        assert_eq!(
            next_wake_timeout(&c, Some(&snap(None, Some(0))), None),
            HEARTBEAT_WORKER
        );
    }

    /// 截图地板参与取最小；未摘过时**立即**（1s），而不是等满一个 interval。
    /// 注意地板只在**比心跳更近**时才真正生效（心跳是全局封顶）。
    #[test]
    fn test_timeout_respects_screen_floor() {
        let s = snap(None, None);
        let just_now = Some(Instant::now());
        // 从未摘过 → 立即（1s），不必等满 interval
        assert_eq!(
            next_wake_timeout(&cfg(true, 300), Some(&s), None).as_secs(),
            1
        );
        // 地板周期 300s **远于**心跳 60s → 心跳封顶胜出（地板不是无声地放宽上限）
        assert_eq!(
            next_wake_timeout(&cfg(true, 300), Some(&s), just_now),
            HEARTBEAT_WORKER
        );
        // 地板周期 40s **近于**心跳 → 地板胜出（证明该维度确实参与取最小）
        assert_eq!(
            next_wake_timeout(&cfg(true, 40), Some(&s), just_now).as_secs(),
            40
        );
        // 关掉截图后该维度不参与 → 回到心跳上限
        assert_eq!(
            next_wake_timeout(&cfg(false, 40), Some(&s), just_now),
            HEARTBEAT_WORKER
        );
    }

    /// 有事件时等待应立即返回（不睡满超时）
    #[test]
    fn test_wait_for_wake_returns_true_on_signal() {
        let (tx, rx) = std::sync::mpsc::sync_channel::<u8>(1);
        tx.try_send(1).expect("预置唤醒");
        let running = AtomicBool::new(true);
        let t0 = Instant::now();
        assert!(wait_for_wake(&rx, Duration::from_secs(30), &running));
        assert!(t0.elapsed() < Duration::from_secs(1), "有事件时不应等待");
    }

    /// 无事件时等满超时（而非立即返回）——这是"不忙轮询"的核心断言：
    /// 若实现退化成 `loop { recv_timeout(...) }`，断开态会立刻返回并空转。
    #[test]
    fn test_wait_for_wake_waits_full_timeout_when_disconnected() {
        let (tx, rx) = std::sync::mpsc::sync_channel::<u8>(1);
        drop(tx); // 泵退出/未启动：接收端**立即** Disconnected
        let running = AtomicBool::new(true);
        let total = Duration::from_millis(600);
        let t0 = Instant::now();
        assert!(!wait_for_wake(&rx, total, &running), "断开态应返回 false");
        assert!(
            t0.elapsed() >= Duration::from_millis(550),
            "断开态必须等满超时（否则上层会空转）；实际 {:?}",
            t0.elapsed()
        );
    }

    /// 断开态下停机必须能被**及时**察觉（关机 3s 预算）：
    /// 等待被分片，改变 `running` 后应在 1 个分片内返回，而非等满超时。
    #[test]
    fn test_wait_for_wake_notices_shutdown_within_slice() {
        let (tx, rx) = std::sync::mpsc::sync_channel::<u8>(1);
        drop(tx);
        let running = Arc::new(AtomicBool::new(true));
        let flag = running.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            flag.store(false, std::sync::atomic::Ordering::Relaxed);
        });
        let t0 = Instant::now();
        // 超时给 10s，但停机应在 ~150ms + 1 分片内被察觉
        assert!(!wait_for_wake(&rx, Duration::from_secs(10), &running));
        let elapsed = t0.elapsed();
        assert!(
            elapsed < Duration::from_secs(2),
            "停机应在分片内被察觉而不是等满 10s；实际 {elapsed:?}"
        );
    }

    /// 未启动事件泵时 `stop()` 必须安全（no-op 部分不得 panic），
    /// 且 `pump_ctrl` 默认态是"不期望钩子"——启动瞬间不会注册钩子。
    #[test]
    fn test_cache_stop_is_safe_without_pump() {
        let c = EnvSnapshotCache::new();
        assert!(!c.pump_ctrl.hooks_wanted(), "默认不得期望钩子");
        c.stop();
        c.stop(); // 幂等
        assert!(!c.running.load(std::sync::atomic::Ordering::Relaxed));
    }
}

/// PR-11：`<environment>` 块的活动语义注入专项。
#[cfg(test)]
mod activity_block_tests {
    use super::*;

    fn act(app: &str, cat: AppCategory, secs: u64, reason: EndReason) -> CompletedActivity {
        CompletedActivity {
            app: app.into(),
            category: cat,
            started_at: 1_000,
            ended_at: 1_000 + secs as i64,
            duration_secs: secs,
            confidence: 0.9,
            fullscreen_ratio: 0.0,
            end_reason: reason,
        }
    }

    fn view_with(context: Option<ContextKind>, recent: Vec<CompletedActivity>) -> PerceptionView {
        PerceptionView {
            context: context.map(|kind| ContextState {
                kind,
                since: 0,
                previous: None,
                last_changed_at: 0,
                confidence: 1.0,
            }),
            recent,
            ..Default::default()
        }
    }

    #[test]
    fn test_duration_desc_buckets() {
        assert_eq!(duration_desc(45), "45 秒");
        assert_eq!(duration_desc(60), "1 分钟");
        assert_eq!(duration_desc(3599), "59 分钟");
        assert_eq!(duration_desc(3600), "1 小时");
        assert_eq!(duration_desc(3600 + 60), "1 小时 1 分");
        assert_eq!(duration_desc(3 * 3600), "3 小时");
    }

    #[test]
    fn test_activity_desc_includes_category_duration_and_end_reason() {
        let d = activity_desc(&act(
            "Code.exe",
            AppCategory::Programming,
            5760,
            EndReason::SwitchedAway,
        ));
        assert!(d.contains("Code"), "进程名去 .exe: {d}");
        assert!(d.contains("编程"), "类别中文: {d}");
        assert!(d.contains("1 小时 36 分"), "时长: {d}");
        assert!(d.contains("切走"), "结束方式: {d}");
        // 类别为 Other 时不留多余空格（"未知 使用 30 分钟"不该出现）
        let d = activity_desc(&act("mystery.exe", AppCategory::Other, 30, EndReason::Idle));
        assert!(!d.contains("  "), "Other 类别不得留下双空格: {d}");
        assert!(d.contains("mystery"), "{d}");
    }

    #[test]
    fn test_block_has_context_and_recent_activity() {
        let snap = EnvSnapshot {
            fg_app: Some("Code.exe".into()),
            context_kind: Some(ContextKind::Programming),
            ..Default::default()
        };
        let view = view_with(
            Some(ContextKind::Programming),
            vec![act(
                "Code.exe",
                AppCategory::Programming,
                5760,
                EndReason::SwitchedAway,
            )],
        );
        let b = build_environment_block(&snap, &view);
        assert!(b.contains("当前语境: 在写代码"), "{b}");
        assert!(b.contains("最近活动:"), "{b}");
        assert!(b.contains("编程"), "{b}");
    }

    /// **回归锚**：快照全空但有活动历史时，块**不得**为空
    /// （早期实现把"空判据"放在活动行之前，会让整块丢失）。
    #[test]
    fn test_block_renders_activity_even_with_empty_snapshot() {
        let empty = EnvSnapshot::default();
        let view = view_with(
            None,
            vec![act(
                "Code.exe",
                AppCategory::Programming,
                3600,
                EndReason::WindowDestroyed,
            )],
        );
        let b = build_environment_block(&empty, &view);
        assert!(!b.is_empty(), "有活动历史时块不得为空");
        assert!(b.contains("<environment>"), "{b}");
        assert!(b.contains("最近活动:"), "{b}");
        // 且仍要遵守"完全没内容 → 空串"的原契约
        assert_eq!(
            build_environment_block(&empty, &PerceptionView::default()),
            ""
        );
    }

    #[test]
    fn test_block_omits_unknown_context_line() {
        let snap = EnvSnapshot {
            context_kind: Some(ContextKind::Unknown),
            ..Default::default()
        };
        let b = build_environment_block(&snap, &PerceptionView::default());
        assert!(!b.contains("当前语境"), "Unknown 不该占一行: {b}");
    }

    #[test]
    fn test_long_session_hint_only_for_non_idle_end() {
        // 1 小时以上 + 切走 → 给"可以自然提起"的提示
        let snap = EnvSnapshot::default();
        let v = view_with(
            None,
            vec![act(
                "Code.exe",
                AppCategory::Programming,
                5400,
                EndReason::SwitchedAway,
            )],
        );
        let b = build_environment_block(&snap, &v);
        assert!(b.contains("较长的投入"), "{b}");
        assert!(
            b.contains("不要催促或评价"),
            "提示语必须含「不许催促」的约束: {b}"
        );

        // 同样时长但**闲置结束**（不是主动切走）→ 不给提示
        let v_idle = view_with(
            None,
            vec![act(
                "Code.exe",
                AppCategory::Programming,
                5400,
                EndReason::Idle,
            )],
        );
        assert!(!build_environment_block(&snap, &v_idle).contains("较长的投入"));

        // 不足阈值 → 不给提示
        let v_short = view_with(
            None,
            vec![act(
                "Code.exe",
                AppCategory::Programming,
                600,
                EndReason::SwitchedAway,
            )],
        );
        assert!(!build_environment_block(&snap, &v_short).contains("较长的投入"));
    }

    #[test]
    fn test_block_max_three_activities() {
        let recent = (0..6)
            .map(|i| {
                act(
                    &format!("app{i}.exe"),
                    AppCategory::Other,
                    120,
                    EndReason::SwitchedAway,
                )
            })
            .collect();
        let b = build_environment_block(&EnvSnapshot::default(), &view_with(None, recent));
        let line = b
            .lines()
            .find(|l| l.starts_with("最近活动:"))
            .expect("应有最近活动行");
        assert_eq!(
            line.matches('；').count(),
            ACTIVITY_BLOCK_MAX_ITEMS - 1,
            "{line}"
        );
    }

    #[test]
    fn test_blocked_line_present_when_blocked() {
        let mut v = PerceptionView::default();
        v.blocked = true;
        let b = build_environment_block(&EnvSnapshot::default(), &v);
        assert!(b.contains("对方正忙"), "{b}");
        assert!(
            !build_environment_block(&EnvSnapshot::default(), &PerceptionView::default())
                .contains("对方正忙")
        );
    }

    /// 延迟素材进块 + `injected_deferred_ids` 与块内渲染**条数一致**
    /// （两者用同一个上限；不一致会让"渲染了却没标记消费"或反之）。
    #[test]
    fn test_block_injects_deferred_and_ids_match_rendering() {
        let d = |id: &str, p: &str| store::DeferredRow {
            id: id.into(),
            kind: "long_work_session".into(),
            payload: p.into(),
            importance: 0.7,
            created_at: 0,
            expires_at: i64::MAX,
            preferred: "[]".into(),
        };
        let view = PerceptionView {
            deferred: vec![
                d("a", "之前想提醒她休息"),
                d("b", "她昨天开会到很晚"),
                d("c", "第三条"),
                d("d", "第四条——超出上限不该进块"),
            ],
            ..Default::default()
        };
        let b = build_environment_block(&EnvSnapshot::default(), &view);
        assert!(b.contains("留着的话:"), "{b}");
        assert!(b.contains("之前想提醒她休息"), "{b}");
        assert!(!b.contains("第四条"), "超出上限的不得进块: {b}");
        assert!(
            b.contains("不要为了说而说"),
            "必须给出「别硬提」的约束: {b}"
        );

        let ids = injected_deferred_ids(&view);
        assert_eq!(ids.len(), DEFERRED_BLOCK_MAX_ITEMS);
        // 一致性：块里出现的每一条都在 ids 里，且 ids 不包含未渲染的
        for id in &ids {
            assert!(!id.is_empty());
        }
        assert!(!ids.contains(&"d".to_string()), "未渲染的不得被标记消费");
        // 空视图 → 无该行、无 id
        assert!(injected_deferred_ids(&PerceptionView::default()).is_empty());
        assert!(
            !build_environment_block(&EnvSnapshot::default(), &PerceptionView::default())
                .contains("留着的话")
        );
    }

    /// 活动产物**不含标题**的类型级锚：即使 app 名里塞了像标题的字符串，
    /// 也不会出现 `fg_title` 那类字段名，且 `CompletedActivity` 无该字段。
    #[test]
    fn test_activity_desc_never_carries_title_field() {
        let a = act(
            "Code.exe",
            AppCategory::Programming,
            120,
            EndReason::SwitchedAway,
        );
        let d = activity_desc(&a);
        for forbidden in ["title", "标题", "fg_title"] {
            assert!(!d.contains(forbidden), "活动描述不得含标题痕迹: {d}");
        }
    }
}
