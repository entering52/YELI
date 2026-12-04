// L3 Agent 核心层 — perception 共享词汇表
//
// 职责：perception 子树上**跨模块共用**的枚举与值对象（单一真相源）。判定标准：
//       被 ≥2 个模块使用（gate / activity / scores / care / store）才放这里；
//       只服务单模块的类型留在各自文件（如 Purpose/DenyReason 在 gate.rs，
//       Scores 在 scores.rs）。本文件**只有数据，没有逻辑**。
//
// 归属：
//   - AppCategory / ContextKind / ActivityState / EndReason / CompletedActivity
//       产出方 activity.rs + app_categories.rs；消费方 scores/gate/care/world_state
//   - Blocker / Blockers：产出方检测层（PR-3）；消费方 gate / scores
//   - Interaction / MemoryTarget / TimingHint：产出方 care.rs（LLM 输出契约）；
//       消费方 gate / timing / deferred
//
// 线格式：跨 IPC 的类型一律 `#[serde(rename_all)]` + `#[ts(export, rename_all)]`
//       成对出现（R21/R72）。统一用 snake_case：与项目既有约定一致
//       （danger_level 的 safe/confirm/forbidden、title_mode 的 app_and_title），
//       且多词变体大小写歧义为零（CLAUDE.md 反模式「ts rename_all 不影响 serde」）。
//       绑定产物由 `TS_RS_EXPORT_DIR=src-tauri/bindings` 统一指定，PR-12 消费。
//
// 规则：R21/R72（类型成对）、R73（文件头注释）、R20（禁用裸 serde_json::Value）

use serde::{Deserialize, Serialize};
use ts_rs::TS;

// ── 应用类别 ─────────────────────────────────────────────────────────────

/// 应用类别 —— 由**进程名**查表得出（`app_categories.rs` 是唯一产出方，PR-3）。
///
/// 只收录**可判据支撑**的类别。需求文档 §11 的过度细分（WORKING/CREATING/
/// COMMUNICATING 并列）之所以被收敛：这三者在**同一进程内**无法区分（同一个
/// 编辑器里写代码与写文档没有窗口级证据）。因此类别一律由进程名决定，不假装
/// 能从标题推断语义——`Code.exe` 恒为 `Programming`，`WINWORD.EXE` 恒为
/// `Creating`，而不是"看起来像在做图表所以是 Creating"。
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, rename_all = "snake_case")]
pub enum AppCategory {
    /// 办公与文件管理（Excel / 资源管理器 / 压缩工具 / 记事本）
    Working,
    /// 编程与终端（VS Code / WindowsTerminal / pwsh / 各类 IDE）
    Programming,
    /// 内容创作（Word / PPT / Photoshop / 剪映 / Blender / OBS）
    Creating,
    /// 沟通（微信 / QQ / 钉钉 / 飞书 / Teams / Discord）
    Communicating,
    /// 浏览（Chrome / Edge / Firefox / 各类套壳浏览器）
    Browsing,
    /// 影音（本地播放器 / 音乐 / 直播客户端）
    Media,
    /// 游戏（含启动器；具体游戏进程见内置表）
    Gaming,
    /// 表外进程 —— **置信度低**，不参与 `Blocker` 判定，不驱动 `ContextKind` 细分
    Other,
}

impl AppCategory {
    /// 评分层的「类别调制」系数（方案 §五.1 的 I 维）：同样的规则命中，
    /// 发生在编程现场比发生在浏览现场更值得关心。
    /// `Other`/`Working` 取中性 1.0——表外进程不因"没认出来"而被压低。
    pub const fn importance_modifier(self) -> f32 {
        match self {
            AppCategory::Programming => 1.0,
            AppCategory::Creating => 0.9,
            AppCategory::Gaming => 0.9,
            AppCategory::Working => 1.0,
            AppCategory::Communicating => 0.7,
            AppCategory::Browsing => 0.6,
            AppCategory::Media => 0.5,
            AppCategory::Other => 0.5,
        }
    }
}

// ── 上下文状态 ───────────────────────────────────────────────────────────

/// 用户此刻的上下文状态（11 态，方案 §四.4）。
///
/// `Presentation` / `Meeting` **刻意不在此列**：它们是门禁修饰符
/// （`Blocker::Presentation` / `Blocker::Meeting`），与当前状态正交——
/// 「正在开会」不替换「在写代码」这个状态，只是叠加了"此刻不可打扰"。
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, rename_all = "snake_case")]
pub enum ContextKind {
    /// 无人操作但人可能在屏幕前（空闲 ≤ 离开阈值）
    Idle,
    /// 离开（空闲 ≥ 阈值）
    Away,
    /// 锁屏
    Locked,
    /// 办公/文件管理
    Working,
    /// 编程
    Programming,
    /// 游戏（窗口化也算——全屏与否另行由 `Blocker` 判定）
    Gaming,
    /// 浏览
    Browsing,
    /// 内容创作
    Creating,
    /// 沟通
    Communicating,
    /// 影音
    Media,
    /// 判据不足（表外进程 / 状态刚切换未满保持期）
    Unknown,
}

