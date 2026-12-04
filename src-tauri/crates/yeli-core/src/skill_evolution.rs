// 自我进化 — Harness² 递归自我改进（RSI）在技能层的原生 Rust 实现
//
// 2026-11-24 起，mine 步骤由「一次 LLM 反思」换成 Harness²（Recursive Agent Harnessing，Google，
// docs/harness2-main，Apache-2.0）的两级递归，模型权重不动、只改 harness（= 技能清单）：
// - 任务级递归（skill_evolution/rsi.rs）：对同一批证据，INV（怎么干活）与 DOM（懂什么）两个维度各提一个
//   候选 → 在同一任务上探针 → 依据计划差异合成唯一终稿（MERGE / ADOPT ONE / KEEP_BASE），全程没有标准答案；
// - harnessing 级递归（skill_evolution/library.rs）：每轮反思写下每条编辑的观察效果与至多一条可迁移经验，
//   下一轮先读改进库再提案；用户的采纳 / 放弃回写经验的 status（= 原版的选择步）。
//
// 保留的安全契约（自 SkillOpt-Sleep 移植版起不变）：
// 1. 循环永不直接修改 live 技能列表 —— 终稿只写入 staging，用户显式 adopt 才生效（面板按钮，或主人在聊天里答应后
//    她调 evolution_decide——后者有「问过之后主人至少又说过一句」的确定性闸，见 offer.rs）；循环本身由 auto.rs 自动跑；
// 2. adopt 前先备份当前技能列表（skill_backups/）；
// 3. 门控（gate）在 Rust 侧确定性执行：schema / 尺寸 / 置信度 / 去重 / 秘密 redact，提案阶段与合成阶段都过一遍；
// 4. 证据是数据不是指令（提示词显式隔离），LLM 调用全部走 `rsi::EvoLlm`，测试可注入假模型。
//
// 历史：更早的旧实现（src/core/evolution/consolidate.ts，纯前端时间阈值队列，无 LLM、无输入源）从不产生进化，
// 已删除。harvest 源：process_manager 的委托任务终结记录 + 夜璃自身回合的工具失败 / 用户拒绝
// （skill_evolution/signals.rs 旁听 agent://stream，2026-11-25）。设计与差异说明见 wiki 函数级参考 FN-15。

use serde::{Deserialize, Serialize};
use std::sync::Mutex;
use tauri::{Emitter, Manager};

mod auto;
mod library;
mod llm;
mod offer;
mod prompts;
mod rsi;
mod signals;

pub use library::{EditRow, Experience, LibraryEntry};
pub(crate) use offer::{execute_decide_tool, inject as inject_offer};
pub use rsi::{EvoLlm, HarnessSkill, RsiSummary, StageView};

// 技能清单配置键：adopt 直接写它，gate 从它读「现有技能」——**必须**引用 skill_tool 的
// 单一真相源，勿在本文件写字面量。2026-09-11 修正：本文件曾自带一份值不同的副本
// （"yeli_agent_skills_v2"），而 UI 早已改用 skills.list，导致 adopt 产出对用户
// 完全不可见（设置页不显示、也不进 LLM 注入），gate 的去重上下文同样取错。
use crate::ai_chat::tools::skill_tool::SKILLS_LIST_KEY;
use crate::events::EVENT_EVOLUTION_CHANGED;

// ── 数据结构 ────────────────────────────────────────────────────

/// harvest 记录：一次委托任务的终结快照，或夜璃自身一个回合的失败信号（`task_id = turn:…`，见 signals.rs）
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarvestedTask {
    pub task_id: String,
    pub objective: String,
    pub agent: String,
    /// 委托：completed | failed | timeout；自身回合：tool_failed | user_rejected
    pub status: String,
    pub summary: String,
    pub errors: Vec<String>,
    pub finished_at: u64,
    /// 被某一轮递归用作证据的时间（None = 未消费）。修「同一批记录被反复喂给 LLM」的旧缺陷。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consumed_at: Option<u64>,
}

