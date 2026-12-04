// LLM 决策器（CUA Phase 1 第二批：替换 Phase 0 的 PendingLlmDecider 占位）。
// 设计依据：docs/CUA电脑操作接入设计.md §6.1（决策纪律：每轮新树、文本上下文）、
// 账本 §7.295/§7.296（Phase 0 锁死语义不变：动作先过拒绝面再过无条件门，
// 顺序不可颠倒——本决策器只产出"意图"，执行链在 step.rs，权限语义零改动）。
//
// 安全模型（三层，层层独立可测）：
//   1. 决策层（本文件）：prompt 纪律 + 连续失败守卫（确定性，不信任模型自觉）；
//   2. 绑定层（step.rs RefTable）：幻觉 ref 一律判无效——记失败尝试后 Refused，
//      绝不"看着像就点"（坐标兜底也必须先过 ref 三重校验）；
//   3. 拒绝面（safety.rs）：黑名单/安全桌面/全屏/密码框；不弹确认窗。
//
// 失败降级（设计要求：失败两次必须请求用户接管，不许无限重试）：
//   守卫在 decide() 入口先看历史——尾部连续 ok=false 记录 ≥2 直接 Takeover，
//   不调 LLM、不产生新动作。历史经 CuaDriveState 跨回合持久（cua_goal.rs
//   每回合写回），所以"上一次的回读结果"对下一次决策可见。

use super::model::{ActionRecord, GuiAction, GuiActionKind, UiTree};
use super::provider::{Decision, StepDecider};
use std::time::Duration;

/// 连续失败降级阈值：尾部连续失败记录达到该数 → 请求用户接管。
const MAX_CONSECUTIVE_FAILURES: usize = 2;
/// 单次决策 LLM 调用超时（回合预算 120s，须给注入与回读留余量）。
const LLM_DECISION_TIMEOUT_SECS: u64 = 60;
/// 决策补全 max_tokens（输出只需一个 JSON 对象）。
/// 缺陷 M（realtest4）：512 被思考型模型的推理 token 间歇性吃光 → 文本段
/// 为空（真机复现过多次空输出）。2048 给思考 + 决策 JSON 留足双份预算。
const LLM_DECISION_MAX_TOKENS: u32 = 2048;
/// 同步桥保险丝：worker 线程连超时都没有返回时的兜底等待。
const BRIDGE_HARD_DEADLINE_SECS: u64 = LLM_DECISION_TIMEOUT_SECS + 30;

/// 生产 LLM 决策器。
///
/// `decide()` 是同步 trait 方法，被 `run_atomic_step`（spawn_blocking 上下文）
/// 调用；LLM 补全是异步的——构造时捕获 runtime handle，每次调用起本地线程
/// `handle.block_on`，channel 带硬超时回收。
/// app 只被补全闭包持有（决策器本体不碰 UI 状态）。
///
/// 非泛型：AppHandle 对任意 Runtime 都是 Send+Sync（其内部只持有
/// R::Handle / dispatcher 等线程安全句柄），不需要 R 本身满足 Send/Sync
/// （Wry 就不满足）——补全闭包捕获 AppHandle<R> 即可跨线程。
pub struct LlmStepDecider {
    /// 任务/步骤上下文。
    step_ctx: String,
    /// 补全通道：生产 = 非流式 LLM（同步桥）；测试 = 罐头脚本注入。
    completion: Box<dyn Fn(&str) -> Result<String, String> + Send + Sync>,
}

impl LlmStepDecider {
    /// 生产构造：走 `send_non_stream_completion`（与目标拆解同一条非流式通道）。
    pub fn new<R: tauri::Runtime>(app: &tauri::AppHandle<R>, step_ctx: String) -> Self {
        Self {
            step_ctx,
            completion: production_completion(app),
        }
    }
}

