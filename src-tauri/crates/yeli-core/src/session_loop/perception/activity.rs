// L3 Agent 核心层 — 活动语义层（ActivitySession 五态 + ContextState）
//
// 职责：把 worker 每轮采到的一串**观测**（`Observation`）收敛成两件事实：
//   ① 「用户在哪个应用上持续待了多久」——`ActivitySession` 五态流转，结束后
//      产出本层唯一的对外产物 `CompletedActivity`；
//   ② 「此刻的上下文是什么」——`ContextState`（11 态，候选须连续保持才提交）。
//
// 纯状态机：**零 I/O、零 Win32、零 Tauri、零 LLM、零配置读取**。所有外部事实
//   （前台进程、句柄、空闲秒数、锁屏、全屏占比、被销毁的窗口）由调用方经
//   `Observation` 传入；时间一律是**注入的 epoch 秒**（不用 `Instant`），因此
//   本层可被纯函数式测试（同一串观测必得同一串流转），也不存在"偷偷依赖系统
//   时钟"的回路。
//
// 为什么「关闭进程」不是活动结束的主判据（设计稿 §四.3 纠正需求 §2/§21）：
//   现实中用户几乎不关编辑器——写代码时是「切到浏览器查一下再切回来」，VS Code
//   进程会连着开一整天。若以「进程退出/窗口关闭」当结束信号，活动几乎永不结束
//   （要等所有应用都关掉才切分一次），`CompletedActivity` 也随之几乎永不产出，
//   整条记忆/评分链路的输入恒为空，功能"看起来是坏的"却没有任何报错。故主判据是
//   **「前台离开且持续 ≥ min_switch_secs」**；`app_closed` 只保留枚举位（留给将来
//   的进程快照增强），本层**不主动产出**。
//
// 为什么短会话要丢弃（`min_session_secs`，默认 60s）：
//   人在应用间扫视（Alt-Tab 找窗口、点开又关掉）会产出大量秒级会话。把它们写进
//   recent/落库只会污染"今天做了什么"的统计与回忆素材，而这类噪声的代价是**记忆
//   的准确度**——不可逆。故 `duration_secs < min_session_secs` 的会话在收尾时
//   静默丢弃：既不产出 transition，也不进 `recent`（丢弃点只有一个，见 `finish`）。
//
// 为什么所有阈值都按**持续时长**去抖，而不是按"事件是否到达"：
//   事件泵给的是瞬时事实（谁在前台、窗口是否被销毁），而"活动"是**跨时间的判断**。
//   一次前台切换可能是抖动（1 帧的 Chrome，Alt-Tab 路过），也可能真是注意力转移；
//   单帧上两者完全不可区分，只能靠"它持续了多久"区分。所以本层每个阈值都是时长
//   （`min_switch_secs` / `idle_pause_secs` / `idle_finish_secs` /
//   `sleep_window_secs`），判定一律是「候选起点 + 阈值」的比较，**不假设调用方的
//   轮询间隔均匀**（worker 可能因睡眠/挂起而长时间没被唤醒，见 `tick`）。
//
// 两处刻意的读法（与设计稿字面一致，但容易被读成矛盾）：
//   · 「首次见到某前台应用**且持续 ≥ min_switch_secs** → `Started`」按字面实现为
//     **延迟启动**：新应用要先在前台站满 `min_switch_secs` 才开会话，`current()`
//     在这几秒内是 `None`；会话起点取**首次见到它的时刻**（不是确认时刻），所以
//     `duration_secs` 不会丢掉这段确认期。这与「切走要先待定」是同一条原则的两面：
//     **前台归属的任何变更（开、换、关）都要先过同一个抖动窗**。
//   · 「锁屏 → `Paused`（会话保留）」与结束判据表的「`locked` → Finished」字面冲突，
//     本层按**结束**处理（`Finished(Locked)`），理由见 `observe` 步骤 ② 的注释。
//
// 聚合口径（`CompletedActivity` 的两个统计字段）：
//   · `fullscreen_ratio` 取会话期间观察到的**最大值**——"这个活动有没有进入过沉浸
//     全屏"是 It 要么发生过要么没发生过的**存在性事实**，末次采样取 0 会把
//     "全屏看了两小时"记成非全屏。
//   · `confidence` 取会话期间类别置信度的**均值**——它回答"这次类别判断整体有多
//     可信"。取最大值会让一次高置信采样掩盖后续的持续不确定（与"宁可保守"的取向
//     相反）；取末次则被最后一帧抖动决定。均值对单次抖动不敏感且可解释。
//   · 采样窗口从**会话成立**（确认那一次观测）开始；确认期（≤ `min_switch_secs`）
//     的观测归属未定，不计入。
//
// 规则：R73（文件头注释）、R12（无 unwrap/expect/panic）、R2（零新增依赖）

use crate::session_loop::perception::types::{
    ActivityState, AppCategory, CompletedActivity, ContextKind, EndReason,
};

// ── 编译期常量 ───────────────────────────────────────────────────────────

/// `recent` 的环形上限。**只保留最近 32 条**：这是"最近发生了什么"的窗口，
/// 不是档案（档案走 DB）。定长上限使内存占用与 uptime 无关——本层是常驻内存
/// 的服务，无界增长等于慢性泄漏。
pub const MAX_RECENT: usize = 32;

/// `Away` 判据：空闲 ≥ 此值即视为"人离开电脑"（方案 §四.4，10 分钟）。
pub const AWAY_SECS: u64 = 600;

/// `Media` 沉浸判据：全屏占比 ≥ 此值。取 0.98 而非 1.0——任务栏、标题栏、DPI
/// 舍入会让"事实上全屏"测得 0.98~0.99，取 1.0 会把它整批漏判。
pub const MEDIA_FULLSCREEN_MIN: f32 = 0.98;

/// `ContextTracker` 保持期的默认值（秒）。10s 足以滤掉"切窗口路过"造成的上下文
/// 抖动，又短于人对"状态切换"的感知延迟（不会让人觉得状态跟不上）。
pub const DEFAULT_MIN_HOLD_SECS: u64 = 10;

// ── 观测（冻结的输入契约）────────────────────────────────────────────────

/// 单次观测（worker 每轮填；本层只消费）。
///
/// ★ 所有字段都是**外部事实**，没有一个由本层推断：类别查表在 `app_categories`，
///   空闲/锁屏/全屏在 `snapshot`，销毁事件在 `win_events`。本层只做"跨时间的
///   收敛"。判据缺失（如 `app: None`）**不是错误**，是"这一路增强没开/没采到"。
#[derive(Clone, Debug, PartialEq)]
pub struct Observation {
    /// 本轮采样时刻（epoch 秒）。本层所有判定都以它为基准，不读系统时钟。
    pub now: i64,
    /// 前台进程名（None = 该源未启用/采集失败）
    pub app: Option<String>,
    /// 前台窗口句柄（0 = 不可用）。用于把「窗口销毁」精确归因到当前活动
    pub hwnd: isize,
    /// 应用类别（由 app_categories 查表；表外 Other）
    pub category: AppCategory,
    /// 类别判定置信度
    pub category_confidence: f32,
    /// 空闲秒数（None = 无该源）
    pub idle_secs: Option<u64>,
    /// 是否锁屏（None = 无该源）
    pub locked: Option<bool>,
    /// 全屏占比 0.0..=1.0（检测层给；非全屏 0.0）
    pub fullscreen_ratio: f32,
    /// 本轮被销毁的顶层窗口句柄（事件泵给；None = 无）
    pub destroyed_hwnd: Option<isize>,
    /// 本轮唤醒原因位（`win_events::flags` 的位或；0 = 仅超时）
    ///
    /// ★ 本层**不据此分支**：唤醒原因只说明"谁把我叫醒了"，而观测本身就是事实
    ///   （超时轮同样重新采了前台、空闲、锁屏）。按 wake 位裁剪判定会给"位漏了"
    ///   的路径引入静默失明（漏一个位 = 一整类事件不再被处理），代价远大于省下
    ///   的几次比较。字段保留给上层做统计/降噪。
    pub wake: u8,
}

// ── 配置 ─────────────────────────────────────────────────────────────────