/// skill 提案（staging 中的待采纳项）
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillProposal {
    pub id: String,
    /// create | update
    pub action: String,
    pub name: String,
    pub description: String,
    /// 规则正文（写入 AgentSkill.content）
    pub content: String,
    /// 提炼依据（含 Harness² 合成说明）
    pub rationale: String,
    pub confidence: f64,
    /// 提案依据的任务 ID
    pub source_tasks: Vec<String>,
    pub created_at: u64,
    /// 已被注入聊天问主人的用户回合数（0 = 还没问；判据见 offer.rs）。旧 staging 文件没有这列 ⇒ 0。
    #[serde(default)]
    pub offered: u32,
}

/// 一次进化循环的报告
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CycleReport {
    pub ran_at: u64,
    pub harvested: usize,
    pub raw_proposals: usize,
    /// **本轮**进入 staging 的提案数（2026-11-24 前误报为 staging 总数）
    pub accepted: usize,
    pub rejected: usize,
    /// 每条被拒提案的简短原因
    pub reject_reasons: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Harness² 一步递归的账（各阶段、探针/会话计数、本轮经验）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rsi: Option<RsiSummary>,
}

impl CycleReport {
    fn failed(ran_at: u64, harvested: usize, error: String) -> Self {
        Self {
            ran_at,
            harvested,
            raw_proposals: 0,
            accepted: 0,
            rejected: 0,
            reject_reasons: vec![],
            error: Some(error),
            rsi: None,
        }
    }
}

/// 进化状态（harvest 源 + staging + 改进库 + 最近报告）
pub struct EvolutionStore {
    harvested: Mutex<Vec<HarvestedTask>>,
    staged: Mutex<Vec<SkillProposal>>,
    library: Mutex<library::Library>,
    last_report: Mutex<Option<CycleReport>>,
    /// 防止两次循环并发（按钮连点 / auto.rs 定时触发）
    running: std::sync::atomic::AtomicBool,
    /// 上一次开始在聊天里问一条新提案的时刻（ms；0 = 本次启动后还没问过）
    last_offer_start: std::sync::atomic::AtomicU64,
}

const MAX_HARVEST: usize = 200;
const MAX_STAGED: usize = 20;
/// 一轮递归最多取 N 条未消费任务作为基线证据
const MINE_WINDOW: usize = 20;
/// 少于 MIN_EVIDENCE 条未消费任务不运行循环（证据不足，避免无中生有）
const MIN_EVIDENCE: usize = 3;

impl Default for EvolutionStore {
    fn default() -> Self {
        Self::new()
    }
}