impl ContextKind {
    /// 由应用类别映射到上下文态。`Other` → `Unknown`（不猜）。
    pub const fn from_category(c: AppCategory) -> Self {
        match c {
            AppCategory::Working => ContextKind::Working,
            AppCategory::Programming => ContextKind::Programming,
            AppCategory::Creating => ContextKind::Creating,
            AppCategory::Communicating => ContextKind::Communicating,
            AppCategory::Browsing => ContextKind::Browsing,
            AppCategory::Media => ContextKind::Media,
            AppCategory::Gaming => ContextKind::Gaming,
            AppCategory::Other => ContextKind::Unknown,
        }
    }

    /// 是否「无人在屏幕前」——`NO_VIEWER` 成员。屏幕通道在此态一律 Deny
    /// （弹了也没人看），但**不阻止**主动 IM（人离开电脑恰是 IM 的最佳时机）。
    pub const fn is_no_viewer(self) -> bool {
        matches!(self, ContextKind::Locked | ContextKind::Away)
    }
}

// ── 活动会话 ─────────────────────────────────────────────────────────────

/// 活动会话五态（方案 §四.3，采纳参考提示词）。仅内存态流转，
/// 只有 `Finished` 产出 `CompletedActivity` 落库。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, rename_all = "snake_case")]
pub enum ActivityState {
    /// 新前台应用确认持续 ≥ MIN_SWITCH_SECS
    Started,
    /// 同应用持续推进（不刷盘，仅内存计时）
    Ongoing,
    /// 切走但未达结束阈值（窗口抖动，不切分会话）
    Switched,
    /// 空闲 ≥ IDLE_PAUSE_SECS 或锁屏
    Paused,
    /// 结束判据命中 → 产出 `CompletedActivity`
    Finished,
}

/// 活动结束原因（方案 §四.3）。**「关闭进程」不是主判据**——现实中用户几乎
/// 不关编辑器，只切走；把"进程退出"当结束信号会导致活动永不结束（需求 §2/§21
/// 的误导点）。主判据是「前台离开且持续」。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, rename_all = "snake_case")]
pub enum EndReason {
    /// 窗口被销毁（EVENT_OBJECT_DESTROY）——最可靠的结束信号
    WindowDestroyed,
    /// 前台离开且持续 ≥ MIN_SWITCH_SECS
    SwitchedAway,
    /// 空闲 ≥ 会话结束阈值（默认 600s）
    Idle,
    /// 锁屏
    Locked,
    /// 进程消失（可选路径，非主判据）
    AppClosed,
}

/// 已完成的活动会话（唯一进入记忆/评分/注入的活动产物）。
///
/// ★ **永不记录窗口标题**：`app` 只存进程名。标题是内容信息，活动语义不需要它，
///   而它恰恰是最该避免落盘的一类数据（需求 §3）。
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct CompletedActivity {
    /// 进程名（如 "Code.exe"）
    pub app: String,
    /// 应用类别
    pub category: AppCategory,
    /// 起始时刻（epoch 秒）
    pub started_at: i64,
    /// 结束时刻（epoch 秒）
    pub ended_at: i64,
    /// 持续秒数（= ended_at − started_at，显式存一份避免消费方各算各的）
    pub duration_secs: u64,
    /// 类别判定置信度（表命中 0.9 / 用户覆盖 0.95 / 表外 0.2）
    pub confidence: f32,
    /// 全屏占比（结束时刻采样；非全屏为 0.0）
    pub fullscreen_ratio: f32,
    /// 结束原因
    pub end_reason: EndReason,
}

// ── 硬否决 ───────────────────────────────────────────────────────────────

/// 硬否决项（方案 §五.3/§七.2）——**不进评分公式**，独立成表。
///
/// 为什么从公式里剥离：若把它做成某个维度的 0 值，乘法会让 `CareScore` 塌成 0
/// 且无法解释（"为什么是 0"不可归因）；独立成表则「被哪一项否决」恒可回答，
/// 且与评分权重解耦——调权重不会意外动摇否决。
///
/// **三重不可覆盖**（有意设计）：① 无配置键 ② 设置页无开关
/// ③ LLM 无权（`interaction="now"` 只是建议，类型层面不存在 LLM → UI 直连）。
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, rename_all = "snake_case")]
pub enum Blocker {
    /// 全屏游戏（QUNS_RUNNING_D3D_FULL_SCREEN，或 类别=gaming ∧ 几何全屏）
    Gaming,
    /// 非游戏的全屏独占（几何全屏 + QUNS 兜底，含副屏与 DPI 归一化）
    Fullscreen,
    /// 演示放映（QUNS_PRESENTATION_MODE）——PPT/投影
    Presentation,
    /// 会议中（麦克风/摄像头近用，注册表 ConsentStore）
    Meeting,
    /// 影音沉浸（类别=media ∧ 全屏）
    Media,
}