/// 活动层阈值。全部是**时长**（秒）——见模块头「为什么按持续时长去抖」。
///
/// 每一项都做成可配置而不是写死：同一套判据在不同使用强度下最优值不同（长时间
/// 专注的人与频繁切窗口的人，"算不算切分"的答案不一样），而本层不读配置，所以
/// 阈值由调用方在构造时注入。
#[derive(Clone, Copy, Debug)]
pub struct ActivityConfig {
    /// 短于此值不产出 `CompletedActivity`（防抖噪声）
    pub min_session_secs: u64,
    /// 抖动窗口：切走未达此值不算切分（切回来即撤销）
    pub min_switch_secs: u64,
    /// 空闲 ≥ 此值 → `ActivityState::Paused`
    pub idle_pause_secs: u64,
    /// 空闲 ≥ 此值 → `Finished(Idle)`
    pub idle_finish_secs: u64,
    /// 无观测超过此值 → 视为中断（`tick` 兜底收尾 / 待定候选作废）
    pub sleep_window_secs: u64,
}

impl Default for ActivityConfig {
    fn default() -> Self {
        Self {
            min_session_secs: 60,
            min_switch_secs: 5,
            idle_pause_secs: 120,
            idle_finish_secs: 600,
            sleep_window_secs: 1800,
        }
    }
}

// ── 会话与流转 ───────────────────────────────────────────────────────────

/// 进行中的活动会话（内存态，不落库）。
///
/// `confidence` / `fullscreen_ratio` 是会话聚合值的**实时投影**（不是最后一次
/// 采样的快照）：`CompletedActivity` 记录的就是它们收尾时的值，中途读 `current()`
/// 拿到的口径与最终落库口径因此完全一致，不会出现"看着是全屏、记下来不是"。
#[derive(Clone, Debug, PartialEq)]
pub struct ActivitySession {
    pub app: String,
    pub category: AppCategory,
    /// 会话起点 = **首次见到该应用成为前台**的时刻（不是确认时刻）
    pub started_at: i64,
    /// 最后一次确证该应用仍在前台的时刻（`app: None` 的轮次不刷新它，
    /// 否则 `tick` 的睡眠兜底永远触发不了）
    pub last_seen_at: i64,
    pub state: ActivityState,
    pub confidence: f32,
    pub fullscreen_ratio: f32,
    /// 前台窗口句柄（用于识别 window_destroyed）；随前台窗口刷新，
    /// 但 `0`（不可用）不会覆盖已有有效句柄
    pub hwnd: isize,
    /// 「已切走」的待定起点（切走但未达 min_switch_secs 时为 Some）
    pub away_since: Option<i64>,
}

/// 本轮发生的状态流转（可能为空——常态就是空）。
#[derive(Clone, Debug, PartialEq)]
pub enum ActivityTransition {
    /// 新会话成立（冷启动确认，或切分后开新会话）
    Started,
    /// 同应用持续推进。★ 本层**从不产出**它：每轮都发会让流转流退化成心跳，
    /// 真实事件被噪声淹没。需要心跳语义的调用方直接读 `current()`。
    Ongoing,
    /// 前台切到了别的应用、但**还没到确认点**（待定）。语义是**暂定**的：
    /// 若在 `min_switch_secs` 内切回，待定被撤销且**不再补发**任何流转
    /// （设计稿「VS Code→Chrome(1帧)→VS Code 不切分」）。真正的切分信号是
    /// 随后的 `Finished(SwitchedAway)` + `Started`，消费者不应把单独的
    /// `Switched` 当作"活动已换人"。
    Switched { from: String, to: String },
    /// 空闲跨过 `idle_pause_secs`（或回到前台且空闲回落时静默退出该态）。
    /// 每个"进入 Paused"只发一次，不重复刷。
    Paused,
    /// 会话结束（且 `duration_secs >= min_session_secs`；否则静默丢弃）
    Finished(CompletedActivity),
}

// ── 内部状态 ─────────────────────────────────────────────────────────────

/// 冷启动候选：新应用要先在前台站满 `min_switch_secs` 才成立会话。
///
/// 为什么冷启动也要过抖动窗：用户在 Alt-Tab 里扫过一串应用，每个都可能被采到
/// 一两帧。若"见到即开会话"，`Started` 流会先被灌一堆注定被 `min_session_secs`
/// 丢弃的会话——下游拿到的是噪声，还得自己再滤一遍。让"开始"与"切换"走同一条
/// 确认规则，本层的输出就没有"待撤销"的成分。
#[derive(Clone, Debug, PartialEq)]
struct PendingStart {
    app: String,
    /// 首次见到它成为前台的时刻（= 未来会话的 `started_at`）
    first_seen: i64,
    /// 最后一次确证它仍在前台的时刻（判"证据是否中断"用）
    last_seen_at: i64,
}

/// 会话聚合器：全屏取最大、置信度取均值（见模块头「聚合口径」）。
#[derive(Clone, Copy, Debug, Default)]
struct Aggregate {
    fs_max: f32,
    /// 置信度用 f64 累加：f32 累加在长会话（数百上千次采样）上会漂移，
    /// 而这里的成本可以忽略。
    conf_sum: f64,
    conf_n: u64,
}

impl Aggregate {
    fn reset(&mut self) {
        *self = Self::default();
    }

    /// 记一次采样（脏值归到保守侧：越界钳到 [0,1]，NaN → 0）
    fn push(&mut self, obs: &Observation) {
        self.fs_max = self.fs_max.max(clamp01(obs.fullscreen_ratio));
        self.conf_sum += f64::from(clamp01(obs.category_confidence));
        self.conf_n = self.conf_n.saturating_add(1);
    }

    /// 均值。零采样 → 0.0（防 0 除；语义上是"没有任何证据"）
    fn mean_confidence(&self) -> f32 {
        if self.conf_n == 0 {
            return 0.0;
        }
        (self.conf_sum / self.conf_n as f64) as f32
    }
}

/// 把 f32 归一到 [0,1]；NaN → 0.0。
/// 脏输入取**低置信/非全屏**侧：宁可少记一次"沉浸"，也不要凭空造出全屏事实。
fn clamp01(v: f32) -> f32 {
    if v.is_nan() {
        0.0
    } else {
        v.clamp(0.0, 1.0)
    }
}

