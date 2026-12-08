# FN-12 · Windows 上下文感知与关怀系统（session_loop/perception/）

> 建立：2026-09-14（具身智能阶段 3 · PR-0/PR-1/PR-2 落地后）
> 上游设计：`docs/superpowers/specs/2026-09-13-windows-context-care-system-design.md`（定稿 v3）
> 输入需求：`docs/Windows 本地上下文感知与 AI Companion 关怀系统需求.md`
> 关联：[FN-03](03-runtime-session-loop.md)（世界状态与回合循环）、[05-运行时与会话循环](../05-运行时与会话循环.md)、[06-Anima 记忆系统](04-anima.md)、[10-IPC 命令与事件](../10-IPC命令与事件.md)
> **真机验收手册**：`docs/superpowers/specs/2026-09-14-perception-care-acceptance.md`（六类场景 + 五条不变量 + 资源三项 + 标定流程）

## 定位与被替代者

本子树是**具身智能阶段 2 的 `session_loop/env_perception.rs` 的演进形态**。阶段 2 用「固定 30s 轮询 + 6 条规则 + 直接调 `show_float`」实现感知；阶段 3 把它拆成**五段职责分离**的子树，并引入唯一的交互出口（门）。

```
Windows 内核 / Shell
  │ 事件源（PR-2 已落地）
  │   SetWinEventHook(EVENT_SYSTEM_FOREGROUND / EVENT_OBJECT_NAMECHANGE /
  │                   EVENT_OBJECT_DESTROY / EVENT_SYSTEM_MINIMIZE*)
  │   WTSRegisterSessionNotification → WM_WTSSESSION_CHANGE（锁屏/解锁/会话切换）
  │   RegisterPowerSettingNotification(GUID_ACDC_POWER_SOURCE /
  │                   GUID_CONSOLE_DISPLAY_STATE) → WM_POWERBROADCAST
  ▼
win_events.rs ── 事件泵线程（message-only 窗口 + 可中断消息循环）
  │   回调只做：① 置位 ② 唤醒   ★绝不采样（慢回调会被系统静默卸载）
  ▼
env-sampler worker（snapshot.rs；动态超时 = min(越线时刻, 截图地板, 60s 心跳)）
  ▼
snapshot.rs ── 瞬时事实采集 + 隐私遮蔽 + 稳定去重                        [已落地]
  ▼
activity.rs ── ActivitySession 五态 + end_reason + ContextState(11 态)      [PR-4/5 待落地]
  ▼
scores.rs ── CareScore = Π xᵢ^wᵢ · (1 − 0.8·Satiety)（纯本地零 LLM）      [已落地]
  ▼
llm_gate.rs ── 后台 LLM 唯一入口（批窗 + 最小间隔 + 双预算）                [PR-7 待落地]
  ▼
care.rs ── LLM 关怀分析 → CareDecision ★不变量 I-1：成功返回必写 anima      [纯逻辑已落地；LLM 调用待落地]
  ▼
NEVA = EVTA − ECA（Horvitz）→ 是否值得此刻打扰                             [已落地]
  ▼
TimingEngine ── Immediate | Delayed | WhenIdle | NextConversation | Never  [已落地]
  ▼  不此刻 → deferred.rs（DeferredCare 素材池，过期优先）                   [PR-9 待落地]
gate.rs ── 交互权限门（唯一出口；HARD_BLOCK；fail-closed）                  [已落地]
  ├─ Silent → candidates.rs → MemoryFilter → anima_remember（单真相源）     [PR-10 待落地]
  └─ Interaction → float-overlay / 轻气泡 / IM 路由（用户对话中降级为素材注入）
```

**铁律**：`LLM → UI` 在**类型层面**不存在——`CareDecision` 不含窗口句柄与任何 UI 能力，唯一出口是 `gate::evaluate`。`HARD_BLOCK` 是编译期常量，无配置键、无 UI 开关、LLM 无权覆盖（不变量 I-2 / I-3）。

## mod.rs — 子树入口

| 项 | 作用 |
|----|------|
| 模块头 | 记录数据流分层、各段「不得越权」的边界、铁律（`LLM → UI` 类型不可达）、适用规则编号 |
| `pub mod` 清单 | `app_categories` / `gate` / `scores` / `snapshot` / `types` / `win_events`（其余子模块按 PR 序增量加入） |

## types.rs — 共享词汇表（跨模块单一真相源）

判定标准：被 **≥2 个模块**使用才放这里；只服务单模块的类型留在各自文件（`Purpose`/`DenyReason`→`gate.rs`，`Scores`/`Route`→`scores.rs`）。**只有数据，没有逻辑。**

| 类型 | 变体/字段 | 用途 |
|------|-----------|------|
| `AppCategory` | `Working/Programming/Creating/Communicating/Browsing/Media/Gaming/Other` | 进程名 → 类别（产出方 `app_categories.rs`）；`importance_modifier()` 供评分层做"类别调制" |
| `ContextKind` | `Idle/Away/Locked/Working/Programming/Gaming/Browsing/Creating/Communicating/Media/Unknown`（11 态） | 用户此刻状态；`from_category()` 映射（`Other`→`Unknown`，**不猜**）；`is_no_viewer()` 判 `Locked/Away`。⚠️ **`Idle` 只表示"前台没有应用"**，不表示"表外进程"——见 `activity::classify` ⑥ 的修正说明 |
| `ActivityState` | `Started/Ongoing/Switched/Paused/Finished` | 活动会话五态（仅内存态，只有 Finished 产出落库产物） |
| `EndReason` | `WindowDestroyed/SwitchedAway/Idle/Locked/AppClosed` | 活动结束原因。**「关闭进程」不是主判据**——现实中用户几乎不关编辑器，只切走 |
| `CompletedActivity` | `app/category/started_at/ended_at/duration_secs/confidence/fullscreen_ratio/end_reason` | 唯一进入记忆/评分/注入的活动产物。★ **永不记录窗口标题**（有测试锚定） |
| `Blocker` + `Blockers` | `Gaming/Fullscreen/Presentation/Meeting/Media`，`Blockers` 为 `u8` 位集 | 硬否决项；`hit()` 按严重度序返回首个命中；`ALL` 供表完整性测试 |
| `Interaction` | `None/Now/Later` | LLM 的互动建议（**恒为建议**）。修正参考提示词的 `possible`——它与 `timing:"later"` 语义重叠 |
| `MemoryTarget` | `None/ShortTerm/LongTerm` | LLM 的记忆建议。**不复用**既有 `MemoryType{Episodic,Semantic,Procedural,Dream}` 语义（照搬需求 §16 会造出第二套记忆类型） |
| `TimingHint` | `Now/Later/NextConversation/Never` | 时机建议（`NextConversation` = 下次用户开口时作对话素材，**不是延迟弹窗**） |

线格式：**snake_case**（与项目既有约定一致：`danger_level` 的 `safe/confirm/forbidden`、`title_mode` 的 `app_and_title`），多词变体大小写歧义为零。跨 IPC 类型一律 `#[serde(rename_all)]` + `#[ts(export, rename_all)]` **成对**（R21/R72）。

## gate.rs — 交互权限门（唯一出口）

**纯函数**：所有状态经 `GateInput` 传入（无 I/O、无全局态、无 Win32、**不读配置**）。因此可被穷举测试，且"绕过"没有表达式可写。

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `evaluate(&GateInput) -> GateVerdict` | **裁决唯一入口**。下表 9 步，任一步 Deny 即终止并返回该步原因（不合并、不汇总） | 各投递通道（PR-3 起接入） | 投递层 / stats |
| `HARD_BLOCK: &[Blocker]` | 编译期常量表（5 项）。**改动需改代码 + code review**，这是有意设计 | `evaluate` 步骤 2 | — |
| `NO_VIEWER: &[ContextKind]` | `Locked/Away`。**只约束屏幕通道**——主动 IM 在人离开电脑时恰恰是最佳时机（`spontaneous::decide_route` 正是这么路由的） | `evaluate` 步骤 3 | — |
| `Purpose` | `ProactiveBubble/FloatWindow/ImMessage` + 三个 `const fn` 谓词（见下） | 调用方 | `evaluate` |
| `DenyReason` | 9 个变体；`code()` 稳定短码（落 stats，**不随文案变动**）/ `detail()` 可读补充 | `GateVerdict::Deny` | stats / 审计视图 |
| `GateVerdict` | `Allow` / `Deny(DenyReason)` | `evaluate` | 调用方 |
| `GateInput` | 14 个字段（通道、时刻、fail_closed、通道开关、上下文、Blockers、会话中、勿扰、冷却/日限/全局预算） | 调用方按通道语义填 | `evaluate` |

### 裁决九步与通道适用性

| 步 | 判据 | 适用通道 | DenyReason |
|----|------|----------|-----------|
| **0** | `fail_closed`（输入不可用：配置降级/快照缺失） | 全部 | `FailClosed` |
| 1 | 通道总开关关 | 全部 | `Disabled` |
| 2 | `HARD_BLOCK` 命中（游戏/全屏/演示/会议/影音） | **全部（含主动 IM）** | `HardBlock(Blocker)` |
| 3 | `NO_VIEWER`（锁屏/离开） | 仅 `on_screen()` | `NoViewer(ContextKind)` |
| 4 | 用户正在与 AI 会话中 | 仅 `blocked_while_chatting()` | `UserChatting` |
| 5 | 勿扰窗（`quiet_hours_exempt` 可豁免） | 仅 `blocked_by_quiet_hours()` | `QuietHours` |
| 6 | 通道冷却（`now - last_delivery_at < cooldown_secs`） | 全部 | `Cooldown` |
| 7 | 通道当日上限 | 全部 | `DailyLimit` |
| 8 | 全局当日投递预算（跨通道） | 全部 | `Budget` |

`Purpose` 的三个谓词（**编译期常量，无配置键能改**）：

