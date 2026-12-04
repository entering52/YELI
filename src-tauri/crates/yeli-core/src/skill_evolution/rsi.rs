// skill_evolution/rsi.rs — Harness² 任务级递归（Propose–Probe–Compose，k=1）+ 经验反思
//
// 对应 Harness² core/recursion.py::run_parallel（k=1 时与 run_sequential 等价）与 selection.py 的反思步：
//
//   基线证据（harvest 到的真实任务）──┬─► 提案 INV（怎么干活）──► 探针 inv1 ─┐
//                                    ├─► 提案 DOM（懂什么）  ──► 探针 dom1 ─┼─► 合成 agg1 ──► 探针 agg1 ──► 反思 ──► 改进库
//                                    └─► 探针 base（基线 harness）──────────┘
//
// 预算恒等式（ledger.py）：R = 4k 次探针（base + 2k 候选 + k 终稿），P = 3k 次改进会话（INV + DOM + 合成）；
// 反思不计入（原版同样记在账外）。候选或终稿与基线完全相同时复用基线探针，记为 cached，不再花钱。
// 每个改进会话最多尝试 STAGE_ATTEMPTS 次：门控拒绝的原因原样回灌给模型重答一次，仍不合格就退回当前 harness
// （fell_back）——与 recursion.py::_run_stage 同一契约。
//
// 与原版的诚实差异（详见 wiki 函数级参考 FN-15）：
// - 探针不是真实重跑。夜璃的委托任务有副作用、要真实 CLI 与工作区，无法离线复现；探针只让模型在候选 harness 下
//   为同一任务写出**行动计划**，合成阶段比较的是「计划在基线失败的那一步有没有改变」。它是 Harness² 对比式探针的
//   廉价近似，不是执行证据——所以终稿仍然只进 staging，必须用户采纳才生效（安全契约不变）。
// - 选择（selection.py）由用户完成：采纳 / 放弃回写改进库的 status。

use serde::{Deserialize, Serialize};

use super::library::{EditRow, Experience, LibraryEntry};
use super::prompts::{self, SkillView};
use super::{
    extract_json_object, gate_proposal, now_ms, redact_secrets, truncate_chars, GateContext,
    HarvestedTask, RawProposal, SkillProposal,
};

pub(super) const STAGE_ATTEMPTS: u32 = 2;
const K: u32 = 1;
const PROPOSE_TOKENS: u32 = 3000;
const PROBE_TOKENS: u32 = 900;
const REFLECT_TOKENS: u32 = 1500;

/// 进化管线唯一的 LLM 依赖面（生产 = ProviderLlm；测试 = 脚本化假模型）
#[async_trait::async_trait]
pub trait EvoLlm: Send + Sync {
    async fn complete(&self, system: &str, user: &str, max_tokens: u32) -> Result<String, String>;
}

/// harness 中的一个技能（= skills.list 的一项）。停用的技能不进提示词，但仍参与门控的重名/去重判断
#[derive(Clone, Debug, PartialEq)]
pub struct HarnessSkill {
    pub name: String,
    pub description: String,
    pub content: String,
    pub enabled: bool,
}

/// 一个改进阶段的摘要（随 CycleReport 回前端）
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StageView {
    pub label: String,
    /// INV | DOM | AGG
    pub dim: String,
    pub kept_base: bool,
    pub fell_back: bool,
    pub attempts: u32,
    pub edits: Vec<String>,
    pub notes: String,
    pub error: String,
}

/// 一步 Harness² 递归的账（随 CycleReport 回前端）
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RsiSummary {
    pub method: String,
    pub probe_task: String,
    pub stages: Vec<StageView>,
    pub rollouts: u32,
    pub cached_rollouts: u32,
    pub sessions: u32,
    pub expected_rollouts: u32,
    pub expected_sessions: u32,
    pub kept_base: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lesson: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ledger_error: Option<String>,
}

pub struct StepInput<'a> {
    pub tasks: &'a [HarvestedTask],
    pub skills: &'a [HarnessSkill],
    pub library_text: String,
}

pub struct StepOutput {
    pub proposals: Vec<SkillProposal>,
    pub reject_reasons: Vec<String>,
    pub raw_proposals: usize,
    pub summary: RsiSummary,
    /// proposal_ids 由调用方在入 staging 后回填
    pub library_entry: LibraryEntry,
}