/// u64 秒 → i64 秒。**不用 `as`**：配置值来自用户/配置层，`as` 在大值上静默回绕
/// （`u64::MAX as i64 == -1`，阈值会变成"永不到期"）。溢出时钳到 `i64::MAX`，
/// 那是"永不到期"，属保守侧（宁可延后收尾，也不因回绕而瞬间收尾）。
fn secs_to_i64(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

// ── 活动跟踪器 ───────────────────────────────────────────────────────────

/// 活动跟踪器（有状态；`observe` 吃观测、`tick` 吃时间）。
///
/// 三个状态位互斥地描述"眼下是什么情况"：`current`（有进行中的会话）、
/// `pending`（冷启动候选，只在无会话时存在）、或两者皆无（还没看到任何应用）。
pub struct ActivityTracker {
    cfg: ActivityConfig,
    current: Option<ActivitySession>,
    pending: Option<PendingStart>,
    /// 当前会话（或候选→会话）的聚合值
    agg: Aggregate,
    /// 最近完成的会话，**最新在前**，上限 `MAX_RECENT`
    recent: Vec<CompletedActivity>,
}

impl ActivityTracker {
    pub fn new(cfg: ActivityConfig) -> Self {
        Self {
            cfg,
            current: None,
            pending: None,
            agg: Aggregate::default(),
            recent: Vec::new(),
        }
    }

    /// 消费一次观测，返回本轮发生的状态流转（可能为空）。
    ///
    /// 判定顺序是**归一因**的顺序：销毁 > 锁屏 > （采集失败跳过）> 同应用推进 >
    /// 切走/切分 > 冷启动。同一次观测里若同时满足多条（例如"前台换了 + 原前台窗口
    /// 刚被销毁"），返回的是**归因最精确**的那一条，不合并、不汇总——"被哪个判据
    /// 收尾"必须恒可回答。
    pub fn observe(&mut self, obs: &Observation) -> Vec<ActivityTransition> {
        let mut out = Vec::new();

        // ① 前台窗口被销毁 —— 最可靠、归因最精确的结束信号，**优先于切走**。
        //    只认「销毁的正是本会话的前台窗口」：销毁别的窗口（后台工具窗、子窗口）
        //    与本活动无关，误判会把一个正在进行的会话拦腰砍断。
        //    `h != 0` 是必要守卫：契约里 0 表示"句柄不可用"，不是合法窗口；
        //    少了它，句柄不可用的会话会被"销毁了 0 号窗口"这种空事实结束。
        let own_window_destroyed = matches!(obs.destroyed_hwnd, Some(h) if h != 0)
            && matches!(self.current.as_ref(), Some(s) if Some(s.hwnd) == obs.destroyed_hwnd);
        if own_window_destroyed {
            if let Some(t) = self.finish(obs.now, EndReason::WindowDestroyed) {
                out.push(t);
            }
            return out;
        }

        // ② 锁屏 —— 终态（不是 Paused）。
        //    设计稿在「Paused 的定义」里提到锁屏，又在结束判据表里列了 `locked`，
        //    两处字面冲突。本层按**结束**处理，理由：锁屏后①前台窗口句柄不再有
        //    语义（锁屏桌面不是用户的活动面），会话继续挂着只会在解锁后把两个
        //    隔开的活动**错误地续接成一段**；②锁屏时长不可控（合盖过夜），续接
        //    会让 `duration_secs` 虚高到数小时。解锁后重新过抖动窗，起一段新会话
        //    才是诚实的。`Paused` 留给"人还在屏幕前、只是没动"这一种情形。
        if obs.locked == Some(true) {
            // 锁屏期间候选作废：解锁后重新计时，不继承锁屏前的停留
            self.pending = None;
            if let Some(t) = self.finish(obs.now, EndReason::Locked) {
                out.push(t);
            }
            return out;
        }

        // ③ 前台应用不可用（该源未启用 / 采集失败）→ **跳过本轮，不结束会话**。
        //    增强不是依赖：拿不到前台不等于"用户不在这台机器上"，结束会话等于把
        //    "没采到"误报成"活动变了"。真正的中断由 `tick` 的 `sleep_window_secs`
        //    兜底收尾（这也保证"采集源整个坏掉"最终仍能收尾，不会永久挂着）。
        let Some(app) = obs.app.as_deref() else {
            return out;
        };

        // ④ 仍是当前会话的应用 → 推进
        if matches!(self.current.as_ref(), Some(s) if s.app == app) {
            let idle = obs.idle_secs.unwrap_or(0);
            let finish_by_idle = idle >= self.cfg.idle_finish_secs;

            if let Some(sess) = self.current.as_mut() {
                // 撤销待定：切回来即恢复（设计稿点名的锚「VS Code→Chrome(1帧)→VS Code」）
                sess.away_since = None;
                // ★ 只有真正看到该应用在前台才刷新 last_seen_at
                sess.last_seen_at = obs.now;
                if obs.hwnd != 0 {
                    // 同应用内换了窗口（新开/切换标签页窗口）：句柄锚点必须跟着走，
                    // 否则后续的销毁事件归因不到本会话。0 不覆盖有效句柄。
                    sess.hwnd = obs.hwnd;
                }
            }
            self.agg.push(obs);

            // 空闲跨过结束阈值 → 终态（先聚合再收尾，让这一次采样也计入）
            if finish_by_idle {
                if let Some(t) = self.finish(obs.now, EndReason::Idle) {
                    out.push(t);
                }
                return out;
            }

            let mean = self.agg.mean_confidence();
            let fs_max = self.agg.fs_max;
            let mut entered_pause = false;
            if let Some(sess) = self.current.as_mut() {
                let was_paused = sess.state == ActivityState::Paused;
                sess.state = if idle >= self.cfg.idle_pause_secs {
                    ActivityState::Paused
                } else {
                    // 空闲回落到阈值之下 → 静默回到 Ongoing（"人又动了"不是值得
                    // 广播的转变，每轮都发会退化成心跳）
                    ActivityState::Ongoing
                };
                sess.confidence = mean;
                sess.fullscreen_ratio = fs_max;
                entered_pause = sess.state == ActivityState::Paused && !was_paused;
            }
            if entered_pause {
                out.push(ActivityTransition::Paused);
            }
            return out;
        }

        // ⑤ 前台换到了别的应用
        if let Some(since) = self.current.as_ref().and_then(|s| s.away_since) {
            // 待定中：还没站满 `min_switch_secs` → 什么都不做（也不刷新旧会话的
            // last_seen_at——旧应用确实没再被看到）
            if obs.now.saturating_sub(since) < secs_to_i64(self.cfg.min_switch_secs) {
                return out;
            }
            // 确认切分：结束旧会话并开新会话。
            // `ended_at` 取 **away_since**（真实离开时刻）而非 now——抖动的确认期
            // 属于新应用（人早就到那边了），记给旧会话会让它的时长虚高、新会话
            // 的起点偏晚；两段在 away_since 处无缝拼接，既无重叠也无空洞。
            if let Some(t) = self.finish(since, EndReason::SwitchedAway) {
                out.push(t);
            }
            // 证据中断超过睡眠窗（worker 长时间没被唤醒 / 机器休眠）→ 新会话以
            // 「现在」为起点：中间那段空白没有任何证据，不能记成新应用的活动时间。
            let interrupted =
                obs.now.saturating_sub(since) >= secs_to_i64(self.cfg.sleep_window_secs);
            let start_at = if interrupted { obs.now } else { since };
            self.start_session(obs, app, start_at);
            out.push(ActivityTransition::Started);
            return out;
        }
        if self.current.is_some() {
            // 首次切走 → 进入待定（**不切分会话**，状态记为 Switched）
            let from = self
                .current
                .as_ref()
                .map(|s| s.app.clone())
                .unwrap_or_default();
            if let Some(sess) = self.current.as_mut() {
                sess.away_since = Some(obs.now);
                sess.state = ActivityState::Switched;
            }
            out.push(ActivityTransition::Switched {
                from,
                to: app.to_string(),
            });
            return out;
        }

        // ⑥ 无进行中会话 → 冷启动候选（同样要站满抖动窗，见 `PendingStart`）
        //    证据中断超过睡眠窗的候选先作废：否则 resume 后会把中间那段空白记成
        //    新应用的活动时间。`tick` 也会清它，这里再查一次是为了不依赖调用顺序。
        let stale = matches!(
            self.pending.as_ref(),
            Some(p) if obs.now.saturating_sub(p.last_seen_at) >= secs_to_i64(self.cfg.sleep_window_secs)
        );
        if stale || !matches!(self.pending.as_ref(), Some(p) if p.app == app) {
            self.pending = Some(PendingStart {
                app: app.to_string(),
                first_seen: obs.now,
                last_seen_at: obs.now,
            });
            return out;
        }
        let first_seen = {
            let p = self.pending.as_mut().map(|p| {
                p.last_seen_at = obs.now;
                p.first_seen
            });
            p.unwrap_or(obs.now)
        };
        if obs.now.saturating_sub(first_seen) >= secs_to_i64(self.cfg.min_switch_secs) {
            self.start_session(obs, app, first_seen);
            out.push(ActivityTransition::Started);
        }
        out
    }

    /// 推进内部时钟但**不消费观测**——worker 每轮都会调用（哪怕这一轮什么都没
    /// 采到），用于"长时间没有任何观测"时也把活动收尾、把陈旧候选作废。
    ///
    /// 没有它，一次挂起/休眠就能让会话永久挂着：`observe` 只在有观测时被调用，
    /// 而"没有观测"恰恰是最需要收尾的情形。
    pub fn tick(&mut self, now: i64) -> Vec<ActivityTransition> {
        let mut out = Vec::new();

        // 陈旧候选作废（还没有会话，没啥可产出，但内存与后续计时都要干净）
        let stale_pending = matches!(
            self.pending.as_ref(),
            Some(p) if now.saturating_sub(p.last_seen_at) >= secs_to_i64(self.cfg.sleep_window_secs)
        );
        if stale_pending {
            self.pending = None;
        }

        let Some(last_seen) = self.current.as_ref().map(|s| s.last_seen_at) else {
            return out;
        };
        if now.saturating_sub(last_seen) < secs_to_i64(self.cfg.sleep_window_secs) {
            return out;
        }
        // `ended_at` 取**最后一次确证时刻**，不是 now：空白期没有任何证据，
        // 用 now 会把"合盖 8 小时"记成 8 小时的活动（记忆污染，且不可逆）。
        if let Some(t) = self.finish(last_seen, EndReason::Idle) {
            out.push(t);
        }
        out
    }

    /// 当前进行中的活动（None = 无）
    pub fn current(&self) -> Option<&ActivitySession> {
        self.current.as_ref()
    }

    /// 最近完成的会话（环形上限 `MAX_RECENT`，**最新在前**）
    pub fn recent(&self) -> &[CompletedActivity] {
        &self.recent
    }

    /// 清空全部状态。总开关关闭时调用——否则重开后第一次观测会拿着关闭前的
    /// `away_since` / `pending.first_seen` / `last_seen_at` 当作基线，把"中间那段
    /// 功能关掉的时间"算进时长，或立刻误判一次切分。
    pub fn reset(&mut self) {
        self.current = None;
        self.pending = None;
        self.agg.reset();
        self.recent.clear();
    }

    // ── 私有：流转原语 ───────────────────────────────────────────────────

    /// 开会话。`started_at` 由调用方给（冷启动 = 首次见到；切分 = 离开时刻），
    /// 聚合器从**这一次**观测重新起算。
    fn start_session(&mut self, obs: &Observation, app: &str, started_at: i64) {
        self.agg.reset();
        self.agg.push(obs);
        self.pending = None;
        self.current = Some(ActivitySession {
            app: app.to_string(),
            category: obs.category,
            started_at,
            last_seen_at: obs.now,
            state: ActivityState::Started,
            confidence: self.agg.mean_confidence(),
            fullscreen_ratio: self.agg.fs_max,
            hwnd: obs.hwnd,
            away_since: None,
        });
    }

    /// 收尾当前会话（唯一的 Finished 产出点，也是唯一的丢弃点）。
    ///
    /// `ended_at` 由调用方按各判据的语义给（切走 = away_since；其余 = 收尾时刻）。
    /// 返回 `None` = 本会话因 `duration_secs < min_session_secs` 被丢弃——
    /// **不进 `recent`、不产出流转**，但状态照样清干净（聚合器重置）。
    fn finish(&mut self, ended_at: i64, reason: EndReason) -> Option<ActivityTransition> {
        let sess = self.current.take()?;
        self.pending = None;

        let fs_max = self.agg.fs_max;
        let confidence = self.agg.mean_confidence();
        self.agg.reset();

        // 边界防负：时间戳有可能因时钟回拨/调用方给错而不单调，
        // 负时长按 0 处理 → 必然落在丢弃侧，不会造出诡异的 CompletedActivity。
        let duration = u64::try_from(ended_at.saturating_sub(sess.started_at)).unwrap_or(0);
        if duration < self.cfg.min_session_secs {
            return None;
        }

        let done = CompletedActivity {
            app: sess.app,
            category: sess.category,
            started_at: sess.started_at,
            ended_at,
            duration_secs: duration,
            confidence,
            fullscreen_ratio: fs_max,
            end_reason: reason,
        };
        self.recent.insert(0, done.clone());
        if self.recent.len() > MAX_RECENT {
            self.recent.truncate(MAX_RECENT);
        }
        Some(ActivityTransition::Finished(done))
    }
}

// ── 上下文状态 ───────────────────────────────────────────────────────────

/// 用户此刻的上下文状态（快照）。
///
/// 加 serde：它随 `CareEvent` 落持久化队列（含 `previous`/`last_changed_at`——
/// 转移感知的打扰成本 `care::eci_effective` 靠这两个字段，恢复时必须原样带回）。
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ContextState {
    pub kind: ContextKind,
    /// 当前 kind 的生效起点。**只有提交时才会写**，未满保持期一律沿用旧值。
    pub since: i64,
    /// 上一个 kind（首个提交时是 `Unknown`；进程内从未提交过时为 None）
    pub previous: Option<ContextKind>,
    pub last_changed_at: i64,
    pub confidence: f32,
}

/// 上下文迁移优先级槽位（严格按序，先命中者胜）：
/// `Locked > Away > Gaming > Media(且全屏) > 类别态 > Idle > Unknown`
///
/// 为什么把「槽位」与「kind」分开：`MediaFullscreen`（第 4 档）与 `Category`
/// （第 5 档，类别恰为 Media）产出的 `kind` 与 `confidence` **完全相同**——就
/// 当前输出而言两档不可区分。若只按 kind 做断言，优先级表在测试里会退化成
/// "后 4 档一锅粥"（顺序怎么排都通过）。以槽位为可观测的中间产物，优先级表的
/// **每一格**都能被独立钉死；而保留两档本身是为了与设计稿逐行对应——将来若给
/// "影音沉浸"单独的判据（例如要求同时无空闲、或单独的置信度来源），只需改这一
/// 档的产出，不必重排整张表。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Slot {
    Locked,
    Away,
    Gaming,
    MediaFullscreen,
    Category,
    /// 前台**没有应用**（用户停在桌面/空会话）+ 有短空闲读数。
    /// ⚠️ 不要把它用于"表外进程"——那属于 `Unknown`，见 `classify` ⑥ 的修正说明。
    Idle,
    Unknown,
}