| 谓词 | 真值 | 理由 |
|------|------|------|
| `on_screen()` | `ProactiveBubble \| FloatWindow` | 锁屏时屏幕上的东西物理上看不见；主动 IM 送到手机上看得到 |
| `blocked_while_chatting()` | `ProactiveBubble` | `FloatWindow` 是用户自己在会话里要的；`ImMessage` 不在本机屏幕——都不是"她说话时又插一嘴" |
| `blocked_by_quiet_hours()` | `ProactiveBubble \| ImMessage` | 勿扰是用户**明确表达**的"别打扰我"，主动 IM 同属打扰；会话内索要的浮窗不算打扰 |

**★ 有意偏离设计稿两处**（改动时勿"改回去"）：

1. **fail-closed 上移为第 0 步**。设计稿 §七.1 它排在第 6 步，但第 1~2 步本身要读配置判断总开关——降级时那些值不可信，按原序会把「**配置坏了**」误报成「**用户关掉了功能**」，且将来任一步因缺配置而放行就是静默 fail-open。锚：`test_disabled_and_its_precedence_below_fail_closed`。
2. **通道相对适用性写成编译期谓词**（上表第 3/4/5 步），而非对"交互"一视同仁。设计稿未区分，一刀切会拦掉用户索要的浮窗、或拦死主动 IM。

**回归锚**：`test_hard_block_survives_widest_config_across_whole_input_lattice` 在**整个输入格**上穷举（3 通道 × 5 否决项 × 11 上下文 × 会话中 × 勿扰 × 开关 × 预算余量）证明无放行路径——强于设计稿要求的单点用例。`test_hard_block_table_covers_all_blocker_variants` 保证新增 `Blocker` 变体时不会静默漏登记。

## snapshot.rs — 采样与快照（原 `env_perception.rs`，PR-0 原样搬入）

**职责**：采集瞬时事实 + 隐私遮蔽 + 稳定去重 + 规则引擎；PR-2 起**调度改为事件驱动**（采集逻辑未变）。

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `EnvSnapshotCache` / `snapshot/screen_state.rs::SnapshotState` | 快照与 L2 授权代次、HWND+PID 身份、单调采样时间、摘要票据同锁；`view` 独立且不嵌套锁；元数据只在内存中 | `lib.rs` manage | `world_state::build_environment_block`、`anima::spontaneous` |
| `spawn_sampler(&self, app)` | 启动事件泵 + worker 线程（`env-sampler`）。**调用点唯一**（`initialize_backend`，`lib.rs:1195`） | `lib.rs:1195` | worker 循环 |
| worker 循环 | `loop { wait_for_wake → 检查 running → 读配置 → 收敛钩子态 → 采 L0/L1 → store_sample → 规则引擎 → L2 摘要 → 算下次等待 }` | `wait_for_wake` | `dispatch_hit` |
| `stop(&self)` | 停机：翻 `running` + `pump_ctrl.request_stop()`（**立即**打断两处阻塞，不等超时——关机路径只有 3s 预算） | `ordered_shutdown`（`lib.rs:150`） | — |
| `wait_for_wake(rx, total, running)` | 可中断等待。**断开态必须分片等待**：泵退出后 `recv_timeout` 立即返回 `Disconnected`，裸循环会变成忙轮询（需求 §18 明令禁止） | worker 循环 | — |
| `next_wake_timeout(cfg, snap, last_summary_at)` | 自适应越线调度：取「空闲上升沿 / 专注上升沿 / 截图地板 / 60s 心跳」最小 | worker 循环 | — |
| `store_sample` / `store_sample_at` / `merge_screen_summary` / `stable_eq` | 同锁检查授权代次、上下文与 TTL 后继承/回写；TTL 按实际写入时间检查，采样途中失效或样本自身过期不得恢复授权；仍仅广播稳定字段变化 | worker / L2 任务 | `EVENT_ENV_CHANGED` |
| `snapshot_with_context` / `current_screen_context` | 读摘要时锁外复查真实 HWND+PID、锁内按克隆时的票据校验；不依赖泵事件（泵会跳过本进程窗口），不把新窗口的身份套到旧摘要上；无摘要时不查询 OS | `EnvSnapshotCache::snapshot` | 对话环境注入 / 缓存失效 |
| `listen_screen_config` / `take_wake_flags` / `invalidate_screen` | `perception`、`perception.*` 与全配置重置 `*` 事件立即换代；切窗、标题、销毁、会话、电源等泵事件换代（原因位保留给活动层）；清摘要并通知在飞任务取消，worker 退出注销监听 | 配置事件 / 现有事件泵 / stop | 快照失效、L2 future 取消（含 provider 重试等待） |
| `read_config(app) -> PerceptionConfig` | **`perception.*` 的唯一读取处**（单一真相源）；ConfigManager 不可用 = 全关（fail-closed） | worker 循环 | 下游全部经 `PerceptionConfig` 快照消费 |
| `apply_privacy` | `title_mode` 两态（`app_only` 默认）+ blocklist 遮蔽；app 小写化提到循环外 | L1 采集 | 快照 |
| `ProactiveEngine`（`evaluate`/`gate`/`reset`） | 6 条规则：`late_night_work`（勿扰例外）/`screen_unlock`/`away_return`/`focus_streak`/`battery_unplug`/`app_distraction`；上升沿 + 冷却 + 日限频 | worker 循环 | `dispatch_hit` |
| `dispatch_hit` | 规则命中三产出：轻气泡（→`delivery::show_rule_notice`：规范情绪 + 180s 跨通道冷却）/ 观察回合（→`RuntimeState::submit_perception`）/ 心境扰动（`mood.perturb`）。命中已入关怀 LLM 队列时（`score_and_submit` 返回 true），调用前由 `suppress_notice_if_queued` 抓掉 `float_notice`（心境与观察保留），不对同一事件双弹 | `evaluate` | 见左 |
| `ui_cooldown.rs`（`UiCooldown` / `show_float_cooled`） | 主动屏幕弹窗的**全局最小冷却** `PROACTIVE_UI_COOLDOWN_SECS=180`：`dispatch_hit` 的轻气泡与 `deliver_channels` 的 Float/Bubble 共用一个名额；先原子占位后弹窗、没真弹出则回滚；状态挂 `AppHandle` managed state；不管 Act/Tts、记忆、延迟入池与用户主动 `FloatWindow` 工具 | `delivery` | `show_float` |
| `snapshot/screen_summary.rs::{spawn_screen_summary, screen_summary_authorized, capture_screen_png, settle_then_recheck}` / `snapshot.rs::run_screen_summary` | 携来源票据：实时核验 → **settle 防抖 1.5s（可被切窗/撤权取消）** → **内存截取前台窗口所在显示器（`vision::capture_monitor_rgba_for_hwnd`，不落盘）+ 64 位 dHash** → 再核验 → **画面静止且缓存摘要未过期则整条跳过** → 内存 PNG 编码 → admit → 出站前核验 → VLM → 再核验 → 带票据+指纹回写；总/屏幕开关、敏感、锁屏与全部硬阻塞均须通过；OS 慢查询末尾再次核对身份 | worker 循环 | 快照 |
| `snapshot/screen_diff.rs`（`ScreenFingerprint` / `should_skip_static_shot` / `SCREEN_SETTLE`） | 9×8 灰度网格 dHash（相邻格亮度比较，每格 ≤32×32 采样点，零新依赖）+ 均亮度（补 dHash 对纯色盲：黑屏/白屏 hash 同为 0）；`SnapshotState.last_shot` = 上次**摘要成功回写**时的（上下文, 指纹），与摘要同生同灭（`clear_summary` 一并清）。静止 = 同 `(hwnd,pid)` ∧ 代次一致 ∧ 缓存里有同上下文**未过期**摘要 ∧ 汉明距离 ≤4 ∧ 均亮度差 ≤8；判定只读，**不续期 300s TTL**，也不更新基准指纹（防小漂移累积） | `capture_screen_png` | 跳过 / 继续 VLM |
| `while_screen_authorized` / `ScreenSummaryFlightGuard` | 整个异步流水线每次 poll 前复核授权（含 provider 内部退避后的重试），并监听换代通知/TTL；失效 drop future，RAII 释放在飞标记与已 admit 的图片引用 | `spawn_screen_summary` | `run_screen_summary` / provider / 引用清理 |

**L2 新鲜度与边界**：摘要 TTL 为自来源采样起 **300s**（单调时间），继承和迟到回写不续期；较长采样间隔可出现无摘要空窗。身份使用 HWND+PID，不使用隐藏/截断标题；事件代次覆盖已观测的 A→B→A、锁→解锁与关→开。L1 关闭但 L2 开启时仍只在本地以原始应用名/标题核验 blocklist，不保存/出站原文；窗口身份、标题或锁屏状态未知则拒绝 L2。门禁拒绝/已有任务不触发摘要到期的 1s 重采样。未改配置默认值、权限或持久化；复用现有硬阻塞检测（会议检测仍有其 2s 缓存）。这不是视觉帧稳定算法：未被事件泵观测的瞬时切走又切回仍无法证明；同步 GDI/PNG 段不能被 future 取消抢占，结束后先复核再 admit；无法撤回已发送请求，也不能保证一次 poll 内 OS 查询与截图/发送原子化。沿用主屏截图，不宣称只捕获前台窗口或已覆盖副屏/其他可见窗口的隐私。

**内聚子文件**（均仅服务 snapshot，不新增跨模块契约）：`snapshot/screen_state.rs` 承担票据/缓存/失效；`snapshot/screen_summary.rs` 承担实时门禁/异步取消与每次 poll 核验；既有截图、admit、journal 与引用清理保留在 `snapshot.rs`（保持按文件登记的 I/O 审计路径）；`snapshot/screen_tests.rs` 承担确定性回归（注入时钟/窗口身份、mock 配置事件、受控 Pending future，无真实配置写入或外部 provider）。函数关系：`snapshot.rs worker → screen_state::store_sample → screen_summary::spawn_screen_summary → while_screen_authorized → run_screen_summary → screen_state::merge_screen_summary`。原文件 **3550 行**，尺寸基线已同步下调，子文件各 ≤800 行。测试覆盖同窗继承、HWND/PID 变化与读缓存并发换窗、关后再开、采样途中撤权、锁屏/敏感/全部 blocked、TTL（读/继承/慢采样/迟到响应）、异步恢复前复核、通知早到、stop 与在飞标记释放；Windows 上 `cargo test -p yeli-core --no-default-features --lib -- --test-threads=1` 完整回归 2126 通过、0 失败、25 忽略，含此处 17 项 L2 测试；逆序时钟夹具使用 1s 差值以避免低于 Windows Instant 精度。

