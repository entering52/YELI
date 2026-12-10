// L3 Agent 核心层 — SessionLoop GoalEngine（L2 完整目标驱动）
// 职责: 目标状态机 + 多暂停栈 + 失败指纹 + goal 级 stationarity（纯 Rust，无 tauri 依赖）
// 规则: R8.6.4（文件头注释）, R2.2.1（禁止 unwrap/expect/panic）
// 设计见 docs/SESSIONLOOP_L2_GOALENGINE_DESIGN.md §2/§4/§5/§7。
//
// 关键决策：
// - **TodoStore 步骤为投影**：GoalEngine 持有 `steps: Vec<TodoItem>`（sidecar），actor 每次
//   状态变更后经 `TodoStore.apply()` 镜像（G7，无 goal://step_update 独立事件）。
// - **多暂停栈 VecDeque**（栈深 MAX_PAUSED_GOALS=3）：压栈保留原 pause_reason（UserPaused /
//   FailureBlocked 不自动恢复，尊重用户意图）；仅 Running/Active 目标被抢占时标 Preempted。
// - **失败指纹** = 工具名 + 错误规范化 hash；同指纹连续累加，异指纹重置为 1；修复尝试成功
//   不重置计数（否则同错误永远到不了 3 连败，守卫形同虚设）。
// - 本文件不调用 run_chat_stream（单环不变量 §9.3：goal 钩子只投事件/调度）。

use std::collections::VecDeque;
use std::hash::{Hash, Hasher};
use std::time::Instant;

use ts_rs::TS;

use crate::ai_chat::tools::todo::TodoItem;
use crate::ai_chat::types::TurnKind;
// 截断摘要（UTF-8 字符边界安全，超长附 …）
use crate::runtime::history::truncate_str as truncate_summary;

/// goal_control 请求参数（execute_goal_control → commands::try_goal_control →
/// RuntimeState::try_goal_control 全链透传；收敛参数 arity，clippy::too_many_arguments）。
#[derive(Clone, Debug)]
pub struct GoalControlRequest {
    pub session_id: String,
    /// self-控制防护判定用（GoalStep 回合禁自行 pause/cancel/skip）。
    pub turn_kind: TurnKind,
    pub action: GoalControlAction,
    pub goal_id: String,
    pub step_id: Option<String>,
    /// pause/cancel 必填（记录与汇报用），由 goal_control 工具侧校验。
    pub reason: Option<String>,
}

/// 多暂停目标栈栈深（满时压栈前弹出最旧快照，旧目标视为放弃）。
pub const MAX_PAUSED_GOALS: usize = 3;
/// 拆解步骤数上限（质量护栏，非有界性）。
pub const MAX_GOAL_STEPS: usize = 30;
/// 同错误连续失败次数阈值（≥ 3 → Paused(FailureBlocked) + 目标感知汇报）。
pub const FAILURE_THRESHOLD: u32 = 3;
/// goal 级 stationarity：同工具序列 hash 连续次数。
pub const STATIONARITY_STOP: u32 = 4; // 4 次 noop 停
pub const STATIONARITY_REMIND: u32 = 8; // 8 次提醒
pub const STATIONARITY_HARD_STOP: u32 = 16; // 16 次硬停

/// goal_control 工具 action（wire：resume/pause/skip_step/cancel）。
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GoalControlAction {
    Resume,
    Pause,
    SkipStep,
    Cancel,
}

impl GoalControlAction {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "resume" => Some(Self::Resume),
            "pause" => Some(Self::Pause),
            "skip_step" => Some(Self::SkipStep),
            "cancel" => Some(Self::Cancel),
            _ => None,
        }
    }
}

/// 目标状态（sidecar 内存态；wire 经 `goal://state` 广播）。
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub enum GoalStatus {
    Active,
    Running,
    Paused,
    Completed,
    Cancelled,
}

impl GoalStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            GoalStatus::Active => "Active",
            GoalStatus::Running => "Running",
            GoalStatus::Paused => "Paused",
            GoalStatus::Completed => "Completed",
            GoalStatus::Cancelled => "Cancelled",
        }
    }
}

/// 暂停原因（每次 Paused 必须记录；wire 结构化对象）。
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub enum PauseReason {
    /// 新目标抢占，可自动恢复
    Preempted,
    /// 用户手动暂停（UI / goal_control pause），不可自动恢复
    UserPaused,
    /// 同错误 3 连败，不可自动恢复（需用户显式指示）
    FailureBlocked,
}

impl PauseReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            PauseReason::Preempted => "Preempted",
            PauseReason::UserPaused => "UserPaused",
            PauseReason::FailureBlocked => "FailureBlocked",
        }
    }
}

/// 步骤回合类型（normal 步骤执行 vs 修复尝试回合）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum InFlightKind {
    Step,
    Repair,
}

/// 单个目标的状态（sidecar 字段，设计 §7 逐字段）。
#[derive(Clone, Debug)]
pub struct GoalState {
    pub goal_id: String,
    pub title: String,
    /// 用户原目标描述
    pub description: String,
    pub session_id: String,
    pub status: GoalStatus,
    pub pause_reason: Option<PauseReason>,
    pub consecutive_failures: u32,
    pub last_error_fingerprint: Option<u64>,
    pub last_error: Option<String>,
    /// 前序步骤结果摘要（目标上下文载体）
    pub rollup: String,
    /// goal 级 stationarity 工具序列指纹（只哈希工具名序列，不哈希 args）
    pub seq_hashes: VecDeque<u64>,
    /// 步骤镜像（TodoStore plan steps 的 sidecar 投影）
    pub steps: Vec<TodoItem>,
    /// 下一步执行索引
    pub current_step_index: usize,
    /// 是否有一个步骤回合正在运行
    pub step_in_flight: bool,
    /// 当前在飞回合类型
    pub in_flight_kind: Option<InFlightKind>,
    /// 步骤失败后待发起修复尝试回合（Some(修复上下文)）
    pub pending_repair: Option<String>,
    /// 修复成功后待重试原步骤（Some(改进后的步骤指令 override)）
    pub pending_retry: Option<String>,
    /// 拆解结果（goal_confirm 后 → apply_decomposition 填充；confirm_steps 消费）
    pub pending_steps: Option<Vec<TodoItem>>,
    /// 暂停时记录的具体原因文本（wire goal://state reason.message）
    pub pause_message: Option<String>,
}

/// 被抢占目标快照（含 TodoStore 步骤，恢复时重写 plan）。
#[derive(Clone, Debug)]
pub struct PausedGoal {
    pub snapshot: GoalState,
    /// 压栈前 TodoStore 的步骤快照（恢复时重写 TodoStore plan）
    pub steps: Vec<TodoItem>,
    pub paused_at: Instant,
}

/// 下一次要发起的 GoalStep 回合规格。
#[derive(Clone, Debug)]
pub struct StepTurnSpec {
    pub kind: InFlightKind,
    /// GoalStep 回合的 user 消息（步骤指令 / 修复上下文）
    pub instruction: String,
}

/// 目标级完成/暂停汇报（模板引导 + LLM 自由组织语言）。
#[derive(Clone, Debug)]
pub struct GoalReport {
    pub goal_id: String,
    pub title: String,
    /// 完成：结果摘要；暂停：步骤 + 错误信息
    pub result_summary: String,
    pub pause_reason: Option<PauseReason>,
    pub last_error: Option<String>,
    pub pause_message: Option<String>,
}

/// `step_turn_done` 的返回（actor 据此驱动下一步）。
#[derive(Clone, Debug)]
pub enum StepTurnResult {
    /// 步骤完成，可继续下一步
    StepDone,
    /// 步骤失败（< 3 连败），需要一次修复尝试回合
    RepairNeeded { reason: String },
    /// 修复成功 → 按新指令重试原步骤
    RetryStep { instruction: String },
    /// 目标全部步骤完成 → 生成完成汇报
    GoalCompleted { report: GoalReport },
    /// 同错误 3 连败 → 暂停 + 目标感知汇报
    GoalPaused { report: GoalReport },
    /// 目标无下一步（异常兜底）
    NoProgress,
}

/// 步骤回合完成结果（actor 传入）。
#[derive(Clone, Debug)]
pub enum StepOutcome {
    Success { output: String },
    Failure { tool_name: String, error: String },
}

/// stationarity 判定结果。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum StationarityAction {
    Continue,
    Stop,
    Remind,
    HardStop,
}

/// GoalEngine — SessionLoop 内存 sidecar（单 actor 内，无锁；外部经 Arc<Mutex> 访问）。
#[derive(Clone, Debug, Default)]
pub struct GoalEngine {
    pub active: Option<GoalState>,
    pub paused_goals: VecDeque<PausedGoal>,
}

impl GoalEngine {
    pub fn new() -> Self {
        Self {
            active: None,
            paused_goals: VecDeque::new(),
        }
    }

    /// Phase 11: 从检查点恢复 active 目标（Session::spawn 启动恢复）。
    /// spawn 时内存 active 必为空；防御性处理——已有 active 时不覆盖。
    pub fn restore_from_checkpoint(
        &mut self,
        cp: crate::session_loop::goal_checkpoint::GoalCheckpoint,
    ) {
        if self.active.is_some() {
            return;
        }
        self.active = Some(cp.to_goal_state());
    }

    // ──────────────────────────────────────────────
    // 发起流程（§3）
    // ──────────────────────────────────────────────