impl StepDecider for LlmStepDecider {
    fn decide(&self, tree: &UiTree, history: &[ActionRecord]) -> Decision {
        // 守卫①（确定性）：连续失败降级——先于任何 LLM 调用。
        if let Some(reason) = failure_guard(history) {
            return Decision::Takeover { reason };
        }
        let prompt = build_prompt(&self.step_ctx, tree, history);
        match (self.completion)(&prompt) {
            Ok(text) if text.trim().is_empty() => {
                // 缺陷 M（realtest4）：思考型模型把 max_tokens 全部吃在思考段 →
                // 文本段为空（真机间歇性复现）。重试一次（上限已提到 2048，偶发
                // 残余重试兜得住）；再空则**显式可判定**报错——绝不静默变成
                // 「决策输出不是 JSON:」这种误导性 GiveUp。
                match (self.completion)(&prompt) {
                    Ok(t) if !t.trim().is_empty() => parse_decision(&t),
                    Ok(_) => Decision::GiveUp {
                        reason: "决策器连续两次空输出——疑似 max_tokens 被思考段耗尽".into(),
                    },
                    Err(e) => Decision::GiveUp {
                        reason: format!("决策器 LLM 调用失败: {e}"),
                    },
                }
            }
            Ok(text) => parse_decision(&text),
            Err(e) => Decision::GiveUp {
                reason: format!("决策器 LLM 调用失败: {e}"),
            },
        }
    }
}

/// 连续失败守卫：尾部连续 ok=false 记录数达到阈值 → 接管理由。
/// 纯函数（测试锚）：不信任模型，也不给"再试最后一次"留口子。
pub(crate) fn failure_guard(history: &[ActionRecord]) -> Option<String> {
    let consecutive = history.iter().rev().take_while(|r| !r.ok).count();
    if consecutive >= MAX_CONSECUTIVE_FAILURES {
        Some(format!(
            "连续 {consecutive} 次动作失败（回读未通过或目标控件无效），停止重试，请求用户接管"
        ))
    } else {
        None
    }
}

/// 组决策 prompt：任务 + 当前树 + 历史反馈 + 输出契约。
pub(crate) fn build_prompt(step_ctx: &str, tree: &UiTree, history: &[ActionRecord]) -> String {
    let mut p = String::with_capacity(2048);
    p.push_str("【任务】");
    p.push_str(step_ctx);
    p.push_str("\n\n【当前界面控件树】（ref 是控件的唯一合法引用）\n");
    p.push_str(&tree.to_display());
    p.push_str("\n\n【已执行动作】\n");
    if history.is_empty() {
        p.push_str("（无——这是第一个动作）\n");
    }
    for r in history {
        let flag = if r.ok { "成功" } else { "失败" };
        p.push_str(&format!(
            "- [{flag}] {} — {}\n",
            r.action.describe(),
            r.detail
        ));
    }
    p.push_str(OUTPUT_CONTRACT);
    p
}