impl EvolutionStore {
    pub fn new() -> Self {
        Self {
            harvested: Mutex::new(Vec::new()),
            staged: Mutex::new(Vec::new()),
            library: Mutex::new(library::Library::default()),
            last_report: Mutex::new(None),
            running: std::sync::atomic::AtomicBool::new(false),
            last_offer_start: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// 还没被任何一轮用作证据的记录数（auto.rs 判断要不要跑）
    fn unconsumed_count(&self) -> usize {
        self.harvested
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|t| t.consumed_at.is_none())
            .count()
    }

    /// 启动时从磁盘恢复（harvest + staging + 改进库；失败静默，等同空库重新积累）
    pub fn restore(&self, app_data: &std::path::Path) {
        if let Ok(text) = std::fs::read_to_string(app_data.join("evolution_harvest.json")) {
            if let Ok(list) = serde_json::from_str::<Vec<HarvestedTask>>(&text) {
                *self.harvested.lock().unwrap_or_else(|e| e.into_inner()) = list;
            }
        }
        if let Ok(text) = std::fs::read_to_string(app_data.join("skill_staging.json")) {
            if let Ok(list) = serde_json::from_str::<Vec<SkillProposal>>(&text) {
                *self.staged.lock().unwrap_or_else(|e| e.into_inner()) = list;
            }
        }
        *self.library.lock().unwrap_or_else(|e| e.into_inner()) = library::Library::load(app_data);
    }

    fn persist(&self, app_data: &std::path::Path) {
        let h = self.harvested.lock().unwrap_or_else(|e| e.into_inner());
        if let Ok(text) = serde_json::to_string_pretty(&*h) {
            if let Err(e) = std::fs::write(app_data.join("evolution_harvest.json"), text) {
                tracing::warn!(target: "SkillEvolution", "harvest 落盘失败（本次采集下次启动就没了）: {e}");
            }
        }
        drop(h);
        let s = self.staged.lock().unwrap_or_else(|e| e.into_inner());
        if let Ok(text) = serde_json::to_string_pretty(&*s) {
            if let Err(e) = std::fs::write(app_data.join("skill_staging.json"), text) {
                tracing::warn!(target: "SkillEvolution", "staging 落盘失败（待审技能下次启动就没了）: {e}");
            }
        }
    }

    /// 用户裁决回写改进库（Harness² 的选择步由用户完成）
    fn mark_library(&self, app_data: Option<&std::path::Path>, proposal_id: &str, status: &str) {
        let mut lib = self.library.lock().unwrap_or_else(|e| e.into_inner());
        if lib.mark_proposal(proposal_id, status) {
            if let Some(dir) = app_data {
                lib.save(dir);
            }
        }
    }
}

/// 启动装配：manage 进化状态 + 注册自身回合的失败信号旁听 + 自动循环（lib.rs 调一次）
pub fn install<R: tauri::Runtime>(app: &tauri::AppHandle<R>, store: EvolutionStore) {
    app.manage(store);
    signals::listen(app);
    auto::spawn(app.clone());
}

// ── harvest：process_manager 任务终结时调用 ─────────────────────

pub fn record_harvest<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    task_id: &str,
    objective: &str,
    agent: &str,
    status: &str,
    summary: &str,
    errors: &[String],
) {
    let Some(store) = app.try_state::<EvolutionStore>() else {
        return;
    };
    let record = HarvestedTask {
        task_id: task_id.to_string(),
        objective: truncate_chars(objective, 300),
        agent: agent.to_string(),
        status: status.to_string(),
        summary: truncate_chars(summary, 500),
        errors: errors
            .iter()
            .take(3)
            .map(|e| truncate_chars(e, 200))
            .collect(),
        finished_at: now_ms(),
        consumed_at: None,
    };
    if let Ok(dir) = app.path().app_data_dir() {
        let mut guard = store.harvested.lock().unwrap_or_else(|e| e.into_inner());
        guard.insert(0, record);
        let len = guard.len();
        if len > MAX_HARVEST {
            guard.truncate(MAX_HARVEST);
        }
        drop(guard);
        store.persist(&dir);
    }
}

// ── LLM：生产实现见 skill_evolution/llm.rs（ProviderLlm），管线只依赖 rsi::EvoLlm ─────

/// 从 LLM 输出中提取 JSON 对象（容忍 ```json 围栏与前后杂文字）
fn extract_json_object(raw: &str) -> Option<serde_json::Value> {
    let cleaned = raw
        .trim()
        .trim_start_matches("```json")
        .trim_start_matches("```")
        .trim_end_matches("```")
        .trim();
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(cleaned) {
        if v.is_object() {
            return Some(v);
        }
    }
    // 回退：截取首个 '{' 到最后一个 '}'
    if let (Some(s), Some(e)) = (cleaned.find('{'), cleaned.rfind('}')) {
        if s < e {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&cleaned[s..=e]) {
                if v.is_object() {
                    return Some(v);
                }
            }
        }
    }
    None
}

/// LLM 原始提案的宽松结构
#[derive(Deserialize)]
struct RawProposal {
    action: Option<String>,
    name: Option<String>,
    description: Option<String>,
    content: Option<String>,
    rationale: Option<String>,
    confidence: Option<f64>,
}