impl Blocker {
    /// 声明序 = 严重度序（`Blockers::hit()` 按此序返回首个命中项）。
    pub const ALL: [Blocker; 5] = [
        Blocker::Gaming,
        Blocker::Fullscreen,
        Blocker::Presentation,
        Blocker::Meeting,
        Blocker::Media,
    ];

    /// 位序（用于 `Blockers` 紧凑集合）
    const fn bit_index(self) -> u8 {
        match self {
            Blocker::Gaming => 0,
            Blocker::Fullscreen => 1,
            Blocker::Presentation => 2,
            Blocker::Meeting => 3,
            Blocker::Media => 4,
        }
    }

    /// 中文短名（落 stats 与日志；前端展示同源）
    pub const fn zh(self) -> &'static str {
        match self {
            Blocker::Gaming => "全屏游戏",
            Blocker::Fullscreen => "全屏",
            Blocker::Presentation => "演示放映",
            Blocker::Meeting => "会议中",
            Blocker::Media => "影音全屏",
        }
    }
}

/// 当前命中的硬否决项集合（紧凑位集：无分配、`Copy`、可 `const` 构造）。
///
/// 由检测层（PR-3：QUNS + 类别表 + ConsentStore）产出，gate 只消费。
/// 空集合是常态——正常办公/浏览没有任何 Blocker 命中。
///
/// 加 serde 是因为它进了 `CareEvent`，而事件要落 `anima_care_queue`（见 `store`）。
/// newtype struct 在 serde 下是**透明**的（序列化成内部的 `u8`），因此线格式是一个
/// 小整数而不是对象——这正合适：它是个位集，冗余包装只会让队列行更胖。
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Blockers(u8);

impl Blockers {
    /// 无任何命中
    pub const NONE: Self = Self(0);

    /// 累加一项（链式构造：`Blockers::NONE.with(Blocker::Gaming)`）
    pub const fn with(self, b: Blocker) -> Self {
        Self(self.0 | (1 << b.bit_index()))
    }

    /// 是否命中指定项
    pub const fn contains(self, b: Blocker) -> bool {
        self.0 & (1 << b.bit_index()) != 0
    }

    /// 是否无命中
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// 命中的首项（按 `Blocker::ALL` 严重度序）——用于记录 `DenyReason::HardBlock`
    pub fn hit(self) -> Option<Blocker> {
        Blocker::ALL.into_iter().find(|b| self.contains(*b))
    }

    /// 全部命中项（按严重度序）
    pub fn iter(self) -> impl Iterator<Item = Blocker> {
        Blocker::ALL.into_iter().filter(move |b| self.contains(*b))
    }
}

// ── LLM 输出契约（care.rs 产出，gate / timing 消费）─────────────────────

/// LLM 对「是否值得记住」的建议（方案 §六.4）。**不是**项目既有的
/// `MemoryType{Episodic,Semantic,Procedural,Dream}` 语义——照搬需求文档 §16 的
/// `temporary/session/long_term/discard` 会造出第二套记忆类型。层级一律用
/// `importance` + `tags` + `confidence` 表达，本枚举只决定写入的**重要度档位**。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, rename_all = "snake_case")]
pub enum MemoryTarget {
    /// 不特别记（**仍写**低重要度痕量——不变量 I-1：被唤醒过是事实）
    None,
    /// 当日短期层
    ShortTerm,
    /// 长期层（可被 recall 命中）
    LongTerm,
}

/// LLM 对「是否要互动」的建议（方案 §六.3）。
///
/// 修正参考提示词的 `interaction: "possible"`：它与 `timing: "later"` 表达同一件事，
/// 两字段会给出矛盾组合。收敛为三值，时机交由独立的 `TimingHint` 表达，
/// 并由 `care.rs` 做交叉校验（`now` ⇒ `now`，矛盾时按保守侧降级）。
///
/// **本值恒为建议**：最终裁决在 `gate::evaluate`，且类型层面不存在 LLM → UI 直连。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, rename_all = "snake_case")]
pub enum Interaction {
    /// 不要互动（可以记，但不要说）
    None,
    /// 此刻就说（仍需过 gate）
    Now,
    /// 稍后再说（进 DeferredCare 池）
    Later,
}