### 调度：为什么不是"缩短轮询周期"

固定轮询的延迟下限 = 周期，而周期受 CPU 预算约束——想快就得烧 CPU，二者不可兼得。事件化把延迟与 CPU 解耦：常态下线程**阻塞**在等待（近零占用），变化时由内核唤醒（<100ms）。

**`HEARTBEAT_WORKER` 为什么是 60 而不是更长**：它同时是「心跳上限」与「**返回可被撞见**的周期上限」。`away_return` 要求 `idle < 60s`，而"用户回到电脑前"这件事**没有任何事件**（不装全局键鼠钩子，见隐私否决）——只能靠采样撞见。探测周期 ≤ 60s 时，离开期间每次探测都落在返回后 0~60s 内，`idle < 60` 必然成立。

## win_events.rs — 事件泵（PR-2）

**只做搬运**：置位 → 唤醒 → 退出，绝不采集。

| 函数/类型 | 作用 |
|-----------|------|
| `spawn(running, ctrl) -> (EventPump, Receiver<u8>)` | 启动泵线程；返回唤醒接收端（容量 1：丢重复唤醒，但原因位在原子里不丢） |
| `PumpControl` | 共享控制块（`thread_id` / `hooks_wanted` / `flags`），全无锁原子。worker 用它声明期望钩子态与取原因位；`stop()` 用它立即唤醒泵 |
| `flags`（8 位） | `FOREGROUND`/`NAME`/`DESTROY`/`MINIMIZE`/`SESSION`/`POWER`/`SUSPEND`/`HEARTBEAT`。位比"最后一次原因"更有用：一批事件里同时切窗与解锁时两者都要能看见 |
| `win_event_proc`（回调） | ★ **只做三件事**：`fetch_or` 置位、`NAME` 1s 合并、`PostThreadMessageW` 唤醒 |
| `pump_thread` | 建队列 → message-only 窗口 → 发布 tid → 循环{ 收敛钩子态 → 清 pending → 排空消息 → 转交原因位 → `MsgWaitForMultipleObjectsEx` 等待 } |
| `Sources` | 钩子 + 会话通知 + 电源通知的集合；`degraded()` = 一个都没装上 → 心跳缩到 30s |

**★ 回调里绝不采样/分配/加锁/写盘/日志**：WinEvent 回调执行时间过长会被系统**静默卸载**（`UnhookWinEvent` 生效、此后收不到任何事件），而这件事**没有任何报错**——系统从此失明直到重启。故回调只做原子操作 + 一次内核投递。

**三重防线**（防"事件源失效导致失明"——事件驱动系统特有的失效模式）：
1. 回调零逻辑（快 → 不会被卸载）
2. 60s 心跳兜底（钩子/通知全失效也只是"最迟 60s 发现"，不是失明）
3. 全部事件源注册失败 → 心跳缩到 **30s**（退化为纯定时采样，粒度不差于改造前）

**工程要点**（改动时勿踩）：
- `WINEVENT_SKIPOWNPROCESS` **必须开**——本应用自己有 8+ 个窗口，不开会让自身窗口的标题变化/显隐/销毁统统触发感知唤醒（自激噪声）。
- 钩子用**窄区间**（4 个具体事件），不用 `0..EVENT_MAX` 全区间。
- 回调只看 `id_object == OBJID_WINDOW && id_child == 0`——`EVENT_OBJECT_*` 会为菜单/控件/光标等一切无障碍对象触发（每秒上千次）。
- `EVENT_OBJECT_NAMECHANGE` 1s 合并——浏览器/播放器每秒都在改标题。
- 用 `HWND_MESSAGE`（message-only 窗口：不显示、不进 Z 序、不进任务栏，只为一个消息队列而存在）+ **自写窗口类 `YeliPerceptionPump` 与 `pump_wndproc`**。**不要图省事换成内置 `"STATIC"` 类**：会话/电源通知是否经消息队列投递并无保证，若走 `SendMessage` 就会直接派发到窗口过程、不进队列，内置类只做默认处理 → **注册成功却永远收不到且无报错**。自写过程让两种投递方式收敛到同一处置点。
- 消息循环里 `WM_PUMP_STOP`（线程级控制消息，`hwnd` 为 null，`DispatchMessageW` 对它是 no-op）单独处理，其余**一律派发**；通知类消息的唯一处置点在 `pump_wndproc`。
- `MsgWaitForMultipleObjectsEx` 以 `nCount = 0` 调用 + `QS_ALLINPUT`：返回值 0 即「队列有消息」。这样**不需要 `CreateEventW` 造 HANDLE**，也就避开了跨线程共享裸指针（`HANDLE` 在 windows-sys 里是 `*mut c_void`，不是 Send/Sync）。
- 「清 `wake_pending`」必须在**消费消息之前**，否则"清空后到来"的事件会被拖到下一个心跳。
- 回调无法携带用户数据（`WINEVENTPROC` 无 lParam），故用**进程级静态量**作信箱；泵线程每轮把信箱里的位 OR 进 `PumpControl.flags` 再交给 worker。

## scores.rs — 本地事件价值评分（PR-6）

纯本地、纯函数、零 LLM、零 Win32、零 I/O、零全局状态。

```
CareScore = ( Π xᵢ^{wᵢ} ) × (1 − 0.8·Satiety)      Σwᵢ = 1，xᵢ ∈ [ε, 1]，ε = 0.05
w_I = 0.30  w_N = 0.15  w_D = 0.20  w_R = 0.15  w_U = 0.20
```

| 函数 | 作用 | 边界语义 |
|------|------|----------|
| `importance(rule, category)` | 规则基权 × 类别调制 | 表外规则 0.40（中性偏低，不猜） |
| `novelty(hit, total)` | 惊奇度 `−log₂p̂ / log₂(100)` | `total==0`（无历史）→ 1.0；`p̂>=1`（天天发生）→ ε |
| `duration(secs)` | 指数饱和 `1 − e^(−t/τ)`，τ=1800s | 10min≈0.28 / 1h≈0.86 / 3h≈0.9975；`t<=0` 与 NaN → ε |
| `user_state_impact(fatigue, night)` | `0.30 + 0.50·fatigue + 0.20·night` | 底线 0.30（不是 0：白天不疲劳≠一律闭嘴） |
| `satiety(delivered, max)` | `min(1, delivered/max)` | `max==0` → **1.0（保守取满）**：读不到额度 ≠ 额度无限 |
| `score(&ScoreInput) -> Scores` | 五维连乘 + 饱和度 | 每维**先 clamp 到 [ε,1] 再加权**（ε 下限防塌陷） |
| `route(care, thresholds)` | 四档：`<0.15` Ignore / `[0.15,0.35)` ShortTerm / `[0.35,0.70)` MemoryCandidate / `>=0.70` CareLlmQueue | 0.70 这档才意味着要花 LLM 的钱 |

**为什么是加权积（WPM）而不是加权和**：WPM 的关键性质是**非补偿**——"新奇度 0.9"不能补偿"时长 0.05"；加权和里能，那是错的（"第一次见到但只持续 3 秒"根本不值得开口）。且乘积在 log 空间即加权和，可用线性方法标定。
**为什么指数饱和而不是线性裁剪**：线性 `min(1, t/T)` 让所有 ≥T 的时长并列满分（3h 与 10h 不可区分），`long_session_end` 的语义被抹平。
**为什么每维都要 ε 下限**：没有下限时任一维取 0 会让连乘积恒为 0，于是「为什么是 0」不可归因。ε 保证 `CareScore > 0` 恒成立，"不值得"由 `route` 分档而非 0 分表达。

⚠️ **f32 精度事实**：`1 − e^(−20)`（10h）≈ 2.06e-9，小于 f32 在 1.0 附近的间距（1.19e-7），故 `duration(10h)` 在 f32 上**恰好等于 1.0**。回归断言因此拆两条：f32 侧断言 `3h < 1.0` 且 `|3h−10h| > 1e-3`（真正防线性裁剪的那条锚），"严格 < 1"在原始精度的私有 `duration_raw(f64)` 上验。

`Scores` 已导出 TS 绑定（`bindings/Scores.ts`，camelCase，`neva: number | null`——NEVA 由决策论层 PR-8 填，故为 `Option`）。

## app_categories.rs — 进程名 → 应用类别表（PR-3）

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `CategoryTable::builtin()` / `load(dir)` | 显式实例（测试与长期持有者用；**真正干活的层**） | — | `lookup` |
| `CategoryTable::lookup(&self, name)` | 纯查询（不触盘）：用户覆盖 → 内置表 → `Other/0.2` | 显式实例 / 单例 | PR-3 检测层、评分层 |
| `lookup` / `init` / `is_game` / `is_media` | 进程级单例（`OnceLock<Mutex<CategoryTable>>`）。**未 init 也能工作**（退回内置表，不 panic） | 上层 | — |
| `normalize_key` | 取路径末段 + 小写，**保留 `.exe`** | — | 查表 |
| `BUILTIN`（150 条） | 内置默认表，唯一真相源；`pub` 以便"某某歧义进程不在表里"这条设计原则可被断言 | — | — |

**置信度**：用户覆盖 0.95 / 内置 0.9 / 表外 0.2。0.2 不是"可能属于别的类别"，而是「**我们不知道**」——消费方据此不做强判定（PR-3 的 `Gaming/Media` 硬否决不会因表外进程触发）。