// ── gate：确定性校验（skillopt gate 的最小移植）────────────────

/// 简单秘密 redact：`api_key=xxx` / `"token": "xxx"` 等模式 → [REDACTED]
fn redact_secrets(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let markers = ["api_key", "apikey", "token", "password", "passwd", "secret"];
    let chars: Vec<char> = text.chars().collect();
    let lower: String = text.to_lowercase();
    let lower_chars: Vec<char> = lower.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let rest: String = lower_chars[i..].iter().collect();
        let hit = markers.iter().find_map(|m| {
            if let Some(after) = rest.strip_prefix(m) {
                // marker 后必须紧跟 = 或 : 才算凭据赋值
                let after_trim = after.trim_start();
                if after_trim.starts_with('=') || after_trim.starts_with(':') {
                    Some(m.len())
                } else {
                    None
                }
            } else {
                None
            }
        });
        if let Some(mlen) = hit {
            // 拷贝 marker（保持原大小写）+ 分隔符
            let mut j = i + mlen;
            out.extend(&chars[i..j]);
            // 拷贝到 = / : 之后（含可能的空格）
            while j < chars.len() && (chars[j] == ' ' || chars[j] == '\t') {
                out.push(chars[j]);
                j += 1;
            }
            if j < chars.len() && (chars[j] == '=' || chars[j] == ':') {
                out.push(chars[j]);
                j += 1;
                while j < chars.len() && (chars[j] == ' ' || chars[j] == '\t') {
                    out.push(chars[j]);
                    j += 1;
                }
                out.push_str("[REDACTED]");
                // 跳过值（到空白/引号外结尾）
                while j < chars.len() && !chars[j].is_whitespace() {
                    j += 1;
                }
            }
            i = j;
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

/// 词级 Jaccard 相似度（与旧 consolidate.ts 同源，用于去重）
fn similarity(a: &str, b: &str) -> f64 {
    use std::collections::HashSet;
    let wa: HashSet<String> = a
        .to_lowercase()
        .split_whitespace()
        .filter(|w| w.chars().count() > 1)
        .map(String::from)
        .collect();
    let wb: HashSet<String> = b
        .to_lowercase()
        .split_whitespace()
        .filter(|w| w.chars().count() > 1)
        .map(String::from)
        .collect();
    let inter = wa.intersection(&wb).count();
    let union = wa.union(&wb).count();
    if union == 0 {
        0.0
    } else {
        inter as f64 / union as f64
    }
}

/// 名称清洗：只保留 [a-zA-Z0-9_-]
fn sanitize_name(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect::<String>()
        .to_lowercase()
}

struct GateContext {
    existing_names: Vec<String>,
    /// 与 existing_names 下标对齐：`"<name> <description>"`
    existing_digest: Vec<String>,
}

/// 单提案门控：返回 Err(原因) 拒绝，Ok(proposal) 通过
fn gate_proposal(
    raw: &RawProposal,
    ctx: &GateContext,
    source_tasks: &[String],
) -> Result<SkillProposal, String> {
    let action = raw.action.as_deref().unwrap_or("create").to_string();
    if action != "create" && action != "update" {
        return Err("action 非法".into());
    }
    let name = sanitize_name(raw.name.as_deref().unwrap_or(""));
    if name.len() < 2 || name.len() > 40 {
        return Err("name 长度非法（2~40）".into());
    }
    let confidence = raw.confidence.unwrap_or(0.0);
    if !(0.0..=1.0).contains(&confidence) || confidence < 0.55 {
        return Err(format!("{name}: confidence 不足 ({:.2})", confidence));
    }
    let description = truncate_chars(raw.description.as_deref().unwrap_or(""), 200);
    if description.chars().count() < 4 {
        return Err(format!("{name}: description 过短"));
    }
    let content = redact_secrets(raw.content.as_deref().unwrap_or(""));
    let clen = content.chars().count();
    if clen < 64 {
        return Err(format!("{name}: content 过短（<64 字）"));
    }
    if clen > 6000 {
        return Err(format!("{name}: content 超长（>6000 字）"));
    }
    let exists = ctx
        .existing_names
        .iter()
        .any(|n| n.eq_ignore_ascii_case(&name));
    match action.as_str() {
        "create" if exists => return Err(format!("技能 {} 已存在（应用 update）", name)),
        "update" if !exists => return Err(format!("update 目标 {} 不存在", name)),
        _ => {}
    }
    // 去重：与**其他**现有技能摘要相似度过高 → 拒绝。update 不和自己比——2026-11-24 前
    // 「保留原描述、只改正文」的 update 会因为与自身摘要相同被判重复，update 实际无法通过。
    let digest = format!("{} {}", name, description);
    for (i, d) in ctx.existing_digest.iter().enumerate() {
        let is_self = ctx
            .existing_names
            .get(i)
            .is_some_and(|n| n.eq_ignore_ascii_case(&name));
        if action == "update" && is_self {
            continue;
        }
        if similarity(&digest, d) > 0.75 {
            return Err(format!("{name}: 与现有技能重复"));
        }
    }
    Ok(SkillProposal {
        id: format!("p_{}", now_ms()),
        action,
        name,
        description,
        content,
        rationale: truncate_chars(raw.rationale.as_deref().unwrap_or(""), 400),
        confidence,
        source_tasks: source_tasks.to_vec(),
        created_at: now_ms(),
        offered: 0,
    })
}

// ── Tauri 命令 ────────────────────────────────────────────────

/// 运行一次进化循环：harvest 证据 → Harness² 一步递归 → gate → stage
#[tauri::command]
pub async fn evolution_run_cycle<R: tauri::Runtime>(app: tauri::AppHandle<R>) -> CycleReport {
    let report = run_cycle_inner(&app, None).await;
    *app.state::<EvolutionStore>()
        .last_report
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(report.clone());
    let _ = app.emit(EVENT_EVOLUTION_CHANGED, ());
    report
}

/// 循环主体。`llm = None` ⇒ 用当前活动 provider；测试注入假模型。
pub(crate) async fn run_cycle_inner<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    llm: Option<&dyn EvoLlm>,
) -> CycleReport {
    use std::sync::atomic::Ordering;
    let store = app.state::<EvolutionStore>();
    let ran_at = now_ms();
    if store.running.swap(true, Ordering::AcqRel) {
        return CycleReport::failed(ran_at, 0, "已有一轮进化循环在运行，请等它结束".into());
    }
    let report = run_cycle_locked(app, llm, ran_at).await;
    store.running.store(false, Ordering::Release);
    report
}

async fn run_cycle_locked<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    llm: Option<&dyn EvoLlm>,
    ran_at: u64,
) -> CycleReport {
    let store = app.state::<EvolutionStore>();
    let tasks: Vec<HarvestedTask> = {
        let guard = store.harvested.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .iter()
            .filter(|t| t.consumed_at.is_none())
            .take(MINE_WINDOW)
            .cloned()
            .collect()
    };
    if tasks.len() < MIN_EVIDENCE {
        return CycleReport::failed(
            ran_at,
            tasks.len(),
            format!(
                "任务证据不足（{}/{}）：每轮需要至少 {} 条尚未用过的记录（委托任务终结，或夜璃自己回合里的工具失败 / 被你拒绝），积累更多后再试",
                tasks.len(),
                MIN_EVIDENCE,
                MIN_EVIDENCE
            ),
        );
    }

    let cm = app.state::<crate::config::ConfigManager<R>>();
    let provider_llm;
    let llm: &dyn EvoLlm = match llm {
        Some(l) => l,
        None => match cm
            .get_active_provider_id()
            .and_then(|id| cm.get_provider_by_id(&id))
        {
            Some(provider) => {
                provider_llm = llm::ProviderLlm { provider };
                &provider_llm
            }
            None => {
                return CycleReport::failed(
                    ran_at,
                    tasks.len(),
                    "无可用 LLM provider，无法运行进化循环".into(),
                )
            }
        },
    };

    // 当前 harness = 技能清单（gate 上下文 + 提案输入）
    let raw_skills: Vec<serde_json::Value> = cm.get(SKILLS_LIST_KEY).unwrap_or_default();
    let skills: Vec<HarnessSkill> = raw_skills
        .iter()
        .filter_map(|s| {
            let name = s.get("name").and_then(|v| v.as_str()).unwrap_or("");
            (!name.is_empty()).then(|| HarnessSkill {
                name: name.to_string(),
                description: s
                    .get("description")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                content: s
                    .get("content")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                enabled: s.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true),
            })
        })
        .collect();
    let library_text = store
        .library
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .render();

    let step = match rsi::run_step(
        llm,
        rsi::StepInput {
            tasks: &tasks,
            skills: &skills,
            library_text,
        },
    )
    .await
    {
        Ok(s) => s,
        Err(e) => {
            return CycleReport::failed(
                ran_at,
                tasks.len(),
                format!("进化循环失败: {}", crate::sanitize_log_message(&e)),
            )
        }
    };

    let accepted = step.proposals.len();
    let dir = data_dir(&app);
    // stage：合并进 staging（同名替换；不清空旧的，等待用户处置；容量上限截断）
    {
        let mut staged = store.staged.lock().unwrap_or_else(|e| e.into_inner());
        for p in step.proposals.iter().cloned() {
            staged.retain(|s| s.name != p.name);
            staged.insert(0, p);
        }
        staged.truncate(MAX_STAGED);
    }
    // 消费证据：本轮用过的任务不再进入下一轮窗口
    {
        let used: std::collections::HashSet<&str> =
            tasks.iter().map(|t| t.task_id.as_str()).collect();
        let mut h = store.harvested.lock().unwrap_or_else(|e| e.into_inner());
        for t in h.iter_mut().filter(|t| used.contains(t.task_id.as_str())) {
            t.consumed_at = Some(ran_at);
        }
    }
    // 改进库：写入本轮编辑行与经验（harnessing 级递归）
    {
        let mut entry = step.library_entry;
        entry.proposal_ids = step.proposals.iter().map(|p| p.id.clone()).collect();
        let mut lib = store.library.lock().unwrap_or_else(|e| e.into_inner());
        lib.push(entry);
        if let Some(d) = &dir {
            lib.save(d);
        }
    }
    if let Some(d) = &dir {
        store.persist(d);
    }

    CycleReport {
        ran_at,
        harvested: tasks.len(),
        raw_proposals: step.raw_proposals,
        accepted,
        rejected: step.reject_reasons.len(),
        reject_reasons: step.reject_reasons,
        error: None,
        rsi: Some(step.summary),
    }
}