    /// goal_confirm：有活跃/暂停目标时压栈（Preempted），新目标覆盖为 active。
    /// `current_steps` = TodoStore 当前 plan steps（旧目标恢复时重写 plan 用）。
    /// 返回 true = 有旧目标被抢占压栈。
    ///
    /// P0：终态目标（Completed/Cancelled）无继续价值——**不压栈**、直接让位给新目标
    /// （否则会以 Preempted 名义复活并重新执行已完成的/被用户取消的步骤）。
    pub fn confirm_goal(
        &mut self,
        goal_id: &str,
        session_id: &str,
        title: &str,
        description: &str,
        current_steps: Vec<TodoItem>,
    ) -> bool {
        // 仅非终态旧目标才压栈（终态目标覆盖即可，不产生 Preempted 槽位）
        let preempted = match self.active.as_ref() {
            Some(a) => !matches!(a.status, GoalStatus::Completed | GoalStatus::Cancelled),
            None => false,
        };
        if preempted {
            if let Some(mut prev) = self.active.take() {
                // 压栈保留原 pause_reason：UserPaused / FailureBlocked 不自动恢复；
                // Running/Active（未被用户主动暂停）→ Preempted。
                if prev.pause_reason.is_none() {
                    prev.pause_reason = Some(PauseReason::Preempted);
                }
                prev.status = GoalStatus::Paused;
                if self.paused_goals.len() >= MAX_PAUSED_GOALS {
                    // 栈满：弹出最旧快照（旧目标视为放弃，调用方记日志）
                    self.paused_goals.pop_front();
                }
                self.paused_goals.push_back(PausedGoal {
                    snapshot: prev,
                    steps: current_steps,
                    paused_at: Instant::now(),
                });
            }
        }
        self.active = Some(GoalState {
            goal_id: goal_id.to_string(),
            title: title.to_string(),
            description: description.to_string(),
            session_id: session_id.to_string(),
            status: GoalStatus::Active,
            pause_reason: None,
            consecutive_failures: 0,
            last_error_fingerprint: None,
            last_error: None,
            rollup: String::new(),
            seq_hashes: VecDeque::new(),
            steps: Vec::new(),
            current_step_index: 0,
            step_in_flight: false,
            in_flight_kind: None,
            pending_repair: None,
            pending_retry: None,
            pending_steps: None,
            pause_message: None,
        });
        preempted
    }

    /// 校验拆解步骤（JSON 合法 + 1..=30 + 标题非空）。
    pub fn validate_steps(steps: &[TodoItem]) -> Result<(), String> {
        if steps.is_empty() {
            return Err("拆解结果没有步骤".into());
        }
        if steps.len() > MAX_GOAL_STEPS {
            return Err(format!(
                "拆解步骤数 {} 超过上限 {}",
                steps.len(),
                MAX_GOAL_STEPS
            ));
        }
        for s in steps {
            if s.title.trim().is_empty() {
                return Err("存在标题为空的步骤".into());
            }
        }
        // 缺陷 G（realtest3）：步骤 id 必须唯一——共用 id 会让失败步骤无法推进、
        // goal_control 只能反复报"目标不存在"。计划校验期直接拒绝。
        let mut seen = std::collections::HashSet::new();
        for (i, s) in steps.iter().enumerate() {
            if !seen.insert(&s.id) {
                return Err(format!(
                    "第 {} 个步骤与之前的步骤共用 id（{}）——步骤 id 必须唯一",
                    i + 1,
                    s.id
                ));
            }
        }
        Ok(())
    }

    /// 拆解完成：校验并暂存 pending_steps（等待 goal_confirm_steps 消费）。
    pub fn apply_decomposition(
        &mut self,
        goal_id: &str,
        steps: Vec<TodoItem>,
    ) -> Result<(), String> {
        Self::validate_steps(&steps)?;
        let active = self
            .active
            .as_mut()
            .ok_or_else(|| "无活跃目标".to_string())?;
        if active.goal_id != goal_id {
            return Err(format!("goal_id 不匹配: 活跃目标 {}", active.goal_id));
        }
        // 拆解期间目标可能已被新目标抢占 → 拒绝（decomposition 结果作废）
        if active.status != GoalStatus::Active || active.pending_steps.is_some() {
            return Err("目标已不再处于拆解等待态".into());
        }
        active.pending_steps = Some(steps);
        Ok(())
    }

    /// goal_confirm_steps：写 plan（Actor 负责 TodoStore）→ Active/Running。
    /// steps 为编辑后数组时重置 sidecar（rollup/failures/fingerprint/seq_hashes）。
    /// 返回最终步骤（TodoStore plan 写入依据）。
    pub fn confirm_steps(
        &mut self,
        goal_id: &str,
        steps: Option<Vec<TodoItem>>,
        auto_start: bool,
    ) -> Result<Vec<TodoItem>, String> {
        let active = self
            .active
            .as_mut()
            .ok_or_else(|| "无活跃目标".to_string())?;
        if active.goal_id != goal_id {
            return Err(format!("goal_id 不匹配: 活跃目标 {}", active.goal_id));
        }
        let final_steps = match steps {
            Some(edited) => {
                // 编辑后 sidecar 重置：步骤集已变化，旧计数与摘要不再适用（目标尚未执行，重置无损失）
                active.rollup.clear();
                active.consecutive_failures = 0;
                active.last_error_fingerprint = None;
                active.last_error = None;
                active.seq_hashes.clear();
                Self::validate_steps(&edited)?;
                edited
            }
            None => active
                .pending_steps
                .take()
                .ok_or_else(|| "尚未完成拆解（无待确认步骤）".to_string())?,
        };
        active.steps = final_steps.clone();
        active.pending_steps = None;
        active.current_step_index = 0;
        active.step_in_flight = false;
        active.in_flight_kind = None;
        active.pending_repair = None;
        active.pending_retry = None;
        active.pause_message = None;
        active.status = if auto_start {
            GoalStatus::Running
        } else {
            GoalStatus::Active
        };
        Ok(final_steps)
    }

    // ──────────────────────────────────────────────
    // 执行循环（§4/§5）
    // ──────────────────────────────────────────────

    /// 构造下一次 GoalStep 回合（normal step / repair / retry）。无则可发起回合返回 None。
    /// 优先级：pending_retry（修复后重试）> pending_repair（失败修复）> 下一步骤。
    pub fn next_turn_spec(&mut self) -> Option<StepTurnSpec> {
        let active = self.active.as_mut()?;
        if active.step_in_flight {
            return None;
        }
        if !matches!(active.status, GoalStatus::Active | GoalStatus::Running) {
            return None;
        }
        // 1) 修复成功 → 重试原步骤（override 指令）
        if let Some(instr) = active.pending_retry.take() {
            active.step_in_flight = true;
            active.in_flight_kind = Some(InFlightKind::Step);
            active.status = GoalStatus::Running;
            // 步骤开始执行 → in_progress
            if active.current_step_index < active.steps.len() {
                active.steps[active.current_step_index].status = "in_progress".to_string();
            }
            return Some(StepTurnSpec {
                kind: InFlightKind::Step,
                instruction: instr,
            });
        }
        // 2) 步骤失败（< 3 连败）→ 修复尝试回合
        if let Some(ctx) = active.pending_repair.take() {
            active.step_in_flight = true;
            active.in_flight_kind = Some(InFlightKind::Repair);
            active.status = GoalStatus::Running;
            return Some(StepTurnSpec {
                kind: InFlightKind::Repair,
                instruction: ctx,
            });
        }
        // 3) 正常下一步
        let idx = active.current_step_index;
        if idx < active.steps.len() {
            let step = active.steps[idx].clone();
            active.step_in_flight = true;
            active.in_flight_kind = Some(InFlightKind::Step);
            active.status = GoalStatus::Running;
            // 步骤开始执行 → in_progress（前端计划卡 ◐；此前执行中仍显示 pending ○）
            active.steps[idx].status = "in_progress".to_string();
            return Some(StepTurnSpec {
                kind: InFlightKind::Step,
                instruction: build_step_instruction(active, &step),
            });
        }
        None
    }

    /// 步骤回合完成（GoalStep 回合结束，actor 调用）。
    pub fn step_turn_done(&mut self, outcome: StepOutcome) -> StepTurnResult {
        let Some(active) = self.active.as_mut() else {
            return StepTurnResult::NoProgress;
        };
        // 目标已终结（用户取消/完成）→ 忽略迟到的回合结果（goal_cancel 已清 in-flight）
        if matches!(active.status, GoalStatus::Cancelled | GoalStatus::Completed) {
            active.step_in_flight = false;
            active.in_flight_kind = None;
            return StepTurnResult::NoProgress;
        }
        // I2：in-flight 已被外部暂停/取消清掉（pause/cancel 置 step_in_flight=false + kind=None）
        // → 迟到的回合结果是「用户暂停/取消」而非本步骤失败，不计数、不改步骤状态。
        // 正常 actor 流：next_turn_spec 启动步骤时置 step_in_flight=true + kind=Some；
        // 未经 next_turn_spec 直接调本方法（测试捷径）也会在此短路——测试须遵循真实流程。
        if !active.step_in_flight && active.in_flight_kind.is_none() {
            return StepTurnResult::NoProgress;
        }
        let kind = active.in_flight_kind.take().unwrap_or(InFlightKind::Step);
        active.step_in_flight = false;
        match outcome {
            StepOutcome::Success { output } => match kind {
                InFlightKind::Repair => {
                    // 修复尝试成功 → 按新指令重试同一步骤（不重置失败计数）。
                    // P0-2：重试指令必须携带完整步骤上下文（目标/rollup/步骤标题+id）——
                    // 此前只拼修复分析文本，重试回合不知道「当前步骤」是什么（失忆）。
                    let step_idx = active.current_step_index;
                    let step = active.steps.get(step_idx).cloned();
                    let base = match &step {
                        Some(s) => build_step_instruction(active, s),
                        None => format!(
                            "[目标执行] 目标「{}」：{}\n",
                            active.title, active.description
                        ),
                    };
                    let instruction = format!(
                        "{}\n\n上一修复回合的分析与改进方案：\n{}\n\n请根据该方案重新执行上面的步骤。不要重复分析，直接继续执行。",
                        base,
                        truncate_summary(&output, 2000)
                    );
                    active.pending_retry = Some(instruction.clone());
                    StepTurnResult::RetryStep { instruction }
                }
                InFlightKind::Step => self.record_step_success(output),
            },
            StepOutcome::Failure { tool_name, error } => match kind {
                InFlightKind::Repair => self.record_repair_failure(tool_name, error),
                InFlightKind::Step => self.record_step_failure(tool_name, error),
            },
        }
    }