const OUTPUT_CONTRACT: &str = "\
【输出要求】只输出一个 JSON 对象，禁止输出任何其他文字：
{\"action\":\"click\",\"ref\":\"e3\"}                    — 单击
{\"action\":\"double_click\",\"ref\":\"e3\"}             — 双击
{\"action\":\"right_click\",\"ref\":\"e3\"}              — 右键
{\"action\":\"type\",\"ref\":\"e5\",\"text\":\"文本\"}    — 在光标处插入文本（保留既有内容）
{\"action\":\"type\",\"ref\":\"e5\",\"text\":\"文本\",\"replace\":true} — 清空并替换整个字段/全文（会删除既有内容，仅当任务明确要求整体替换时使用）
{\"action\":\"hotkey\",\"key\":\"ctrl+s\"}               — 组合键
{\"action\":\"focus_window\"}                            — 把目标窗口带到前台
{\"decision\":\"done\",\"summary\":\"完成说明\"}          — 任务已完成
{\"decision\":\"takeover\",\"reason\":\"原因\"}           — 需要用户接管
{\"decision\":\"giveup\",\"reason\":\"原因\"}             — 无法完成
规则：
1. ref 只能使用控件树中真实存在的编号；编造的 ref 会被判无效并记为失败。
2. 刚刚失败的动作不要原样重复——换一个控件或换一种方式。
3. 一次只输出一个动作；动作执行后你会看到新的界面快照再决定下一步。
4. type 默认是插入：会保留控件里已有的内容；带 \"replace\":true 才是整体替换。
5. done 的 summary 只能陈述回读记录里实际读回的内容——读不到的内容不许写进汇报。";

/// 解析 LLM 输出 → Decision。纯函数（测试锚）。
///
/// 幻觉防护的分工：这里**不**校验 ref 是否在树里（校验在 step.rs 的
/// RefTable 三重校验，硬拒 + 记失败）——决策层只保证输出形状合法。
/// 模型引用了不存在的 ref 时动作照常下发，由绑定层判无效并回读失败，
/// 下轮决策在【已执行动作】里看到该失败记录后自行纠正。
pub(crate) fn parse_decision(text: &str) -> Decision {
    let Some(cleaned) = extract_json(text) else {
        return Decision::GiveUp {
            reason: format!("决策输出不是 JSON: {}", truncate_for_log(text)),
        };
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(cleaned) else {
        return Decision::GiveUp {
            reason: format!("决策 JSON 解析失败: {}", truncate_for_log(cleaned)),
        };
    };
    // 结论变体优先
    if let Some(d) = v.get("decision").and_then(|d| d.as_str()) {
        return match d {
            "done" => Decision::Done {
                summary: v
                    .get("summary")
                    .and_then(|s| s.as_str())
                    .unwrap_or("任务完成")
                    .to_string(),
            },
            "takeover" => Decision::Takeover {
                reason: string_field(&v, "reason", "模型请求用户接管"),
            },
            "giveup" => Decision::GiveUp {
                reason: string_field(&v, "reason", "模型放弃"),
            },
            other => Decision::GiveUp {
                reason: format!("未知 decision 变体: {other}"),
            },
        };
    }
    // 动作变体
    let Some(kind_str) = v.get("action").and_then(|a| a.as_str()) else {
        return Decision::GiveUp {
            reason: format!(
                "决策输出缺少 action/decision: {}",
                truncate_for_log(cleaned)
            ),
        };
    };
    let kind = match kind_str {
        "click" => GuiActionKind::Click,
        "double_click" => GuiActionKind::DoubleClick,
        "right_click" => GuiActionKind::RightClick,
        "type" => GuiActionKind::Type,
        "hotkey" => GuiActionKind::Hotkey,
        "focus_window" => GuiActionKind::FocusWindow,
        other => {
            return Decision::GiveUp {
                reason: format!("未知动作类型: {other}（决策层不允许编造动作原语）"),
            }
        }
    };
    let ref_id = v.get("ref").and_then(|r| r.as_str()).map(String::from);
    let payload = v
        .get("text")
        .or_else(|| v.get("key"))
        .and_then(|s| s.as_str())
        .map(String::from);
    // 缺陷 P（realtest5）：区分「替换全文」与「在光标处插入」。默认插入
    // （保留既有内容）；只有显式 "replace":true 才是清空整个字段再写入。
    let replace_all = matches!(kind, GuiActionKind::Type)
        && v.get("replace").and_then(|r| r.as_bool()).unwrap_or(false);
    // 必填参数形状校验（这是输出格式错误，不是幻觉——GiveUp 快速失败）
    match kind {
        GuiActionKind::Type if payload.is_none() => {
            return Decision::GiveUp {
                reason: "type 动作缺少 text".into(),
            }
        }
        GuiActionKind::Hotkey if payload.is_none() => {
            return Decision::GiveUp {
                reason: "hotkey 动作缺少 key".into(),
            }
        }
        _ => {}
    }
    Decision::Act(GuiAction {
        kind,
        ref_id,
        payload,
        replace_all,
    })
}

/// 容错提取 JSON：剥 markdown 围栏；前后散文时截取首个 { 到末个 }。
fn extract_json(text: &str) -> Option<&str> {
    let t = text.trim();
    let t = t
        .strip_prefix("```json")
        .or_else(|| t.strip_prefix("```"))
        .unwrap_or(t);
    let t = t.strip_suffix("```").unwrap_or(t).trim();
    if t.starts_with('{') {
        return Some(t);
    }
    let start = t.find('{')?;
    let end = t.rfind('}')?;
    (start < end).then(|| &t[start..=end])
}

fn string_field(v: &serde_json::Value, key: &str, fallback: &str) -> String {
    v.get(key)
        .and_then(|s| s.as_str())
        .unwrap_or(fallback)
        .to_string()
}

fn truncate_for_log(s: &str) -> String {
    crate::runtime::history::truncate_str(s, 120)
}

// ──────────────────────────────────────────────
// 同步桥 + 生产补全通道
// ──────────────────────────────────────────────

fn production_completion<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
) -> Box<dyn Fn(&str) -> Result<String, String> + Send + Sync> {
    let app = app.clone();
    // 构造点在异步上下文（cua_step_turn_body / 测试 runtime）→ 捕获 handle。
    // 捕不到（理论上不可能）→ 每次调用报可判定错误，不 panic。
    let handle = tokio::runtime::Handle::try_current().ok();
    Box::new(move |prompt| {
        let Some(rt) = &handle else {
            return Err("决策器无异步运行时上下文（构造点不在异步上下文）".into());
        };
        let (tx, rx) = std::sync::mpsc::channel::<Result<String, String>>();
        let rt = rt.clone();
        let app = app.clone();
        let prompt = prompt.to_string();
        std::thread::spawn(move || {
            let res = rt.block_on(async {
                match tokio::time::timeout(
                    Duration::from_secs(LLM_DECISION_TIMEOUT_SECS),
                    llm_decide_once(&app, &prompt),
                )
                .await
                {
                    Ok(r) => r,
                    Err(_) => Err(format!("决策 LLM 超时（>{LLM_DECISION_TIMEOUT_SECS}s）")),
                }
            });
            let _ = tx.send(res);
        });
        match rx.recv_timeout(Duration::from_secs(BRIDGE_HARD_DEADLINE_SECS)) {
            Ok(r) => r,
            Err(_) => Err("决策器同步桥无响应（worker 线程异常）".into()),
        }
    })
}

/// 一次非流式决策补全（与目标拆解 build_decomposition_request 同一条通道，
/// session_id 用保留名便于日志归属；无 persona、无工具——决策是纯函数调用）。
async fn llm_decide_once<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    prompt: &str,
) -> Result<String, String> {
    use crate::ai_chat::types::{ChatMessage, ChatRequest};
    let (provider, workspace) = crate::runtime::turn::resolve_provider_and_workspace(app).await?;
    let request = ChatRequest {
        session_id: "cua-step-decider".into(),
        messages: vec![
            ChatMessage {
                role: "system".into(),
                content: "你是桌面操作决策器。只输出一个 JSON 对象，禁止任何解释文字。\
                          只能引用控件树中真实存在的 ref；执行失败过的动作不要原样重复。"
                    .into(),
            },
            ChatMessage {
                role: "user".into(),
                content: prompt.to_string(),
            },
        ],
        system_prompt: String::new(),
        provider,
        tools: vec![],
        workspace_path: workspace,
        temperature: Some(0.1),
        round: 0,
        request_id: uuid::Uuid::new_v4().to_string(),
        turn_kind: crate::ai_chat::types::TurnKind::Normal,
        tools_curated: false,
        agent_mode: Default::default(),
        subject: String::new(),
    };
    crate::ai_chat::provider::send_non_stream_completion(app, &request, LLM_DECISION_MAX_TOKENS)
        .await
        .map_err(|e| e.message)
}

// ──────────────────────────────────────────────
// 测试：mock LLM 响应（绝不真调模型），复用 step::tests 的假实现。
// 三类场景：① 正常多步成功 ② 幻觉 ref → 失败回读 ③ 连续两次失败 → 接管。
// ──────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::embodiment::gui::model::{ActionPath, Reliability, TargetSpec};
    use crate::embodiment::gui::provider::{ActionExecutor, CuaError, CuaRuntimeDeps};
    use crate::embodiment::gui::refs::ElementBinding;
    use crate::embodiment::gui::safety::ActionBudget;
    use crate::embodiment::gui::step::tests::{test_tree, FakeProvider};
    use crate::embodiment::gui::step::{
        run_atomic_step, AtomicStepOutcome, EmergencyStop, SuspendReason,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    /// 罐头 LLM：按序弹出响应文本；耗尽后报错（防止测试静默吃满脚本）。
    struct CannedLlm {
        script: Mutex<std::collections::VecDeque<String>>,
        calls: AtomicUsize,
    }

    impl CannedLlm {
        fn new(script: Vec<&str>) -> Arc<Self> {
            Arc::new(Self {
                script: Mutex::new(script.into_iter().map(String::from).collect()),
                calls: AtomicUsize::new(0),
            })
        }
    }

    /// 用罐头 LLM 装配 LlmStepDecider。
    fn decider_with(llm: Arc<CannedLlm>) -> LlmStepDecider {
        LlmStepDecider {
            step_ctx: "在记事本里完成输入".into(),
            completion: Box::new(move |prompt: &str| {
                let n = llm.calls.fetch_add(1, Ordering::SeqCst);
                assert!(
                    prompt.contains("e1") && prompt.contains("【输出要求】"),
                    "prompt 应含控件树与输出契约"
                );
                let mut s = llm.script.lock().unwrap_or_else(|e| e.into_inner());
                s.pop_front()
                    .ok_or_else(|| format!("罐头脚本已耗尽（第 {} 次调用）", n + 1))
            }),
        }
    }

    /// 计数执行器：断言注入次数。
    #[derive(Default)]
    struct CountingExec(AtomicUsize);
    impl ActionExecutor for CountingExec {
        fn execute(
            &self,
            _a: &GuiAction,
            _t: &UiTree,
            _b: Option<&ElementBinding>,
        ) -> Result<ActionPath, CuaError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(ActionPath::UiaPattern)
        }
    }

    struct Idle10(f64);
    impl crate::embodiment::gui::provider::IdleProbe for Idle10 {
        fn idle_secs(&self) -> f64 {
            self.0
        }
    }

    struct AuthOn(bool);
    impl crate::embodiment::gui::provider::AuthorizationProbe for AuthOn {
        fn is_authorized(&self) -> bool {
            self.0
        }
    }

    fn whitelisted_policy() -> crate::embodiment::gui::safety::GuiPolicy {
        let mut p = crate::embodiment::gui::safety::GuiPolicy::default();
        p.allowed_apps = vec!["notepad.exe".into()];
        p
    }

    /// 装配全假运行时（除决策器外全部假实现，语义对齐 step::tests）。
    fn deps_with(decider: LlmStepDecider, provider: FakeProvider) -> CuaRuntimeDeps {
        CuaRuntimeDeps {
            provider: Box::new(provider),
            decider: Box::new(decider),
            executor: Box::new(CountingExec::default()),
            idle: Box::new(Idle10(10.0)),
            auth: Box::new(AuthOn(true)),
            policy: whitelisted_policy(),
        }
    }

    /// 失败记录构造（守卫测试用）。
    fn failed_record(detail: &str) -> ActionRecord {
        ActionRecord {
            action: GuiAction {
                kind: GuiActionKind::Click,
                ref_id: Some("e2".into()),
                payload: None,
                replace_all: false,
            },
            path: ActionPath::UiaPattern,
            reliability: Reliability::High,
            ok: false,
            detail: detail.into(),
            at: std::time::Instant::now(),
        }
    }

    fn run(deps: &CuaRuntimeDeps, history: &mut Vec<ActionRecord>) -> AtomicStepOutcome {
        let emergency = EmergencyStop::shared();
        let mut budget = ActionBudget::new(20);
        run_atomic_step(
            deps,
            &emergency,
            &TargetSpec::default(),
            &mut budget,
            history,
        )
    }

    // ⓪ 缺陷 M（realtest4）：思考型模型间歇性把 max_tokens 吃光 → 空文本输出。
    // 修法：重试一次 + 双空显式报错。罐头脚本直接模拟空响应。
    #[test]
    fn empty_llm_output_retried_once_then_recovers() {
        let llm = CannedLlm::new(vec![
            "",                                 // 第一次：空（思考吃光 max_tokens）
            r#"{"action":"click","ref":"e2"}"#, // 重试：正常决策
        ]);
        let decider = decider_with(llm);
        let decision = decider.decide(&test_tree(), &[]);
        assert!(
            matches!(&decision, Decision::Act(a) if a.ref_id.as_deref() == Some("e2")),
            "空输出重试一次后应恢复为正常决策，实际 {decision:?}"
        );
    }

    /// 双空必须**显式可判定**报错——绝不静默变成「决策输出不是 JSON:」
    ///（真机空响应正是被这种误导性 GiveUp 掩盖的）。
    #[test]
    fn double_empty_llm_output_fails_with_explicit_reason() {
        let llm = CannedLlm::new(vec!["", ""]);
        let decider = decider_with(llm);
        let decision = decider.decide(&test_tree(), &[]);
        match decision {
            Decision::GiveUp { reason } => {
                assert!(
                    reason.contains("空输出"),
                    "错误必须可判定（含「空输出」）: {reason}"
                )
            }
            other => panic!("双空应 GiveUp，实际 {other:?}"),
        }
    }

    // ① 正常多步成功：type（回读匹配）→ done
    #[test]
    fn llm_decider_success_multi_action() {
        let llm = CannedLlm::new(vec![
            r#"{"action":"type","ref":"e1","text":"你好"}"#,
            r#"{"decision":"done","summary":"输入完成"}"#,
        ]);
        let deps = deps_with(decider_with(llm), FakeProvider::new(true, Some("你好")));
        let mut history = vec![];
        let out = run(&deps, &mut history);
        match out {
            // Q（realtest5）：完成汇报携带系统回读证据（来自实际读回值）
            AtomicStepOutcome::Completed { summary } => assert!(
                summary.starts_with("输入完成（系统回读证据：控件实际读回全文 \"你好\"）"),
                "汇报应带实际读回证据: {summary}"
            ),
            other => panic!("期望 Completed，实际 {other:?}"),
        }
        assert_eq!(history.len(), 1, "一次成功动作应恰好留一条记录");
        assert!(history[0].ok, "回读匹配的动作应记成功");
    }

    // ② 幻觉 ref：不在树里的 e99 → 判无效、记失败（回读失败语义）、零注入
    #[test]
    fn llm_decider_hallucinated_ref_is_rejected_and_recorded() {
        let llm = CannedLlm::new(vec![
            r#"{"action":"click","ref":"e99"}"#,
            r#"{"decision":"done","summary":"should not reach"}"#,
        ]);
        let deps = deps_with(decider_with(llm), FakeProvider::new(true, None));
        let mut history = vec![];
        let out = run(&deps, &mut history);
        match out {
            AtomicStepOutcome::Refused { reason } => {
                let msg = reason.message();
                assert!(
                    msg.contains("未知引用") && msg.contains("e99"),
                    "拒绝原因应指向 ref 无效: {msg}"
                );
            }
            other => panic!("期望 Refused，实际 {other:?}"),
        }
        assert_eq!(history.len(), 1, "幻觉尝试必须留失败记录（决策反馈依赖它）");
        assert!(!history[0].ok);
        assert!(
            history[0].detail.contains("不在当前控件树"),
            "失败明细应写明目标不存在: {}",
            history[0].detail
        );
    }

    // ③ 连续两次失败 → 接管：守卫先于 LLM（零调用），原子层 Suspended(Takeover)
    #[test]
    fn llm_decider_degrades_to_takeover_after_two_failures() {
        let llm = CannedLlm::new(vec![]); // 空脚本：任何 LLM 调用都会报错
        let decider = decider_with(llm.clone());
        let history = vec![
            failed_record("回读失败: 期望 你好 实际 空"),
            failed_record("目标控件无效（e99 不在当前控件树）"),
        ];
        let decision = decider.decide(&test_tree(), &history);
        match decision {
            Decision::Takeover { reason } => {
                assert!(reason.contains("连续"), "接管理由应说明连续失败: {reason}");
            }
            other => panic!("期望 Takeover，实际 {other:?}"),
        }
        assert_eq!(
            llm.calls.load(Ordering::SeqCst),
            0,
            "守卫必须先于任何 LLM 调用"
        );
        // 全链路：带 2 条失败历史跑一步 → Suspended(Takeover)，不注入
        let deps = deps_with(decider_with(llm), FakeProvider::new(true, None));
        let mut history = vec![
            failed_record("回读失败: 期望 你好 实际 空"),
            failed_record("目标控件无效（e99 不在当前控件树）"),
        ];
        let out = run(&deps, &mut history);
        match out {
            AtomicStepOutcome::Suspended {
                reason: SuspendReason::Takeover { .. },
            } => {}
            other => panic!("期望 Suspended(Takeover)，实际 {other:?}"),
        }
    }

    // 解析层单元：围栏剥离 / 未知动作 / 缺参数 / 非 JSON
    #[test]
    fn parse_decision_fences_and_errors() {
        // markdown 围栏
        assert!(matches!(
            parse_decision("```json\n{\"decision\":\"done\",\"summary\":\"ok\"}\n```"),
            Decision::Done { .. }
        ));
        // 前后散文包裹
        assert!(matches!(
            parse_decision("好的，下一步是 {\"action\":\"click\",\"ref\":\"e2\"} 请执行"),
            Decision::Act(_)
        ));
        // 未知动作原语 → GiveUp（不允许编造）
        assert!(matches!(
            parse_decision(r#"{"action":"drag","ref":"e1"}"#),
            Decision::GiveUp { .. }
        ));
        // type 缺 text
        assert!(matches!(
            parse_decision(r#"{"action":"type","ref":"e1"}"#),
            Decision::GiveUp { .. }
        ));
        // 非 JSON
        assert!(matches!(
            parse_decision("先点击确定"),
            Decision::GiveUp { .. }
        ));
    }

    // 守卫只看尾部连续：单次失败不触发
    #[test]
    fn failure_guard_requires_consecutive_tail() {
        let h = vec![
            ActionRecord {
                action: GuiAction {
                    kind: GuiActionKind::Type,
                    ref_id: Some("e1".into()),
                    payload: Some("hi".into()),
                    replace_all: false,
                },
                path: ActionPath::UiaPattern,
                reliability: Reliability::High,
                ok: true,
                detail: "回读匹配".into(),
                at: std::time::Instant::now(),
            },
            failed_record("回读失败: 期望 hi 实际 空"),
        ];
        assert!(failure_guard(&h).is_none(), "1 次失败不该触发接管");
        assert!(failure_guard(&[failed_record("a"), failed_record("b")]).is_some());
    }

    // ── 缺陷 P（realtest5）：type 的 replace 标志解析 ──

    #[test]
    fn type_replace_flag_defaults_to_insert() {
        // 未带 replace → 插入语义（保留既有内容）
        match parse_decision(r#"{"action":"type","ref":"e1","text":"g1"}"#) {
            Decision::Act(a) => assert!(!a.replace_all, "默认必须插入语义"),
            other => panic!("期望 Act，实际 {other:?}"),
        }
        // 显式 replace:true → 替换全文语义
        match parse_decision(r#"{"action":"type","ref":"e1","text":"g1","replace":true}"#) {
            Decision::Act(a) => assert!(a.replace_all, "显式声明应解析为替换语义"),
            other => panic!("期望 Act，实际 {other:?}"),
        }
        // replace:false 等价缺省
        match parse_decision(r#"{"action":"type","ref":"e1","text":"g1","replace":false}"#) {
            Decision::Act(a) => assert!(!a.replace_all),
            other => panic!("期望 Act，实际 {other:?}"),
        }
        // 非 type 动作不受 replace 影响
        match parse_decision(r#"{"action":"click","ref":"e1","replace":true}"#) {
            Decision::Act(a) => assert!(!a.replace_all, "click 不承载替换语义"),
            other => panic!("期望 Act，实际 {other:?}"),
        }
    }
}