**只收录可判据支撑的进程名**：歧义进程（`javaw.exe`/`java.exe`/`python.exe`/`node.exe`/`launcher.exe`/`update.exe`/`setup.exe`/`backgroundtaskhost.exe`）一律落 `Other`——同一个 `javaw.exe` 既可能是 Minecraft 也可能是任意 Java 桌面应用，进程名无法分辨。**宁可认不出，也不制造假精度**：类别一旦猜错，下游的类别调制与硬否决都会跟着错且不可归因。这是设计原则，不是待补齐的 TODO。

**接入方式（2026-09-14 修正）**：必须在启动时调 `app_categories::init(&app_data_dir)` —— 否则单例永远只用内置表，**用户的 `app_categories.json` 从不被读取**（此前 `init` 零调用点，"用户可以自己教它认应用"是死代码，且没有任何报错）。已接在 `EnvSnapshotCache::spawn_sampler` 的启动段。
**生效时机**：单例按 `(mtime, 文件长度)` 指纹自动重载 → 用户改完文件**无需重启**。

**缓存策略**：热路径（每次前台变化都查表）不得读盘。指纹 = `(mtime, 文件长度)`——**不能只比 mtime**：Windows 文件时间戳更新粒度约 15.6ms（跟随系统时钟节拍），同一节拍内的两次写入会得到相同 mtime，只比 mtime 会漏掉一次真实修改。
**坏数据逐条忽略**：解析用 `#[serde(untagged)] enum RawOverride { Known(AppCategory), Unknown(IgnoredAny) }`——类别串交给 `AppCategory` 自己的 serde 校验（单一真相源），`IgnoredAny` 宽容吞下非法值。若用 `HashMap<String,String>`，一条坏值会让**整个文件**失败。整文件失败 → 静默退回内置表（类别表是增强不是依赖）。

## blockers.rs — 硬否决检测（PR-3）

| 函数/类型 | 作用 | 上游 | 下游 |
|-----------|------|------|------|
| `detect_with(fg_app, ratio) -> HardState` | 四种判据叠加后的检测结论 | 采样线程 / `detect_live` | `gate::evaluate` 步骤 2 |
| `detect_live()` | 自己取前台信息（无快照的调用方用） | `float_window` | 同上 |
| `HardState` | `blockers` + `os_quiet_time`（QUNS_QUIET_TIME → 并入勿扰窗）+ `not_present`（QUNS_NOT_PRESENT → 与 WTS 锁屏互为独立证据） | — | 消费方 |
| `quns_raw` / `quns_is_fullscreen_like` | `SHQueryUserNotificationState` 及纯映射 | Shell | `detect_with` |
| `fullscreen_blocker(category)` | 全屏**归因**：Gaming / Media / 其余 Fullscreen（不猜） | — | — |
| `meeting_active` / `probe_meeting` / `in_use_from_values` | 会议检测：注册表 ConsentStore 的麦克风/摄像头占用 | 注册表 | `detect_with` |
| `filetime_to_unix` | FILETIME → Unix 秒 | — | `in_use_from_values` |
| `is_immersive(hit)` | 「屏幕被占满」（≠ `is_empty`：会议/演示可能窗口化） | 投递层描述环境 | — |
| `viewer_context(snap, os_not_present)` | 仅供 `NO_VIEWER` 判定的小上下文（快照缺失 → `Unknown`，即**不判定**） | `float_window` | `GateInput` |

**四种判据为什么必须叠加**：QUNS 是 Shell 的权威视图（认 D3D 独占全屏/演示/UWP 全屏），但**对无边框窗口化全屏常不报**；几何判据补上后者但分不清游戏与看片，故用**类别表调制归因**；会议既不全屏也不独占，前两者都看不见，只能靠设备占用。

**真机核对的事实**（不是文档推测）：`ConsentStore` 的值是 **`REG_QWORD`**（FILETIME，非 DWORD/BINARY），占用判据是 `stop == 0 && start > 0`；桌面程序在 `\NonPackaged\` 下（键名是**把反斜杠换成 `#` 的完整路径**），打包应用直接在能力键下。

**两条已知局限（有意接受，方向安全）**：① 只看"设备被占用"，不区分开会/游戏语音/录屏 → 宁可多挡；② 6h 陈旧保护是**必须的**——进程崩溃会让 `stop` 永远为 0，没有它 `Blocker::Meeting` 常驻、关怀被**永久挡死且无任何报错**。

## care.rs — 关怀决策的纯逻辑（PR-8）

| 函数/类型 | 作用 |
|-----------|------|
| `parse_decision(raw) -> Result<CareDecision, CareParseError>` | LLM 输出契约：**宽容外壳**（代码围栏/空白）+ **严格内核**（缺字段/未知枚举/错类型一律 `Err`）。未知枚举**必须报错**——静默降级会让"prompt 被改坏"伪装成"AI 忽然变安静" |
| `CareDecision` | `care_level/memory/interaction/timing/confidence/reason` + 本地填的 `scores/rules_hit/warnings`。**不含窗口句柄/无 UI 能力**（不变量 I-2） |
| `CareWarning` | 交叉校验标记（`interaction=now` 而 `timing≠now` → 降级为 `later` + 警告；反向**合法**） |
| `eci` / `ECI_TABLE` | 打扰成本表（唯一真相源；"每个 `ContextKind` 都有取值"由编译期穷举 match 闸门保证） |
| `eci_effective` | **转移感知成本**（见下） |
| `c_time` / `neva` / `should_interrupt` | `c_time`（1.0 / 深夜 1.6）→ `NEVA = care·c_time − ECA` → 严格大于 λ |
| `decide_timing` | 把 LLM 的时机建议与 NEVA 合成：**NEVA 不足时降级 Now → Later**（听 NEVA 不听 LLM）；`expires_fast` 且不能 Now → `Never`（**不准入池**） |
| `defer_eligibility` / `expires_at` | 延迟准入三条件 + 按 kind 的过期时刻（`LateNight` 用 `chrono::Local` 算次日 12:00，跨月/跨年正确） |

### ★ "关心但不打扰"到底由什么保证（原设计稿此处写错了）

设计稿 §5.2 原文称 *"`Programming` 需要 `CareScore > 1.0` 才可能 Now —— 数学上不可能"*。**在当时的设计下这是错的**，实现阶段被真实评分链验伪。现在由三层共同保证，缺一层都不成立：

1. **`c_time` 只保留深夜一档**（1.0 / 1.6）。初版额外给"长时间投入刚结束"加了 1.8 倍，把门槛从 **1.0** 压到 **0.556**，而长会话结束这条最高权规则的 `care ≈ 0.80` → 会 Now。**`c_time` 是"时间价值"，不该承担"该不该说"的职责。**
2. **白天门槛恒为 1.0**（`λ + ECI(Programming) = 0.10 + 0.90`），`care ≤ 1.0` → 不可能。**穷举证明**（对 `care ∈ [0,1)` 全量断言），不是散文断言。
   ⚠️ f32：`care = 1.0` 时 `1.0 − 0.9f32` 比 `λ` 高 **1 ulp** → 越线。要触发它五维必须全满（10h+ × 深夜 × 初次 × 零投递 × 边界）——**那件事恰恰最该说话**，故不用 ε 补，已用断言钉住。
3. **`eci_effective` 的转移感知**：长会话结束的瞬间当前上下文已变成 `Browsing`（ECI 0.50 → 门槛 0.6），`care 0.80` 会**立刻**越线。故离开高成本上下文后的 **180s 窗口内取 `max(当前, 刚离开的)`**（依据：注意力残留，Leroy 2009），**只在保守方向生效**。

诚实的表述：白天深工作下 `care < 1.0` 恒不可能 Now；刚结束心流的 3 分钟内成本仍按 0.90 计；**深夜门槛 0.625，深夜劝睡照常能说**。

## store.rs — 持久化层（v14 五表 CRUD）

只做 SQL，不做判定：无 Tauri、无 Win32、无 async、不读配置，全部函数吃 `&Connection`，因此可在内存库上完整测试（18 项）。

| 函数/类型 | 作用 |
|-----------|------|
| `day_key(ts)` / `day_bounds(now)` / `now_epoch()` | **本地自然日**口径。不用 UTC 日：对 UTC+8 用户会把凌晨 0–8 点算进前一天，于是"今日预算"每天上午错位重置 |
| `insert_stats_batch` / `list_stats_by_day` / `list_all_stats` / `stats_route_counts` / `purge_stats_before` | 感知统计（单事务批量写；**含被 Ignore 的事件**） |
| `insert_decision` / `list_decisions` / `list_all_decisions` / `mark_decision_consumed` / `purge_decisions_before` | 决策审计 |
| `insert_deferred` / `list_active_deferred` / `consume_deferred` / `purge_expired_deferred` | 延迟素材池（**超额先淘汰最不重要且最旧的**） |
| `insert_candidate` / `list_pending_candidates` / `decide_candidate` / `purge_candidates_before` | 记忆候选池（`decide_candidate` **拒绝非法裁定值**——静默写入会让候选凭空从"未决"里消失） |
| `get_llm_budget` / `bump_llm_budget` / `llm_budget_allows` | 后台 LLM 预算（按 `(scope, day)` 分账，与 dreamer 互不吃账） |
| `novelty_counts` / `novelty_since_day` | 惊奇度所需的近 7 日 `(命中数, 总数)` |
| `delivered_today` | 饱和度分子，**只数 `consumed_at` 非空的**（真的投递过）。把它算成"产生了决策"会让系统"因为说得多而更不想说"，方向就反了 |
| `export_snapshot` / `CareExport` | 备份导出用的一致快照（一次锁内取全） |
| `enqueue_care_event` / `list_pending_care_events` / `delete_care_event` / `bump_care_event_attempts` / `care_queue_len` / `purge_stale_care_events` | **关怀事件队列**（v15 `anima_care_queue`，事务性发件箱）。FIFO；`attempts` 毒丸上限 3；深度上限 200；陈旧上界 24h |
| `purge_old` | 保留期清理（统计 90 天 / 审计 30 天 / 陈旧队列 24h） |