/// 槽位 → 对外 kind。`Category` 与 `MediaFullscreen` 在此汇合（见 `Slot` 注释）。
fn slot_kind(slot: Slot, category: AppCategory) -> ContextKind {
    match slot {
        Slot::Locked => ContextKind::Locked,
        Slot::Away => ContextKind::Away,
        Slot::Gaming => ContextKind::Gaming,
        Slot::MediaFullscreen => ContextKind::Media,
        Slot::Category => ContextKind::from_category(category),
        Slot::Idle => ContextKind::Idle,
        Slot::Unknown => ContextKind::Unknown,
    }
}

/// 归属槽位（纯函数，优先级表就这一份实现）。
fn classify(obs: &Observation) -> Slot {
    // ① 锁屏：与"人在不在"无关，是设备状态，压过一切应用判据
    if obs.locked == Some(true) {
        return Slot::Locked;
    }
    // ② 离开：空闲够久 → 人在不在屏幕前比"什么应用在前台"更重要
    if matches!(obs.idle_secs, Some(s) if s >= AWAY_SECS) {
        return Slot::Away;
    }
    // ③ 游戏：窗口化也算（是否全屏由 Blocker 另行判定），故不看 fullscreen
    if obs.category == AppCategory::Gaming {
        return Slot::Gaming;
    }
    // ④ 影音沉浸：类别是 Media **且** 全屏。非全屏的 Media（音乐播放器、
    //    挂着的直播小窗）不是沉浸，落到第 ⑤ 档——kind 仍是 Media（类别态即
    //    Media），所以这两档在对外输出上等价，区别只在槽位（见 `Slot` 注释）。
    if obs.category == AppCategory::Media && clamp01(obs.fullscreen_ratio) >= MEDIA_FULLSCREEN_MIN {
        return Slot::MediaFullscreen;
    }
    // ⑤ 类别态（除 Other 外一律映射到同名态）
    if obs.category != AppCategory::Other {
        return Slot::Category;
    }
    // ⑥ Idle 只留给「前台**压根没有应用**」——用户停在桌面/空会话，
    //    那才真的"在电脑前但没在忙"。要求"有空闲读数"是刻意的：读不到空闲
    //    （源未启用）与"空闲 0"是两回事，前者没有证据支持任何判断。
    //
    //  ★ 2026-09-14 修正（真机验收暴露）：此前这里**不看 app**，只要表外进程 +
    //    有空闲读数就返回 `Idle`。后果有两个，且都严重：
    //    ① **语义错**：用户在某个未收录的应用里敲了一分钟，状态显示"空闲中"
    //       ——因为他那个进程不在内置类别表里。"我不认识这个应用"被写成了
    //       "他没在做事"，而真正该说的是"我不知道他在做什么"。
    //    ② **方向错（更糟）**：`Idle` 的 ECI 是所有上下文里**最便宜**的（0.15，
    //       表意是"最佳打扰时机"）。于是"认不出的应用"会让前台通道**更愿意插话**
    //       ——对一个以"宁可漏发"为取向的系统，这是把不确定性用在了危险的那一侧。
    //    正确判据：**没认出来就是没认出来**（`Unknown`），不往任一方向猜。
    if obs.app.is_none() && obs.idle_secs.is_some() {
        return Slot::Idle;
    }
    // ⑦ 判据不足
    Slot::Unknown
}

/// 槽位 → 置信度。
///
/// 锁屏/离开/空闲是**客观读数**（锁屏事件、GetLastInputInfo），不经过类别表，
/// 因此与类别置信度无关，恒为 1.0；其余用观测里带进来的类别置信度（表命中 0.9 /
/// 用户覆盖 0.95 / 表外 0.2）。
fn slot_confidence(slot: Slot, obs: &Observation) -> f32 {
    match slot {
        Slot::Locked | Slot::Away | Slot::Idle => 1.0,
        Slot::Gaming | Slot::MediaFullscreen | Slot::Category | Slot::Unknown => {
            clamp01(obs.category_confidence)
        }
    }
}

/// 上下文状态跟踪器。
///
/// 去抖的理由与活动层同源：`ContextKind` 决定 `gate` 的 `NO_VIEWER` 判定与投递
/// 决策，一次 1 帧的抖动切换若立刻生效，会让"刚锁屏又解锁"这类噪声直接改变
/// 交互权限。所以候选必须**连续保持** `min_hold_secs` 才提交，`previous` /
/// `since` / `last_changed_at` 也只在提交时更新（未满保持期读到的一律是旧状态，
/// 不会有 "since 变了但 kind 没变" 的中间态泄漏出去）。
pub struct ContextTracker {
    min_hold_secs: u64,
    current: ContextState,
    /// 候选 kind + 首次出现的时刻。按 kind（= 将要提交的那个可观测值）而非槽位
    /// 记：Media 的第 4/5 档 kind 相同、提交结果也相同，对它们之间的切换重置保持
    /// 期只会平白推迟一次"其实早就成立"的提交。
    candidate: Option<(ContextKind, i64)>,
}

