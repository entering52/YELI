//! L6 表现层 — 「常规设置」页父子开关依赖的单一真相源
//! 职责: 给定各节根开关与中间层开关的当前状态，算出每个子项**此刻是否可用**。
//!       设置页模板的 `:disabled` 一律绑定本模块的输出，禁止在模板里手写
//!       `!a || !b` 之类的表达式——依赖关系只在这里定义一次。
//!
//! ⚠️ 本表是 Rust 读取点的镜像，改动前必须先读对侧代码：
//!   - `perception.enabled`            → `session_loop/perception/snapshot.rs` 节根；
//!                                        关闭时 tick 直接跳过（零 Win32 调用）
//!   - `perception.foreground_window.*`→ snapshot.rs L1 隐私分级（fg_enabled 关则
//!                                        连进程名都不使用）
//!   - `perception.proactive.*`        → snapshot.rs `if cfg.proactive {`（规则引擎总闸）
//!   - `perception.care.enabled`       → 关怀事件唯一生产者 `score_and_submit` 位于
//!                                        **上述 proactive 块内**（snapshot.rs:999 的
//!                                        `care_enabled` 判定）→ 关怀是主动观察的下级，
//!                                        不是感知总开关的直接下级
//!
//! 为什么需要它: 「关怀依赖主动观察」这类事实**只能读 Rust 才知道**（前端键名
//!   `perception.care.*` 与 `perception.proactive.*` 看起来是平级的）。散在模板里
//!   既测不到也说不清，故收敛为纯函数 + 单测锚定（tests/unit/core/settingsGates.test.ts）
//!   + 静态锚（scripts/settings-gates.test.mjs：接口字段 ↔ 模板 `:disabled` 绑定对账、
//!     禁止模板手写门控表达式、门控入参 ref 必须真的接在配置读写上）。

/** 「环境感知」节三个开关的当前状态（均为 UI ref 的实时值） */
export interface PerceptionSwitchState {
  /** perception.enabled — 节根开关 */
  enabled: boolean
  /** perception.foreground_window.enabled */
  foreground: boolean
  /** perception.proactive.enabled */
  proactive: boolean
}

/**
 * 每个键 = **对应那一行设置此刻是否可用**（= 其全部祖先开关均为开）。
 *
 * ⚠️ 注意区分「行自身的可用性」与「该行的**值**对下级的约束」：
 *   - `foreground` / `screen` / `proactive` 是**行自身**的可用性，只随节根变化——
 *     一个开关即使当前是关的，只要祖先都开着，它自己就必须可点（否则关了就再也开不回来）。
 *   - 它们**当前的值**对下级的影响，体现在 `titleMode` / `quietHours` / `moodLink` / `care` 上。
 *     所以在 proactive 为关时，`proactive === true`（该行可点）而 `quietHours === false`。
 */
export interface PerceptionGates {
  /** 感知前台应用（行自身；其值约束 titleMode） */
  foreground: boolean
  /** 窗口标题（perception.foreground_window.title_mode） */
  titleMode: boolean
  /** 屏幕观察（视觉感知） */
  screen: boolean
  /** 主动观察（行自身；其值约束 quietHours / moodLink / care） */
  proactive: boolean
  /** 勿扰时段（perception.proactive.quiet_hours_start/end） */
  quietHours: boolean
  /** 观察牵动情绪（perception.proactive.moodLink） */
  moodLink: boolean
  /** 关怀总闸（perception.care.enabled）及其 8 项节奏参数 */
  care: boolean
}

/** 「环境感知」节：子项可用性推导 */
export function perceptionGates(s: PerceptionSwitchState): PerceptionGates {
  // 节根关闭 = 零采样，其下一切（含二级）不可用
  const on = s.enabled
  // 主动观察及其全部下级：键名同为 `perception.proactive.*`，且规则引擎
  //   （关怀事件的唯一来源）整体位于 `if cfg.proactive` 之内
  const proactive = on && s.proactive
  return {
    foreground: on,
    titleMode: on && s.foreground,
    screen: on,
    proactive: on,
    quietHours: proactive,
    moodLink: proactive,
    care: proactive,
  }
}

/** 「自发想念」节：子项可用性推导 */
export interface SpontaneousGates {
  /** 想念贴合当下（spontaneous.perceiveGrounding） */
  grounding: boolean
  /** 每天最多（spontaneous.maxPerDay） */
  maxPerDay: boolean
}

/**
 * 「自发想念」节：子项可用性推导。
 *
 * @param enabled            spontaneous.enabled — 节根开关
 * @param perceptionEnabled  perception.enabled — **跨节依赖**：grounding 注入的是
 *   `build_environment_block` 的脱敏摘要，感知关闭时快照为空、摘要无内容，
 *   该开关为 true 也等于没开（UI 不得允许这种静默空转）
 */
export function spontaneousGates(enabled: boolean, perceptionEnabled: boolean): SpontaneousGates {
  return {
    grounding: enabled && perceptionEnabled,
    maxPerDay: enabled,
  }
}