**口径边界**：`delivered_today` 只数**关怀通道**（LLM 决策）的投递；存量 6 条规则的轻气泡有自己的 per-rule 日限，不并入——两套节流各管一段，合并会让"调规则日限"意外改动全局预算的语义。

## llm_gate.rs — 后台 LLM 成本闸（唯一入口）

**全库唯一**允许发起后台 LLM 调用的地方。四道闸依次：状态闸（硬否决 / 无人在场，**纯内存，零 DB 开销**——游戏期事件最密集，省下的是峰值）→ 最小间隔 → 小时预算 → 日预算。

| 要点 | 说明 |
|---|---|
| 与 `gate.rs` 的分工 | `gate` 回答「此刻允不允许产生交互」（护人）；本模块回答「值不值得花一次调用」（省钱）。**顺序不能反**——反了会"花完钱再被拦"，而被拦下的调用照样计费 |
| 日预算持久 | `anima_llm_budget`，scope=`perception_care`。**钱的硬边界** |
| 小时预算**不持久** | 内存滚动窗。取舍显式：逐调用时间戳需要新表新列，而小时窗的价值低于日窗；重启后最多多花 6 次，日窗仍兜底 |
| `max_calls_per_day = 0` | 是**紧急刹车**（不许调用），不是"不限量"。`llm_budget_allows` 对"今日无记录"按 `calls=0` 参与比较——直接放行会让 0 变成不限量，而这个错误只在"设了 0 且今天还没调用过"时显形（最该生效的那一刻失效） |
| `remaining_today` | DB 读失败返回 `None`（读不到），不冒充 0（用完了）——两者在界面上是两句完全不同的话 |

## care_runner.rs — 关怀流水线（唯一通路）

```
worker 投递事件 → 批窗聚合（≤60s / ≤8 条）→ llm_gate → LLM 关怀分析
  → 解析（失败 → 回退本地规则，**不写记忆**）
  → ★ 不变量 I-1：成功返回必写 anima（source="care"）
  → NEVA + TimingEngine → gate → 投递气泡 / 入延迟池
```

| 要点 | 说明 |
|---|---|
| **独立于回合队列**（I-4） | `submit_perception` 的三道丢弃闸是"观察回合"的正确语义（绝不拉起线程），但**关怀决策不能因为"用户没开对话窗"就消失**——恰恰相反，"用户一整天没理我"正是最需要她的时刻 |
| 为什么有批窗 | 一次调用能分析一批事件，成本按次计。没有批窗时"两分钟连切六次应用"会产生六次调用（六份钱、六条记忆、六个可能的气泡） |
| `user_chatting` **投递前实时查** | 不用事件携带的陈旧值：批窗最长 60s，那之后用户很可能已经开口——用旧值会让"对话中禁止独立 UI"在最需要它的时刻失效。查 `RuntimeState::local_session_busy()`（判据是"有运行中的回合"，不是"有会话"：后者在用户关掉聊天窗后仍存在，拿它当"正在聊天"会让关怀永不弹窗——静默失效） |
| 失败路径 | 调用失败 / 解析失败 → **不写记忆**（不用不可靠输出污染）。两者都照样记账（失败的调用同样消耗配额，不记会让"预算用尽"永不触发） |
| 被拦下不丢关怀 | gate 拒绝 → `maybe_defer` 转成"稍后/下次对话"的素材。这是"游戏时不打扰"的另一半：不是删掉，是推到合适的时机 |
| **持久化队列（事务性发件箱）** | 事件**先 INSERT 进 `anima_care_queue`，再用 id 唤醒消费者**（2026-09-14 补齐）。内存通道因此退化为**纯唤醒信号**——它可以丢、可以满、可以断，队列的完整性不受影响；崩溃恢复自动成立（启动时把残留行捞出来处理）；关机路径不再需要"排空队列"。`attempts` 是毒丸保护（3 次即丢弃），反序列化失败的行立即删除（否则每次启动都重试同一份坏数据）。 |
| 判定链可测（2026-09-14 补齐） | `decide_after_llm` 把「LLM 返回之后」的整条链抽成**纯函数**（档位判定 → NEVA → 时机 → 门 → 最终意图），11 条测试端到端覆盖。此前这一段只有零散单测，**没有一条断言把 LLM 输出与最终结果串起来**。 |

## candidates.rs — 记忆候选过滤（不变量 I-1 的落点）

本模块存在的唯一理由：设计稿 §一#9「长期记忆不能变成操作日志」与约束①「每次 LLM 成功唤醒必写 anima」是**一对张力**。处方不是"少写"（那会破坏 I-1），而是**分级写入 + 低档不注入**。所以决定性产物不是 `verdict` 而是 **`injectable`**——它是"记忆"与"操作日志"之间那道闸。

| LLM 档位 | importance | tags | injectable |
|---|---|---|---|
| `long_term` | `max(care_score, 0.6)` | `care`/`long_term`/rule | ✅ |
| `short_term` | `clamp(care_score, 0.2, 0.55)` | `care`/`short_term`/rule | ❌ |
| `none`（痕量） | `clamp(care_score, 0.10, 0.25)` | `care`/`trace`/rule | ❌ |

- **LLM 参与 ⇒ 永不 Drop**（I-1 的直接锚，穷举 3 档 × 9 分数验证）。唯一例外是**空内容**——那不是 I-1 的例外，而是其**前提不成立**（留痕的载体就是内容本身；"被唤醒过"这个事实仍由决策审计承载）。
- `kind` **不参与判定**（透传字段）：给某来源开后门（如"活动结束一定 Keep"）会绕开 `care_score` 这条唯一的本地判据。
- ⚠️ **档位区间在 importance 上有重叠**（trace `[0.10,0.25]` 与 short_term `[0.2,0.55]` 在 `[0.2,0.25]` 重叠——设计稿数字如此）。**判别档位必须读 `tags`，读 importance 会在重叠区判错**。

## delivery.rs — 关怀多通道投递（2026-10-14 新）

| 函数/类型 | 作用 |
|---|---|
| `CareChannel{Float,Bubble,Act,Tts}` / `parse_channels` | 通道枚举；白名单解析（未知项丢弃、去重保序、空集回落 `DEFAULT_CHANNELS=[Bubble]`） |
| `route_channels(channels, &GateInput)` | 每个通道各过一次 `gate::evaluate`，只返回放行的通道——**唯一放行判定点** |
| `deliver_channels` | 只对 `route_channels` 的返回值动手：Float/Bubble → `show_float_tool_best_effort`（conversation/notice）；Act → emit `agent://body-act` `{kind:"emotion",emotion:<统一情绪>}`；Tts → 先 `speak::tts_enabled()`，开启才 emit `{kind:"speak",text}`（≤300 字）。返回**实际投递**的通道 |
| `deliver` | 读 `perception.care.channels`（`unwrap_or_else(\|\| vec!["bubble"])`，与前端 `?? ['bubble']` 由 `config-keys.test.mjs` C3 逐字对撞） |
| `live_gate_input` | 为无事件上下文的调用方（`spontaneous.rs`）现取 blockers/快照组 `GateInput` |

要点：**一轮扇出只有一个关怀情绪**（2026-12-08 Step 1 起）——`deliver` / `deliver_channels` 接 `emotion: Option<&str>`，入口处经 `resolve_care_emotion`（`live2d_act::normalize_emotion` 归一，缺省/不认识回落 `DEFAULT_CARE_EMOTION = "happy"`）解析**一次**，Float/Bubble 的 show_float `emotion` 参数与 Act 的 body-act 载荷用同一个 canonical 值（此前 Act 固定 `sad`、浮窗固定 `happy`，会出现「Live2D 悲伤 + 表情包开心」的分裂）。语境情绪由调用方给：`care_runner::care_emotion_for_rule`（`late_night` → `sleepy`，其余 `None` → happy）、`anima/spontaneous.rs` 传 `None`。默认情绪必须是 canonical（`default_care_emotion_is_canonical_and_resolution_falls_back`），一致性由 `act_and_float_fan_out_with_one_identical_canonical_emotion` 锁住；Act/Tts 与 `live2d_act`/`speak` 工具同事件同 `BodyActPayload`，前端 `useBodyAct` 仅 hub 窗口朗读；Act/Tts 不走 `float_window` 的 5s/3 次限流，节流只来自门的冷却/日限。

## commands.rs — IPC 只读视图

`anima_deferred_care_list` / `anima_care_decisions(limit)` / `anima_perception_stats(day)` 三个独立命令，供设置页的「感知关怀」面板消费。决策审计**不下发 `scores_json`**（那是标定脚本的数据，前端审计视图不需要）。

## 已落地 / 待落地

