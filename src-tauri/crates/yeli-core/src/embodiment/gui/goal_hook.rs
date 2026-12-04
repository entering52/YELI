// CUA ↔ GoalEngine 桥接 — 多步托管挂在既有任务引擎上（设计 §6.5）
//
// GoalEngine（session_loop/goal_engine.rs）已是成熟多步框架（30 步上限 /
// 失败 3 次熔断 / pause-resume-cancel / 检查点恢复），本文件**不另造状态机**，
// 只做两件事：
//   1. 把「CUA 操作步骤」作为 GoalEngine 的一步执行：next_turn_spec 启动 →
//      原子四步（step.rs）→ step_turn_done 回填，失败/熔断/完成语义全部复用引擎；
//   2. 非幂等恢复：接管/暂停后恢复一律**重新取树**，绝不重放历史动作
//      （设计 §7.3 协议）；引擎检查点（goal_checkpoint）天然保证已完成步骤不重跑。
//
// Phase 0 边界：drive_goal 是纯 Rust 驱动器（测试直驱真实 GoalEngine 实例）；
// 接进 session actor（GoalStep 回合调度）是 Phase 1 的接线工作。

use tauri::Manager;

use crate::ai_chat::tools::todo::TodoItem;
use crate::session_loop::goal_engine::{
    GoalEngine, GoalReport, GoalStatus, PauseReason, StepOutcome, StepTurnResult,
};

use super::model::{ActionRecord, TargetSpec};
use super::provider::{AuthorizationProbe, CuaRuntimeDeps};
use super::safety::ActionBudget;
use super::step::{run_atomic_step, AtomicStepOutcome, EmergencyStop, SuspendReason};

/// CUA 任务计划（哪些步骤是 CUA 操作步骤 + 目标窗口）。
///
/// TodoItem 无 kind 字段（wire 形状冻结），Phase 0 用显式 step_id 集合标记；
/// Phase 1 若给 TodoItem 加 kind，这里随之简化。
#[derive(Clone, Debug)]
pub struct CuaStepPlan {
    pub goal_id: String,
    /// 目标窗口定位（安全面校验对象）
    pub target: TargetSpec,
    /// 标记为 CUA 操作步骤的 step_id 集合（不在集合内的步骤走普通 LLM 回合）
    pub cua_step_ids: Vec<String>,
}

/// 驱动结果。
#[derive(Clone, Debug)]
pub enum DriveOutcome {
    /// 目标全部完成（含引擎完成汇报）
    GoalCompleted { report: GoalReport },
    /// 目标被引擎暂停（3 连败熔断 / 原地打转）
    GoalPaused { report: GoalReport },
    /// 用户接管/外部暂停/授权撤销——挂起等 resume（恢复后重新取树）
    Suspended { goal_id: String, reason: String },
    /// 急停中止（任务取消，无残留注入）
    Aborted { goal_id: String, reason: String },
    /// 遇到非 CUA 步骤——需要调用方跑普通 LLM 回合后回调 step_turn_done，
    /// 再重新进入 drive_goal（混合目标支持；Phase 1 接 session actor）
    NeedsChatTurn {
        goal_id: String,
        instruction: String,
    },
}

/// 任务级驱动状态（跨步骤持有：预算 + 动作历史）。
pub struct CuaDriveState {
    pub budget: ActionBudget,
    pub history: Vec<ActionRecord>,
}

impl CuaDriveState {
    pub fn new(max_actions: usize) -> Self {
        Self {
            budget: ActionBudget::new(max_actions),
            history: Vec::new(),
        }
    }
}