/// 时机建议（方案 §四.2 TimingEngine 的输入）。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export, rename_all = "snake_case")]
pub enum TimingHint {
    /// 立即
    Now,
    /// 延迟到条件满足（空闲/解锁/离开结束）
    Later,
    /// 留到用户下次主动开口时作为对话素材提及——**不是延迟弹窗**
    NextConversation,
    /// 永不（本次只记忆）
    Never,
}

// ── 测试 ─────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blockers_bitset_accumulates_and_reports_in_severity_order() {
        let b = Blockers::NONE.with(Blocker::Media).with(Blocker::Gaming);
        assert!(!b.is_empty());
        assert!(b.contains(Blocker::Gaming));
        assert!(b.contains(Blocker::Media));
        assert!(!b.contains(Blocker::Meeting));
        // Gaming 声明序在 Media 之前 → hit() 返回 Gaming（严重度优先）
        assert_eq!(b.hit(), Some(Blocker::Gaming));
        assert_eq!(
            b.iter().collect::<Vec<_>>(),
            vec![Blocker::Gaming, Blocker::Media]
        );
        assert_eq!(Blockers::NONE.hit(), None);
        assert!(Blockers::NONE.is_empty());
    }

    #[test]
    fn context_kind_no_viewer_membership() {
        assert!(ContextKind::Locked.is_no_viewer());
        assert!(ContextKind::Away.is_no_viewer());
        // Idle 不是「无人在屏幕前」——人在屏幕前只是没动
        assert!(!ContextKind::Idle.is_no_viewer());
        assert!(!ContextKind::Unknown.is_no_viewer());
    }

    #[test]
    fn category_to_context_kind_does_not_guess_for_other() {
        assert_eq!(
            ContextKind::from_category(AppCategory::Other),
            ContextKind::Unknown
        );
        assert_eq!(
            ContextKind::from_category(AppCategory::Programming),
            ContextKind::Programming
        );
        // 每个类别都映射到自身同名态（Other 除外）——防止将来加类别漏映射
        for c in [
            AppCategory::Working,
            AppCategory::Programming,
            AppCategory::Creating,
            AppCategory::Communicating,
            AppCategory::Browsing,
            AppCategory::Media,
            AppCategory::Gaming,
        ] {
            assert_ne!(ContextKind::from_category(c), ContextKind::Unknown);
        }
    }

    /// serde/ts 成对 + 线格式回归锚（防 CLAUDE.md 反模式：ts rename_all 不影响 serde）
    #[test]
    fn wire_format_is_snake_case_and_round_trips() {
        assert_eq!(
            serde_json::to_string(&Blocker::Presentation).expect("serialize"),
            "\"presentation\""
        );
        assert_eq!(
            serde_json::to_string(&EndReason::SwitchedAway).expect("serialize"),
            "\"switched_away\""
        );
        assert_eq!(
            serde_json::to_string(&TimingHint::NextConversation).expect("serialize"),
            "\"next_conversation\""
        );
        assert_eq!(
            serde_json::to_string(&MemoryTarget::LongTerm).expect("serialize"),
            "\"long_term\""
        );
        assert_eq!(
            serde_json::to_string(&Interaction::Now).expect("serialize"),
            "\"now\""
        );
        // 反序列化方向（前端同款 JSON）
        let k: ContextKind = serde_json::from_str("\"programming\"").expect("deserialize");
        assert_eq!(k, ContextKind::Programming);
        let c: AppCategory = serde_json::from_str("\"other\"").expect("deserialize");
        assert_eq!(c, AppCategory::Other);
    }

    /// `CompletedActivity` 的字段线格式是 camelCase（结构体字段用项目惯例），
    /// 且**不含任何标题字段**——这是 privacy 承诺的类型层锚（需求 §3）。
    #[test]
    fn completed_activity_has_no_title_field_and_camel_case_wire() {
        let a = CompletedActivity {
            app: "Code.exe".into(),
            category: AppCategory::Programming,
            started_at: 100,
            ended_at: 205,
            duration_secs: 105,
            confidence: 0.9,
            fullscreen_ratio: 0.0,
            end_reason: EndReason::SwitchedAway,
        };
        let json = serde_json::to_string(&a).expect("serialize");
        assert!(
            json.contains("\"durationSecs\":105"),
            "camelCase wire: {json}"
        );
        assert!(
            json.contains("\"endReason\":\"switched_away\""),
            "wire: {json}"
        );
        // 标题类字段名一旦出现在本结构体即视为隐私回归
        for forbidden in ["title", "Title", "window_title", "windowTitle"] {
            assert!(
                !json.contains(forbidden),
                "CompletedActivity 不得含标题字段: {json}"
            );
        }
    }
}