    /// 步骤成功：标记 completed + output + rollup 更新 + 推进索引。
    /// 全部完成 → Completed + GoalReport。
    /// 成功即清零失败计数——「连续失败」的语义是失败之间不得有成功；
    /// 否则三个不同步骤各失败一次（期间均有成功）会累计成假 3 连败误暂停。
    fn record_step_success(&mut self, output: String) -> StepTurnResult {
        let Some(active) = self.active.as_mut() else {
            return StepTurnResult::NoProgress;
        };
        // 步骤最终成功：重置失败链（修复成功→重试→成功 同样在此清零；修复成功本身不重置）
        active.consecutive_failures = 0;
        active.last_error_fingerprint = None;
        active.last_error = None;
        let idx = active.current_step_index;
        if idx >= active.steps.len() {
            return StepTurnResult::NoProgress;
        }
        let title = active.steps[idx].title.clone();
        active.steps[idx].status = "completed".to_string();
        active.steps[idx].output = Some(truncate_summary(&output, 2000));
        active.rollup.push_str(&format!(
            "- {}: {}\n",
            title,
            truncate_summary(&output, 500)
        ));
        active.current_step_index += 1;
        if active.current_step_index >= active.steps.len() {
            active.status = GoalStatus::Completed;
            let report = GoalReport {
                goal_id: active.goal_id.clone(),
                title: active.title.clone(),
                result_summary: format!(
                    "目标「{}」的所有步骤已完成。完成结果摘要：\n{}",
                    active.title,
                    if active.rollup.trim().is_empty() {
                        "（无步骤摘要）".to_string()
                    } else {
                        active.rollup.clone()
                    }
                ),
                pause_reason: None,
                last_error: None,
                pause_message: None,
            };
            StepTurnResult::GoalCompleted { report }
        } else {
            StepTurnResult::StepDone
        }
    }

    /// 步骤失败：指纹判定 + 3 连败暂停 / <3 修复。
    fn record_step_failure(&mut self, tool_name: String, error: String) -> StepTurnResult {
        self.record_failure_inner(tool_name, error)
    }

    /// 修复尝试失败：视为步骤再次失败（继续计数）。
    fn record_repair_failure(&mut self, tool_name: String, error: String) -> StepTurnResult {
        self.record_failure_inner(tool_name, error)
    }

    fn record_failure_inner(&mut self, tool_name: String, error: String) -> StepTurnResult {
        let Some(active) = self.active.as_mut() else {
            return StepTurnResult::NoProgress;
        };
        // P0-1 ②：LLM 报告失败（llm_reported）的指纹只看工具名——错误文本每次不同
        // （「无法完成：原因 A/B/C」），按全文哈希会让 3 连败守卫永不触发、修复回合死循环。
        // 语义：LLM 反复自述失败 = 同一种失败（根本做不到），按工具名稳定累计。
        let fp = if tool_name.starts_with("llm_") {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            tool_name.hash(&mut hasher);
            hasher.finish()
        } else {
            Self::fingerprint(&tool_name, &error)
        };
        if active.last_error_fingerprint == Some(fp) {
            active.consecutive_failures = active.consecutive_failures.saturating_add(1);
        } else {
            active.consecutive_failures = 1;
            active.last_error_fingerprint = Some(fp);
        }
        active.last_error = Some(error.clone());
        let idx = active.current_step_index;
        let step_title = if idx < active.steps.len() {
            active.steps[idx].status = "failed".to_string();
            active.steps[idx].title.clone()
        } else {
            "当前步骤".to_string()
        };
        if active.consecutive_failures >= FAILURE_THRESHOLD {
            active.status = GoalStatus::Paused;
            active.pause_reason = Some(PauseReason::FailureBlocked);
            let msg = format!(
                "步骤「{}」连续失败 {} 次（同错误）。错误信息：{}",
                step_title,
                active.consecutive_failures,
                truncate_summary(&error, 500)
            );
            active.pause_message = Some(msg.clone());
            let report = GoalReport {
                goal_id: active.goal_id.clone(),
                title: active.title.clone(),
                result_summary: format!(
                    "目标「{}」暂停。暂停原因：{}\n错误信息：{}\n请向用户汇报暂停情况，并说明可以如何继续（继续重试 / 跳过该步骤 / 调整步骤 / 取消目标）。",
                    active.title, msg, truncate_summary(&error, 500)
                ),
                pause_reason: Some(PauseReason::FailureBlocked),
                last_error: Some(truncate_summary(&error, 500)),
                pause_message: Some(msg),
            };
            StepTurnResult::GoalPaused { report }
        } else {
            let reason = format!(
                "步骤「{}」失败（连续 {} 次同错误）。错误信息：{}",
                step_title,
                active.consecutive_failures,
                truncate_summary(&error, 500)
            );
            active.pending_repair = Some(build_repair_prompt(active, &error));
            StepTurnResult::RepairNeeded { reason }
        }
    }

    /// 失败指纹：工具名 + 错误文本规范化 hash（同错误判定依据）。
    pub fn fingerprint(tool_name: &str, error: &str) -> u64 {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        tool_name.hash(&mut hasher);
        normalize_error(error).hash(&mut hasher);
        hasher.finish()
    }

    // ──────────────────────────────────────────────
    // goal 级 stationarity（§6）
    // ──────────────────────────────────────────────

    /// 记录一回合的工具序列指纹（只哈希工具名序列，不哈希 args）。
    /// 同指纹连续：4 次停 / 8 次提醒 / 16 次硬停。
    pub fn record_tool_sequence(&mut self, goal_id: &str, hash: u64) -> StationarityAction {
        let Some(active) = self.active.as_mut() else {
            return StationarityAction::Continue;
        };
        if active.goal_id != goal_id {
            return StationarityAction::Continue;
        }
        active.seq_hashes.push_back(hash);
        while active.seq_hashes.len() > STATIONARITY_HARD_STOP as usize {
            active.seq_hashes.pop_front();
        }
        let trailing = active
            .seq_hashes
            .iter()
            .rev()
            .take_while(|h| **h == hash)
            .count() as u32;
        match trailing {
            n if n >= STATIONARITY_HARD_STOP => {
                // 硬停：取消目标（原地打转到极值）
                let msg = format!(
                    "目标在原地打转（相同工具序列重复 {} 次），已强制停止。",
                    trailing
                );
                active.status = GoalStatus::Cancelled;
                active.pause_message = Some(msg.clone());
                // 清 in-flight：迟到的回合结果不再处理（I2 短路兜底）
                active.step_in_flight = false;
                active.in_flight_kind = None;
                StationarityAction::HardStop
            }
            n if n >= STATIONARITY_REMIND => StationarityAction::Remind,
            n if n >= STATIONARITY_STOP => {
                // 停：暂停目标，等用户指示
                active.status = GoalStatus::Paused;
                active.pause_reason = Some(PauseReason::FailureBlocked);
                let msg = format!(
                    "目标在原地打转（相同工具序列重复 {} 次），已暂停，等待你的指示。",
                    trailing
                );
                active.pause_message = Some(msg.clone());
                // 清 in-flight：迟到的回合结果不再处理（I2 短路兜底）
                active.step_in_flight = false;
                active.in_flight_kind = None;
                StationarityAction::Stop
            }
            _ => StationarityAction::Continue,
        }
    }

    // ──────────────────────────────────────────────
    // 控制命令（§8）
    // ──────────────────────────────────────────────

    /// 暂停（UserPaused / 外部）。若目标已在 Running，应取消运行中回合（actor 负责）。
    pub fn pause(
        &mut self,
        goal_id: &str,
        reason: PauseReason,
        message: impl Into<String>,
    ) -> Result<(), String> {
        let active = self
            .active
            .as_mut()
            .ok_or_else(|| "无活跃目标".to_string())?;
        if active.goal_id != goal_id {
            return Err(format!("目标不存在或非活跃: {}", goal_id));
        }
        if active.status == GoalStatus::Completed || active.status == GoalStatus::Cancelled {
            return Err("目标已终结，无法暂停".to_string());
        }
        active.status = GoalStatus::Paused;
        active.pause_reason = Some(reason);
        active.pause_message = Some(message.into());
        // 暂停时当前步骤回退为 pending（回合被中断，未完成）
        if active.step_in_flight {
            let idx = active.current_step_index;
            if idx < active.steps.len() {
                active.steps[idx].status = "pending".to_string();
            }
            active.step_in_flight = false;
            active.in_flight_kind = None;
        }
        Ok(())
    }