/// 驱动一个 GoalEngine 目标：CUA 步骤由原子四步执行，普通步骤交还调用方。
///
/// 前置：目标已 confirm_steps（steps 已写入），status 为 Active/Running。
/// 可重入：Suspended 后外部 resume 再调本函数即从当前步骤继续（重新取树）。
pub fn drive_goal(
    engine: &mut GoalEngine,
    plan: &CuaStepPlan,
    deps: &CuaRuntimeDeps,
    emergency: &EmergencyStop,
    state: &mut CuaDriveState,
) -> DriveOutcome {
    loop {
        // ── 外部状态检查（暂停/取消在步骤间生效；步骤内由 step.rs 三重门负责）──
        let (status, goal_id) = match engine.active.as_ref() {
            Some(a) => (a.status.clone(), a.goal_id.clone()),
            None => {
                return DriveOutcome::Aborted {
                    goal_id: plan.goal_id.clone(),
                    reason: "活跃目标已消失".into(),
                };
            }
        };
        match status {
            GoalStatus::Paused => {
                return DriveOutcome::Suspended {
                    goal_id,
                    reason: "目标已被外部暂停（用户/抢占），恢复后从当前步骤继续".into(),
                };
            }
            GoalStatus::Cancelled => {
                return DriveOutcome::Aborted {
                    goal_id,
                    reason: "目标已被取消".into(),
                };
            }
            GoalStatus::Completed => {
                return DriveOutcome::GoalCompleted {
                    report: rollup_report(engine, &plan.goal_id),
                };
            }
            _ => {}
        }

        // ── 启动下一步（引擎内部标记 in_progress + step_in_flight）──
        let Some(spec) = engine.next_turn_spec() else {
            return DriveOutcome::Aborted {
                goal_id,
                reason: "无可发起的步骤回合（异常兜底）".into(),
            };
        };

        // 当前步骤 id（next_turn_spec 之后 current_step_index 即当前步骤）
        let step_id = engine
            .active
            .as_ref()
            .and_then(|a| a.steps.get(a.current_step_index))
            .map(|s| s.id.clone());

        let is_cua = step_id
            .as_deref()
            .is_some_and(|id| plan.cua_step_ids.iter().any(|x| x == id));
        if !is_cua {
            // ── 普通步骤：交还调用方跑 LLM 回合（混合目标）──
            return DriveOutcome::NeedsChatTurn {
                goal_id,
                instruction: spec.instruction,
            };
        }

        // ── CUA 操作步骤：原子四步（取树→决策→门→执行→回读）──
        let atomic = run_atomic_step(
            deps,
            emergency,
            &plan.target,
            &mut state.budget,
            &mut state.history,
        );
        // 原子结果 → 引擎 StepOutcome（拒绝/失败都走 Failure 通道，
        // 复用引擎同指纹 3 连败熔断语义）
        let step_outcome = match atomic {
            AtomicStepOutcome::Completed { summary } => StepOutcome::Success { output: summary },
            AtomicStepOutcome::Refused { reason } => StepOutcome::Failure {
                tool_name: "gui_action".into(),
                error: format!("拒绝面命中: {}", reason.message()),
            },
            AtomicStepOutcome::Failed { error } => StepOutcome::Failure {
                tool_name: "gui_action".into(),
                error,
            },
            AtomicStepOutcome::Suspended { reason } => {
                // 接管/授权撤销：引擎侧同步暂停（UserPaused：不自动恢复，尊重用户）。
                // 恢复 = 用户 resume + 重新取树（不重放历史动作）。
                let msg = match &reason {
                    SuspendReason::Takeover { idle_secs } => format!(
                        "用户接管（输入空闲 {idle_secs:.2}s 低于阈值），任务挂起；恢复后重新观察界面继续，不重放历史动作"
                    ),
                    SuspendReason::ExternalPaused => "外部暂停".into(),
                    SuspendReason::AuthorizationRevoked => {
                        "CUA 授权已被撤销，任务挂起（重新授权后可继续）".into()
                    }
                };
                let _ = engine.pause(&goal_id, PauseReason::UserPaused, msg.clone());
                return DriveOutcome::Suspended {
                    goal_id,
                    reason: msg,
                };
            }
            AtomicStepOutcome::Aborted { reason } => {
                let _ = engine.cancel(&goal_id);
                return DriveOutcome::Aborted { goal_id, reason };
            }
        };

        // ── 回填引擎（完成/修复/熔断语义复用引擎）──
        match engine.step_turn_done(step_outcome) {
            StepTurnResult::StepDone => continue,
            StepTurnResult::GoalCompleted { report } => {
                return DriveOutcome::GoalCompleted { report };
            }
            StepTurnResult::GoalPaused { report } => {
                return DriveOutcome::GoalPaused { report };
            }
            StepTurnResult::RepairNeeded { .. } => {
                // CUA 语义的"修复" = 换一种方式重试（重新取树、新 ref）：
                // 清 pending_repair 直接重跑当前步骤；再失败由引擎计数，
                // 同指纹 3 连败 → FailureBlocked 熔断（引擎既有语义）。
                if let Some(a) = engine.active.as_mut() {
                    a.pending_repair = None;
                }
                continue;
            }
            StepTurnResult::RetryStep { .. } => {
                // 修复回路对 CUA 不适用（Phase 0 无 LLM 修复回合）——等同重试一次
                if let Some(a) = engine.active.as_mut() {
                    a.pending_retry = None;
                }
                continue;
            }
            StepTurnResult::NoProgress => {
                return DriveOutcome::Aborted {
                    goal_id,
                    reason: "引擎无进展（异常兜底）".into(),
                };
            }
        }
    }
}