// ── 预算账本（ledger.py）────────────────────────────────────────────────

#[derive(Default)]
struct Ledger {
    rollouts: Vec<(String, bool)>,
    sessions: Vec<String>,
}

impl Ledger {
    fn rollout(&mut self, label: &str, cached: bool) {
        self.rollouts.push((label.to_string(), cached));
    }
    fn session(&mut self, label: &str) {
        self.sessions.push(label.to_string());
    }
    /// R = 4k、P = 3k 且无重复标签；先查重复——重复标签可以凑出正确的计数
    fn check_identity(&self) -> Result<(), String> {
        let mut seen = std::collections::HashSet::new();
        let mut dup = Vec::new();
        let labels = self
            .rollouts
            .iter()
            .map(|(l, _)| format!("rollout:{l}"))
            .chain(self.sessions.iter().map(|s| format!("session:{s}")));
        for l in labels {
            if !seen.insert(l.clone()) {
                dup.push(l);
            }
        }
        let (r, p) = (self.rollouts.len() as u32, self.sessions.len() as u32);
        if dup.is_empty() && r == 4 * K && p == 3 * K {
            return Ok(());
        }
        Err(format!(
            "预算恒等式不成立：R={r}（应 {}）、P={p}（应 {}）、重复标签 {dup:?}",
            4 * K,
            3 * K
        ))
    }
}

// ── 一个改进阶段（recursion.py::_run_stage）──────────────────────────────

struct Stage {
    label: String,
    dim: String,
    edits: Vec<SkillProposal>,
    kept_base: bool,
    fell_back: bool,
    execution_failed: bool,
    attempts: u32,
    notes: String,
    error: String,
    rejects: Vec<String>,
    raw: usize,
}

impl Stage {
    fn view(&self) -> StageView {
        StageView {
            label: self.label.clone(),
            dim: self.dim.clone(),
            kept_base: self.kept_base,
            fell_back: self.fell_back,
            attempts: self.attempts,
            edits: self
                .edits
                .iter()
                .map(|e| format!("{} {}", e.action, e.name))
                .collect(),
            notes: truncate_chars(&self.notes, 600),
            error: truncate_chars(&self.error, 300),
        }
    }
}

#[derive(Deserialize, Default)]
struct StageReply {
    #[serde(default)]
    decision: String,
    #[serde(default)]
    edits: Vec<serde_json::Value>,
    #[serde(default)]
    notes: String,
}

async fn run_stage(
    llm: &dyn EvoLlm,
    label: &str,
    dim: &str,
    mission: &str,
    ctx: &GateContext,
    source_tasks: &[String],
) -> Stage {
    let mut stage = Stage {
        label: label.into(),
        dim: dim.into(),
        edits: vec![],
        kept_base: true,
        fell_back: false,
        execution_failed: false,
        attempts: 0,
        notes: String::new(),
        error: String::new(),
        rejects: vec![],
        raw: 0,
    };
    let mut feedback = String::new();
    for attempt in 1..=STAGE_ATTEMPTS {
        stage.attempts = attempt;
        let prompt = if feedback.is_empty() {
            mission.to_string()
        } else {
            format!("{mission}\n\n# 你上一次的回答被拒绝了\n\n{feedback}\n\n修正后按同样的 JSON 格式重新回答。")
        };
        let raw = match llm
            .complete(prompts::SYSTEM_IMPROVER, &prompt, PROPOSE_TOKENS)
            .await
        {
            Ok(t) => t,
            Err(e) => {
                // 传输层失败不重试同一阶段（与原版 ProposerError 一致：execution_failed，退回当前 harness）
                stage.execution_failed = true;
                stage.fell_back = true;
                stage.error = crate::sanitize_log_message(&e);
                return stage;
            }
        };
        let Some(reply) =
            extract_json_object(&raw).and_then(|v| serde_json::from_value::<StageReply>(v).ok())
        else {
            feedback =
                "输出不是合法的 JSON 对象（需要 decision / edits / notes 三个字段）。".into();
            continue;
        };
        stage.notes = reply.notes.clone();
        if reply.decision.trim().eq_ignore_ascii_case("keep_base") || reply.edits.is_empty() {
            stage.kept_base = true;
            stage.edits.clear();
            stage.error.clear();
            return stage;
        }
        stage.raw = reply.edits.len();
        let mut ok = Vec::new();
        let mut bad = Vec::new();
        // 超出 2 条只截断、记一笔，不触发重答（重答要花一次完整调用，而多余的编辑并不影响前两条）
        let overflow = reply.edits.len().saturating_sub(2);
        for item in reply.edits.iter().take(2) {
            match serde_json::from_value::<RawProposal>(item.clone()) {
                Ok(rp) => match gate_proposal(&rp, ctx, source_tasks) {
                    Ok(p) if ok.iter().any(|x: &SkillProposal| x.name == p.name) => {
                        bad.push(format!("{}: 同一阶段内重名", p.name))
                    }
                    Ok(p) => ok.push(p),
                    Err(why) => bad.push(why),
                },
                Err(e) => bad.push(format!("编辑结构非法: {e}")),
            }
        }
        if bad.is_empty() || attempt == STAGE_ATTEMPTS {
            stage.kept_base = ok.is_empty();
            stage.fell_back = ok.is_empty();
            if ok.is_empty() {
                stage.error = bad.join("；");
            }
            if overflow > 0 {
                bad.push(format!("另有 {overflow} 条编辑超出上限 2 条，已忽略"));
            }
            stage.rejects = bad.iter().map(|b| format!("{label}: {b}")).collect();
            stage.edits = ok;
            return stage;
        }
        feedback = format!("这些编辑没有通过门控：{}。", bad.join("；"));
    }
    stage.fell_back = true;
    stage.kept_base = true;
    stage.error = truncate_chars(&feedback, 300);
    stage
}