impl ContextTracker {
    pub fn new(min_hold_secs: u64) -> Self {
        Self {
            min_hold_secs,
            // 哨兵：`since`/`last_changed_at` = 0 表示"进程内还没提交过任何状态"，
            // 首个提交会写入真实时刻。`previous` = None 同理（不是"上一个状态是
            // Unknown"，而是"没有上一个"）。这与 `Kind::Unknown`（判据不足）是
            // 两件事，调用方据此可区分"还没开始"与"开始了但看不清"。
            current: ContextState {
                kind: ContextKind::Unknown,
                since: 0,
                previous: None,
                last_changed_at: 0,
                confidence: 0.0,
            },
            candidate: None,
        }
    }

    /// 消费一次观测。返回 `Some` **仅当本轮发生了提交**（状态真的变了）。
    /// `now` 是本轮时刻（与 `obs.now` 同源时传同一个值；分开是让调用方能自己
    /// 决定"判定基准时刻"，例如补算历史观测）。
    pub fn observe(&mut self, obs: &Observation, now: i64) -> Option<ContextState> {
        let slot = classify(obs);
        let kind = slot_kind(slot, obs.category);

        // 与当前状态同类：这不是"变更"，顺手把候选撤掉。否则一个已经等于当前
        // 状态的候选会在保持期满后"提交"一次假变更（`previous` 会变成它自己，
        // 消费方看到一次毫无变化的切换）。
        if kind == self.current.kind {
            self.candidate = None;
            return None;
        }

        // 候选起点：同候选沿用原起点（"连续保持"从**首次出现**算起），
        // 换了候选则重新计时——中途被打断就不算"连续保持"。
        let since = match self.candidate {
            Some((cand, since)) if cand == kind => since,
            _ => {
                self.candidate = Some((kind, now));
                now
            }
        };
        if now.saturating_sub(since) < secs_to_i64(self.min_hold_secs) {
            return None;
        }

        // 提交（唯一写入点）
        self.candidate = None;
        self.current = ContextState {
            kind,
            since: now,
            previous: Some(self.current.kind),
            last_changed_at: now,
            confidence: slot_confidence(slot, obs),
        };
        Some(self.current)
    }

    /// 当前上下文（未提交过时是 `Unknown` 哨兵，见 `new`）
    pub fn current(&self) -> ContextState {
        self.current
    }
}

