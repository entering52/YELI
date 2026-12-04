// CUA 原子步骤 — 「一步之内：取树 → 决策 → 执行 → 回读校验」（设计 §6.2/§6.5）
//
// 这是 GoalEngine 一"步"的内部原子循环，不是独立任务状态机：
// 多步编排/预算/暂停恢复一律复用 GoalEngine（goal_hook.rs 桥接）。
//
// 两道运行时保护在本文件合流：
//   ① 急停——EmergencyStop 原子标志，每个相位 + 注入前后检查
//   ② 接管门——IdleProbe 空闲 < 阈值 = 用户正在操作 → 立即挂起（不抢控制权）
// 电脑控制不弹确认窗；总开关、白名单与写死拒绝面在动作前照常校验。
//
// 检查点：每完成一个动作周期更新 PhaseCheckpoint；恢复（含接管后继续）一律
// **重新取树**，绝不重放历史动作（设计 §7.3 协议）。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use super::model::{
    ActionPath, ActionRecord, GuiAction, GuiActionKind, ReadExpectation, RefusalReason, TargetSpec,
    UiTree,
};
use super::provider::{CuaRuntimeDeps, Decision};
use super::refs::{ElementBinding, RefTable};
use super::safety::ActionBudget;

/// 急停标志（热键线程 / 外部调用方共享；设计 §6.4：CUA 动作必须自己持有取消标志，
/// dispatch 层的取消只是放弃等待，拦不住已发出的注入）。
#[derive(Debug, Default)]
pub struct EmergencyStop {
    triggered: AtomicBool,
    /// 触发原因（审计）
    reason: parking_lot::Mutex<Option<String>>,
}

impl EmergencyStop {
    pub fn shared() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn trigger(&self, reason: impl Into<String>) {
        self.triggered.store(true, Ordering::SeqCst);
        *self.reason.lock() = Some(reason.into());
    }

    pub fn is_triggered(&self) -> bool {
        self.triggered.load(Ordering::SeqCst)
    }

    /// 消费历史触发（缺陷 K，realtest4）：swap 复位并返回是否曾触发。
    /// 语义：急停只对**按下时刻在跑**的目标生效——新回合开始时把上一次
    /// 遗留的触发位消费掉，绝不许一次按键永久禁用后续所有桌面任务。
    /// 原子性保证消费与触发不丢不重：并发 trigger 与 consume 至多一个赢。
    pub fn consume_triggered(&self) -> bool {
        let was = self.triggered.swap(false, Ordering::SeqCst);
        if was {
            *self.reason.lock() = None; // 触发已处理，审计原因同步清除
        }
        was
    }

    pub fn reason(&self) -> Option<String> {
        self.reason.lock().clone()
    }

    /// 仅测试用：复位
    pub fn reset_for_test(&self) {
        self.triggered.store(false, Ordering::SeqCst);
        *self.reason.lock() = None;
    }
}

/// 原子步骤内的相位（检查点粒度）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepPhase {
    Observe,
    Decide,
    Act,
    Verify,
}

/// 相位检查点（崩溃/挂起后恢复的依据：恢复 = 从 Observe 重新开始，
/// cycles_done 只用于预算对账——不重放历史动作）。
#[derive(Clone, Debug, Default)]
pub struct PhaseCheckpoint {
    pub cycles_done: usize,
    pub last_phase: Option<StepPhase>,
}

/// 挂起原因（可恢复：接管/外部暂停/授权撤销——恢复后重新取树继续）。
#[derive(Clone, Debug)]
pub enum SuspendReason {
    /// 用户动了鼠标键盘 → 判定接管，立刻挂起（设计 §7.3）
    Takeover { idle_secs: f64 },
    /// 外部暂停（用户 UI 暂停 / GoalEngine pause）
    ExternalPaused,
    /// 授权在任务中被撤销（随时可撤销的运行时表达）
    AuthorizationRevoked,
}

/// 原子步骤结果。
#[derive(Clone, Debug)]
pub enum AtomicStepOutcome {
    /// 步骤完成（summary 是回读校验支撑的文本结论——防幻觉完成）
    Completed { summary: String },
    /// 挂起（可恢复；恢复后重新取树）
    Suspended { reason: SuspendReason },
    /// 急停中止（不可恢复，任务终止）
    Aborted { reason: String },
    /// 拒绝面命中（明确错误回报，绝不静默降级）
    Refused { reason: RefusalReason },
    /// 执行失败（GoalEngine 计数熔断）
    Failed { error: String },
}