// ── harness 运算 ──────────────────────────────────────────────────────

fn apply(base: &[HarnessSkill], edits: &[SkillProposal]) -> Vec<HarnessSkill> {
    let mut out = base.to_vec();
    for e in edits {
        let s = HarnessSkill {
            name: e.name.clone(),
            description: e.description.clone(),
            content: e.content.clone(),
            enabled: true,
        };
        match out
            .iter()
            .position(|x| x.name.eq_ignore_ascii_case(&e.name))
        {
            Some(i) => out[i] = s,
            None => out.push(s),
        }
    }
    out
}

fn render(h: &[HarnessSkill]) -> String {
    let views: Vec<SkillView<'_>> = h
        .iter()
        .filter(|s| s.enabled)
        .map(|s| SkillView {
            name: &s.name,
            description: &s.description,
            content: &s.content,
        })
        .collect();
    prompts::render_harness(&views)
}

fn render_edits(edits: &[SkillProposal]) -> String {
    if edits.is_empty() {
        return "（KEEP_BASE：未改动）".into();
    }
    edits
        .iter()
        .map(|e| {
            format!(
                "- {} `{}`：{}\n  依据：{}\n  正文：{}",
                e.action,
                e.name,
                e.description,
                e.rationale,
                truncate_chars(&e.content, 1200)
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn render_evidence(tasks: &[HarvestedTask]) -> String {
    tasks
        .iter()
        .map(|t| {
            let errors = if t.errors.is_empty() {
                String::new()
            } else {
                format!(" 错误: {}", t.errors.join("; "))
            };
            redact_secrets(&format!(
                "- [{}] [{}] [agent={}] {} => {}{}",
                t.task_id, t.status, t.agent, t.objective, t.summary, errors
            ))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// 探针任务：最近一条未成功的任务（失败最能区分 harness），都成功就取最近一条
fn pick_probe_task(tasks: &[HarvestedTask]) -> &HarvestedTask {
    tasks
        .iter()
        .find(|t| t.status != "completed")
        .unwrap_or(&tasks[0])
}

async fn probe(
    llm: &dyn EvoLlm,
    task: &HarvestedTask,
    harness: &[HarnessSkill],
) -> Result<String, String> {
    let task_text = redact_secrets(&format!(
        "目标：{}\n执行代理：{}",
        task.objective, task.agent
    ));
    llm.complete(
        prompts::SYSTEM_EXECUTOR,
        &prompts::probe(&task_text, &render(harness)),
        PROBE_TOKENS,
    )
    .await
    .map(|p| truncate_chars(p.trim(), 1500))
    .map_err(|e| crate::sanitize_log_message(&e))
}

fn plan_text(r: &Result<String, String>) -> String {
    match r {
        Ok(p) if !p.trim().is_empty() => p.clone(),
        Ok(_) => "（探针没有产出计划）".into(),
        Err(e) => format!("（探针失败：{e}）"),
    }
}

// ── 反思（selection.py 的 experience 步）──────────────────────────────

#[derive(Deserialize, Default)]
struct ReflectReply {
    #[serde(default)]
    edits: Vec<EditRow>,
    #[serde(default)]
    experience: Option<Experience>,
}

/// 只靠 confounded / no observed effect 行支撑的经验是猜测 ⇒ 丢弃（确定性执行原版提示词里的那条规则）
fn admissible(reply: ReflectReply) -> (Vec<EditRow>, Option<Experience>) {
    let grounded = reply
        .edits
        .iter()
        .any(|r| matches!(r.verdict.trim().to_lowercase().as_str(), "helped" | "hurt"));
    let exp = reply
        .experience
        .filter(|x| x.is_complete() && grounded)
        .map(|mut x| {
            x.cue = truncate_chars(&redact_secrets(&x.cue), 300);
            x.lesson = truncate_chars(&redact_secrets(&x.lesson), 600);
            x.evidence = truncate_chars(&redact_secrets(&x.evidence), 600);
            x.confidence = truncate_chars(&x.confidence, 120);
            x
        });
    (reply.edits.into_iter().take(12).collect(), exp)
}

// ── 一步递归 ─────────────────────────────────────────────────────────

pub async fn run_step(llm: &dyn EvoLlm, input: StepInput<'_>) -> Result<StepOutput, String> {
    let tasks = input.tasks;
    if tasks.is_empty() {
        return Err("没有可用的任务证据".into());
    }
    let base = input.skills;
    let source_tasks: Vec<String> = tasks.iter().map(|t| t.task_id.clone()).collect();
    let evidence = render_evidence(tasks);
    let base_text = render(base);
    let ctx = GateContext {
        existing_names: base.iter().map(|s| s.name.clone()).collect(),
        existing_digest: base
            .iter()
            .map(|s| format!("{} {}", s.name, s.description))
            .collect(),
    };
    let probe_task = pick_probe_task(tasks);
    let mut ledger = Ledger::default();

    // 阶段一：INV ‖ DOM ‖ 基线探针（三者互不依赖）
    let inv_job = prompts::propose("INV", &evidence, &base_text, &input.library_text);
    let dom_job = prompts::propose("DOM", &evidence, &base_text, &input.library_text);
    let (inv, dom, base_plan) = tokio::join!(
        run_stage(llm, "inv1", "INV", &inv_job, &ctx, &source_tasks),
        run_stage(llm, "dom1", "DOM", &dom_job, &ctx, &source_tasks),
        probe(llm, probe_task, base),
    );
    ledger.rollout("base", false);
    ledger.session("inv1");
    ledger.session("dom1");
    if inv.execution_failed && dom.execution_failed {
        return Err(format!("LLM 调用失败：{}", inv.error));
    }

    // 阶段二：候选探针（与基线相同的 harness 复用基线探针）
    let inv_h = apply(base, &inv.edits);
    let dom_h = apply(base, &dom.edits);
    let (inv_plan, dom_plan) = tokio::join!(
        async {
            if inv.edits.is_empty() {
                None
            } else {
                Some(probe(llm, probe_task, &inv_h).await)
            }
        },
        async {
            if dom.edits.is_empty() {
                None
            } else {
                Some(probe(llm, probe_task, &dom_h).await)
            }
        },
    );
    ledger.rollout("inv1", inv_plan.is_none());
    ledger.rollout("dom1", dom_plan.is_none());
    let inv_plan = inv_plan.unwrap_or_else(|| base_plan.clone());
    let dom_plan = dom_plan.unwrap_or_else(|| base_plan.clone());

    // 阶段三：合成
    let pool = format!(
        "## 探针任务\n[{}] {}\n\n## base（未修改的 harness）的计划\n{}\n\n## inv1 的编辑\n{}\n### inv1 的计划\n{}\n\n## dom1 的编辑\n{}\n### dom1 的计划\n{}",
        probe_task.task_id,
        probe_task.objective,
        plan_text(&base_plan),
        render_edits(&inv.edits),
        plan_text(&inv_plan),
        render_edits(&dom.edits),
        plan_text(&dom_plan),
    );
    let decisions = [&inv, &dom]
        .iter()
        .map(|s| {
            format!(
                "{}: {}",
                s.label,
                if s.error.is_empty() {
                    &s.notes
                } else {
                    &s.error
                }
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let agg_job = prompts::compose(
        &evidence,
        &base_text,
        &pool,
        &decisions,
        &input.library_text,
    );
    let agg = run_stage(llm, "agg1", "AGG", &agg_job, &ctx, &source_tasks).await;
    ledger.session("agg1");

    // 阶段四：终稿探针（未改动 ⇒ 复用基线）
    let final_h = apply(base, &agg.edits);
    let final_plan = if agg.edits.is_empty() {
        ledger.rollout("agg1", true);
        base_plan.clone()
    } else {
        ledger.rollout("agg1", false);
        probe(llm, probe_task, &final_h).await
    };

    // 阶段五：反思（账外；失败不影响终稿）
    let record = format!(
        "{pool}\n\n## agg1（合成终稿）的编辑\n{}\n### agg1 的计划\n{}\n\n## 合成说明\n{}",
        render_edits(&agg.edits),
        plan_text(&final_plan),
        if agg.error.is_empty() {
            &agg.notes
        } else {
            &agg.error
        },
    );
    let (edit_rows, experience) = match llm
        .complete(
            prompts::SYSTEM_REFLECTOR,
            &prompts::reflect(&evidence, &record),
            REFLECT_TOKENS,
        )
        .await
    {
        Ok(raw) => admissible(
            extract_json_object(&raw)
                .and_then(|v| serde_json::from_value::<ReflectReply>(v).ok())
                .unwrap_or_default(),
        ),
        Err(e) => {
            tracing::warn!(target: "SkillEvolution", "反思调用失败（本轮不写经验）: {}", crate::sanitize_log_message(&e));
            (vec![], None)
        }
    };

    let ledger_error = ledger.check_identity().err();
    if let Some(e) = &ledger_error {
        tracing::warn!(target: "SkillEvolution", "{e}");
    }

    // 终稿 → staging 提案：把合成说明附在依据后面，方便用户审批时看见证据链
    let notes_tail = truncate_chars(agg.notes.trim(), 240);
    let proposals: Vec<SkillProposal> = agg
        .edits
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let mut p = p.clone();
            p.id = format!("p{}_{}", i, now_ms());
            if !notes_tail.is_empty() {
                p.rationale = truncate_chars(
                    &format!("{}｜Harness² 合成：{}", p.rationale, notes_tail),
                    600,
                );
            }
            p
        })
        .collect();

    let mut reject_reasons = Vec::new();
    for s in [&inv, &dom, &agg] {
        reject_reasons.extend(s.rejects.iter().cloned());
    }
    let cached = ledger.rollouts.iter().filter(|(_, c)| *c).count() as u32;
    let summary = RsiSummary {
        method: format!("Harness² 并行递归 k={K}（INV/DOM 提案 → 计划探针 → 合成 → 反思）"),
        probe_task: probe_task.task_id.clone(),
        stages: vec![inv.view(), dom.view(), agg.view()],
        rollouts: ledger.rollouts.len() as u32,
        cached_rollouts: cached,
        sessions: ledger.sessions.len() as u32,
        expected_rollouts: 4 * K,
        expected_sessions: 3 * K,
        kept_base: agg.edits.is_empty(),
        lesson: experience.as_ref().map(|x| x.lesson.clone()),
        ledger_error,
    };
    let library_entry = LibraryEntry {
        id: format!("lib_{}", now_ms()),
        created_at: now_ms(),
        task_ids: source_tasks,
        proposal_ids: vec![],
        edits: edit_rows,
        experience,
        status: if proposals.is_empty() {
            "kept_base".into()
        } else {
            "pending".into()
        },
    };
    Ok(StepOutput {
        raw_proposals: inv.raw + dom.raw + agg.raw,
        proposals,
        reject_reasons,
        summary,
        library_entry,
    })
}