| 状态 | 内容 |
|------|------|
| ✅ PR-0 | `env_perception.rs` → `perception/snapshot.rs` 纯搬运（原 `session_loop::env_perception` 兼容别名已于 2026-12-08 删除，所有调用方直接引用 `session_loop::perception::snapshot::`） |
| ✅ PR-1 | `types.rs` 词汇表 + `gate.rs` 唯一出口（HARD_BLOCK / NO_VIEWER / fail-closed / 九步裁决） |
| ✅ PR-2 | `win_events.rs` 事件泵 + `snapshot` 改被唤醒 + 自适应越线调度 + 60s 心跳兜底 |
| ✅ PR-3 | `app_categories.rs` 类别表 + `blockers.rs` 硬否决检测（QUNS / 几何 / 类别调制 / ConsentStore 会议）+ **`float_window` 判定收敛为过门** |
| ✅ PR-4/5 | `activity.rs`：ActivitySession 五态 + `end_reason` + `ContextState` 11 态（优先级槽位 + 去抖） |
| ✅ PR-6（部分） | `scores.rs` 评分数学（**尚未接线进主流程**） |
| ✅ PR-8（纯逻辑） | `care.rs`：LLM 契约 + NEVA + `eci_effective` + TimingEngine + 延迟准入（**LLM 调用与 CareScheduler 待落地**） |
| ✅ 迁移 v14 | 五张表落地 + `clear_all` 覆盖（隐私锚）+ 版本号断言改为引用 `CURRENT_VERSION` |
| ✅ PR-6 | 评分接线 + shadow stats 落 `anima_perception_stats`（**含被 Ignore 的事件**） |
| ✅ PR-7 | `llm_gate.rs` 单入口 + `anima_llm_budget` + 批窗（在 `care_runner` 内） |
| ✅ PR-8 | `care_runner.rs`：LLM 调用 + 批窗调度（独立于回合队列）+ 不变量 I-1 落库 |
| ✅ PR-9 | 延迟素材池（`store::*_deferred`）+ 三处消费（gate 拒绝转池 / 注入 `<environment>` / 注入即消费） |
| ✅ PR-10 | `candidates.rs` + `immune::memory_injectable` **真正接上注入过滤** + `anima_remember(+source)` |
| ✅ PR-11 | `world_state` 注入：当前语境 + 最近 3 条活动 + 延迟素材（进 **`<environment>`**，不是 `<world>`——见下） |
| ✅ PR-13 | 迁移 v14 + `clear_all` 覆盖 + 备份导出伴生文件 `.care.jsonl` |
| ✅ PR-14 | `scripts/calibrate-care-weights.mjs`（9 条契约测试）+ 验收手册 `docs/superpowers/specs/2026-09-14-perception-care-acceptance.md` |
| ✅ 收尾 | 编排判定链抽为 `decide_after_llm` 并补 11 条端到端测试；关怀队列改**持久化**（迁移 v15 `anima_care_queue`） |
| ⏳ 真机验收 | 投递到达 / 六个硬否决场景 / 24h 资源占用 / 7 日 I-5 占比——见验收手册 §7 |

### 为什么活动语义进 `<environment>` 而不是 `<world>`

设计稿 §十一 写的是"`world_state` 扩 `recent_activity`"，实现落在 `<environment>` 块。理由不是偏好而是**安全边界**：`<world>` 块在 **IM 路径也会注入**，而活动历史（在用哪个应用、用了多久）属于**桌面信息**——放进 `<world>` 会让远程渠道（QQ/微信）拿到桌面活动，那是隐私回归。`<environment>` 块本来就只在本地回合注入（文件头写明"IM 路径不注入"），活动信息归它天然正确。

## 修改记录