/// 完成态汇报（引擎侧 rollup 汇总）。
fn rollup_report(engine: &GoalEngine, fallback_goal_id: &str) -> GoalReport {
    match engine.active.as_ref() {
        Some(a) => GoalReport {
            goal_id: a.goal_id.clone(),
            title: a.title.clone(),
            result_summary: a.rollup.clone(),
            pause_reason: None,
            last_error: None,
            pause_message: None,
        },
        None => GoalReport {
            goal_id: fallback_goal_id.to_string(),
            title: String::new(),
            result_summary: String::new(),
            pause_reason: None,
            last_error: None,
            pause_message: None,
        },
    }
}

/// 构造 CuaStepPlan 的便捷函数（全部步骤都按 CUA 操作步骤执行）。
pub fn plan_for_all_steps(goal_id: &str, steps: &[TodoItem], target: TargetSpec) -> CuaStepPlan {
    CuaStepPlan {
        goal_id: goal_id.to_string(),
        target,
        cua_step_ids: steps.iter().map(|s| s.id.clone()).collect(),
    }
}

/// 授权探测的配置装配（真实实现：读 embodiment.gui.enabled，
/// 每个动作周期重读——"随时可撤销"的运行时表达）。
pub struct ConfigAuthorizationProbe<R: tauri::Runtime> {
    pub app: tauri::AppHandle<R>,
}

impl<R: tauri::Runtime> AuthorizationProbe for ConfigAuthorizationProbe<R> {
    fn is_authorized(&self) -> bool {
        match self.app.try_state::<crate::config::ConfigManager<R>>() {
            Some(cm) => cm.get::<bool>(super::CFG_ENABLED).unwrap_or(false),
            None => false, // 降级态 fail-closed
        }
    }
}