/// 运行一个原子步骤：循环「取树→决策→门→执行→回读」直到决策 Done/GiveUp
/// 或预算/门中断。每个周期重新取树（设计 §6.1 纪律：不依赖历史截图存活，
/// 状态以文本留在上下文）。
///
/// `budget` 由调用方（goal_hook）跨步骤持有——单任务预算是任务级的。
pub fn run_atomic_step(
    deps: &CuaRuntimeDeps,
    emergency: &EmergencyStop,
    target: &TargetSpec,
    budget: &mut ActionBudget,
    history: &mut Vec<ActionRecord>,
) -> AtomicStepOutcome {
    run_atomic_step_inner(deps, emergency, target, budget, history, Instant::now())
}

/// 内层（now 注入便于测试；不公开）。
fn run_atomic_step_inner(
    deps: &CuaRuntimeDeps,
    emergency: &EmergencyStop,
    target: &TargetSpec,
    budget: &mut ActionBudget,
    history: &mut Vec<ActionRecord>,
    _now: Instant,
) -> AtomicStepOutcome {
    // 缺陷 Q（realtest5）：最近一次回读**实际取回**的内容——Done 汇报的证据行
    // 只来自这里（绝不用期望文本冒充实际内容）。
    let mut last_readback_evidence: Option<String> = None;
    loop {
        // ── 相位 0：急停 / 授权检查（每个周期开头）──
        if emergency.is_triggered() {
            return AtomicStepOutcome::Aborted {
                reason: emergency.reason().unwrap_or_else(|| "急停触发".into()),
            };
        }
        if !deps.auth.is_authorized() {
            return AtomicStepOutcome::Suspended {
                reason: SuspendReason::AuthorizationRevoked,
            };
        }

        // ── ① Observe：取控件树（主路）──
        let tree = match deps.provider.capture_tree(target, 120) {
            Ok(t) => t,
            Err(e) => {
                return AtomicStepOutcome::Failed {
                    error: format!("取控件树失败: {e}"),
                }
            }
        };
        let mut refs = RefTable::new(
            tree.hwnd,
            tree.pid,
            std::time::Duration::from_secs(deps.policy.ref_ttl_secs),
        );
        for n in &tree.nodes {
            refs.register(n);
        }

        // 目标级拒绝面（写死清单 + 白名单 + 全屏 + 安全桌面）
        if let Err(reason) = super::safety::evaluate_target(&tree, &deps.policy) {
            return AtomicStepOutcome::Refused { reason };
        }

        // ── ② Decide ──
        let decision = deps.decider.decide(&tree, history);
        let action = match decision {
            Decision::Done { summary } => {
                // 缺陷 Q（realtest5）：完成汇报携带系统回读证据——证据只来自
                // 实际取回的内容。模型叙述可以错，但证据行让"做不成却报做成"
                // 在用户可见的留痕里无所遁形。
                let summary = match &last_readback_evidence {
                    Some(v) => format!("{summary}（系统回读证据：控件实际读回全文 {v:?}）"),
                    None => summary,
                };
                return AtomicStepOutcome::Completed { summary };
            }
            Decision::GiveUp { reason } => {
                return AtomicStepOutcome::Failed { error: reason };
            }
            Decision::Takeover { reason } => {
                // 模型主动请求接管：挂起等用户处理（reason 进日志/事件层）
                tracing::info!(target: "AI_Cua", "决策请求接管: {reason}");
                return AtomicStepOutcome::Suspended {
                    reason: SuspendReason::Takeover { idle_secs: -1.0 },
                };
            }
            Decision::Act(a) => a,
        };

        // ── ③ Gate：拒绝面 → 急停/接管复核（不弹确认窗）──
        let binding = match resolve_binding(&refs, &tree, &action) {
            Ok(b) => b,
            Err(reason) => {
                // 幻觉防护（Phase 1 第二批）：模型给出的 ref 不在当前控件树 →
                // 判无效，按回读失败语义记一条失败尝试后硬拒绝（零注入），
                // 绝不"看着像就点"。决策器下一轮在【已执行动作】里看到该记录
                // 自行纠正；连续两次失败由 LlmStepDecider 守卫降级为请求接管。
                history.push(ActionRecord {
                    action: action.clone(),
                    path: ActionPath::CoordinateFallback, // 未执行，路径仅占位
                    reliability: ActionPath::CoordinateFallback.reliability(),
                    ok: false,
                    detail: format!(
                        "目标控件无效: {}（不在当前控件树，未执行任何注入）",
                        reason.message()
                    ),
                    at: Instant::now(),
                });
                return AtomicStepOutcome::Refused { reason };
            }
        };
        if let Err(reason) = super::safety::evaluate_action(&tree, &action, binding.as_ref()) {
            return AtomicStepOutcome::Refused { reason };
        }
        if emergency.is_triggered() {
            return AtomicStepOutcome::Aborted {
                reason: emergency
                    .reason()
                    .unwrap_or_else(|| "急停触发（注入前）".into()),
            };
        }
        let idle_secs = deps.idle.idle_secs();
        if super::safety::takeover_triggered(idle_secs, &deps.policy) {
            return AtomicStepOutcome::Suspended {
                reason: SuspendReason::Takeover { idle_secs },
            };
        }
        if budget.remaining() == 0 {
            return AtomicStepOutcome::Failed {
                error: format!("动作预算耗尽（{} 次）", budget.max_actions),
            };
        }

        // ── ④ Act：执行（UIA Pattern 优先 / SendInput 兜底低可靠度）──
        // 缺陷 Q/P（realtest5）：Type 注入前先做一次**实际回读**快照（感知，
        // 不注入）。快照进入期望的 preserve 字段——回读校验据此证明既有内容
        // 仍在（插入语义），把"整体覆盖"当场判失败。快照取不到则 None，
        // 绝不用期望文本或推断值顶替。
        let expect: Option<ReadExpectation> =
            match (binding.as_ref(), read_expectation_for(&action)) {
                (Some(b), Some(mut e)) => {
                    let selector = super::provider::ReadbackSelector {
                        rect: b.rect,
                        name: b.name.clone(),
                    };
                    if let Ok(pre) =
                        deps.provider
                            .read_back(target, &selector, &ReadExpectation::default())
                    {
                        e.preserve = pre.value;
                    }
                    Some(e)
                }
                _ => None,
            };
        let path = match deps.executor.execute(&action, &tree, binding.as_ref()) {
            Ok(p) => p,
            Err(e) => {
                history.push(ActionRecord {
                    action: action.clone(),
                    path: ActionPath::CoordinateFallback, // 未执行，路径仅占位
                    reliability: ActionPath::CoordinateFallback.reliability(),
                    ok: false,
                    detail: format!("执行失败: {e}"),
                    at: Instant::now(),
                });
                return AtomicStepOutcome::Failed {
                    error: format!("动作 {} 执行失败: {e}", action.describe()),
                };
            }
        };
        budget.try_consume();

        // ── ⑤ Verify：回读校验（Type 必读回比对；防幻觉完成）──
        let mut readback = None;
        if let (Some(b), Some(expect)) = (binding.as_ref(), expect) {
            let selector = super::provider::ReadbackSelector {
                rect: b.rect,
                name: b.name.clone(),
            };
            match deps.provider.read_back(target, &selector, &expect) {
                Ok(rb) => {
                    if !rb.matched {
                        // 缺陷 Q（realtest5）：失败明细必须说清"实际读回了什么、
                        // 为什么不通过"——用同一份判定逻辑（evaluate_readback）
                        // 给出人话原因，让决策器下一轮能据实纠正。
                        let check = super::model::evaluate_readback(&expect, rb.value.as_deref());
                        let reason = check.reason.unwrap_or_else(|| "回读校验未通过".into());
                        history.push(ActionRecord {
                            action: action.clone(),
                            path,
                            reliability: path.reliability(),
                            ok: false,
                            detail: format!("回读校验未通过: {reason}"),
                            at: Instant::now(),
                        });
                        return AtomicStepOutcome::Failed {
                            error: format!(
                                "动作 {} 已执行但回读校验未通过——{reason}",
                                action.describe()
                            ),
                        };
                    }
                    // Q：证据行只记录实际读回值（绝不记录期望文本）
                    last_readback_evidence = rb.value.clone();
                    readback = Some(rb);
                }
                Err(e) => {
                    // 回读失败 ≠ 执行失败：记录后按失败处理（fail-closed，
                    // 不允许"可能成功了"的完成——设计 §6.3）
                    history.push(ActionRecord {
                        action: action.clone(),
                        path,
                        reliability: path.reliability(),
                        ok: false,
                        detail: format!("回读失败: {e}"),
                        at: Instant::now(),
                    });
                    return AtomicStepOutcome::Failed {
                        error: format!("动作 {} 回读失败: {e}", action.describe()),
                    };
                }
            }
        }

        history.push(ActionRecord {
            // Q（realtest5）：成功记录同样引用实际读回值——决策上下文里
            // 「控件实际读回全文 …」让下一轮汇报只能基于真实内容展开。
            detail: readback
                .as_ref()
                .map(|rb| {
                    format!(
                        "回读通过（控件实际读回全文 {:?}）",
                        rb.value.clone().unwrap_or_default()
                    )
                })
                .unwrap_or_else(|| "已执行".into()),
            action: action.clone(),
            path,
            reliability: path.reliability(),
            ok: true,
            at: Instant::now(),
        });

        // 周期完成 → 下一轮（重新取树）
    }
}