    /// 恢复（UI / goal_control resume）：Paused → Running（或 Active 未开始 → Running）。
    pub fn resume(&mut self, goal_id: &str) -> Result<(), String> {
        let active = self
            .active
            .as_mut()
            .ok_or_else(|| "无活跃目标".to_string())?;
        if active.goal_id != goal_id {
            return Err(format!("目标不存在或非活跃: {}", goal_id));
        }
        if active.status == GoalStatus::Completed || active.status == GoalStatus::Cancelled {
            return Err("目标已终结，无法恢复".to_string());
        }
        active.status = GoalStatus::Running;
        active.pause_reason = None;
        active.pause_message = None;
        active.pending_repair = None;
        active.pending_retry = None;
        Ok(())
    }

    /// 取消（用户 cancel / goal_control cancel）：未执行步骤标 cancelled + 状态 Cancelled。
    pub fn cancel(&mut self, goal_id: &str) -> Result<(), String> {
        let active = self
            .active
            .as_mut()
            .ok_or_else(|| "无活跃目标".to_string())?;
        if active.goal_id != goal_id {
            return Err(format!("目标不存在或非活跃: {}", goal_id));
        }
        if active.status == GoalStatus::Completed || active.status == GoalStatus::Cancelled {
            return Err("目标已终结，无法取消".to_string());
        }
        active.status = GoalStatus::Cancelled;
        active.pause_reason = None;
        active.pause_message = None;
        for s in active.steps.iter_mut() {
            if s.status != "completed" {
                s.status = "cancelled".to_string();
            }
        }
        active.step_in_flight = false;
        active.in_flight_kind = None;
        active.pending_repair = None;
        active.pending_retry = None;
        Ok(())
    }

    /// 跳过当前步骤（用户显式指示）：标 cancelled + 从步骤队列移除，继续下一步。
    pub fn skip_step(&mut self, goal_id: &str) -> Result<(), String> {
        let active = self
            .active
            .as_mut()
            .ok_or_else(|| "无活跃目标".to_string())?;
        if active.goal_id != goal_id {
            return Err(format!("目标不存在或非活跃: {}", goal_id));
        }
        if active.status == GoalStatus::Completed || active.status == GoalStatus::Cancelled {
            return Err("目标已终结，无法跳过".to_string());
        }
        let idx = active.current_step_index;
        if idx >= active.steps.len() {
            return Err("没有可跳过的步骤".to_string());
        }
        // 跳过：标 cancelled 并从队列移除（后续步骤基于不完整前置结果的风险由用户决策承担）
        active.steps.remove(idx);
        active.step_in_flight = false;
        active.in_flight_kind = None;
        active.pending_repair = None;
        active.pending_retry = None;
        active.status = GoalStatus::Running;
        // 若跳过的是最后一步 → 完成
        if active.current_step_index >= active.steps.len() {
            active.status = GoalStatus::Completed;
        }
        Ok(())
    }

    // ──────────────────────────────────────────────
    // 自动恢复（§4 心跳泵）
    // ──────────────────────────────────────────────

    /// 双 lane 抢占恢复（2026-08-25）：active 目标因**用户消息到达**被抢占暂停
    /// （Preempted，仍在 active 槽——与 `snapshot_active` 压栈的 Preempted 不同）
    /// → 用户回合结束后泵自动恢复 Running，被中断步骤（pause 已回退 pending）重跑。
    /// UserPaused（用户明确说停）/ FailureBlocked（打转熔断）不自动恢复——尊重暂停语义。
    /// 返回恢复的 goal_id（None = 无可恢复）。
    pub fn resume_preempted_active(&mut self) -> Option<String> {
        let active = self.active.as_mut()?;
        if active.status != GoalStatus::Paused {
            return None;
        }
        if active.pause_reason != Some(PauseReason::Preempted) {
            return None;
        }
        active.status = GoalStatus::Running;
        active.pause_reason = None;
        active.pause_message = None;
        Some(active.goal_id.clone())
    }

    /// 自动恢复**最近暂停的 Preempted 目标**（栈顶优先；UserPaused / FailureBlocked 不自动恢复）。
    /// 已恢复的目标直接置为 active（status Running）；返回 `(恢复后目标, TodoStore 步骤快照)`，
    /// 调用方负责用快照重写 TodoStore plan（恢复最近暂停目标必须重建 plan）。
    ///
    /// **P0 门控**：仅当当前 active 为空或已终结（Completed/Cancelled）时才恢复——
    /// 非终态 active（Active 等拆解/确认、Running、Paused）一律不自动恢复。
    /// 否则「刚确认的新目标在下一个心跳被秒杀、旧目标复活」必现（此前无条件覆盖 active）。
    ///
    /// **I3**：Active 未确认目标（拆解完成但未 confirm_steps，TodoStore 快照可能空/陈旧）被抢占时，
    /// 从 `pending_steps`（真实拆解）恢复步骤，避免恢复后无下一步卡 Running 或执行陈旧步骤。
    pub fn auto_resume_paused(&mut self) -> Option<(GoalState, Vec<TodoItem>)> {
        // P0 门控：active 非终态时禁止恢复（新目标/暂停目标优先，不被旧目标挤掉）
        match self.active.as_ref() {
            Some(a) if !matches!(a.status, GoalStatus::Completed | GoalStatus::Cancelled) => {
                return None;
            }
            _ => {}
        }
        let mut resume_idx = None;
        for i in (0..self.paused_goals.len()).rev() {
            if self.paused_goals[i].snapshot.pause_reason == Some(PauseReason::Preempted) {
                resume_idx = Some(i);
                break;
            }
        }
        let resume_idx = resume_idx?;
        let pg = self.paused_goals.remove(resume_idx)?;
        let mut snapshot = pg.snapshot;
        // 防御：恢复目标（sidecar）全部步骤已完成 → 无继续价值，跳过恢复（终态不压栈，
        // 此为异常路径；必须在本方法覆盖 steps 之前检查——pg.steps 是外部 TodoStore
        // plan 快照，可能为空，空数组 all() 恒真会误判）
        if !snapshot.steps.is_empty() && snapshot.steps.iter().all(|s| s.status == "completed") {
            return None;
        }
        // I3：Active 未确认目标（拆解完成但未 confirm_steps，pending_steps=Some，steps 可能空/陈旧）
        // → 用 pending_steps 恢复真实拆解；已确认目标（pending_steps=None）用 TodoStore 快照。
        if snapshot.pending_steps.is_some() {
            if let Some(pending) = snapshot.pending_steps.take() {
                snapshot.steps = pending;
                snapshot.pending_steps = None;
            }
        } else {
            snapshot.steps = pg.steps.clone();
        }
        snapshot.status = GoalStatus::Running;
        snapshot.pause_reason = None;
        snapshot.pause_message = None;
        snapshot.current_step_index = snapshot
            .steps
            .iter()
            .position(|s| s.status != "completed")
            .unwrap_or(snapshot.steps.len().saturating_sub(1));
        snapshot.step_in_flight = false;
        snapshot.in_flight_kind = None;
        snapshot.pending_repair = None;
        snapshot.pending_retry = None;
        let plan_steps = snapshot.steps.clone();
        self.active = Some(snapshot.clone());
        Some((snapshot, plan_steps))
    }
}

// ──────────────────────────────────────────────
// 辅助
// ──────────────────────────────────────────────

/// 规范化错误文本：去空白、统一换行、截断（指纹稳定性）。
fn normalize_error(error: &str) -> String {
    error
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(200)
        .collect()
}

/// 普通步骤回合的指令：目标上下文块（goal 描述 + 当前步骤 + rollup 前序摘要）
/// + 完成信号协议（P0-1）：步骤 id + task action=update 标记 completed/failed + 「无法完成：」前缀约定。
///   引擎据此把「agent 自述失败」识别为 Failure（此前任何 reply_text 都判 Success，
///   步骤内真实困难永远传不到失败/修复机制——Y13 模板文本也会被误记 completed）。
fn build_step_instruction(active: &GoalState, step: &TodoItem) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "[目标执行] 目标「{}」：{}\n",
        active.title, active.description
    ));
    if !active.rollup.trim().is_empty() {
        out.push_str(&format!("已完成步骤摘要：\n{}\n", active.rollup));
    }
    out.push_str(&format!(
        "当前要执行的步骤（第 {} 步）：\n{}\n步骤 id: {}\n",
        step.order + 1,
        step.title,
        step.id
    ));
    out.push_str("请执行该步骤。这是内部执行回合：不要向用户解释，直接调用工具完成任务；\n");
    out.push_str("执行效率约束（必读）：\n\
- 动手前先做前置检查（glob/read 确认目标文件/目录是否存在、数量多少）；若步骤前提不成立（目录为空、无匹配文件、无需处理），直接总结「无需处理：<原因>」并标记 completed，不要为空操作跑完整流程。\n\
- 当前环境是 Windows：列目录/找文件用 glob，读文件用 read，搜内容用 grep——不要用 ls/dir/cat 等 shell 命令（会直接失败）。\n\
- 命令或工具失败时先读错误信息换正确做法，同一命令最多尝试 2 次；确需 shell 操作（删除/移动目录）用 powershell -Command \"…\"。\n");
    out.push_str("完成后：用一句话总结执行结果，并调用 task 工具（action=update）把当前步骤标记为 completed（task_id 为上面的步骤 id）。\n");
    out.push_str("若无法完成：总结必须以「无法完成：」开头说明原因，并把步骤标记为 failed（task action=update status=failed）。\n");
    out.push_str("若过程中有值得长期记住的发现（用户偏好、项目事实、决策），用 memory_write 工具沉淀（步骤回合本身不写长期记忆）。\n");
    out.push_str("除非用户明确要求，不得暂停、取消或跳过当前目标。");
    out
}