// ── 测试 ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    const CODE: &str = "Code.exe";
    const CHROME: &str = "chrome.exe";
    const GAME: &str = "game.exe";

    /// 中性观测（用例只改自己关心的字段）
    fn obs(now: i64, app: &str) -> Observation {
        Observation {
            now,
            app: Some(app.to_string()),
            hwnd: 0x1000,
            category: AppCategory::Programming,
            category_confidence: 0.9,
            idle_secs: Some(0),
            locked: Some(false),
            fullscreen_ratio: 0.0,
            destroyed_hwnd: None,
            wake: 0,
        }
    }

    /// 带全屏占比与类别置信度的观测
    fn obs_fs(now: i64, app: &str, fullscreen_ratio: f32, category_confidence: f32) -> Observation {
        Observation {
            fullscreen_ratio,
            category_confidence,
            ..obs(now, app)
        }
    }

    /// **表外进程不得被判成 `Idle`**（2026-09-14 真机验收暴露的修正）。
    ///
    /// 真机症状：用户在一个未收录的应用（workbuddy）里连续操作 1–4 分钟，
    /// hub 状态行一直显示「空闲中」——因为该进程不在内置类别表 → 类别 `Other`
    /// → `classify` 曾返回 `Idle`。语义上错（"我不认识它" ≠ "他没在忙"），
    /// 方向上更错（`Idle` 的 ECI 最便宜，会让"认不出的应用"变成**更愿意插话**的
    /// 场景——对一个以"宁可漏发"为取向的系统，这是把不确定性用在了危险一侧）。
    #[test]
    fn test_unknown_app_is_not_idle() {
        // 表外进程 + 有短空闲读数 → Unknown（不是 Idle）
        let mut unknown_app = obs(1_700_000_000, "workbuddy.exe");
        unknown_app.category = AppCategory::Other;
        assert_eq!(
            classify(&unknown_app),
            Slot::Unknown,
            "表外进程必须落 Unknown（'我不认识它' ≠ '他没在忙'）"
        );
        assert_eq!(
            slot_kind(Slot::Unknown, AppCategory::Other),
            ContextKind::Unknown
        );

        // 对照：前台**没有应用**时才真的是 Idle（那才是"在电脑前但没在忙"）
        let mut no_app = unknown_app.clone();
        no_app.app = None;
        assert_eq!(classify(&no_app), Slot::Idle, "无前台应用才是 Idle");

        // 再对照：有应用但读不到空闲 → 没有证据支持任何判断 → Unknown
        let mut no_idle = unknown_app;
        no_idle.idle_secs = None;
        assert_eq!(classify(&no_idle), Slot::Unknown);
    }

    fn cfg() -> ActivityConfig {
        ActivityConfig::default()
    }

    /// 把一个已成立（Started）的会话推进到 `at` 时刻仍在持续
    fn run_until(trk: &mut ActivityTracker, at: i64) {
        trk.observe(&obs(at, CODE));
    }

    /// 取出流转里的 `Finished`（断言辅助）
    fn finished(tr: &[ActivityTransition]) -> Option<CompletedActivity> {
        tr.iter().find_map(|t| match t {
            ActivityTransition::Finished(a) => Some(a.clone()),
            _ => None,
        })
    }

    /// 1. 单应用会话：持续 ≥ min_session_secs 后切走并保持 → Finished(SwitchedAway)
    #[test]
    fn test_single_app_session_finishes_on_switch_away() {
        let mut trk = ActivityTracker::new(cfg());

        // 首次见到（t=1000）只登记候选：新应用要先站满 min_switch_secs
        assert!(trk.observe(&obs(1000, CODE)).is_empty());
        // 站满 → Started；★ 起点取**首次见到**的 1000，不是确认时刻 1005，
        //   否则每次会话都会凭空少掉一个抖动窗的时长
        assert_eq!(
            trk.observe(&obs(1005, CODE)),
            vec![ActivityTransition::Started]
        );
        assert_eq!(trk.current().map(|s| s.started_at), Some(1000));
        assert_eq!(trk.current().map(|s| s.state), Some(ActivityState::Started));

        // 同应用持续推进：只刷新 last_seen_at，**不产出流转**（否则流转流退化成心跳）
        assert!(trk.observe(&obs(1100, CODE)).is_empty());
        assert_eq!(trk.current().map(|s| s.last_seen_at), Some(1100));
        assert_eq!(trk.current().map(|s| s.state), Some(ActivityState::Ongoing));

        // 切走：进入待定，会话不切分
        assert_eq!(
            trk.observe(&obs(1101, CHROME)),
            vec![ActivityTransition::Switched {
                from: CODE.to_string(),
                to: CHROME.to_string(),
            }]
        );
        assert_eq!(trk.current().map(|s| s.app.as_str()), Some(CODE));
        assert_eq!(trk.current().and_then(|s| s.away_since), Some(1101));
        assert_eq!(
            trk.current().map(|s| s.state),
            Some(ActivityState::Switched)
        );

        // 待定超过 min_switch_secs（5s）→ 结束旧会话 + 开新会话
        let tr = trk.observe(&obs(1106, CHROME));
        let done = finished(&tr).expect("应产出 Finished");
        assert_eq!(done.end_reason, EndReason::SwitchedAway);
        assert_eq!(done.app, CODE);
        assert_eq!(done.started_at, 1000);
        // ended_at = 真实离开时刻（away_since），不是确认时刻
        assert_eq!(done.ended_at, 1101);
        assert_eq!(done.duration_secs, 101);
        assert_eq!(done.category, AppCategory::Programming);
        // 新会话在同一时刻接上（无缝：无重叠、无空洞）
        assert!(tr.contains(&ActivityTransition::Started));
        assert_eq!(
            trk.current().map(|s| (s.app.as_str(), s.started_at)),
            Some((CHROME, 1101))
        );
        assert_eq!(trk.recent().len(), 1);
    }

    /// 2. **设计稿点名的锚**：VS Code → Chrome(1 帧) → VS Code 不切分
    #[test]
    fn test_brief_switch_does_not_split_session() {
        let mut trk = ActivityTracker::new(cfg());
        assert!(trk.observe(&obs(0, CODE)).is_empty());
        trk.observe(&obs(5, CODE)); // Started（started_at = 0）
        run_until(&mut trk, 100);

        // 1 帧 Chrome：进入待定（Switched 是**暂定**信号，不是切分）
        assert_eq!(
            trk.observe(&obs(101, CHROME)),
            vec![ActivityTransition::Switched {
                from: CODE.to_string(),
                to: CHROME.to_string(),
            }]
        );
        // 抖动窗内切回：撤销待定，**不产出任何流转**
        assert!(trk.observe(&obs(102, CODE)).is_empty());
        assert_eq!(trk.current().and_then(|s| s.away_since), None);
        assert_eq!(trk.current().map(|s| s.app.as_str()), Some(CODE));
        assert_eq!(trk.current().map(|s| s.state), Some(ActivityState::Ongoing));

        // 全程没有 Finished，recent 为空：会话从未被切分
        assert!(trk.recent().is_empty());
        // 且待定撤销后不影响后续推进
        assert!(trk.observe(&obs(200, CODE)).is_empty());
        assert_eq!(trk.current().map(|s| s.last_seen_at), Some(200));
    }

    /// 3. 本体窗口被销毁 → Finished(WindowDestroyed)，且**优先于** switched_away
    #[test]
    fn test_destroyed_fg_window_yields_window_destroyed() {
        let mut trk = ActivityTracker::new(cfg());
        let hwnd = 0x1234isize;
        // 全程同一个前台窗口（句柄锚点会随前台窗口刷新，见步骤 ④）
        for at in [0i64, 5, 100] {
            let mut o = obs(at, CODE);
            o.hwnd = hwnd;
            trk.observe(&o);
        }
        assert_eq!(trk.current().map(|s| s.hwnd), Some(hwnd));

        // 同一轮里**同时**满足两条判据：前台换成了 Chrome（切走）+ 本会话的前台
        // 窗口刚被销毁。销毁必须优先——否则会先进入待定，等 5s 才收尾，
        // 而那 5s 里这个会话其实已经不存在了。
        let mut o = obs(101, CHROME);
        o.hwnd = 0x9999;
        o.destroyed_hwnd = Some(hwnd);
        let tr = trk.observe(&o);
        assert_eq!(tr.len(), 1, "只应产出收尾那一条：{tr:?}");
        let done = finished(&tr).expect("应产出 Finished");
        assert_eq!(done.end_reason, EndReason::WindowDestroyed);
        assert_eq!(done.app, CODE);
        assert_eq!(done.duration_secs, 101);
        assert!(!tr
            .iter()
            .any(|t| matches!(t, ActivityTransition::Switched { .. })));
        assert!(trk.current().is_none());
        // 下一轮才重新走冷启动（不在此轮顺手开新会话）
        assert!(trk.observe(&obs(102, CHROME)).is_empty());
        assert_eq!(
            trk.observe(&obs(107, CHROME)),
            vec![ActivityTransition::Started]
        );
    }

    /// 4. 销毁的是别的窗口 → 不影响当前会话
    #[test]
    fn test_destroyed_other_window_does_not_finish() {
        let mut trk = ActivityTracker::new(cfg());
        let mut o = obs(0, CODE);
        o.hwnd = 0x1234;
        trk.observe(&o);
        let mut o = obs(5, CODE);
        o.hwnd = 0x1234;
        trk.observe(&o);
        run_until(&mut trk, 100);

        // 后台工具窗被销毁
        let mut o = obs(101, CODE);
        o.hwnd = 0x1234;
        o.destroyed_hwnd = Some(0x7777);
        assert!(trk.observe(&o).is_empty());
        assert_eq!(trk.current().map(|s| s.app.as_str()), Some(CODE));
        assert!(trk.recent().is_empty());

        // 句柄不可用（0）：契约里 0 不是合法窗口，不得据此结束会话
        let mut o = obs(102, CODE);
        o.hwnd = 0;
        o.destroyed_hwnd = Some(0);
        assert!(trk.observe(&o).is_empty());
        assert_eq!(trk.current().map(|s| s.app.as_str()), Some(CODE));
        // 0 也不得覆盖已有的有效句柄
        assert_eq!(trk.current().map(|s| s.hwnd), Some(0x1234));
    }

    /// 5. 短于 min_session_secs 的会话被丢弃（不产出、不进 recent）
    #[test]
    fn test_short_session_is_discarded() {
        let mut trk = ActivityTracker::new(cfg());
        assert!(trk.observe(&obs(0, CODE)).is_empty());
        trk.observe(&obs(5, CODE)); // Started（started_at = 0）
        trk.observe(&obs(20, CODE));

        trk.observe(&obs(21, CHROME)); // 切走待定
        let tr = trk.observe(&obs(26, CHROME)); // 确认切分 → 旧会话 21s < 60s
        assert!(
            finished(&tr).is_none(),
            "短会话必须被丢弃，不得产出 Finished：{tr:?}"
        );
        assert!(trk.recent().is_empty(), "短会话不得进 recent");
        // 丢的是"证据不足的旧会话"，不是切分本身：新会话照常成立
        assert!(tr.contains(&ActivityTransition::Started));
        assert_eq!(trk.current().map(|s| s.app.as_str()), Some(CHROME));
    }

    /// 6. 空闲跨过 pause → Paused；跨过 finish → Finished(Idle)
    #[test]
    fn test_idle_pauses_then_finishes() {
        let mut trk = ActivityTracker::new(cfg());
        assert!(trk.observe(&obs(0, CODE)).is_empty());
        trk.observe(&obs(5, CODE));
        trk.observe(&obs(10, CODE));

        // 空闲跨过 idle_pause_secs（120）→ Paused，会话保留
        let mut o = obs(130, CODE);
        o.idle_secs = Some(130);
        assert_eq!(trk.observe(&o), vec![ActivityTransition::Paused]);
        assert_eq!(trk.current().map(|s| s.state), Some(ActivityState::Paused));
        assert!(trk.recent().is_empty(), "Paused 不是结束");

        // 仍是 Paused 时不重复刷（进入该态只播报一次）
        let mut o = obs(200, CODE);
        o.idle_secs = Some(200);
        assert!(trk.observe(&o).is_empty());
        assert_eq!(trk.current().map(|s| s.state), Some(ActivityState::Paused));

        // 人又动了：静默回到 Ongoing（不产出流转，但状态必须能退出 Paused）
        assert!(trk.observe(&obs(201, CODE)).is_empty());
        assert_eq!(trk.current().map(|s| s.state), Some(ActivityState::Ongoing));

        // 空闲跨过 idle_finish_secs（600）→ Finished(Idle)
        let mut o = obs(700, CODE);
        o.idle_secs = Some(700);
        let tr = trk.observe(&o);
        let done = finished(&tr).expect("应产出 Finished");
        assert_eq!(done.end_reason, EndReason::Idle);
        assert_eq!(done.ended_at, 700);
        assert_eq!(done.duration_secs, 700);
        assert!(trk.current().is_none());
    }

    /// 7. 锁屏 → Finished(Locked)
    #[test]
    fn test_lock_finishes_with_locked() {
        let mut trk = ActivityTracker::new(cfg());
        assert!(trk.observe(&obs(0, CODE)).is_empty());
        trk.observe(&obs(5, CODE));
        run_until(&mut trk, 120);

        let mut o = obs(121, CODE);
        o.locked = Some(true);
        let tr = trk.observe(&o);
        let done = finished(&tr).expect("应产出 Finished");
        assert_eq!(done.end_reason, EndReason::Locked);
        assert_eq!(done.ended_at, 121);
        assert_eq!(done.duration_secs, 121);
        assert!(trk.current().is_none());

        // 锁屏期间不得开新会话，且候选不得被携带到解锁之后
        let mut o = obs(130, CODE);
        o.locked = Some(true);
        assert!(trk.observe(&o).is_empty());
        assert!(trk.current().is_none());

        // 解锁后重新过抖动窗（基线不残留）
        let mut o = obs(200, CODE);
        o.locked = Some(false);
        assert!(trk.observe(&o).is_empty(), "解锁首个观测只登记候选");
        let mut o = obs(205, CODE);
        o.locked = Some(false);
        assert_eq!(trk.observe(&o), vec![ActivityTransition::Started]);
        assert_eq!(trk.current().map(|s| s.started_at), Some(200));
    }

    /// 8. `app: None` 不结束会话；`tick` 超过 sleep_window 以 Idle 收尾；
    ///    证据中断后候选/新会话的起点不得把空白记成活动
    #[test]
    fn test_missing_foreground_does_not_end_session() {
        let mut trk = ActivityTracker::new(cfg());
        assert!(trk.observe(&obs(0, CODE)).is_empty());
        trk.observe(&obs(5, CODE));
        run_until(&mut trk, 100);

        // 连续多轮拿不到前台：只跳过，不结束会话
        for i in 1..=10 {
            let mut o = obs(100 + i, CODE);
            o.app = None;
            assert!(trk.observe(&o).is_empty());
            assert_eq!(trk.current().map(|s| s.app.as_str()), Some(CODE));
            // ★ last_seen_at 不得被 None 轮刷新——否则睡眠兜底永远触发不了
            assert_eq!(trk.current().map(|s| s.last_seen_at), Some(100));
        }

        // tick 未超睡眠窗（1800）→ 不动
        assert!(trk.tick(1899).is_empty());
        assert!(trk.current().is_some());
        // 超过 → 以 Idle 收尾，ended_at 取**最后确证时刻**（不把空白记成活动）
        let tr = trk.tick(1900);
        let done = finished(&tr).expect("应产出 Finished");
        assert_eq!(done.end_reason, EndReason::Idle);
        assert_eq!(done.ended_at, 100);
        assert_eq!(done.duration_secs, 100);
        assert!(trk.current().is_none());

        // 长时间空白后再见到 Code：候选重新计时（起点是 9000，不是 100）
        assert!(trk.observe(&obs(9000, CODE)).is_empty());
        assert_eq!(
            trk.observe(&obs(9005, CODE)),
            vec![ActivityTransition::Started]
        );
        assert_eq!(trk.current().map(|s| s.started_at), Some(9000));

        // 候选期间证据中断超过睡眠窗 → 候选作废并按"现在"重新计时
        let mut trk2 = ActivityTracker::new(cfg());
        assert!(trk2.observe(&obs(0, CODE)).is_empty());
        assert!(
            trk2.observe(&obs(2000, CODE)).is_empty(),
            "候选已作废，不立即开会话"
        );
        assert_eq!(
            trk2.observe(&obs(2005, CODE)),
            vec![ActivityTransition::Started]
        );
        assert_eq!(trk2.current().map(|s| s.started_at), Some(2000));

        // 切走待定期间证据中断超过睡眠窗 → 新会话以"现在"为起点（空白不算新应用的活动）
        let mut trk3 = ActivityTracker::new(cfg());
        trk3.observe(&obs(0, CODE));
        trk3.observe(&obs(5, CODE));
        trk3.observe(&obs(100, CODE));
        trk3.observe(&obs(200, CHROME)); // 待定
        let tr = trk3.observe(&obs(2005, CHROME)); // 1805s 后才确认
        let done = finished(&tr).expect("旧会话应照常收尾");
        assert_eq!(done.end_reason, EndReason::SwitchedAway);
        assert_eq!(done.ended_at, 200);
        assert_eq!(done.duration_secs, 200);
        assert_eq!(
            trk3.current().map(|s| s.started_at),
            Some(2005),
            "空白不得记成新会话的时长"
        );
    }

    /// 9. recent 环形上限 32，最新在前
    #[test]
    fn test_recent_is_capped_and_newest_first() {
        let mut trk = ActivityTracker::new(cfg());
        trk.observe(&obs(0, "App0.exe"));
        trk.observe(&obs(5, "App0.exe")); // Started

        // 每个会话活 200s（≥ min_session_secs），随后被下一轮切走确认
        let mut away = 0i64;
        for i in 1..=40 {
            let sw = away + 200;
            let name = format!("App{i}.exe");
            let tr = trk.observe(&obs(sw, &name));
            assert!(matches!(
                tr.as_slice(),
                [ActivityTransition::Switched { .. }]
            ));
            let tr = trk.observe(&obs(sw + 5, &name));
            let done = finished(&tr).expect("每个会话都应被记录");
            assert_eq!(done.duration_secs, 200);
            away = sw;
        }

        assert_eq!(trk.recent().len(), MAX_RECENT);
        assert_eq!(trk.recent()[0].app, "App39.exe", "最新在前");
        assert_eq!(trk.recent()[MAX_RECENT - 1].app, "App8.exe");
        // 时间戳单调不增（"最新在前"的另一种表述）
        for w in trk.recent().windows(2) {
            assert!(w[0].ended_at >= w[1].ended_at, "recent 必须按时间倒序");
        }
    }

    /// 10. reset 清空一切；清空后首个观测不会因陈旧基线误判
    #[test]
    fn test_reset_clears_everything_and_avoids_stale_baseline() {
        let mut trk = ActivityTracker::new(cfg());
        trk.observe(&obs(0, CODE));
        trk.observe(&obs(5, CODE));
        trk.observe(&obs(100, CODE));
        trk.observe(&obs(101, CHROME)); // 故意留一个待定切分
        assert!(trk.current().is_some());
        assert!(trk.current().and_then(|s| s.away_since).is_some());

        trk.reset();
        assert!(trk.current().is_none());
        assert!(trk.recent().is_empty());

        // 首个观测：不得因关闭前的 away_since / last_seen_at / 聚合值而误判
        // （若 reset 漏清 current，这里就会是"同应用推进"而不是冷启动）
        let tr = trk.observe(&obs(102, CODE));
        assert!(tr.is_empty(), "reset 后不得产出任何流转：{tr:?}");
        assert!(trk.current().is_none(), "reset 后不得带着旧会话复出");
        assert!(trk.recent().is_empty());
        // 抖动窗也确实从 reset 之后重新计时
        assert!(trk.observe(&obs(103, CODE)).is_empty());
        assert_eq!(
            trk.observe(&obs(107, CODE)),
            vec![ActivityTransition::Started]
        );
        assert_eq!(trk.current().map(|s| s.started_at), Some(102));
    }

    /// 11. 上下文优先级表逐格断言：Locked > Away > Gaming > Media(全屏) > 类别态 > Idle > Unknown
    #[test]
    fn test_context_priority_table() {
        let base = |cat: AppCategory| {
            let mut o = obs(0, "x.exe");
            o.category = cat;
            o
        };

        // ① Locked 压过一切应用判据（含 Gaming）
        let mut o = base(AppCategory::Gaming);
        o.locked = Some(true);
        o.idle_secs = Some(9999);
        o.fullscreen_ratio = 1.0;
        assert_eq!(classify(&o), Slot::Locked);
        // ② Away（空闲 ≥ 600）压过 Gaming
        let mut o = base(AppCategory::Gaming);
        o.idle_secs = Some(600);
        assert_eq!(classify(&o), Slot::Away);
        assert_eq!(classify(&base(AppCategory::Gaming)), Slot::Gaming);
        let mut o = base(AppCategory::Gaming);
        o.idle_secs = Some(AWAY_SECS - 1);
        assert_eq!(classify(&o), Slot::Gaming);
        // ③ Gaming 压过 Media（Gaming 类别 + 全屏仍是 Gaming）
        let mut o = base(AppCategory::Gaming);
        o.fullscreen_ratio = 1.0;
        assert_eq!(classify(&o), Slot::Gaming);
        // ④ Media 且全屏 → 影音沉浸档
        let mut o = base(AppCategory::Media);
        o.fullscreen_ratio = 1.0;
        assert_eq!(classify(&o), Slot::MediaFullscreen);
        assert_eq!(
            slot_kind(Slot::MediaFullscreen, AppCategory::Media),
            ContextKind::Media
        );
        // 全屏阈值边界（左闭）：0.979 → 普通类别态；0.98 → 沉浸档
        let mut o = base(AppCategory::Media);
        o.fullscreen_ratio = 0.979;
        assert_eq!(classify(&o), Slot::Category);
        let mut o = base(AppCategory::Media);
        o.fullscreen_ratio = MEDIA_FULLSCREEN_MIN;
        assert_eq!(classify(&o), Slot::MediaFullscreen);
        // ★ 非全屏 Media 落到第 ⑤ 档（类别态）——它的 kind 与第 ④ 档**相同**
        //   （类别态就是 Media），confidence 也相同，因此对外输出上两档不可区分。
        //   所以这里断言的是**槽位**：只有槽位能把"第 4 档命中"与"第 5 档命中"
        //   分开，否则优先级表的后半段写成任何顺序都能通过测试（见 `Slot` 注释）。
        let mut o = base(AppCategory::Media);
        o.fullscreen_ratio = 0.0;
        assert_eq!(classify(&o), Slot::Category);
        assert_eq!(
            slot_kind(Slot::Category, AppCategory::Media),
            ContextKind::Media
        );
        // ⑤ 类别态：除 Other 外每个类别都落到自己的同名态
        for c in [
            AppCategory::Working,
            AppCategory::Programming,
            AppCategory::Creating,
            AppCategory::Communicating,
            AppCategory::Browsing,
            AppCategory::Media,
            AppCategory::Gaming,
        ] {
            assert_eq!(
                slot_kind(classify(&base(c)), c),
                ContextKind::from_category(c)
            );
        }
        // ⑥ 表外进程：**认不出 ≠ 没在忙**（2026-09-14 真机验收修正）
        //    · 有应用但表外 → Unknown（不猜；此前错误地判成 Idle，会让"认不出的
        //      应用"拿到最便宜的打扰成本，把不确定性用在危险的一侧）
        //    · 只有"前台**没有应用**"才是 Idle（那才真的"在电脑前但没在忙"）
        //    · 有应用但读不到空闲 → 没证据 → Unknown
        let mut o = base(AppCategory::Other);
        o.idle_secs = Some(0);
        assert_eq!(classify(&o), Slot::Unknown, "表外进程不得判成 Idle");
        let mut no_app = base(AppCategory::Other);
        no_app.app = None;
        no_app.idle_secs = Some(0);
        assert_eq!(classify(&no_app), Slot::Idle, "无前台应用才是 Idle");
        let mut o = base(AppCategory::Other);
        o.idle_secs = None;
        assert_eq!(classify(&o), Slot::Unknown);

        // 置信度来源：客观读数恒 1.0，其余用类别置信度
        let mut o = base(AppCategory::Gaming);
        o.category_confidence = 0.2;
        assert!((slot_confidence(classify(&o), &o) - 0.2).abs() < 1e-6);
        // Idle 的置信度恒 1.0 —— 它由客观读数（无前台应用）得出，不依赖类别
        assert!((slot_confidence(classify(&no_app), &no_app) - 1.0).abs() < 1e-6);
        let mut o = base(AppCategory::Programming);
        o.locked = Some(true);
        assert!((slot_confidence(classify(&o), &o) - 1.0).abs() < 1e-6);

        // tracker 层面的可观测输出：两档 kind 相同（这正是上面的断言要区分的点）
        let mut c = ContextTracker::new(0); // 0 → 首帧即提交，便于逐格验证
        let mut full = obs(0, "vlc.exe");
        full.category = AppCategory::Media;
        full.fullscreen_ratio = 1.0;
        assert_eq!(
            c.observe(&full, 0).map(|s| s.kind),
            Some(ContextKind::Media),
            "第 4 档"
        );
        let mut c = ContextTracker::new(0);
        let mut windowed = obs(0, "vlc.exe");
        windowed.category = AppCategory::Media;
        windowed.fullscreen_ratio = 0.0;
        assert_eq!(
            c.observe(&windowed, 0).map(|s| s.kind),
            Some(ContextKind::Media),
            "第 5 档：kind 与第 4 档相同（故优先级只能靠槽位断言）"
        );
    }

    /// 12. 上下文去抖：候选保持不足 min_hold_secs 不提交，满了才提交且 previous 正确
    #[test]
    fn test_context_debounce_requires_hold() {
        let mut c = ContextTracker::new(DEFAULT_MIN_HOLD_SECS);
        let prog = obs(0, CODE);
        assert_eq!(c.current().kind, ContextKind::Unknown, "初始哨兵");

        // 首轮只登记候选
        assert!(c.observe(&prog, 0).is_none());
        assert_eq!(c.current().kind, ContextKind::Unknown);
        // 差 1 秒 → 仍不提交
        assert!(c.observe(&prog, 9).is_none());
        assert_eq!(c.current().kind, ContextKind::Unknown);
        assert_eq!(c.current().previous, None, "未提交前不得动 previous");
        assert_eq!(c.current().since, 0, "未提交前 since 保持哨兵");

        // 满 10s → 提交
        let st = c.observe(&prog, 10).expect("满保持期应提交");
        assert_eq!(st.kind, ContextKind::Programming);
        assert_eq!(st.previous, Some(ContextKind::Unknown));
        assert_eq!(st.since, 10);
        assert_eq!(st.last_changed_at, 10);
        assert!((st.confidence - 0.9).abs() < 1e-6);
        assert_eq!(c.current(), st);
        // 提交后同类观测不是变更
        assert!(c.observe(&prog, 11).is_none());

        // 候选被打断 → 计时重置（Gaming 只保持 3s 不提交）
        let mut game = obs(0, GAME);
        game.category = AppCategory::Gaming;
        assert!(c.observe(&game, 12).is_none());
        assert!(c.observe(&game, 15).is_none());
        assert_eq!(
            c.current().kind,
            ContextKind::Programming,
            "未满保持期不得提交"
        );
        // 回到 Programming：候选重置为 Programming@15，9s 后仍不提交
        assert!(c.observe(&prog, 15).is_none());
        assert!(c.observe(&prog, 24).is_none(), "24-15=9 < 10");
        assert_eq!(c.current().kind, ContextKind::Programming);
        // 再切到 Gaming：候选重置为 Gaming@30，满 10s 后提交
        assert!(c.observe(&game, 30).is_none());
        let st = c.observe(&game, 40).expect("30+10 满保持期");
        assert_eq!(st.kind, ContextKind::Gaming);
        assert_eq!(
            st.previous,
            Some(ContextKind::Programming),
            "previous = 旧 kind"
        );
        assert_eq!(st.since, 40);
        assert_eq!(st.last_changed_at, 40);
        assert_eq!(st.confidence, 0.9);
    }

    /// 13. 聚合口径：fullscreen 取会话最大值、confidence 取会话均值
    #[test]
    fn test_fullscreen_ratio_is_session_max_and_confidence_is_mean() {
        let mut trk = ActivityTracker::new(cfg());
        // t=0 只是候选（不计入聚合）；t=5 起会话成立，聚合从**成立那次**开始
        assert!(trk.observe(&obs_fs(0, CODE, 0.0, 0.1)).is_empty());
        assert_eq!(
            trk.observe(&obs_fs(5, CODE, 0.5, 0.5)),
            vec![ActivityTransition::Started]
        );
        // 中途全屏过（1.0），随后回到 0.0 —— 若取末次就会把"全屏看过"记丢
        assert!(trk.observe(&obs_fs(50, CODE, 1.0, 0.9)).is_empty());
        assert!(trk.observe(&obs_fs(100, CODE, 0.0, 0.2)).is_empty());

        // 会话内存态是聚合值的实时投影（与最终落库口径一致）
        assert_eq!(trk.current().map(|s| s.fullscreen_ratio), Some(1.0));
        let live_conf = trk.current().map(|s| s.confidence).unwrap_or(0.0);
        assert!(
            (live_conf - (0.5 + 0.9 + 0.2) / 3.0).abs() < 1e-4,
            "实时均值：{live_conf}"
        );

        // 切走 → 收尾，记的是 max / mean（不是末次 0.0 / 0.2，也不是最大 0.9）
        trk.observe(&obs(101, CHROME));
        let tr = trk.observe(&obs(106, CHROME));
        let done = finished(&tr).expect("应产出 Finished");
        assert_eq!(done.fullscreen_ratio, 1.0, "全屏取会话最大值");
        assert!(
            (done.confidence - (0.5 + 0.9 + 0.2) / 3.0).abs() < 1e-4,
            "置信度取会话均值：{}",
            done.confidence
        );
        assert!(done.confidence < 0.9, "取均值 ≠ 取最大值");
        assert!(done.confidence > 0.2, "取均值 ≠ 取末次");
        assert!(done.fullscreen_ratio > 0.0, "取最大值 ≠ 取末次");

        // 脏输入归到保守侧：NaN/越界不制造虚假的全屏与高置信
        let before = trk
            .current()
            .map(|s| (s.fullscreen_ratio, s.confidence))
            .unwrap_or((0.0, 0.0));
        let mut bad = obs(200, CHROME);
        bad.fullscreen_ratio = f32::NAN;
        bad.category_confidence = 2.0;
        assert!(trk.observe(&bad).is_empty());
        let after = trk
            .current()
            .map(|s| (s.fullscreen_ratio, s.confidence))
            .unwrap_or((0.0, 0.0));
        assert_eq!(after.0, before.0, "NaN 不得污染全屏聚合（max 侧被钳到 0）");
        assert!(
            (0.0..=1.0).contains(&after.1),
            "置信度必须落在 [0,1]：{}",
            after.1
        );
    }
}