/// 解析动作的元素绑定（ref 三重校验；FocusWindow/LaunchApp 无 ref）。
fn resolve_binding(
    refs: &RefTable,
    tree: &UiTree,
    action: &GuiAction,
) -> Result<Option<ElementBinding>, RefusalReason> {
    let Some(ref_id) = &action.ref_id else {
        return Ok(None);
    };
    match refs.validate(ref_id, tree.hwnd, tree.pid, Instant::now()) {
        Ok(b) => Ok(Some(b.clone())),
        Err(e) => Err(e.to_reason()),
    }
}

/// 回读期望（仅 Type 有文本期望；Click 等以树状态变化为主，Phase 0 不强校验）。
/// 缺陷 P（realtest5）：replace_all 随动作带入——插入/替换两种语义分开判定。
fn read_expectation_for(action: &GuiAction) -> Option<ReadExpectation> {
    match action.kind {
        GuiActionKind::Type => Some(ReadExpectation {
            expect_text: action.payload.clone(),
            expect_focused: None,
            preserve: None,
            replace_all: action.replace_all,
        }),
        _ => None,
    }
}

// ──────────────────────────────────────────────
// 假实现测试（provider.rs trait 抽象的存在理由：COM 不进测试）
// goal_hook.rs 的测试复用本模块的 fakes。
// ──────────────────────────────────────────────

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::embodiment::gui::model::{GuiActionKind, Readback, Rect, UiNode};
    use crate::embodiment::gui::provider::{
        ActionExecutor, AuthorizationProbe, CuaError, CuaRuntimeDeps, Decision, IdleProbe,
        ReadbackSelector, StepDecider, UiProvider,
    };
    use crate::embodiment::gui::safety::GuiPolicy;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    /// 标准测试树：notepad.exe 白名单窗口，e1=Edit、e2=Button。
    pub(crate) fn test_tree() -> UiTree {
        tree_with_password(false)
    }

    /// e1 为密码框的树（拒绝面测试）。
    pub(crate) fn tree_with_password(password: bool) -> UiTree {
        let mk = |ref_id: &str, role: &str, name: &str, pw: bool, rect: Rect| UiNode {
            ref_id: ref_id.into(),
            role: role.into(),
            name: name.into(),
            is_password: pw,
            enabled: true,
            focused: false,
            rect,
        };
        UiTree {
            window_title: "测试-记事本".into(),
            process_name: "notepad.exe".into(),
            hwnd: 0xA1,
            pid: 4242,
            is_fullscreen: false,
            window_rect: Rect {
                left: 0,
                top: 0,
                right: 800,
                bottom: 600,
            },
            secure_desktop: false,
            nodes: vec![
                mk(
                    "e1",
                    "Edit",
                    "文本框",
                    password,
                    Rect {
                        left: 10,
                        top: 10,
                        right: 400,
                        bottom: 50,
                    },
                ),
                mk(
                    "e2",
                    "Button",
                    "确定",
                    false,
                    Rect {
                        left: 10,
                        top: 60,
                        right: 120,
                        bottom: 100,
                    },
                ),
            ],
            truncated: false,
            total_nodes: 2,
            generated_at: Instant::now(),
        }
    }

    /// 假感知：capture_tree 返回罐头树；read_back 返回罐头结果。
    /// Q/P（realtest5）扩展：
    /// - `value_seq`：按序弹出的回读值——注入前快照与注入后校验两连读
    ///   各取一次，耗尽后回退 `readback` 罐头。
    /// - `live_match`：true 时 matched 不再信罐头，改走真实判定逻辑
    ///   evaluate_readback（拿罐头 value 与传入期望实算）。
    pub(crate) struct FakeProvider {
        pub readback: Mutex<Readback>,
        pub password_tree: bool,
        pub value_seq: Mutex<VecDeque<Option<String>>>,
        pub live_match: bool,
    }

    impl FakeProvider {
        pub(crate) fn new(readback_matched: bool, value: Option<&str>) -> Self {
            Self {
                readback: Mutex::new(Readback {
                    ref_id: "e1".into(),
                    name: "文本框".into(),
                    value: value.map(String::from),
                    focused: true,
                    enabled: true,
                    matched: readback_matched,
                }),
                password_tree: false,
                value_seq: Mutex::new(VecDeque::new()),
                live_match: false,
            }
        }

        /// Q/P 复现专用：两连读（注入前/注入后）+ 实时判定。
        pub(crate) fn seq_live(values: Vec<Option<&str>>) -> Self {
            let p = Self::new(true, None);
            {
                let mut seq = p.value_seq.lock().unwrap_or_else(|e| e.into_inner());
                *seq = values.into_iter().map(|v| v.map(String::from)).collect();
            }
            Self {
                live_match: true,
                ..p
            }
        }
    }

    impl UiProvider for FakeProvider {
        fn capture_tree(
            &self,
            _target: &TargetSpec,
            _max_nodes: usize,
        ) -> Result<UiTree, CuaError> {
            Ok(if self.password_tree {
                tree_with_password(true)
            } else {
                test_tree()
            })
        }

        fn read_back(
            &self,
            _target: &TargetSpec,
            _selector: &ReadbackSelector,
            expectation: &ReadExpectation,
        ) -> Result<Readback, CuaError> {
            let mut rb = self
                .readback
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            {
                let mut seq = self.value_seq.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(v) = seq.pop_front() {
                    rb.value = v;
                }
            }
            if self.live_match {
                rb.matched = crate::embodiment::gui::model::evaluate_readback(
                    expectation,
                    rb.value.as_deref(),
                )
                .matched;
            }
            Ok(rb)
        }
    }

    /// 脚本决策器：按序弹出决策；脚本耗尽后回退 default（失败熔断等循环场景）。
    pub(crate) struct ScriptedDecider {
        pub script: Mutex<VecDeque<Decision>>,
        pub default: Decision,
    }

    impl ScriptedDecider {
        pub(crate) fn new(script: Vec<Decision>, default: Decision) -> Self {
            Self {
                script: Mutex::new(script.into_iter().collect()),
                default,
            }
        }
    }

    impl StepDecider for ScriptedDecider {
        fn decide(&self, _tree: &UiTree, _history: &[super::ActionRecord]) -> Decision {
            let mut s = self.script.lock().unwrap_or_else(|e| e.into_inner());
            s.pop_front().unwrap_or_else(|| self.default.clone())
        }
    }

    /// 假执行器：计数 + 固定返回路径。
    pub(crate) struct FakeExecutor {
        pub calls: AtomicUsize,
    }

    impl FakeExecutor {
        pub(crate) fn new() -> Self {
            Self {
                calls: AtomicUsize::new(0),
            }
        }
    }

    impl ActionExecutor for FakeExecutor {
        fn execute(
            &self,
            _action: &GuiAction,
            _target: &UiTree,
            _binding: Option<&ElementBinding>,
        ) -> Result<ActionPath, CuaError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(ActionPath::UiaPattern)
        }
    }

    pub(crate) struct FakeIdle(pub f64);

    impl IdleProbe for FakeIdle {
        fn idle_secs(&self) -> f64 {
            self.0
        }
    }

    pub(crate) struct FakeAuth(pub bool);

    impl AuthorizationProbe for FakeAuth {
        fn is_authorized(&self) -> bool {
            self.0
        }
    }

    /// 白名单 notepad.exe 的测试策略。
    pub(crate) fn whitelisted_policy() -> GuiPolicy {
        let mut p = GuiPolicy::default();
        p.allowed_apps = vec!["notepad.exe".into()];
        p
    }

    /// 装配运行时依赖束（全部假实现）。
    pub(crate) fn test_deps(
        policy: GuiPolicy,
        decider: ScriptedDecider,
        provider: FakeProvider,
        idle: f64,
        auth: bool,
    ) -> CuaRuntimeDeps {
        CuaRuntimeDeps {
            provider: Box::new(provider),
            decider: Box::new(decider),
            executor: Box::new(FakeExecutor::new()),
            idle: Box::new(FakeIdle(idle)),
            auth: Box::new(FakeAuth(auth)),
            policy,
        }
    }

    fn click_e2() -> Decision {
        Decision::Act(GuiAction {
            kind: GuiActionKind::Click,
            ref_id: Some("e2".into()),
            payload: None,
            replace_all: false,
        })
    }

    fn type_e1(text: &str) -> Decision {
        Decision::Act(GuiAction {
            kind: GuiActionKind::Type,
            ref_id: Some("e1".into()),
            payload: Some(text.into()),
            replace_all: false,
        })
    }

    // ── 原子四步全链路 ──

    #[test]
    fn type_then_done_completes_with_readback() {
        let deps = test_deps(
            whitelisted_policy(),
            ScriptedDecider::new(
                vec![
                    type_e1("你好"),
                    Decision::Done {
                        summary: "输入完成".into(),
                    },
                ],
                Decision::Done {
                    summary: "默认完成".into(),
                },
            ),
            FakeProvider::new(true, Some("你好")),
            10.0,
            true,
        );
        let emergency = EmergencyStop::shared();
        let mut budget = ActionBudget::new(20);
        let mut history = Vec::new();
        let out = run_atomic_step(
            &deps,
            &emergency,
            &TargetSpec::default(),
            &mut budget,
            &mut history,
        );
        match out {
            // Q（realtest5）：完成汇报必须附系统回读证据（来自实际读回值）
            AtomicStepOutcome::Completed { summary } => {
                assert!(
                    summary.starts_with("输入完成（系统回读证据：控件实际读回全文 \"你好\"）"),
                    "汇报应携带实际读回证据：{summary}"
                );
            }
            other => panic!("期望 Completed，实际 {other:?}"),
        }
        assert_eq!(history.len(), 1, "Type 动作应留一条历史");
        assert!(history[0].ok);
        assert!(
            history[0].detail.contains("控件实际读回全文"),
            "成功记录应引用实际读回值：{}",
            history[0].detail
        );
        assert_eq!(budget.used, 1);
    }

    // ── 运行时保护 ──

    #[test]
    fn takeover_suspends_before_injection() {
        let deps = test_deps(
            whitelisted_policy(),
            ScriptedDecider::new(
                vec![click_e2()],
                Decision::Done {
                    summary: String::new(),
                },
            ),
            FakeProvider::new(true, None),
            0.05, // 用户 0.05s 前动过输入设备 → 接管
            true,
        );
        let emergency = EmergencyStop::shared();
        let mut budget = ActionBudget::new(20);
        let mut history = Vec::new();
        let out = run_atomic_step(
            &deps,
            &emergency,
            &TargetSpec::default(),
            &mut budget,
            &mut history,
        );
        match out {
            AtomicStepOutcome::Suspended {
                reason: SuspendReason::Takeover { .. },
            } => {}
            other => panic!("期望 Takeover 挂起，实际 {other:?}"),
        }
        assert_eq!(budget.used, 0, "接管必须发生在注入之前");
    }

    #[test]
    fn emergency_stop_aborts_immediately() {
        let deps = test_deps(
            whitelisted_policy(),
            ScriptedDecider::new(
                vec![click_e2()],
                Decision::Done {
                    summary: String::new(),
                },
            ),
            FakeProvider::new(true, None),
            10.0,
            true,
        );
        let emergency = EmergencyStop::shared();
        emergency.trigger("测试急停");
        let mut budget = ActionBudget::new(20);
        let mut history = Vec::new();
        let out = run_atomic_step(
            &deps,
            &emergency,
            &TargetSpec::default(),
            &mut budget,
            &mut history,
        );
        assert!(matches!(out, AtomicStepOutcome::Aborted { .. }));
        assert_eq!(budget.used, 0);
    }

    // ── 拒绝面 ──

    #[test]
    fn empty_whitelist_refuses_even_authorized() {
        // 白名单默认空 = 授权开了也拒绝一切（NotWhitelisted 优先于动作执行）
        let deps = test_deps(
            GuiPolicy::default(),
            ScriptedDecider::new(
                vec![click_e2()],
                Decision::Done {
                    summary: String::new(),
                },
            ),
            FakeProvider::new(true, None),
            10.0,
            true, // 授权开启
        );
        let emergency = EmergencyStop::shared();
        let mut budget = ActionBudget::new(20);
        let mut history = Vec::new();
        let out = run_atomic_step(
            &deps,
            &emergency,
            &TargetSpec::default(),
            &mut budget,
            &mut history,
        );
        match out {
            AtomicStepOutcome::Refused {
                reason: super::RefusalReason::NotWhitelisted { .. },
            } => {}
            other => panic!("期望 NotWhitelisted，实际 {other:?}"),
        }
    }

    #[test]
    fn password_target_refused() {
        let provider = FakeProvider {
            readback: Mutex::new(Readback {
                ref_id: "e1".into(),
                name: "文本框".into(),
                value: None,
                focused: false,
                enabled: true,
                matched: true,
            }),
            password_tree: true,
            value_seq: Mutex::new(VecDeque::new()),
            live_match: false,
        };
        let deps = test_deps(
            whitelisted_policy(),
            ScriptedDecider::new(
                vec![type_e1("secret")],
                Decision::Done {
                    summary: String::new(),
                },
            ),
            provider,
            10.0,
            true,
        );
        let emergency = EmergencyStop::shared();
        let mut budget = ActionBudget::new(20);
        let mut history = Vec::new();
        let out = run_atomic_step(
            &deps,
            &emergency,
            &TargetSpec::default(),
            &mut budget,
            &mut history,
        );
        match out {
            AtomicStepOutcome::Refused {
                reason: super::RefusalReason::PasswordField { .. },
            } => {}
            other => panic!("期望 PasswordField 拒绝，实际 {other:?}"),
        }
    }

    // ── 回读 fail-closed ──

    #[test]
    fn readback_mismatch_fails_closed() {
        let deps = test_deps(
            whitelisted_policy(),
            ScriptedDecider::new(
                vec![type_e1("期望文本")],
                Decision::Done {
                    summary: String::new(),
                },
            ),
            FakeProvider::new(false, Some("实际不同")), // matched=false
            10.0,
            true,
        );
        let emergency = EmergencyStop::shared();
        let mut budget = ActionBudget::new(20);
        let mut history = Vec::new();
        let out = run_atomic_step(
            &deps,
            &emergency,
            &TargetSpec::default(),
            &mut budget,
            &mut history,
        );
        match out {
            AtomicStepOutcome::Failed { error } => {
                assert!(error.contains("回读"), "失败原因应指明回读校验: {error}");
            }
            other => panic!("期望 Failed（回读不通过），实际 {other:?}"),
        }
    }

    #[test]
    fn budget_exhaustion_hard_stops() {
        let deps = test_deps(
            whitelisted_policy(),
            ScriptedDecider::new(
                vec![click_e2()],
                Decision::Done {
                    summary: String::new(),
                },
            ),
            FakeProvider::new(true, None),
            10.0,
            true,
        );
        let emergency = EmergencyStop::shared();
        let mut budget = ActionBudget::new(0); // 预算耗尽
        let mut history = Vec::new();
        let out = run_atomic_step(
            &deps,
            &emergency,
            &TargetSpec::default(),
            &mut budget,
            &mut history,
        );
        match out {
            AtomicStepOutcome::Failed { error } => {
                assert!(error.contains("预算"), "{error}");
            }
            other => panic!("期望预算耗尽失败，实际 {other:?}"),
        }
    }

    #[test]
    fn revoked_authorization_suspends() {
        let deps = test_deps(
            whitelisted_policy(),
            ScriptedDecider::new(
                vec![click_e2()],
                Decision::Done {
                    summary: String::new(),
                },
            ),
            FakeProvider::new(true, None),
            10.0,
            false, // 授权已撤销
        );
        let emergency = EmergencyStop::shared();
        let mut budget = ActionBudget::new(20);
        let mut history = Vec::new();
        let out = run_atomic_step(
            &deps,
            &emergency,
            &TargetSpec::default(),
            &mut budget,
            &mut history,
        );
        match out {
            AtomicStepOutcome::Suspended {
                reason: SuspendReason::AuthorizationRevoked,
            } => {}
            other => panic!("期望授权撤销挂起，实际 {other:?}"),
        }
    }

    // ── 缺陷 Q/P（realtest5）：回读虚报 + 注入覆盖 ──

    /// Q 复现：注入前 hello、注入后全文只剩 g1（被整体覆盖），期望文本 g1
    /// 恰好等于实际全文——旧逻辑（期望==实际全文）会判通过。新校验拿注入
    /// 前快照做保留性证明，必须判失败并指明"内容已丢失"。
    #[test]
    fn overwrite_falsified_by_pre_snapshot() {
        let deps = test_deps(
            whitelisted_policy(),
            ScriptedDecider::new(
                vec![
                    type_e1("g1"),
                    Decision::Done {
                        summary: "不该到这里".into(),
                    },
                ],
                Decision::Done {
                    summary: String::new(),
                },
            ),
            FakeProvider::seq_live(vec![Some("hello\n"), Some("g1")]),
            10.0,
            true,
        );
        let emergency = EmergencyStop::shared();
        let mut budget = ActionBudget::new(20);
        let mut history = Vec::new();
        let out = run_atomic_step(
            &deps,
            &emergency,
            &TargetSpec::default(),
            &mut budget,
            &mut history,
        );
        match out {
            AtomicStepOutcome::Failed { error } => {
                assert!(
                    error.contains("已丢失") && error.contains("hello"),
                    "失败原因应指明既有内容丢失: {error}"
                );
            }
            other => panic!("期望 Failed（整体覆盖必须现形），实际 {other:?}"),
        }
        assert!(!history.is_empty() && !history[0].ok, "失败必须留痕");
        assert!(
            history[0].detail.contains("已丢失"),
            "历史明细应说明内容丢失: {}",
            history[0].detail
        );
    }

    /// P 正向：插入语义下既有内容保留、新文本出现 → 通过，且汇报证据引用
    /// 实际读回的全文（hello\\n\\ng1），不是期望文本。
    #[test]
    fn insert_preserves_prior_content() {
        let deps = test_deps(
            whitelisted_policy(),
            ScriptedDecider::new(
                vec![
                    type_e1("g1"),
                    Decision::Done {
                        summary: "第三行已写入".into(),
                    },
                ],
                Decision::Done {
                    summary: String::new(),
                },
            ),
            FakeProvider::seq_live(vec![Some("hello\n"), Some("hello\n\ng1")]),
            10.0,
            true,
        );
        let emergency = EmergencyStop::shared();
        let mut budget = ActionBudget::new(20);
        let mut history = Vec::new();
        let out = run_atomic_step(
            &deps,
            &emergency,
            &TargetSpec::default(),
            &mut budget,
            &mut history,
        );
        match out {
            AtomicStepOutcome::Completed { summary } => {
                assert!(
                    summary.contains("\"hello\\n\\ng1\""),
                    "汇报证据必须是实际读回的全文: {summary}"
                );
            }
            other => panic!("期望 Completed（插入保留既有内容），实际 {other:?}"),
        }
        assert!(history[0].ok);
        assert!(
            history[0].detail.contains("hello\\n\\ng1"),
            "成功明细引用实际值: {}",
            history[0].detail
        );
    }

    /// Q fail-closed：回读取不到内容（None）→ 必须失败，绝不推断"应该写好了"。
    #[test]
    fn unreadable_value_fails_closed() {
        let deps = test_deps(
            whitelisted_policy(),
            ScriptedDecider::new(
                vec![type_e1("g1")],
                Decision::Done {
                    summary: String::new(),
                },
            ),
            FakeProvider::seq_live(vec![Some("hello"), None]),
            10.0,
            true,
        );
        let emergency = EmergencyStop::shared();
        let mut budget = ActionBudget::new(20);
        let mut history = Vec::new();
        let out = run_atomic_step(
            &deps,
            &emergency,
            &TargetSpec::default(),
            &mut budget,
            &mut history,
        );
        match out {
            AtomicStepOutcome::Failed { error } => {
                assert!(error.contains("取不到"), "读不到必须如实失败: {error}");
            }
            other => panic!("期望 Failed（取不到内容），实际 {other:?}"),
        }
    }

    /// P 语义区分：显式 replace=true 是"替换全文"——期望全文相等判通过；
    /// 实际 != 期望全文则失败。既有内容在这种模式下按声明被替换，不做保留性校验。
    #[test]
    fn replace_all_semantics_checked_by_full_equality() {
        // 替换成功：注入前 hello，注入后全文恰好等于期望 → 通过
        let deps = test_deps(
            whitelisted_policy(),
            ScriptedDecider::new(
                vec![Decision::Act(GuiAction {
                    kind: GuiActionKind::Type,
                    ref_id: Some("e1".into()),
                    payload: Some("g1".into()),
                    replace_all: true,
                })],
                Decision::Done {
                    summary: String::new(),
                },
            ),
            FakeProvider::seq_live(vec![Some("hello\n"), Some("g1")]),
            10.0,
            true,
        );
        let emergency = EmergencyStop::shared();
        let mut budget = ActionBudget::new(20);
        let mut history = Vec::new();
        let out = run_atomic_step(
            &deps,
            &emergency,
            &TargetSpec::default(),
            &mut budget,
            &mut history,
        );
        assert!(
            matches!(out, AtomicStepOutcome::Completed { .. }),
            "显式替换且全文相等应通过: {out:?}"
        );

        // 替换未达成：实际全文 != 期望 → 失败
        let deps = test_deps(
            whitelisted_policy(),
            ScriptedDecider::new(
                vec![Decision::Act(GuiAction {
                    kind: GuiActionKind::Type,
                    ref_id: Some("e1".into()),
                    payload: Some("g1".into()),
                    replace_all: true,
                })],
                Decision::Done {
                    summary: String::new(),
                },
            ),
            FakeProvider::seq_live(vec![Some("hello\n"), Some("g1x")]),
            10.0,
            true,
        );
        let emergency = EmergencyStop::shared();
        let mut budget = ActionBudget::new(20);
        let mut history = Vec::new();
        let out = run_atomic_step(
            &deps,
            &emergency,
            &TargetSpec::default(),
            &mut budget,
            &mut history,
        );
        match out {
            AtomicStepOutcome::Failed { error } => {
                assert!(error.contains("替换语义"), "替换失败要说明语义: {error}");
            }
            other => panic!("期望 Failed（替换未达成），实际 {other:?}"),
        }
    }
}