/// 失败前缀判定（P0-1 ②）：LLM 按步骤指令约定，无法完成时总结以「无法完成：」开头。
/// 取前 30 字符匹配（容忍「这个步骤无法完成」类前置措辞），命中 → llm_reported 失败。
/// pub(crate)：唯一消费方是 `runtime/session/goal_runner.rs` 的 `classify_step_outcome`
/// （GoalStep 回合结果分类表，2026-09-25 起有单测钉住窗口边界）。
pub(crate) fn llm_reported_failure(text: &str) -> bool {
    const PREFIXES: &[&str] = &["无法完成", "未能完成", "不能完成", "做不了", "无法执行"];
    let head: String = text.trim().chars().take(30).collect();
    PREFIXES.iter().any(|p| head.contains(p))
}

/// 修复尝试回合的指令：失败分析 + 改进方案。
fn build_repair_prompt(active: &GoalState, error: &str) -> String {
    let idx = active.current_step_index;
    let step_title = if idx < active.steps.len() {
        &active.steps[idx].title
    } else {
        "当前步骤"
    };
    format!(
        "[目标执行修复] 目标「{}」的步骤「{}」执行失败。\n错误信息：{}\n\n请分析失败原因，并生成改进后的执行方案。这个回合不直接执行该步骤，而是：\n1. 分析根因\n2. 给出改进后的步骤指令/补充上下文\n完成后用一句话说明你的改进方案。",
        active.title,
        step_title,
        truncate_summary(error, 1000)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(title: &str) -> TodoItem {
        // 委托 todo 模块的测试构造辅助：本文件顶在行数棘轮上零余量，
        // TodoItem 加字段不该在这里跟涨字面量
        crate::ai_chat::tools::todo::test_todo_item(
            uuid::Uuid::new_v4().to_string(),
            title.into(),
            0,
        )
    }

    fn engine_with_active(goal_id: &str, titles: &[&str]) -> GoalEngine {
        let mut e = GoalEngine::new();
        e.confirm_goal(goal_id, "s1", "写 README", "把 README 写完", vec![]);
        let steps: Vec<TodoItem> = titles.iter().map(|t| step(t)).collect();
        e.apply_decomposition(goal_id, steps.clone())
            .expect("decomp ok");
        e.confirm_steps(goal_id, None, false).expect("confirm ok");
        e
    }

    // ── 拆解 JSON 校验 ──

    #[test]
    fn test_validate_steps_rejects_empty() {
        assert!(GoalEngine::validate_steps(&[]).is_err());
    }

    #[test]
    fn test_validate_steps_rejects_too_many() {
        let steps: Vec<TodoItem> = (0..=MAX_GOAL_STEPS)
            .map(|i| step(&format!("s{i}")))
            .collect();
        assert!(GoalEngine::validate_steps(&steps).is_err());
    }

    #[test]
    fn test_validate_steps_rejects_empty_title() {
        let steps = vec![step("ok"), step("")];
        assert!(GoalEngine::validate_steps(&steps).is_err());
    }

    // ── 缺陷 G（realtest3）：步骤 id 唯一性 ──

    #[test]
    fn test_validate_steps_rejects_duplicate_ids() {
        // 真机复现：4 个步骤全用同一个 id → 失败步骤卡 0/4、goal_control 报"目标不存在"
        let mut a = step("打开记事本");
        let mut b = step("输入文本");
        let mut c = step("保存文件");
        let mut d = step("关闭窗口");
        a.id = "cua-d0d3".into();
        b.id = "cua-d0d3".into();
        c.id = "cua-d0d3".into();
        d.id = "cua-d0d3".into();
        let err = GoalEngine::validate_steps(&[a, b, c, d]).unwrap_err();
        assert!(
            err.contains("共用 id") && err.contains("cua-d0d3"),
            "错误消息要指明重复的 id: {err}"
        );
        // 唯一 id 通过
        let mut a = step("a");
        let mut b = step("b");
        a.id = "cua-d0d3-1".into();
        b.id = "cua-d0d3-2".into();
        assert!(GoalEngine::validate_steps(&[a, b]).is_ok());
    }

    #[test]
    fn test_validate_steps_rejects_partial_duplicate_ids() {
        let mut a = step("a");
        let mut b = step("b");
        let mut c = step("c");
        a.id = "s-1".into();
        b.id = "s-2".into();
        c.id = "s-1".into(); // 与第 1 步重复
        let err = GoalEngine::validate_steps(&[a, b, c]).unwrap_err();
        assert!(err.contains("第 3 个步骤"), "要指出第几个重复: {err}");
    }

    #[test]
    fn test_apply_decomposition_wrong_goal_id() {
        let mut e = GoalEngine::new();
        e.confirm_goal("g1", "s1", "t", "d", vec![]);
        let err = e.apply_decomposition("g2", vec![step("x")]).unwrap_err();
        assert!(err.contains("goal_id"));
    }

    #[test]
    fn test_decomposition_after_preempt_rejected() {
        let mut e = GoalEngine::new();
        e.confirm_goal("g1", "s1", "t1", "d1", vec![]);
        e.confirm_goal("g2", "s1", "t2", "d2", vec![]); // g1 被抢占
        let err = e.apply_decomposition("g1", vec![step("x")]).unwrap_err();
        assert!(err.contains("goal_id"), "err={err}");
    }

    // ── 状态机全转移 ──

    #[test]
    fn test_confirm_goal_preempts_and_pushes_stack() {
        let mut e = GoalEngine::new();
        let preempted = e.confirm_goal("g1", "s1", "t1", "d1", vec![]);
        assert!(!preempted);
        assert_eq!(e.active.as_ref().unwrap().goal_id, "g1");

        let steps = vec![step("s1")];
        let preempted = e.confirm_goal("g2", "s1", "t2", "d2", steps);
        assert!(preempted, "g1 应被抢占");
        assert_eq!(e.active.as_ref().unwrap().goal_id, "g2");
        assert_eq!(e.paused_goals.len(), 1);
        assert_eq!(e.paused_goals[0].snapshot.goal_id, "g1");
        assert_eq!(
            e.paused_goals[0].snapshot.pause_reason,
            Some(PauseReason::Preempted)
        );
    }

    #[test]
    fn test_paused_goal_keeps_user_pause_reason_on_preempt() {
        let mut e = GoalEngine::new();
        e.confirm_goal("g1", "s1", "t1", "d1", vec![]);
        e.pause("g1", PauseReason::UserPaused, "用户暂停").unwrap();
        // 用户已暂停的目标被新目标抢占 → 保留 UserPaused（不自动恢复）
        e.confirm_goal("g2", "s1", "t2", "d2", vec![]);
        assert_eq!(
            e.paused_goals[0].snapshot.pause_reason,
            Some(PauseReason::UserPaused)
        );
    }

    #[test]
    fn test_stack_overflow_pops_oldest() {
        let mut e = GoalEngine::new();
        e.confirm_goal("g0", "s1", "t0", "d0", vec![]);
        e.confirm_goal("g1", "s1", "t1", "d1", vec![]);
        e.confirm_goal("g2", "s1", "t2", "d2", vec![]);
        e.confirm_goal("g3", "s1", "t3", "d3", vec![]);
        // 4 次确认：栈 [g0,g1,g2]，active=g3（还没满）
        assert_eq!(e.paused_goals.len(), 3);
        assert_eq!(e.active.as_ref().unwrap().goal_id, "g3");
        // 第 5 次确认 → 栈满弹出最旧 g0
        e.confirm_goal("g4", "s1", "t4", "d4", vec![]);
        assert_eq!(e.paused_goals.len(), MAX_PAUSED_GOALS);
        assert!(
            e.paused_goals.iter().all(|p| p.snapshot.goal_id != "g0"),
            "最旧 g0 应被弹出"
        );
        // 栈内容为 [g1,g2,g3]，最新 g3 压栈
        assert_eq!(e.active.as_ref().unwrap().goal_id, "g4");
        assert_eq!(e.paused_goals.back().unwrap().snapshot.goal_id, "g3");
    }

    /// P0 门控 + 仅恢复 Preempted：active 非终态时一律不自动恢复；
    /// active 终结（Cancelled）后恢复最近 Preempted；UserPaused 永不自动恢复。
    #[test]
    fn test_auto_resume_only_preempted() {
        let mut e = GoalEngine::new();
        // 制造三个暂停目标：g0(UserPaused), g1(Preempted), g2(Preempted)
        e.confirm_goal("g0", "s1", "t0", "d0", vec![]);
        e.pause("g0", PauseReason::UserPaused, "手动").unwrap();
        e.confirm_goal("g1", "s1", "t1", "d1", vec![]);
        e.confirm_goal("g2", "s1", "t2", "d2", vec![]);
        // 栈（后进后出）：[g0(UserPaused), g1(Preempted)]，active = g2（非终态）
        // P0：active 非终态 → 不自动恢复（新目标不被秒杀）
        assert!(e.auto_resume_paused().is_none(), "active 非终态不得被覆盖");
        // g2 终结 → 恢复最近 Preempted → g1
        e.cancel("g2").unwrap();
        let (resumed, _) = e.auto_resume_paused().expect("g2 终结后应恢复 g1");
        assert_eq!(resumed.goal_id, "g1");
        // 剩余 g0(UserPaused) 不自动恢复
        assert!(e.auto_resume_paused().is_none());
        assert_eq!(e.paused_goals.len(), 1);
        assert_eq!(e.paused_goals[0].snapshot.goal_id, "g0");
    }

    /// 双 lane 抢占恢复（2026-08-25）：active 槽内 Preempted（用户消息抢占）自动恢复；
    /// UserPaused / FailureBlocked / 非暂停状态一律不恢复。
    #[test]
    fn test_resume_preempted_active_only_for_preempted() {
        let mut e = engine_with_active("g1", &["s1"]);
        e.next_turn_spec().expect("启动步骤（Running + in-flight）");

        // 用户消息抢占：Preempted → 可自动恢复，步骤回退 pending
        e.pause("g1", PauseReason::Preempted, "用户消息到达")
            .unwrap();
        assert_eq!(e.active.as_ref().unwrap().steps[0].status, "pending");
        assert_eq!(e.resume_preempted_active(), Some("g1".into()));
        let a = e.active.as_ref().unwrap();
        assert_eq!(a.status, GoalStatus::Running);
        assert_eq!(a.pause_reason, None);
        assert_eq!(a.pause_message, None);

        // 用户手动暂停：不自动恢复（尊重暂停语义）
        e.next_turn_spec().expect("重启步骤");
        e.pause("g1", PauseReason::UserPaused, "手动").unwrap();
        assert_eq!(e.resume_preempted_active(), None);
        assert_eq!(e.active.as_ref().unwrap().status, GoalStatus::Paused);

        // 打转熔断：不自动恢复
        e.resume("g1").unwrap();
        e.next_turn_spec().expect("重启步骤");
        e.pause("g1", PauseReason::FailureBlocked, "打转").unwrap();
        assert_eq!(e.resume_preempted_active(), None);

        // 非暂停状态（Running）不恢复
        e.resume("g1").unwrap();
        assert_eq!(e.resume_preempted_active(), None);

        // 无 active 目标不恢复
        let mut empty = GoalEngine::new();
        assert_eq!(empty.resume_preempted_active(), None);
    }

    /// P0：终态目标（Completed/Cancelled）不压栈——直接让位给新目标，不产生 Preempted 槽位。
    #[test]
    fn test_confirm_goal_does_not_stack_terminal_goal() {
        let mut e = engine_with_active("g1", &["s1"]);
        // 完成 g1（全部步骤 completed → Completed）
        e.next_turn_spec().expect("启动步骤");
        e.step_turn_done(StepOutcome::Success {
            output: "done".into(),
        });
        assert_eq!(e.active.as_ref().unwrap().status, GoalStatus::Completed);
        // 确认 g2 → g1 不压栈
        let preempted = e.confirm_goal("g2", "s1", "新目标", "新描述", vec![]);
        assert!(!preempted, "终态目标不产生抢占");
        assert_eq!(e.paused_goals.len(), 0, "终态目标不得入栈");
        assert_eq!(e.active.as_ref().unwrap().goal_id, "g2");
        // 取消的 g1 同样不压栈（cancelled 是终态）
        e.cancel("g2").unwrap();
        let preempted = e.confirm_goal("g3", "s1", "目标3", "描述3", vec![]);
        assert!(!preempted, "已取消目标不产生抢占");
        assert_eq!(e.paused_goals.len(), 0);
        assert_eq!(e.active.as_ref().unwrap().goal_id, "g3");
    }

    /// P0 防御：Preempted 快照步骤全 completed（异常路径）→ 恢复时跳过，不复活重跑最后一步。
    #[test]
    fn test_auto_resume_skips_all_completed_snapshot() {
        let mut e = GoalEngine::new();
        e.confirm_goal("g1", "s1", "t1", "d1", vec![]);
        // 压栈前把 g1 步骤置为全 completed（模拟异常路径——终态压栈已被禁止）
        {
            let a = e.active.as_mut().unwrap();
            a.steps = vec![step("s1")];
            a.steps[0].status = "completed".to_string();
        }
        e.confirm_goal("g2", "s1", "t2", "d2", vec![]);
        assert_eq!(e.paused_goals.len(), 1);
        e.cancel("g2").unwrap();
        assert!(
            e.auto_resume_paused().is_none(),
            "全 completed 快照不得复活重跑"
        );
    }

    #[test]
    fn test_confirm_steps_edits_reset_sidecar() {
        let mut e = engine_with_active("g1", &["s1", "s2"]);
        // 先制造一次失败计数（遵循 actor 流程：next_turn_spec 启动步骤后再报回合结果）
        e.next_turn_spec().expect("启动步骤");
        e.step_turn_done(StepOutcome::Failure {
            tool_name: "bash".into(),
            error: "boom".into(),
        });
        assert_eq!(e.active.as_ref().unwrap().consecutive_failures, 1);
        // 编辑步骤 → sidecar 重置
        let edited = vec![step("新步骤")];
        e.confirm_steps("g1", Some(edited), true)
            .expect("edited ok");
        let a = e.active.as_ref().unwrap();
        assert_eq!(a.consecutive_failures, 0);
        assert_eq!(a.last_error_fingerprint, None);
        assert_eq!(a.last_error, None);
        assert!(a.rollup.is_empty());
        assert!(a.seq_hashes.is_empty());
        assert_eq!(a.steps.len(), 1);
    }

    // ── 执行循环 ──

    #[test]
    fn test_next_turn_spec_and_success_flow() {
        let mut e = engine_with_active("g1", &["s1", "s2"]);
        // Active → next_turn_spec 返回第一步
        let spec = e.next_turn_spec().expect("第一步");
        assert_eq!(spec.kind, InFlightKind::Step);
        assert!(spec.instruction.contains("s1"));
        assert_eq!(e.active.as_ref().unwrap().status, GoalStatus::Running);
        // in-flight 期间不重复发起
        assert!(e.next_turn_spec().is_none());

        // 成功 → StepDone，rollup 更新
        let r = e.step_turn_done(StepOutcome::Success {
            output: "完成 s1".into(),
        });
        assert!(matches!(r, StepTurnResult::StepDone));
        assert_eq!(e.active.as_ref().unwrap().current_step_index, 1);
        assert!(e.active.as_ref().unwrap().rollup.contains("s1"));

        // 第二步成功 → GoalCompleted
        let spec = e.next_turn_spec().expect("第二步");
        assert!(spec.instruction.contains("s2"));
        let r = e.step_turn_done(StepOutcome::Success {
            output: "完成 s2".into(),
        });
        match r {
            StepTurnResult::GoalCompleted { report } => {
                assert_eq!(report.goal_id, "g1");
                assert!(report.result_summary.contains("所有步骤已完成"));
            }
            other => panic!("期望 GoalCompleted，得到 {other:?}"),
        }
        assert_eq!(e.active.as_ref().unwrap().status, GoalStatus::Completed);
        assert_eq!(e.active.as_ref().unwrap().steps[0].status, "completed");
    }

    #[test]
    fn test_failure_fingerprint_same_error_increments() {
        let mut e = engine_with_active("g1", &["s1"]);
        // 同指纹（bash + 同错误）连续累加：失败 → 修复回合 → 重试 → 失败……
        e.next_turn_spec().expect("启动步骤");
        let r1 = e.step_turn_done(StepOutcome::Failure {
            tool_name: "bash".into(),
            error: "permission denied".into(),
        });
        assert!(matches!(r1, StepTurnResult::RepairNeeded { .. }));
        assert_eq!(e.active.as_ref().unwrap().consecutive_failures, 1);
        assert_eq!(e.active.as_ref().unwrap().steps[0].status, "failed");

        // 发起修复回合（actor 流程：next_turn_spec 取 pending_repair）
        let spec = e.next_turn_spec().expect("修复回合");
        assert_eq!(spec.kind, InFlightKind::Repair);

        // 修复成功 → 重试（不重置失败计数）
        let r = e.step_turn_done(StepOutcome::Success {
            output: "分析完成".to_string(),
        });
        assert!(matches!(r, StepTurnResult::RetryStep { .. }));
        assert_eq!(
            e.active.as_ref().unwrap().consecutive_failures,
            1,
            "修复成功不重置计数"
        );

        // 发起重试回合（pending_retry override）
        let spec = e.next_turn_spec().expect("重试回合");
        assert_eq!(spec.kind, InFlightKind::Step);

        // 重试再次失败（同错误）→ 计数累加
        let r2 = e.step_turn_done(StepOutcome::Failure {
            tool_name: "bash".into(),
            error: "permission denied".into(),
        });
        assert!(matches!(r2, StepTurnResult::RepairNeeded { .. }));
        assert_eq!(e.active.as_ref().unwrap().consecutive_failures, 2);

        // 第三次同错误 → GoalPaused
        let _spec = e.next_turn_spec().expect("修复回合2");
        let r3 = e.step_turn_done(StepOutcome::Failure {
            tool_name: "bash".into(),
            error: "permission denied".into(),
        });
        match r3 {
            StepTurnResult::GoalPaused { report } => {
                assert_eq!(report.pause_reason, Some(PauseReason::FailureBlocked));
            }
            other => panic!("期望 GoalPaused，得到 {other:?}"),
        }
        assert_eq!(e.active.as_ref().unwrap().status, GoalStatus::Paused);
        assert_eq!(e.active.as_ref().unwrap().consecutive_failures, 3);
    }

    #[test]
    fn test_different_error_resets_counter() {
        let mut e = engine_with_active("g1", &["s1"]);
        e.next_turn_spec().expect("启动");
        e.step_turn_done(StepOutcome::Failure {
            tool_name: "bash".into(),
            error: "err A".into(),
        });
        assert_eq!(e.active.as_ref().unwrap().consecutive_failures, 1);
        e.next_turn_spec().expect("修复回合");
        e.step_turn_done(StepOutcome::Failure {
            tool_name: "bash".into(),
            error: "err B".into(),
        });
        // 异错误 → 重置为 1
        assert_eq!(e.active.as_ref().unwrap().consecutive_failures, 1);
    }

    /// P0-1 ②：llm_reported 失败指纹只看工具名——「无法完成：原因 A/B」不同文本
    /// 也按同错误稳定累计（否则 3 连败守卫永不触发，修复回合无限循环）。
    #[test]
    fn test_llm_reported_failure_stable_fingerprint() {
        let mut e = engine_with_active("g1", &["s1"]);
        e.next_turn_spec().expect("启动");
        e.step_turn_done(StepOutcome::Failure {
            tool_name: "llm_reported".into(),
            error: "无法完成：原因 A".into(),
        });
        assert_eq!(e.active.as_ref().unwrap().consecutive_failures, 1);
        e.next_turn_spec().expect("修复回合");
        e.step_turn_done(StepOutcome::Failure {
            tool_name: "llm_reported".into(),
            error: "无法完成：原因 B".into(),
        });
        // 不同文本仍累计（同错误语义 = LLM 反复自述失败）
        assert_eq!(e.active.as_ref().unwrap().consecutive_failures, 2);
        e.next_turn_spec().expect("修复回合2");
        let r = e.step_turn_done(StepOutcome::Failure {
            tool_name: "llm_reported".into(),
            error: "无法完成：原因 C".into(),
        });
        assert!(
            matches!(r, StepTurnResult::GoalPaused { .. }),
            "3 次自述失败应暂停"
        );
    }

    /// P0-2：修复成功后的重试指令必须携带完整步骤上下文（目标/步骤标题+id），
    /// 重试回合不再「失忆」——此前只拼修复分析文本，agent 不知道要重试什么。
    #[test]
    fn test_retry_instruction_keeps_step_context() {
        let mut e = engine_with_active("g1", &["写代码"]);
        e.next_turn_spec().expect("启动");
        e.step_turn_done(StepOutcome::Failure {
            tool_name: "bash".into(),
            error: "E".into(),
        });
        // 修复回合成功 → RetryStep
        e.next_turn_spec().expect("修复回合");
        let r = e.step_turn_done(StepOutcome::Success {
            output: "根因：缺少依赖；方案：先安装依赖".into(),
        });
        match r {
            StepTurnResult::RetryStep { instruction } => {
                assert!(
                    instruction.contains("写代码"),
                    "指令应含步骤标题: {instruction}"
                );
                assert!(
                    instruction.contains("步骤 id"),
                    "指令应含步骤 id: {instruction}"
                );
                assert!(
                    instruction.contains("action=update"),
                    "指令应含完成信号协议: {instruction}"
                );
                assert!(
                    instruction.contains("根因"),
                    "指令应含修复分析: {instruction}"
                );
            }
            other => panic!("期望 RetryStep，得到 {other:?}"),
        }
    }

    /// P0-1：build_step_instruction 含步骤 id + 完成/失败信号协议（agent 可据此
    /// 用 task action=update 报告步骤成败——引擎反向信号通道）+ memory_write 沉淀提示。
    #[test]
    fn test_build_step_instruction_signal_protocol() {
        let mut e = engine_with_active("g1", &["写代码"]);
        e.next_turn_spec().expect("启动");
        let active = e.active.as_ref().unwrap();
        let step = &active.steps[0];
        let instruction = build_step_instruction(active, step);
        assert!(
            instruction.contains(&step.id),
            "指令应含步骤 id: {instruction}"
        );
        assert!(
            instruction.contains("action=update"),
            "指令应含 task action=update 协议"
        );
        assert!(
            instruction.contains("无法完成："),
            "指令应含「无法完成：」前缀约定"
        );
        assert!(
            instruction.contains("memory_write"),
            "指令应提示 memory_write 沉淀: {instruction}"
        );
    }

    /// P0-1 ②：前缀判定函数——「无法完成：」开头命中；正常总结不命中。
    #[test]
    fn test_llm_reported_failure_prefix_matching() {
        assert!(llm_reported_failure("无法完成：API key 无效"));
        assert!(llm_reported_failure("这个步骤无法完成，因为没有权限"));
        assert!(llm_reported_failure("未能完成该步骤，项目结构不符"));
        assert!(!llm_reported_failure("已完成该步骤，项目已重构"));
        assert!(!llm_reported_failure(""));
    }

    /// 步骤最终成功 → 失败链清零（修复→重试→成功路径；修复成功本身不重置）。
    #[test]
    fn test_step_success_resets_failure_counter() {
        let mut e = engine_with_active("g1", &["s1", "s2"]);
        e.next_turn_spec().expect("启动步骤");
        e.step_turn_done(StepOutcome::Failure {
            tool_name: "bash".into(),
            error: "E".into(),
        });
        assert_eq!(e.active.as_ref().unwrap().consecutive_failures, 1);
        // 修复回合成功（计数保留——重试同一失败步骤）
        e.next_turn_spec().expect("修复回合");
        let r = e.step_turn_done(StepOutcome::Success {
            output: "修复分析完成".into(),
        });
        assert!(matches!(r, StepTurnResult::RetryStep { .. }));
        assert_eq!(
            e.active.as_ref().unwrap().consecutive_failures,
            1,
            "修复成功不重置"
        );
        // 重试回合成功 → 步骤完成 → 计数清零
        e.next_turn_spec().expect("重试回合");
        let r = e.step_turn_done(StepOutcome::Success {
            output: "s1 完成".into(),
        });
        assert!(matches!(r, StepTurnResult::StepDone));
        let a = e.active.as_ref().unwrap();
        assert_eq!(a.consecutive_failures, 0, "步骤成功应清零失败链");
        assert_eq!(a.last_error_fingerprint, None);
        assert_eq!(a.last_error, None);
        // 后续步骤再失败 → 从 1 重新计数（不受历史影响）
        e.next_turn_spec().expect("s2 启动");
        e.step_turn_done(StepOutcome::Failure {
            tool_name: "bash".into(),
            error: "E".into(),
        });
        assert_eq!(e.active.as_ref().unwrap().consecutive_failures, 1);
    }

    #[test]
    fn test_fingerprint_ignores_whitespace_variance() {
        let fp1 = GoalEngine::fingerprint("bash", "line1\n  line2   line3");
        let fp2 = GoalEngine::fingerprint("bash", "line1 line2 line3");
        assert_eq!(fp1, fp2, "错误规范化应去空白统一");
        let fp3 = GoalEngine::fingerprint("read", "line1 line2 line3");
        assert_ne!(fp1, fp3, "不同工具名指纹不同");
    }

    #[test]
    fn test_repair_failure_counts_as_step_failure() {
        let mut e = engine_with_active("g1", &["s1"]);
        e.next_turn_spec().expect("启动");
        e.step_turn_done(StepOutcome::Failure {
            tool_name: "bash".into(),
            error: "E".into(),
        });
        assert_eq!(e.active.as_ref().unwrap().consecutive_failures, 1);
        // 修复尝试回合失败 → 视为再次失败（修复回合经 next_turn_spec 发起）
        e.next_turn_spec().expect("修复回合");
        let r = e.step_turn_done(StepOutcome::Failure {
            tool_name: "bash".into(),
            error: "E".into(),
        });
        assert!(matches!(r, StepTurnResult::RepairNeeded { .. }));
        assert_eq!(e.active.as_ref().unwrap().consecutive_failures, 2);
        e.next_turn_spec().expect("修复回合2");
        let r = e.step_turn_done(StepOutcome::Failure {
            tool_name: "bash".into(),
            error: "E".into(),
        });
        assert!(matches!(r, StepTurnResult::GoalPaused { .. }));
    }

    #[test]
    fn test_skip_step_removes_and_continues() {
        let mut e = engine_with_active("g1", &["s1", "s2", "s3"]);
        e.skip_step("g1").unwrap();
        let a = e.active.as_ref().unwrap();
        assert_eq!(a.steps.len(), 2);
        assert_eq!(a.steps[0].title, "s2");
        assert_eq!(a.current_step_index, 0);
        // 跳过最后一步 → Completed
        e.skip_step("g1").unwrap();
        e.skip_step("g1").unwrap();
        assert_eq!(e.active.as_ref().unwrap().status, GoalStatus::Completed);
    }

    #[test]
    fn test_pause_sets_pending_and_reason() {
        let mut e = engine_with_active("g1", &["s1", "s2"]);
        e.next_turn_spec(); // 开始步骤 → in-flight
        e.pause("g1", PauseReason::UserPaused, "用户手动暂停")
            .unwrap();
        let a = e.active.as_ref().unwrap();
        assert_eq!(a.status, GoalStatus::Paused);
        assert_eq!(a.pause_reason, Some(PauseReason::UserPaused));
        assert!(!a.step_in_flight, "暂停后不应有在飞步骤");
        assert_eq!(a.steps[0].status, "pending", "被中断的步骤回退为 pending");
    }

    #[test]
    fn test_resume_sets_running() {
        let mut e = engine_with_active("g1", &["s1"]);
        e.pause("g1", PauseReason::UserPaused, "暂停").unwrap();
        e.resume("g1").unwrap();
        assert_eq!(e.active.as_ref().unwrap().status, GoalStatus::Running);
        assert_eq!(e.active.as_ref().unwrap().pause_reason, None);
        // 恢复后可继续
        let spec = e.next_turn_spec().expect("恢复后应可继续");
        assert!(spec.instruction.contains("s1"));
    }

    #[test]
    fn test_cancel_marks_steps_cancelled() {
        let mut e = engine_with_active("g1", &["s1", "s2"]);
        e.next_turn_spec();
        e.cancel("g1").unwrap();
        let a = e.active.as_ref().unwrap();
        assert_eq!(a.status, GoalStatus::Cancelled);
        assert!(a.steps.iter().all(|s| s.status == "cancelled"));
        assert!(!a.step_in_flight);
    }

    /// I2：用户暂停在飞步骤 → 迟到回合结果不计数失败、步骤保持 pending（pause 已回退）。
    #[test]
    fn test_paused_inflight_step_late_result_not_counted() {
        let mut e = engine_with_active("g1", &["s1", "s2"]);
        e.next_turn_spec().expect("启动步骤");
        // 用户暂停（pause 清 step_in_flight + in_flight_kind，当前步骤回退 pending）
        e.pause("g1", PauseReason::UserPaused, "用户暂停").unwrap();
        assert_eq!(e.active.as_ref().unwrap().steps[0].status, "pending");
        // 迟到的回合结果（cancelled）→ NoProgress，不计数失败、不改步骤状态
        let r = e.step_turn_done(StepOutcome::Failure {
            tool_name: "turn_cancelled".into(),
            error: "步骤回合被取消/超时".into(),
        });
        assert!(matches!(r, StepTurnResult::NoProgress), "暂停不计数失败");
        let a = e.active.as_ref().unwrap();
        assert_eq!(a.consecutive_failures, 0, "暂停不计入失败");
        assert_eq!(a.status, GoalStatus::Paused);
        assert_eq!(a.pause_reason, Some(PauseReason::UserPaused));
        assert_eq!(a.steps[0].status, "pending", "步骤保持 pending");
    }

    /// I3：Active 未确认目标（拆解完成未 confirm_steps）被抢占 → 新目标终结后恢复时
    /// 从 pending_steps 重建步骤。P0：新目标非终态时不得先恢复旧目标。
    #[test]
    fn test_auto_resume_active_unconfirmed_restores_pending_steps() {
        let mut e = GoalEngine::new();
        e.confirm_goal("gA", "s1", "目标A", "描述A", vec![]);
        // A 拆解完成但未 confirm_steps（steps 空，pending_steps 有真实步骤）
        let pending = vec![step("A真实步骤1"), step("A真实步骤2")];
        e.apply_decomposition("gA", pending.clone())
            .expect("decomp");
        assert_eq!(e.active.as_ref().unwrap().status, GoalStatus::Active);
        // 发起 B 抢占（TodoStore 快照为空/陈旧）
        e.confirm_goal("gB", "s1", "目标B", "描述B", vec![]);
        assert_eq!(e.paused_goals.len(), 1);
        // P0：B 非终态（Active 等待中）→ 不自动恢复（B 不被秒杀）
        assert!(e.auto_resume_paused().is_none(), "B 未终结时不得恢复 A");
        // B 终结 → 恢复 A → 应从 pending_steps 恢复步骤
        e.cancel("gB").unwrap();
        let (resumed, plan_steps) = e.auto_resume_paused().expect("B 终结后恢复 A");
        assert_eq!(resumed.goal_id, "gA");
        assert_eq!(resumed.status, GoalStatus::Running);
        assert_eq!(plan_steps.len(), 2, "从 pending_steps 恢复真实拆解");
        assert_eq!(plan_steps[0].title, "A真实步骤1");
        // 恢复后仍能推进（next_turn_spec 返回第一步）
        let spec = e.next_turn_spec().expect("恢复后可推进");
        assert!(spec.instruction.contains("A真实步骤1"));
    }

    /// I2 兜底 + I3 补：已 confirm_steps 的目标被抢占 → 新目标终结后恢复用 TodoStore 快照
    /// （保持既有语义）。P0：新目标非终态时不得先恢复旧目标。
    #[test]
    fn test_auto_resume_confirmed_goal_uses_todo_snapshot() {
        let mut e = GoalEngine::new();
        e.confirm_goal("g1", "s1", "旧目标", "旧描述", vec![]);
        e.confirm_steps("g1", Some(vec![step("旧步骤")]), false)
            .expect("confirm");
        // 抢占时传入 TodoStore 快照（真实 flow：handle_goal_confirm 捕获 store.snapshot().steps）
        e.confirm_goal("g2", "s1", "新目标", "新描述", vec![step("旧步骤")]);
        // P0：g2 非终态 → 不恢复
        assert!(e.auto_resume_paused().is_none(), "g2 未终结时不得恢复 g1");
        e.cancel("g2").unwrap();
        let (resumed, plan) = e.auto_resume_paused().expect("g2 终结后恢复 g1");
        assert_eq!(resumed.goal_id, "g1");
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].title, "旧步骤");
    }

    /// P0：auto_resume 仅在 active 终结/空时恢复；恢复目标直接 Running + 快照步骤重建。
    #[test]
    fn test_auto_resume_restores_steps_snapshot() {
        let mut e = GoalEngine::new();
        e.confirm_goal("g1", "s1", "t1", "d1", vec![]);
        let g1_steps = vec![step("旧步骤")];
        e.confirm_goal("g2", "s1", "t2", "d2", g1_steps.clone());
        // P0：g2 非终态 → 不恢复
        assert!(e.auto_resume_paused().is_none());
        e.cancel("g2").unwrap();
        let (resumed, steps) = e.auto_resume_paused().expect("g2 终结后应恢复 g1");
        assert_eq!(resumed.goal_id, "g1");
        assert_eq!(resumed.status, GoalStatus::Running, "恢复后应直接 Running");
        assert_eq!(resumed.pause_reason, None);
        assert_eq!(
            e.active.as_ref().unwrap().goal_id,
            "g1",
            "恢复目标置为 active"
        );
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].title, "旧步骤", "快照应携带 TodoStore 步骤");
    }

    #[test]
    fn test_goal_control_pause_resume_cancel_via_engine() {
        let mut e = engine_with_active("g1", &["s1", "s2"]);
        // pause
        assert!(e.pause("g1", PauseReason::UserPaused, "手动").is_ok());
        assert!(
            e.pause("g1", PauseReason::UserPaused, "重复").is_ok(),
            "幂等"
        );
        // resume
        assert!(e.resume("g1").is_ok());
        // cancel
        assert!(e.cancel("g1").is_ok());
        assert!(e.cancel("g1").is_err(), "已取消目标不可再取消");
    }

    // ── stationarity ──

    #[test]
    fn test_stationarity_stop_at_4() {
        let mut e = engine_with_active("g1", &["s1"]);
        let h = 42u64;
        for _ in 0..3 {
            assert_eq!(
                e.record_tool_sequence("g1", h),
                StationarityAction::Continue
            );
        }
        assert_eq!(e.record_tool_sequence("g1", h), StationarityAction::Stop);
        assert_eq!(e.active.as_ref().unwrap().status, GoalStatus::Paused);
    }

    #[test]
    fn test_stationarity_remind_at_8() {
        let mut e = engine_with_active("g1", &["s1"]);
        let h = 42u64;
        for i in 0..8 {
            // 第 4 次已 Stop（Paused），继续计数仍可到 Remind（引擎不做状态拦截）
            e.record_tool_sequence("g1", h);
            if i == 7 {
                assert_eq!(e.record_tool_sequence("g1", h), StationarityAction::Remind);
            }
        }
    }

    #[test]
    fn test_stationarity_hard_stop_at_16() {
        let mut e = engine_with_active("g1", &["s1"]);
        for _ in 0..16 {
            e.record_tool_sequence("g1", 7u64);
        }
        assert_eq!(
            e.record_tool_sequence("g1", 7u64),
            StationarityAction::HardStop
        );
        assert_eq!(e.active.as_ref().unwrap().status, GoalStatus::Cancelled);
    }

    #[test]
    fn test_stationarity_different_hash_continues() {
        let mut e = engine_with_active("g1", &["s1"]);
        for h in 1..10 {
            assert_eq!(
                e.record_tool_sequence("g1", h),
                StationarityAction::Continue
            );
        }
        // 异序列不改变状态（confirm_steps auto_start=false → Active；stationarity 不启动执行）
        assert_eq!(e.active.as_ref().unwrap().status, GoalStatus::Active);
    }

    #[test]
    fn test_wrong_goal_id_stationarity_noop() {
        let mut e = engine_with_active("g1", &["s1"]);
        assert_eq!(
            e.record_tool_sequence("g-other", 42u64),
            StationarityAction::Continue
        );
    }
}