| 日期 | 变更 |
|------|------|
| 2026-12-08 | **感知重构 Step 4：L2 屏幕视觉改造**。① `vision.rs`：GDI `BitBlt` 抽成 `capture_rect_rgba(left,top,w,h)`（虚拟桌面坐标，副屏可为负；宽高必须为正且 ≤64M 像素），新增 `capture_monitor_rgba_for_hwnd(hwnd)`（`MonitorFromWindow(NEAREST)` + `GetMonitorInfoW.rcMonitor`；`hwnd==0`/查询失败回退主屏；非 Windows 明确 Err），`encode_png` 放开 `pub(crate)`；`vision` 工具 `action=screenshot` 行为不变（仍截主屏，内部复用）；删除仅 L2 使用的 `execute_screenshot_tool`。② L2 流水线（`screen_summary.rs::capture_screen_png`）：settle 防抖 `SCREEN_SETTLE=1500ms`（在 `while_screen_authorized` 内，期间再切窗/撤权/停机立即取消，等满后再复核授权）→ 内存截屏 + dHash（blocking 线程）→ 静止跳过（`screen_diff.rs`，规则见上表）→ 内存 PNG 编码 → admit。**不再落 `%TEMP%`**（`sweep_stale_shots` 仅留作清理旧版本崩溃残留）。`SnapshotState` 新增 `last_shot`；`merge_screen_summary_fp_at` 随摘要回写落指纹，`run_screen_summary` 返回 `L2Summary{text, shot}`。③ 测试：`screen_diff_tests.rs`（dHash 同图/微调/明显不同/纯色明暗、静止跳过命中、不同窗口不复用、TTL 不续期、失效同灭、被拒回写不落指纹、settle 等满/撤权取消/停机取消）+ `vision.rs` 参数校验与显示器矩形用例。已知取舍：默认 `interval_secs=300` 与摘要 TTL 300s 相同，下一轮到点时旧摘要恰已过期，静止跳过**仅在配置间隔 <300s（下限 60s）时生效**；不放宽 TTL 是刻意的（旧画面不得被当作当前事实）。 |
| 2026-12-08 | **感知重构 Step 3：校准 `focus_streak` 评分 + 跨通道防连击**。① `scores.rs`：`focus_streak` 基权 0.60 → **0.75**（仍 < `late_night 0.80` < `long_session_end 0.85`）；新增 `RULE_HIT_RELEVANCE = SessionBoundary`，所有规则命中一律按边沿事件喂关联度（原 `focus_streak` 特判 `SteadySameContext=0.3`，在 `r=0.15` 指数下压掉约 17%，叠加白天 `U=0.30` 后连深夜上界都只有 ≈0.68）。校准读数（Programming/Working、首次、N=1）：深夜 45min ≈ 0.759 / 60min ≈ 0.776 → `CareLlmQueue`；**白天 45min ≈ 0.686 仍落 `MemoryCandidate`**（≈60min 才勉强越线 0.7003，而 `focus_streak` 只在跨越 45min 的上升沿触发）；Media/Other/Browsing/Communicating 深夜 ≤0.70；10/20min、已投递 ≥1/8 次均 <0.70；命中率 5% 仍进档、20% 压回（新奇度门）；`Weights::sum()==1`、`EPS=0.05` 不变。测试 `scores_calibration_tests.rs`（7 例）+ `companion_smoke_body` 的 ② 改断言深夜 `CareLlmQueue`/白天 `MemoryCandidate`。② 防双弹：`score_and_submit` 返回 `bool`（路由 `CareLlmQueue` ∧ care 开 ∧ `submit` 落库成功）；worker 对入队命中经 `suppress_notice_if_queued` 去掉 `float_notice`（`mood`/`observation_template` 保留）。③ 新 `ui_cooldown.rs`：`PROACTIVE_UI_COOLDOWN_SECS=180` 的跨通道最小冷却，`dispatch_hit` 与 `deliver_channels` 的 Float/Bubble 共用（占位→弹窗→失败回滚，时钟回拨按已过期）；`dispatch_hit` 弹窗改走 `delivery::show_rule_notice`，补规范情绪（`care_emotion_for_rule` → `resolve_care_emotion`，`late_night` → sleepy，其余 happy）。④ 测试：`ui_cooldown` 3 例、`delivery` 2 例（情绪参数 / 跨通道冷却三段）、`snapshot/care_dedupe_tests.rs` 3 例（入队返回值 / 抑制 / 端到端）。已知取舍：已入队的命中若被关怀链判为不说（NEVA 延迟/门拒/预算），用户看不到轻气泡（此前会弹）；`late_night` 规则命中时长恒 0（`D=ε`），评分上界 ≈0.45，本批未动，仍进不了 LLM 档。 |
| 2026-12-08 | **感知重构 Step 2：批窗提前唤醒 + 延迟素材软消费**。① 新 `care_window.rs`：`wait_batch_window` 取代 `run_loop` 里的死等 `sleep(batch_window_secs)`，`select!` 监听批窗到点 / `rx.recv()` / 每 1s 一次的 `anima_running` 检查；返回 `WindowEnd{Elapsed,Urgent,Full,Shutdown,Closed}`——强时效规则（`is_urgent_rule`：`long_session_end`/`away_return`/`screen_unlock`，与 `expires_fast_rule` 是两个不相交的维度）、队列待处理条数达 `CARE_BATCH_MAX_EVENTS` 即提前结束，通道关闭/停机立即退出循环（未处理的行留在持久化队列，下次启动捡起）。`CareHandle::submit` 的唤醒载荷由事件 id 改为**规则名**（不再读库就能判强时效）。② 新 `deferred_inject.rs`：延迟素材**软消费**——`EnvSnapshotCache` 新增内存状态（id → `(注入次数, 上次注入时刻)`），`view_for_injection(now)` 返回已按重注冷却（`DEFERRED_REINJECT_COOLDOWN_SECS=120`）过滤的视图（`build_environment_block` 与 `injected_deferred_ids` 读同一份，条数一致的不变量由结构保证），`commit_deferred_injection` 记数，第 1 次不动库，达到 `DEFERRED_MAX_INJECTIONS=2` 才 `consume_deferred` 核销；核销后计数保留为墓碑直到素材离开视图（防不超过 60s 的视图陈旧窗里被当新素材再注入），核销失败退回「上限−1」下次重试；`world_state::build_environment_block` 接线，不改表结构。③ 测试：`care_window` 的确定性异步用例（暂停时钟：等满窗 / 强时效提前（首事件与窗中）/ 满队列 / 通道关闭 / 停机标志）、`deferred_inject` 用例（第 1 次不核销 / 120s 冷却内不重注 / 过冷却第 2 次核销 / 渲染与标记条数一致 / 回收 / 失败重试 / 时钟回拨）。 |
| 2026-12-08 | **感知重构 Step 1：统一投递情绪 + 删 `env_perception` 别名**。① `delivery.rs`：删 `ACT_EMOTION="sad"` 与 `CARE_FLOAT_EMOTION="happy"` 两个分裂的硬编码，改为 `DEFAULT_CARE_EMOTION="happy"` + `resolve_care_emotion`（`normalize_emotion` 归一、缺省/不认识回落）；`deliver`/`deliver_channels` 增 `emotion: Option<&str>`，扇出入口解析一次，Float/Bubble 与 Act 用同一个 canonical 值。② `care_runner.rs`：新增 `care_emotion_for_rule`（`late_night` → `sleepy`，其余 `None`），`deliver_care` 按批内最后一条事件的规则传情绪；`anima/spontaneous.rs` 传 `None`。③ 删除 `session_loop/mod.rs` 的 `pub use perception::snapshot as env_perception` 及过期注释，`world_state.rs`/`delivery.rs`/`spontaneous.rs`/`skill_evolution/auto.rs`/壳层 `lib.rs` 全部直接引用 `session_loop::perception::snapshot::`，不留垫片。④ 测试：`act_and_float_fan_out_with_one_identical_canonical_emotion`（Float/Bubble × 缺省/canonical/别名/非法，Act 与浮窗配图情绪逐字一致）、`default_care_emotion_is_canonical_and_resolution_falls_back`、`test_care_emotion_for_rule`，`companion_smoke` 的 act 情绪由 `sad` 改 `happy` 并校验浮窗配图同情绪。 |
| 2026-11-11 | L2 授权与新鲜度：HWND+PID、事件代次和 300s TTL 绑定来源票据；配置（含全量重置）、窗口、锁屏等事件失效旧任务；截图后/admit 前、出站与每次异步恢复前、回写及缓存读取均复核相应边界。缓存、授权流水线、确定性测试拆至 `snapshot/{screen_state,screen_summary,screen_tests}.rs`；原文件尺寸登记下调 3576→3550，事件载荷、I/O 与尺寸检查通过。未修改授权默认值或真实配置；真实桌面与 provider 验收仍需单独进行。 |
| 2026-10-14 | **`perception.foreground_window.enabled` 默认改开（陪伴落地批三，用户决策）+ 触发链路端到端冒烟**。① `snapshot.rs::read_config` 的 `fg_enabled`：键缺失 → **true**（原 false），显式 false 原样尊重，`ConfigManager` 不可用仍 fail-closed；前端 `SettingsView.vue` 的 ref 初值与 `?? true` 兜底同步（行内等长替换，棘轮基线不动），「感知前台应用」文案改「默认开启：只读你在用的应用名，**不读窗口标题**」。**隐私打码在默认路径上仍成立**（`companion_smoke` 三条证据）：标题读取整段仍在 `if cfg.fg_enabled` 门内（源码锚）、`title_mode` 默认 `AppOnly` ⇒ `apply_privacy` 返回标题 None、切「应用名+标题」后黑名单命中仍遮蔽；关掉 fg 则连进程名都不读。② 为让冒烟读真配置，`PerceptionConfig` 的 `activity_min_session_secs / activity_min_switch_secs / activity_idle_pause_secs` 升 `pub(crate)`（行内）。③ 新增端到端冒烟 `smoke_mock_default_config_care_triggers_reach_their_delivery_paths`（默认值、什么都不写）：真 `ActivityTracker`（阈值 = worker 的 `activity_config` 同源）里同一应用 ≥1h 后切走 → `Finished`（再过 worker 两条筛选：时长 ≥3600s ∧ 结束原因 ≠ Idle）→ 真 `score_rule_hit` 进 `CareLlmQueue` → 真关怀链 → 弹出；`focus_streak` 真 `ProactiveEngine` 命中 → 其投递载荷 `float_notice` 经真 `show_float_tool_best_effort` 弹出（**实测**：默认权重下它 care≈0.62 够不到 0.70，不进关怀 LLM 链，且因 `Relevance::SteadySameContext=0.3` 连上限都 <0.70）。④ 同一条长会话事件在深工作现场（ECA=0.90）经 `decide_after_llm` 被降级为延迟素材（设计行为，纯函数断言）。⑤ **拆文件**：冒烟撑到 881 行 ⇒ 撞 file-size 门禁，基建留 `companion_smoke.rs`（553 行）、身体工具与触发链路搬到新文件 `companion_smoke_body.rs`（358 行）。 |
| 2026-10-14 | **感知总开关 / 主动观察 / 自发想念默认改开 + 浮窗·气泡二选一（陪伴落地批二）**。① `perception.enabled`（`snapshot.rs::read_config`）、`perception.proactive.enabled`（同处 + `care_runner::read_proactive_enabled`）、`spontaneous.enabled`（`spontaneous.rs::read_config`）：键缺失 → **true**，显式 false 原样尊重，`ConfigManager` 不可用仍全 fail-closed 为 false；前端 `SettingsView.vue` 的 ref 初值与 `?? true` 兜底同步（行数不变，棘轮基线不动），文案标明默认开启与一键关闭。**仍默认关**：`perception.foreground_window.enabled`（前台应用名）、`perception.screen.enabled`、`tts.enabled`。② **隐私打码在默认路径上仍生效**：`fg_enabled` 默认 false ⇒ worker 里 `fg_app` 恒 None（`let fg_app = if cfg.fg_enabled {…} else {None}`，由 `companion_smoke` 的源码锚钉住）；开了前台应用后 `title_mode` 默认 `app_only` ⇒ `apply_privacy` 标题 None；选「应用名+标题」时黑名单（进程名/标题关键词，读取时小写归一）命中 ⇒ 遮蔽 + sensitive。③ `snapshot.rs::read_config` 的 `try_state` 改 `ConfigManager<R>`（此前 mock 下恒 None），`PerceptionConfig`/`read_config`/`apply_privacy`、`SpontConfig`/`read_config` 升 `pub(crate)` 供冒烟读取（行数不变）。④ **浮窗与轻气泡二选一**：`delivery::parse_channels` 同时含 float 与 bubble 只保留先出现的并 `tracing::warn!`；设置页「表达方式」选一个自动取消另一个（至少保留一个），读取存量时同规则归一；`show_float_tool_best_effort` 改返回 `bool`（`shown` 才 true），`deliver_channels` 据此只把**真正弹出**的 float/bubble 计入已送达（此前被门/5s·3 次限流拦下的仍被计入）。回归：`delivery::parse_float_and_bubble_are_mutually_exclusive_first_wins`、`companion_smoke::smoke_mock_delivery_counts_only_actually_shown_float` 与 `perception_and_spontaneous_defaults_on_privacy_masking_holds_on_default_path`（变异：去掉 `continue` / 去掉 `fg_enabled` 门均转红）、`PerceptionCareSettings.test.ts` 二选一用例。 |
| 2026-10-14 | **`perception.care.enabled` 默认改开 + 关怀链 mock-app 冒烟（陪伴落地批）**：用户决策「auto = 授权自主执行」。① `care_runner::care_enabled`：键缺失 → **true**（原 false），用户显式存过的值（含 false）原样尊重，`ConfigManager` 不可用仍 fail-closed 为 false；前端 `PerceptionCareSettings.vue` 的兜底与初值同步为 true（`config-keys` C3 对撞）。**生产者仍在 `perception.enabled ∧ perception.proactive.enabled` 之内（二者仍默认关）**，故默认开只在用户开了主动观察后才有可见效果。② `care_runner` 5 处 `try_state::<ConfigManager>()` 与 `LlmGateConfig::from_config` 改为 `ConfigManager<R>`（生产 R=Wry 行为不变）——此前这些读点在 MockRuntime 下恒 None，care 链无法在 mock-app 里被真实驱动。③ 新增 `companion_smoke.rs`（`#[cfg(test)]`，**mock-app 冒烟，非视觉验收**）：合成 `CareEvent`（真实 `score_rule_hit` 评分 + 真实持久化队列 `submit`）→ 真实 `care_runner::spawn`/`run_loop`（打到本机假 LLM）→ `decide_after_llm`/`gate::evaluate` → `delivery` 四通道；放行 → float/act/tts 各按 `BodyActPayload` 契约下发（act = `sad`，tts = `kind=speak`），拦下（全屏 / 免打扰）→ 零事件，显式关 → 零出站；另钉 `live2d_act`/`speak`/`send_sticker` 经 `execute_builtin_tool` 的前端事件。**已知现状（用例钉住）**：float 与 bubble 同选时共享 `show_float` 的 5s 水位，只出现一个，`deliver_channels` 仍把 bubble 计为已投递。真机步骤见 `docs/冒烟清单_陪伴与身体.md`。 |
| 2026-10-14 | **关怀多通道投递 `perception/delivery.rs`（新）**：`CareChannel{Float,Bubble,Act,Tts}`，配置键 `perception.care.channels`（字符串数组，白名单解析、去重保序、空集回落 `[bubble]` = 改造前行为）；`route_channels` 每通道各过一次 `gate::evaluate`（唯一放行点），`deliver_channels` 只对放行通道动手；`care_runner::deliver_bubble` → `deliver_care` → `delivery::deliver`，`CareOutcome` 增 `gate_input`；`spontaneous.rs` 的 Float 路由改走 `delivery::deliver(live_gate_input(..))`。**集成修正**：① Act 通道情绪由非 canonical 的 `worried` 改为 `sad`（`act_emotion_is_canonical` 钉死与 `emotion.ts` 同源）；② Act/Tts 事件与 `live2d_act`/`speak` 共用 `agent://body-act` + `BodyActPayload{kind,…}`（此前 `{action,…}` 形状前端不认），Tts 走 `kind=speak`（前端仅 hub 窗口朗读）并受 `speak::tts_enabled` 约束、文本按 300 字截断，原无人消费的 `agent://care-speak` 删除；③ 通道键以 `vec!["bubble"]` 默认注册进契约脚本（`config-contract.mjs` 增数组默认解析，撤掉 FALLBACK_UNPARSED 豁免）。 |
| 2026-09-14 | 建立本子树：PR-0 从 `env_perception.rs` 纯搬运出 `snapshot.rs`；PR-1 落 `types.rs` + `gate.rs`（唯一出口，fail-closed 上移为第 0 步、通道适用性写成编译期谓词——两处有意偏离设计稿，见上文）；PR-2 落 `win_events.rs` 事件泵并把采样线程改为「事件唤醒 + 自适应越线 + 60s 心跳」，**替代原固定 30s 轮询** |
| 2026-09-14 | `scores.rs`（WPM 评分）与 `app_categories.rs`（150 条类别表）落地，尚未接线 |
| 2026-09-14 | 事件泵的窗口类由内置 `"STATIC"` 改为**自写 `YeliPerceptionPump` + `pump_wndproc`**（消除"发送投递被静默丢弃"的可能）；新增 `sources_registered/hooks_registered/wts_registered/power_registered` 分项诊断与真机注册锚测试；Cargo.toml 增 `Win32_System_LibraryLoader` |
| 2026-09-14 | **PR-3 落地**：`blockers.rs`（QUNS + 几何 + 类别调制 + ConsentStore 会议；真机核对值为 `REG_QWORD`/FILETIME、加 6h 陈旧保护）；`float_window` 删掉自带全屏判据、收敛为过门；`snapshot` 抽出 `foreground_basics`（单一真相源，**标题的隐私边界在类型上切开**）；事件泵加"被销毁窗口句柄"信箱（供活动语义精确归因） |
| 2026-09-14 | **迁移 v14** 五表落地（`anima_deferred_care` / `memory_candidates` / `llm_budget` / `care_decisions` / `perception_stats`）+ `clear_all` 覆盖（隐私回归锚）+ 两处写死版本号的测试改为引用 `CURRENT_VERSION` |
| 2026-09-14 | `activity.rs`（PR-4/5，13 项测试）与 `care.rs`（PR-8 纯逻辑，18 项测试）落地 |
| 2026-09-14 | **更正设计稿 §5.2 的"数学上不可能"**（被真实评分链验伪）：`c_time` 去掉未授权的长会话加成；新增 `eci_effective` 转移感知成本；ECI 表补 `Creating`；钉住 f32 1 ulp 事实。设计稿已同步为 §5.2.1 |
| 2026-09-14 | **PR-6 接线**：worker 串起 blockers → activity → context → 评分 → stats；`EnvSnapshot` 扩 5 个派生字段（`contextKind`/`category`/`sessionDurationSecs`/`fullscreenRatio`/`blocked`）并导出 TS 绑定；`sample_foreground` 拆成 `foreground_basics` + `read_foreground_title` + `apply_privacy`（标题只在那一条路径上出现） |
| 2026-09-14 | **PR-7/8/9**：`llm_gate.rs`、`care_runner.rs`（批窗 + LLM + I-1 + NEVA/Timing + gate + 投递/入池）、延迟素材注入与消费；规则 id `late_night_work` → **`late_night`**（对齐设计稿的评分权重表，两名并存会让该规则查不到表而静默落 0.40） |
| 2026-09-14 | **PR-10**：`immune::memory_injectable` **真正接上**注入过滤（此前 `inject_mark` 是死代码，真实注入路径无任何过滤）；`RememberInput` 扩 `source`/`fact_kind`/`confidence`（此前三者硬编码，关怀记忆无法与用户话语区分） |
| 2026-09-14 | **PR-11/13/14**：活动语义与延迟素材进 `<environment>` 块（不进 `<world>`——IM 路径会注入后者）；`anima_export` 增伴生文件 `.care.jsonl`（一致快照 + 原子写）；标定脚本与验收手册落地 |
| 2026-09-14 | **收尾（清两笔欠账）**：① 把「LLM 返回之后」的整条判定链抽成纯函数 `decide_after_llm`，补 11 条端到端测试（I-1 / 硬否决转素材 / 对话中不投递 / 勿扰生效与深夜例外 / 转移感知成本 / 时效性不入池 / 冷却与预算）；② 关怀事件队列改为**持久化**（迁移 **v15** `anima_care_queue`，事务性发件箱），并顺带修掉一处真缺陷——**用户自己配的勿扰窗此前对关怀通道完全失效**（`GateInput.quiet_hours` 只看了系统级专注助手），现在由 worker 把每轮已算出的 `muted` 随事件传入 |
| 2026-09-14 | **首轮真机验收暴露三处缺陷，全部修复**：① **表外进程被误判为 `Idle`**（`classify` ⑥ 此前不看 `app`）——语义错（"我不认识它" ≠ "他没在忙"）且**方向错**（`Idle` 的 ECI 最便宜，会让"认不出的应用"更愿意插话，把不确定性用在危险一侧）；现改为 `Unknown`，`Idle` 只留给"前台没有应用"。② **`app_categories::init` 零调用点**：用户的 `app_categories.json` 从不被读取，"自己教它认应用"是死代码；已接在启动段。③ **状态行对表外应用整行不显示**（类别表只 150 条，用户看到的是"状态永远不动"= 功能坏了）；前端改为**回落显示进程名**（`workbuddy · 2 分钟`），显示"我们最确定的那一层"而不是"要么精确要么不说" |
| 2026-10-23 | **批 265 死代码清理**：删除零调用 `current_fullscreen_ratio`（`blockers.rs`；`detect_live` 自取前台快照，无单独取该比值的消费方）。 |
| 2026-10-23 | **批 265 小 helper 收口**：`store::now_epoch` 保留 `pub` 签名（`backup.rs`/`world_state.rs` 仍在用），实现改为委托 `runtime::history::now_secs`，全 crate 时钟只剩一份实现；`blockers.rs` 删除本地 `now_epoch`，改 `use crate::session_loop::perception::store::now_epoch`。行数：store 1347→1345 / blockers 567→561。 |