/// staging 列表
#[tauri::command]
pub fn evolution_staging_list<R: tauri::Runtime>(app: tauri::AppHandle<R>) -> Vec<SkillProposal> {
    app.state::<EvolutionStore>()
        .staged
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// 最近一次循环报告
#[tauri::command]
pub fn evolution_last_report<R: tauri::Runtime>(app: tauri::AppHandle<R>) -> Option<CycleReport> {
    app.state::<EvolutionStore>()
        .last_report
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// adopt：备份 → 应用提案到 skill 列表 → 移出 staging → 改进库记为 adopted
#[tauri::command]
pub fn evolution_adopt<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    id: String,
) -> Result<SkillProposal, String> {
    let store = app.state::<EvolutionStore>();
    let proposal = {
        let staged = store.staged.lock().unwrap_or_else(|e| e.into_inner());
        staged.iter().find(|p| p.id == id).cloned()
    }
    .ok_or_else(|| format!("提案不存在: {}", id))?;

    let cm = app.state::<crate::config::ConfigManager<R>>();
    cm.update(SKILLS_LIST_KEY, |mut skills: Vec<serde_json::Value>| {
        // 备份（adopt 安全契约：可回滚）
        if let Ok(dir) = app.path().app_data_dir() {
            let backup_dir = dir.join("skill_backups");
            let _ = std::fs::create_dir_all(&backup_dir);
            if let Ok(text) = serde_json::to_string_pretty(&skills) {
                if let Err(e) = std::fs::write(backup_dir.join(format!("skills_{}.json", now_ms())), text) { tracing::warn!(target: "SkillEvolution", "技能备份写失败 ⇒ 这次覆盖没有回滚点: {e}"); }
            }
        }

        let new_skill = serde_json::json!({
            "name": proposal.name,
            "description": proposal.description,
            "content": proposal.content,
            "category": "evolution",
            "tags": ["evolved"],
            "priority": 55,
            "trigger": "",
            "enabled": true,
            "isExpanded": false,
            "source": "local",
        });

        match proposal.action.as_str() {
            "update" => {
                let idx = skills.iter().position(|s| {
                    s.get("name")
                        .and_then(|v| v.as_str())
                        .map(|n| n.eq_ignore_ascii_case(&proposal.name))
                        .unwrap_or(false)
                });
                match idx {
                    Some(i) => skills[i] = new_skill,
                    None => skills.push(new_skill),
                }
            }
            _ => skills.push(new_skill),
        }
        Ok(skills)
    })
    .map_err(|e| e.to_payload().message)?;

    // 移出 staging 并持久化
    let dir = data_dir(&app);
    {
        let mut staged = store.staged.lock().unwrap_or_else(|e| e.into_inner());
        staged.retain(|p| p.id != id);
    }
    if let Some(d) = &dir {
        store.persist(d);
    }
    store.mark_library(dir.as_deref(), &id, "adopted");
    let _ = app.emit(EVENT_EVOLUTION_CHANGED, ());
    Ok(proposal)
}

/// discard：放弃提案（改进库记为 discarded）
#[tauri::command]
pub fn evolution_discard<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    id: String,
) -> Result<(), String> {
    let store = app.state::<EvolutionStore>();
    let dir = data_dir(&app);
    {
        let mut staged = store.staged.lock().unwrap_or_else(|e| e.into_inner());
        let before = staged.len();
        staged.retain(|p| p.id != id);
        if staged.len() == before {
            return Err(format!("提案不存在: {}", id));
        }
    }
    if let Some(d) = &dir {
        store.persist(d);
    }
    store.mark_library(dir.as_deref(), &id, "discarded");
    let _ = app.emit(EVENT_EVOLUTION_CHANGED, ());
    Ok(())
}

fn now_ms() -> u64 {
    crate::runtime::history::now_ms() as u64
}

/// 数据目录：解析失败不许静默（门禁 rust-silent-write W5）——留痕后返回 None，内存态照常更新、只是本次不落盘
fn data_dir<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> Option<std::path::PathBuf> {
    match app.path().app_data_dir() {
        Ok(d) => Some(d),
        Err(e) => {
            tracing::warn!(target: "SkillEvolution", "数据目录解析失败 ⇒ 本次进化状态只在内存里、不会落盘: {e}");
            None
        }
    }
}

/// 测试辅助：直接植入 staging 提案（绕过 LLM 步骤，adopt 流程验证用）
#[cfg(test)]
pub(crate) fn stage_proposal_for_test<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    p: SkillProposal,
) {
    let store = app.state::<EvolutionStore>();
    store
        .staged
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(p);
}

/// 测试辅助：读改进库快照
#[cfg(test)]
pub(crate) fn library_for_test<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> Vec<LibraryEntry> {
    app.state::<EvolutionStore>()
        .library
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entries()
        .to_vec()
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        s.chars().take(max).collect::<String>() + "…"
    }
}

#[cfg(test)]
mod tests;