/// 从配置装配策略（生产入口；全部缺省 = 保守拒绝）。
pub fn policy_from_config<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
) -> super::safety::GuiPolicy {
    let read = |key: &str| -> Option<serde_json::Value> {
        app.try_state::<crate::config::ConfigManager<R>>()
            .map(|cm| cm.get_raw(key))
            .filter(|v| !v.is_null())
    };
    let mut p = super::safety::GuiPolicy::default();
    if let Some(v) = read(super::CFG_ALLOWED_APPS) {
        if let Some(arr) = v.as_array() {
            p.allowed_apps = arr
                .iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect();
        }
    }
    if let Some(v) = read(super::CFG_BLOCKED_APPS) {
        if let Some(arr) = v.as_array() {
            p.blocked_apps = arr
                .iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect();
        }
    }
    if let Some(v) = read(super::CFG_MAX_ACTIONS).and_then(|v| v.as_u64()) {
        p.max_actions_per_task = v as usize;
    }
    if let Some(v) = read(super::CFG_REF_TTL).and_then(|v| v.as_u64()) {
        p.ref_ttl_secs = v;
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai_chat::tools::todo::TodoItem;
    use crate::embodiment::gui::provider::Decision;
    use crate::embodiment::gui::step::tests::{
        test_deps, whitelisted_policy, FakeProvider, ScriptedDecider,
    };

    fn todo(id: &str, title: &str) -> TodoItem {
        TodoItem {
            id: id.into(),
            title: title.into(),
            status: "pending".into(),
            order: 0,
            ..Default::default()
        }
    }

    /// 已 confirm_steps（auto_start）的引擎 + 全 CUA 计划。
    fn engine_with_steps(ids: &[&str]) -> (GoalEngine, CuaStepPlan) {
        let mut engine = GoalEngine::new();
        engine.confirm_goal("g1", "s1", "测试目标", "测试目标描述", vec![]);
        let steps: Vec<TodoItem> = ids.iter().map(|i| todo(i, "步骤{i}")).collect();
        engine
            .apply_decomposition("g1", steps.clone())
            .unwrap_or_default();
        engine.confirm_steps("g1", None, true).unwrap_or_default();
        let plan = CuaStepPlan {
            goal_id: "g1".into(),
            target: TargetSpec {
                title_contains: Some("测试".into()),
                process_name: Some("notepad.exe".into()),
            },
            cua_step_ids: ids.iter().map(|s| s.to_string()).collect(),
        };
        (engine, plan)
    }

    fn deps_with(
        script: Vec<Decision>,
        default: Decision,
    ) -> crate::embodiment::gui::provider::CuaRuntimeDeps {
        test_deps(
            whitelisted_policy(),
            ScriptedDecider::new(script, default),
            FakeProvider::new(true, None),
            10.0,
            true,
        )
    }

    #[test]
    fn drive_goal_completes_all_cua_steps() {
        let (mut engine, plan) = engine_with_steps(&["s1", "s2"]);
        let deps = deps_with(
            vec![
                Decision::Done {
                    summary: "步骤1完成".into(),
                },
                Decision::Done {
                    summary: "步骤2完成".into(),
                },
            ],
            Decision::Done {
                summary: String::new(),
            },
        );
        let emergency = EmergencyStop::shared();
        let mut state = CuaDriveState::new(20);
        let out = drive_goal(&mut engine, &plan, &deps, &emergency, &mut state);
        match out {
            DriveOutcome::GoalCompleted { report } => {
                assert_eq!(report.goal_id, "g1");
            }
            other => panic!("期望 GoalCompleted，实际 {other:?}"),
        }
        // 引擎侧终态校验
        let active = engine
            .active
            .as_ref()
            .unwrap_or_else(|| panic!("active 应存在"));
        assert_eq!(active.status, GoalStatus::Completed);
        assert!(active.steps.iter().all(|s| s.status == "completed"));
    }

    #[test]
    fn takeover_suspends_engine_and_resume_continues() {
        let (mut engine, plan) = engine_with_steps(&["s1", "s2"]);
        // 第一轮：步骤 1 决策请求接管 → 引擎应被暂停（UserPaused）
        let deps = deps_with(
            vec![Decision::Takeover {
                reason: "界面不明".into(),
            }],
            Decision::Done {
                summary: String::new(),
            },
        );
        let emergency = EmergencyStop::shared();
        let mut state = CuaDriveState::new(20);
        let out = drive_goal(&mut engine, &plan, &deps, &emergency, &mut state);
        match out {
            DriveOutcome::Suspended { reason, .. } => {
                assert!(reason.contains("接管"), "{reason}");
            }
            other => panic!("期望 Suspended，实际 {other:?}"),
        }
        let active = engine
            .active
            .as_ref()
            .unwrap_or_else(|| panic!("active 应存在"));
        assert_eq!(active.status, GoalStatus::Paused);
        assert_eq!(active.pause_reason, Some(PauseReason::UserPaused));

        // 用户 resume 后重新驱动：从当前步骤继续（重新取树，不重放）
        engine.resume("g1").unwrap_or_default();
        let deps2 = deps_with(
            vec![
                Decision::Done {
                    summary: "步骤1完成".into(),
                },
                Decision::Done {
                    summary: "步骤2完成".into(),
                },
            ],
            Decision::Done {
                summary: String::new(),
            },
        );
        let out2 = drive_goal(&mut engine, &plan, &deps2, &emergency, &mut state);
        assert!(
            matches!(out2, DriveOutcome::GoalCompleted { .. }),
            "{out2:?}"
        );
    }

    #[test]
    fn mixed_goal_yields_chat_turn_for_non_cua_step() {
        // s1 是 CUA 步骤，s2 是普通步骤 → 第二步交还调用方跑 LLM 回合
        let (mut engine, _) = engine_with_steps(&["s1", "s2"]);
        let plan = CuaStepPlan {
            goal_id: "g1".into(),
            target: TargetSpec {
                title_contains: Some("测试".into()),
                process_name: Some("notepad.exe".into()),
            },
            cua_step_ids: vec!["s1".into()], // 仅 s1 标记 CUA
        };
        let deps = deps_with(
            vec![Decision::Done {
                summary: "CUA 步骤完成".into(),
            }],
            Decision::Done {
                summary: String::new(),
            },
        );
        let emergency = EmergencyStop::shared();
        let mut state = CuaDriveState::new(20);
        let out = drive_goal(&mut engine, &plan, &deps, &emergency, &mut state);
        match out {
            DriveOutcome::NeedsChatTurn { instruction, .. } => {
                assert!(!instruction.is_empty(), "应带回步骤指令");
            }
            other => panic!("期望 NeedsChatTurn，实际 {other:?}"),
        }
        // 调用方跑完 LLM 回合后回填：最后一步 → GoalCompleted
        let result = engine.step_turn_done(StepOutcome::Success {
            output: "普通步骤完成".into(),
        });
        assert!(
            matches!(result, StepTurnResult::GoalCompleted { .. }),
            "{result:?}"
        );
    }

    #[test]
    fn emergency_abort_cancels_goal() {
        let (mut engine, plan) = engine_with_steps(&["s1"]);
        let deps = deps_with(
            vec![],
            Decision::Done {
                summary: String::new(),
            },
        );
        let emergency = EmergencyStop::shared();
        emergency.trigger("测试急停");
        let mut state = CuaDriveState::new(20);
        let out = drive_goal(&mut engine, &plan, &deps, &emergency, &mut state);
        match out {
            DriveOutcome::Aborted { reason, .. } => assert!(reason.contains("急停"), "{reason}"),
            other => panic!("期望 Aborted，实际 {other:?}"),
        }
        let active = engine
            .active
            .as_ref()
            .unwrap_or_else(|| panic!("active 应存在"));
        assert_eq!(active.status, GoalStatus::Cancelled, "急停必须取消目标");
    }
}