## 评估（已知局限与风险）

| 项 | 说明 |
|----|------|
| **投递语义已消除不确定性** | 曾担心 `WTSRegisterSessionNotification` / `RegisterPowerSettingNotification` 若经 `SendMessage` 投递就会被内置 `STATIC` 类静默丢弃（注册成功、永远收不到）。**已改为自写窗口类 + `pump_wndproc`**，两种投递方式都收敛到同一处置点，不再依赖未验证的语义。 |
| **注册已真机验证；投递待真机验证** | `test_pump_registers_all_sources_on_message_only_window` 在本机断言：4/4 WinEvent 钩子 + 会话通知 + 2/2 电源通知**全部注册成功**（分项断言——`SetWinEventHook` 必然成功，故"总数>0"证明不了窗口可用）。**但"注册成功"不等于"消息真的到达"**：仍需真机做 PR-2 的验收（切窗/锁屏/拔电源/挂起 各 <100ms 触发）。若某来源静默不投递，心跳兜底保证"收敛而非失明"（最迟 60s）。 |
| `hooks_wanted` 收敛延迟 | 泵每轮（≤60s）才收敛钩子安装态，故"打开总开关"到"钩子真正注册"最长 60s。这是"无 config 监听收敛"的代价（原 30s tick 时为 30s）。 |
| 非 Windows 分支 | `win_events::spawn` 返回空壳（不启线程），worker 纯定时采样。项目平台为 Windows，此分支只为可编译性。 |
| 别名债务 | 已清零（2026-12-08）：`session_loop::env_perception` 别名已删除，无遗留调用方。 |
| 前置缺陷（侦察发现，影响后续 PR） | ① `immune::inject_mark` 是**死代码**（零生产调用点），真实注入路径无 confidence/fact_kind 过滤——PR-10 的不变量 I-1「trace 不进注入」需**真的接线**；② `anima_remember` 的 `source` 硬编码 `"user"` 且不可参数化——PR-10 需扩展 `RememberInput`；③ `backup.rs` 导出只读 `anima_memories` 一张表——**新表不会被自动导出**，PR-13 需显式补（`clear_all` 已于 v14 一并覆盖，不再欠）。 |
| 检测层尚未接线 | `blockers.rs` 目前只有 `float_window` 一个消费方；采样 worker 还没有把 `HardState` / 活动 / 上下文 / 评分串起来（PR-6 接线）。在此之前**关怀通路的判据是齐全的但没人调用**。 |
| QUNS 是轮询式查询 | Shell 没有公开的"通知状态变化"事件，故 QUNS 由采样线程按需查询（微秒级、无副作用），不占事件预算；会议探测带 2s TTL 缓存。 |
| 未收录的游戏归因 | 表外游戏的进程名（如 `left4dead2.exe`）会归到 `Fullscreen` 而非 `Gaming`。**决策完全相同**（两者都在 HARD_BLOCK 里），只影响统计归因。若要更准，可在采集层保留**完整路径**并加"路径含 `\steamapps\common\` → Gaming"之类的规则（当前只传进程名）。 |
| 类别表覆盖有限（150 条） | 表外应用一律 `Other` → `ContextKind::Unknown`（ECI 取 `Unknown` 档）。**用户的解法是写 `{appData}/app_categories.json`**（现在 `init` 已接上，改完即生效无需重启）——见 `app_categories.rs` 的内置表格式。这不是"待补全的表"，而是设计上"不猜 + 可覆盖"的取舍。 |
| **批窗延迟（≤60s）** | 关怀不是即时的：事件先进批窗，最长等 60s 才做一次分析。对"该休息了"这类分钟级语义可接受。（2026-12-08 Step 2 起，`long_session_end`/`away_return`/`screen_unlock` 与队列攒满 8 条不再死等满窗，见 `care_window.rs`；其余事件仍等满窗。） |
| ~~队列是内存的~~ **已解决** | 队列已落 `anima_care_queue`（v15 事务性发件箱）。消费语义有两点要说清：① 处理**成功与失败都删除行**——不重试是刻意的（关怀是时效性的，重试一条几小时前的事件没有价值；真要重试的是崩溃那种"根本没处理"的情形，而那时行还在）；② 尝试计数在**取出时**递增，所以到上限的判定是"取过 3 次都没处理完"。 |
| **“注入即消费”已改软消费** | 2026-12-08 Step 2 起：延迟素材注入 `<environment>` 块不再立刻核销，最多注入 2 次、间隔 ≥120s，第 2 次才核销（见 `deferred_inject.rs`）。仍然没有“她是否真的提了”的检测（需要语义比对）：两次都没提就不再提。计数只在内存，重启归零（最坏多说一次，不会丢）。 |
| 前端尚未真机验收 | 设置页的「关怀」区、状态栏语境行、统计/审计面板已落地并有 vitest 覆盖，但**没有在真机上看过**（本环境无法启动完整 GUI）。 |
