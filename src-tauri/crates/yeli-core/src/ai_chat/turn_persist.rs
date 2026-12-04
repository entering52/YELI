// 回合成功后持久化管线（自 app 壳 rpc.rs 下沉，2026-08-24 骨架对齐）
// 职责：Anima 长期记忆（回合后 LLM 分析 + 余弦去重 + 联想边 + 心境扰动 +
// 关系演化）。
// 调用方：SessionLoop::TurnExecutor（回合成功收尾）——core 内闭环；
// app 壳 rpc.rs 不再持有该管线（此前 turn_executor 经 crate::rpc 反向依赖 app）。

use serde_json::Value;
use tauri::{AppHandle, Emitter, Manager, Runtime};

use crate::ai_chat::types::{CancelToken, ChatRequest, ProviderConfig, TurnKind};
use crate::anima::embedder::Embedder;
use crate::runtime::history::truncate_str;
use crate::session_loop::types::TurnSource;

/// 从 LLM 返回的 JSON 响应中解析 fact 列表。
/// 期望格式: {"facts": ["fact1", "fact2", ...]}
/// 如果 JSON 解析失败，fallback 为按行解析（每条非空行作为一个 fact）。
/// 纯函数 — 无副作用，可独立测试。
pub fn parse_facts_from_llm_response(raw: &str) -> Result<Vec<String>, String> {
    let mut s = raw.trim().to_string();
    // Remove outermost markdown code fences, possibly with language tag
    if let Some(rest) = s
        .strip_prefix("```json\n")
        .or_else(|| s.strip_prefix("```json"))
    {
        s = rest.to_string();
    } else if let Some(rest) = s.strip_prefix("```\n").or_else(|| s.strip_prefix("```")) {
        s = rest.to_string();
    }
    if let Some(rest) = s.strip_suffix("\n```").or_else(|| s.strip_suffix("```")) {
        s = rest.to_string();
    }
    let json_str = s.trim();

    // Try JSON format first
    if let Some(parsed) = crate::ai_chat::turn_analysis_parse::parse_json_lenient(json_str) {
        let facts: Vec<String> = parsed
            .get("facts")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();

        if !facts.is_empty() {
            return Ok(facts);
        }
        // Valid JSON with empty facts — not a plain-text response
        return Err("No facts extracted from response".to_string());
    }

    // Fallback: JSON parse failed entirely — treat each non-empty line as a fact.
    // Only activate when the text looks like a multi-line fact list (≥2 lines),
    // to avoid treating single-line garbage as facts.
    let lines: Vec<String> = json_str
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| {
            !l.is_empty()
                && !l.starts_with('{')    // skip raw JSON lines
                && !l.starts_with("事实")
                && !l.starts_with("以下是")
                && !l.starts_with("Here")
                && l.len() > 1
        })
        .collect();

    if lines.len() < 2 {
        return Err("No facts extracted from response".to_string());
    }

    Ok(lines)
}

/// R63: LLM-based fact extraction from conversation.
/// Extracts discrete facts from user+assistant exchange, returns one fact per line.
/// Falls back gracefully — caller handles errors by storing raw text.
///
/// 2026-08-19 升级为回合分析器：一次旁路调用同时产出
/// ① 离散事实（含内容类型 kind 与情感权重 weight）
/// ② 用户情感标注（valence/arousal/confidence）——供关系演化使用，
///    取代「最后一条用户消息过情感词典」的旧路径（反讽/复杂语气不再误判）。
/// 旁路调用（stream=false，回合后异步）对主对话流零污染，也不受人格影响
///（分析器出戏判断，避免陪伴人格把负面信号往轻里报的谄媚偏差）。
#[derive(Debug)]
pub struct ExtractedFact {
    pub content: String,
    /// 内容类型：situation=进行中的近况/事件 / fact=稳定事实 / preference=偏好。
    /// 写入记忆 tags，world_state 据此把 situation 钉进「用户近况」。
    pub kind: String,
    /// 情感权重 0~1 → 记忆 importance = 0.5 + weight*0.4（高情绪事实召回排序更靠前）
    pub weight: f32,
}

pub struct TurnAnalysis {
    pub facts: Vec<ExtractedFact>,
    /// Some((valence, arousal, confidence))：LLM 情感标注；None = 未产出（词表降级）
    pub emotion: Option<(f32, f32, f32)>,
}

const TURN_ANALYZER_SYSTEM: &str = "你是对话分析器。严格回复JSON，不要输出任何其他内容：\n\
{\"facts\": [{\"content\": \"事实描述\", \"kind\": \"fact\", \"weight\": 0.5}], \"user_valence\": 0.0, \"user_arousal\": 0.3, \"confidence\": 0.8}\n\
\n\
规则：\n\
- facts：离散客观信息，不提取寒暄。kind：situation=正在发展的近况/事件（如\"用户父亲生病住院\"）、fact=稳定事实（如\"用户养了一只猫\"）、preference=偏好（如\"用户喜欢科幻\"）。仅用户明确表达可作用户偏好证据，AI 结果、执行日志或汇报模板不代表用户偏好。weight=情感权重0~1（0中性，1强烈）\n\
- user_valence：用户消息的真实情绪效价-1.0~1.0，注意反讽（\"呵呵真是太好笑了\"是负面）\n\
- user_arousal：用户情绪唤醒度0.0~1.0（0平静，1激动）\n\
- confidence：情绪判断置信度0~1\n\
- 无可提取内容时：{\"facts\": [], \"user_valence\": 0.0, \"user_arousal\": 0.3, \"confidence\": 0.0}";

/// 解析回合分析响应。合法 JSON（含空 facts——寒暄无可提取是正常结果）→ Ok；
/// JSON 完全不可解析 → 尝试旧版逐行 facts 兜底（无情感），再失败才 Err。
pub fn parse_turn_analysis(raw: &str) -> Result<TurnAnalysis, String> {
    let mut s = raw.trim().to_string();
    if let Some(rest) = s
        .strip_prefix("```json\n")
        .or_else(|| s.strip_prefix("```json"))
    {
        s = rest.to_string();
    } else if let Some(rest) = s.strip_prefix("```\n").or_else(|| s.strip_prefix("```")) {
        s = rest.to_string();
    }
    if let Some(rest) = s.strip_suffix("\n```").or_else(|| s.strip_suffix("```")) {
        s = rest.to_string();
    }
    let json_str = s.trim();

    if let Some(parsed) = crate::ai_chat::turn_analysis_parse::parse_json_lenient(json_str) {
        let mut facts = Vec::new();
        if let Some(arr) = parsed.get("facts").and_then(|v| v.as_array()) {
            for v in arr {
                if let Some(o) = v.as_object() {
                    let content = o
                        .get("content")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    if content.is_empty() {
                        continue;
                    }
                    let kind = match o.get("kind").and_then(|v| v.as_str()) {
                        Some("situation") | Some("fact") | Some("preference") => {
                            o.get("kind").and_then(|v| v.as_str()).unwrap_or("fact")
                        }
                        _ => "fact",
                    }
                    .to_string();
                    let weight = o
                        .get("weight")
                        .and_then(|v| v.as_f64())
                        .map(|w| w.clamp(0.0, 1.0) as f32)
                        .unwrap_or(0.3);
                    facts.push(ExtractedFact {
                        content,
                        kind,
                        weight,
                    });
                } else if let Some(line) = v.as_str() {
                    // 兼容旧格式：裸字符串事实
                    if !line.trim().is_empty() {
                        facts.push(ExtractedFact {
                            content: line.trim().to_string(),
                            kind: "fact".into(),
                            weight: 0.3,
                        });
                    }
                }
            }
        }
        // 情感字段：三者齐全且置信度 > 0 才采信（confidence=0 = LLM 自认判断不了）
        let valence = parsed.get("user_valence").and_then(|v| v.as_f64());
        let arousal = parsed.get("user_arousal").and_then(|v| v.as_f64());
        let confidence = parsed.get("confidence").and_then(|v| v.as_f64());
        let emotion = match (valence, arousal, confidence) {
            (Some(v), Some(a), Some(c)) if c > 0.0 => Some((
                v.clamp(-1.0, 1.0) as f32,
                a.clamp(0.0, 1.0) as f32,
                c.clamp(0.0, 1.0) as f32,
            )),
            _ => None,
        };
        return Ok(TurnAnalysis { facts, emotion });
    }

    // JSON 解析失败 → 旧版逐行 facts 兜底（无情感标注）
    let legacy = parse_facts_from_llm_response(raw)?;
    Ok(TurnAnalysis {
        facts: legacy
            .into_iter()
            .map(|content| ExtractedFact {
                content,
                kind: "fact".into(),
                weight: 0.3,
            })
            .collect(),
        emotion: None,
    })
}

pub async fn analyze_turn_with_llm(
    user_msg: &str,
    assistant_reply: &str,
    provider: &ProviderConfig,
) -> Result<TurnAnalysis, String> {
    let analysis_prompt = format!("用户：{user_msg}\nAI：{assistant_reply}");

    let is_anthropic = crate::ai_chat::provider::is_anthropic(&provider.provider);
    let api_key = crate::ai_chat::provider::resolve_api_key(provider).map_err(|e| e.message)?;

    let (url, body) = if is_anthropic {
        let url = crate::ai_chat::provider::anthropic_messages_url(&provider.base_url);
        let body = serde_json::json!({
            "model": provider.model_name,
            // 缺陷 M（realtest4）：700 被思考型模型的推理 token 间歇性吃光 →
            // 文本段为空（真机 "No facts extracted" 多次复现）。2048 双份预算。
            "max_tokens": 2048,
            "system": TURN_ANALYZER_SYSTEM,
            "messages": [{"role": "user", "content": analysis_prompt}],
            "stream": false,
        });
        (url, body)
    } else {
        let url = crate::ai_chat::provider::chat_completions_url(&provider.base_url);
        let body = serde_json::json!({
            "model": provider.model_name,
            "messages": [
                {"role": "system", "content": TURN_ANALYZER_SYSTEM},
                {"role": "user", "content": analysis_prompt}
            ],
            "temperature": 0.3,
            // 缺陷 M（realtest4）：同上——2048 防思考段吃光小预算
            "max_tokens": 2048,
            "stream": false,
        });
        (url, body)
    };

    let client = crate::ai_chat::provider::build_llm_client().map_err(|e| e.message)?;
    let mut req = client
        .post(&url)
        .header("Content-Type", "application/json")
        .timeout(std::time::Duration::from_secs(30));

    if is_anthropic {
        req = req
            .header("x-api-key", &api_key)
            .header("anthropic-version", "2023-06-01");
    } else {
        req = req.header("Authorization", format!("Bearer {}", api_key));
    }

    let resp = req
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("extraction request failed: {}", e))?;

    let status = resp.status();
    let resp_text = resp
        .text()
        .await
        .map_err(|e| format!("reading response: {}", e))?;

    if !status.is_success() {
        // A2: 原 eprintln 直写 stderr 绕过脱敏层；细节并入 Err（截断），由调用点经 emit_log 上报。
        return Err(format!(
            "extraction HTTP {status}: {}",
            truncate_str(&resp_text, 300)
        ));
    }

    // Extract content from API response envelope before parsing facts
    let content = if is_anthropic {
        serde_json::from_str::<serde_json::Value>(&resp_text)
            .ok()
            .and_then(|v| v["content"][0]["text"].as_str().map(String::from))
            .unwrap_or(resp_text)
    } else {
        serde_json::from_str::<serde_json::Value>(&resp_text)
            .ok()
            .and_then(|v| {
                v["choices"][0]["message"]["content"]
                    .as_str()
                    .map(String::from)
            })
            .unwrap_or(resp_text)
    };

    let analysis = parse_turn_analysis(&content)?;
    Ok(analysis)
}

/// 抽取内容的类型 → 记忆类型（2026-09-22）。
///
/// `kind` 取值域见 [`ExtractedFact::kind`]：`situation`（进行中的近况/事件）、
/// `fact`（稳定事实）、`preference`（偏好）。
/// 只有 `situation` 是「情景/经历」→ `Episodic`；其余是语义知识 → `Semantic`。
/// 抽成纯函数的理由：分流判据要能**不跑真 LLM**就单测（`persist_successful_turn`
/// 整条路径需要 provider，无法直接断言落库行的 memory_type）。
pub fn memory_type_for_fact(kind: &str) -> crate::anima::model::MemoryType {
    use crate::anima::model::MemoryType;
    match kind {
        "situation" => MemoryType::Episodic,
        _ => MemoryType::Semantic,
    }
}

/// 仅 Normal 用户/IM 回合的末条 user 消息非空时可自动提炼；内部回合的模板/历史不作证据。
fn automatic_memory_input<'a>(request: &'a ChatRequest, source: &TurnSource) -> Option<&'a str> {
    if request.turn_kind != TurnKind::Normal
        || !matches!(source, TurnSource::UserMessage | TurnSource::ImMessage)
    {
        return None;
    }
    request
        .messages
        .iter()
        .rev()
        .find(|m| m.role == "user")
        .map(|m| m.content.as_str())
        .filter(|content| !content.trim().is_empty())
}

/// 回合成功后的持久化管线（注释历史见 git；此处为 app 壳 rpc.rs 原文下沉）
/// ① Anima 长期记忆：仅 Normal 用户/IM 回合自动分析 + 去重 + 联想边 + 心境扰动
///    内部汇报/观察不自动提炼；显式 memory_write 工具不受此门禁影响。
/// ①' 关系演化（仅 UserMessage）：用分析产出的情感（LLM 标注 > 词表降级）
///    调 on_interaction 演化亲密度/信任——取代旧 evolve_local_relation 的纯词表路径
pub async fn persist_successful_turn<R: Runtime>(
    app: &AppHandle<R>,
    request: &ChatRequest,
    reply_text: &str,
    cancel: &CancelToken,
    source: &TurnSource,
) {
    let evolve_relation = matches!(source, TurnSource::UserMessage);
    // ── ① Anima 长期记忆：回合后分析 + 余弦去重 + 联想边 + 心境扰动 ──
    if !cancel.is_cancelled() && !reply_text.is_empty() {
        if let Some(last_msg) = automatic_memory_input(request, source) {
            let last_msg = last_msg.to_string();
            let app2 = app.clone();
            let reply_text_clone = reply_text.to_string();
            let provider = request.provider.clone();
            // 取消令牌需要**自持一份**才能 move 进 'static 任务：`cancel` 是借用进来的
            // `&CancelToken`，写 `cancel.clone()` 会因方法解析优先命中 `&T: Clone`
            // 而仍是引用（经典坑），故显式 `CancelToken::clone`。不新建令牌（裁决要求复用）。
            let cancel2 = CancelToken::clone(cancel);
            // R63: LLM turn analysis (facts + emotion) with cosine deduplication
            tokio::spawn(async move {
                let anima_state = match app2.try_state::<crate::anima::commands::AnimaState>() {
                    Some(s) => s,
                    None => {
                        crate::emit_log(&app2, "warn", "Anima", "AnimaState 不可用，跳过事实抽取");
                        return;
                    }
                };
                let conn = anima_state.conn.clone();
                let embedder = anima_state.embedder.clone();
                let mood = anima_state.mood.clone();
                // v1.7 向量索引同步：R63 绕过命令直插仓库，需手动同步索引
                let ann = anima_state.ann.clone();
                // 回合后分析：事实 + 情感一次产出；失败降级为原文单条 + 词表情感
                //（寒暄回合 facts=[] 是正常结果，不降级——避免把无信息量对话当记忆存）
                let analysis =
                    match analyze_turn_with_llm(&last_msg, &reply_text_clone, &provider).await {
                        Ok(a) => a,
                        Err(e) => {
                            // A2: 错误细节（含 LLM 响应，已截断）经 emit_log 脱敏上报，不 eprintln 直写 stderr
                            crate::emit_log(
                                &app2,
                                "warn",
                                "MemoryExtract",
                                &format!("LLM analysis failed ({e}), falling back to raw text"),
                            );
                            TurnAnalysis {
                                facts: vec![ExtractedFact {
                                    content: format!(
                                        "用户：{}\n夜璃：{}",
                                        truncate_str(&last_msg, 300),
                                        truncate_str(&reply_text_clone, 500)
                                    ),
                                    kind: "fact".into(),
                                    weight: 0.3,
                                }],
                                emotion: None,
                            }
                        }
                    };
                // 情感降级链：LLM 标注 > 情感词典（固定置信度 0.5——词表无置信度概念）
                let (rel_valence, _rel_arousal, rel_confidence) =
                    analysis.emotion.unwrap_or_else(|| {
                        let (v, a) = crate::anima::soul::estimate_emotion(&last_msg);
                        (v, a, 0.5)
                    });
                // L1（纯 CPU + 一条有界 SELECT，**绝不发 LLM**）在既有阻塞段内完成，
                // 并把候选带出闭包；L2 判定与修订落地回到 async 上下文再做
                // （`扩展规格` perf_budget 第 4 条：L2 判定异步化、remember 先落库后校验）。
                let app_l2 = app2.clone();
                let conn_l2 = conn.clone();
                let cand = tokio::task::spawn_blocking(
                    move || -> Option<crate::anima::immune::ConflictCandidate> {
                        let app3 = app2.clone();
                        // 2026-09-22：关系配置在调用点解析一次（anima.relations.* 由此生效）
                        let rel_cfg = crate::anima::relations::RelationsConfig::resolve(&app3);
                        // 2026-09-22：免疫配置同理解析一次（anima.conflict.* / anima.confidence.*
                        // 由此生效），供 L1 判据与 L2 门槛共用
                        let conf_cfg = crate::anima::immune::ConfidenceConfig::resolve(&app3);
                        let emb_guard = embedder.read();
                        let guard = conn.lock();
                        let now = crate::runtime::history::now_secs();
                        let mut all_active = match crate::anima::repository::load_all_active_model(
                            &guard,
                            emb_guard.kind().as_str(),
                        ) {
                            Ok(v) => Some(v),
                            Err(e) => {
                                crate::emit_log(
                                    &app3,
                                    "warn",
                                    "Anima",
                                    &format!("载入活跃记忆失败，余弦去重降级: {e}"),
                                );
                                None
                            }
                        };
                        // 2026-09-22：走配置覆盖版（anima.embedding.threshold_dedup 由此生效；
                        // 未配置任何覆盖键时与 thresholds_for 逐位相等）
                        let dedup_threshold = crate::anima::embedder::thresholds_with_cfg(
                            emb_guard.kind().as_str(),
                            &crate::anima::embedder::ThresholdOverrides::resolve(&app3),
                        )
                        .dedup;
                        // v1.6 L1 候选的余弦下限：未配置 `anima.conflict.minCosine` 时按当前
                        // embedding 模型查表（hash 0.85 / bge-small-zh 0.92）——**不写死 0.85**
                        // （`扩展规格` 的「跨版本冲突（conflicts）」第 1 条明文禁令：所有余弦阈值入 config、按模型查表、统一单值）。
                        let min_cosine = crate::anima::immune::resolve_min_cosine(
                            &conf_cfg,
                            emb_guard.kind().as_str(),
                            &crate::anima::embedder::ThresholdOverrides::resolve(&app3),
                        );
                        // 一次写入最多产出 1 个 L2 候选（`pick_conflict_candidates` 内 top-1）
                        let mut conflict_candidate: Option<
                            crate::anima::immune::ConflictCandidate,
                        > = None;
                        let mut inserted_facts = 0usize;
                        // 批次式心境日志（2026-09-21 修复）：逐条 perturb 立即生效，整批只落一条
                        // 末态记录 —— 原实现逐条 INSERT 会在同一毫秒内撞 ts 主键被静默丢弃。
                        let mut mood_log_entry: Option<crate::anima::model::MoodLogEntry> = None;
                        for fact in &analysis.facts {
                            let emb = emb_guard.embed(&fact.content);
                            // R63: cosine dedup（过期行不参与；命中有效 situation 则续期，见 lifecycle）
                            if let Some(ref all) = all_active {
                                if crate::anima::lifecycle::dedup_or_renew(
                                    &guard,
                                    all,
                                    &emb,
                                    dedup_threshold,
                                    &fact.kind,
                                    now,
                                ) {
                                    continue;
                                }
                            }
                            let (valence, arousal) =
                                crate::anima::soul::estimate_emotion(&fact.content);
                            // 2026-09-22 按内容类型分流 memory_type：`situation`（进行中的近况/事件）
                            // 落 **Episodic**，其余（fact 稳定事实 / preference 偏好）落 Semantic。
                            // 依据 docs/记忆系统.md 第 688/1375 行：梦境只聚类 `access_count>=2` 的
                            // **情景记忆**（episodic）。此前这里一律写 Semantic，用户库实测 episodic
                            // 恒 0 条 ⇒ 聚类循环空转 ⇒ 梦境子系统自锁、从未产出过一条
                            //（anima_dream_log / dream_clusters / dream_budget / anima_llm_budget 全 0 行）。
                            // ⚠️ 刻意不动两处：`tags` 仍含 fact.kind（world_state 靠 tags='situation'
                            // 把近况钉进「用户近况」）；`fact_kind` 仍是 inferred（**不**改标 experienced，
                            // 否则会绕过 immune::is_prompt_injectable 的低置信推断过滤门）。
                            let memory_type = memory_type_for_fact(&fact.kind);
                            let mem = crate::anima::model::Memory {
                                id: uuid::Uuid::new_v4().to_string(),
                                embedding: emb,
                                content: truncate_str(&fact.content, 500),
                                memory_type,
                                embedding_dim: emb_guard.dimension(),
                                embedding_model: emb_guard.kind().as_str().into(),
                                valence,
                                arousal,
                                stability: 1.0 + arousal * 2.0,
                                // 情感权重加权：高情绪事实 importance 更高 → 召回排序更靠前、衰减更慢
                                importance: 0.5 + fact.weight * 0.4,
                                access_count: 0,
                                created_at: now,
                                last_accessed: now,
                                source: "extracted".into(),
                                // 内容类型（situation/fact/preference）入 tags——world_state
                                // 据 tags='situation' 把进行中的近况钉进「用户近况」
                                tags: vec![fact.kind.clone()],
                                is_archived: false,
                                // R63 抽取的事实标记为 inferred（与 v8 语义回填一致）
                                base_stability: Some(1.0 + arousal * 2.0),
                                fatigue_at_write: 0.0,
                                fact_kind: "inferred".into(),
                                confidence: 0.5,
                                provenance: "[]".into(),
                                supersedes_id: None,
                                revision: 1,
                                is_revoked: false,
                                subject: "owner".into(),
                                relation_id: None,
                                expires_at: None, // situation 的 48h TTL 由 repository::insert 按标签统一补
                            };
                            if let Err(e) = crate::anima::repository::insert(&guard, &mem) {
                                crate::emit_log(
                                    &app3,
                                    "error",
                                    "Anima",
                                    &format!("事实记忆写入失败: {e}"),
                                );
                            } else {
                                inserted_facts += 1;
                                // v1.7 向量索引同步：事实入库 → 入索引（add 内部跳过零向量/维度不符）
                                ann.write().add(
                                    &mem.id,
                                    &mem.embedding,
                                    mem.importance,
                                    mem.created_at,
                                    mem.last_accessed,
                                    mem.is_archived,
                                );
                                // ── v1.6 L1 矛盾检测（同步、零 LLM、只标记不落库）──
                                // 该行已落库才做检测 → 命中只是"这条新记忆可能与某条旧记忆冲突"，
                                // 是否真冲突由 L2（异步）裁决；L1 自己**绝不改任何数据**。
                                // 失败**不得冒泡打断写入**：降级为 warn + 无候选
                                //（对齐同函数内 `load_all_active_model` 失败降级为 `None` 的写法）。
                                // 每条 fact 只取一次候选（top-1），已有候选时不再重复查库。
                                if conflict_candidate.is_none() {
                                    match crate::anima::immune::pick_conflict_candidates(
                                        &guard,
                                        &mem.id,
                                        &mem.embedding,
                                        &mem.content,
                                        mem.valence,
                                        emb_guard.kind().as_str(),
                                        min_cosine,
                                        &conf_cfg,
                                    ) {
                                        Ok(hits) => {
                                            conflict_candidate = hits.into_iter().next();
                                        }
                                        Err(e) => {
                                            crate::emit_log(
                                                &app3,
                                                "warn",
                                                "Anima",
                                                &format!(
                                                    "L1 矛盾候选查询失败，本轮跳过矛盾检测: {e}"
                                                ),
                                            );
                                        }
                                    }
                                }
                            }
                            // Reload active snapshot so subsequent facts can dedup against this one
                            all_active = match crate::anima::repository::load_all_active_model(
                                &guard,
                                emb_guard.kind().as_str(),
                            ) {
                                Ok(v) => Some(v),
                                Err(e) => {
                                    crate::emit_log(
                                        &app3,
                                        "warn",
                                        "Anima",
                                        &format!("载入活跃记忆失败，余弦去重降级: {e}"),
                                    );
                                    None
                                }
                            };
                            // docs/记忆系统.md §第9步: auto top-3 associations
                            if let Some(ref all) = all_active {
                                // 2026-09-22：联想边阈值走配置覆盖
                                crate::anima::repository::create_associations(
                                    &guard,
                                    &mem.id,
                                    &mem.embedding,
                                    emb_guard.kind().as_str(),
                                    all,
                                    &crate::anima::embedder::ThresholdOverrides::resolve(&app3),
                                );
                            }
                            // 心境扰动：逐条立即生效，落库延后到批次结束（见上方 mood_log_entry）
                            mood_log_entry = Some(mood.perturb(valence, arousal));
                        }
                        if let Some(entry) = &mood_log_entry {
                            if let Err(e) = crate::anima::repository::insert_mood_log(&guard, entry)
                            {
                                crate::emit_log(
                                    &app3,
                                    "warn",
                                    "Anima",
                                    &format!("mood log 写入失败: {e}"),
                                );
                            }
                        }
                        // v1.3 星图失效通知：事实抽取写入记忆（R63 绕过命令直插仓库，补钩子）
                        if inserted_facts > 0 {
                            crate::anima::graph::emit_graph_changed(&app3);
                        }
                        // ── 关系演化（2026-08-19 自 turn_executor::evolve_local_relation 迁入）──
                        // 情感来自回合后分析（LLM 标注 > 词表降级），置信度加权演化步长——
                        // 低置信度（如反讽拿不准）小步演化，防一次误判拽飞亲密度。
                        // 失败静默（warn 日志）——关系是增强不是依赖。
                        if evolve_relation {
                            let evolved = crate::anima::relations::ensure_relation(
                                &guard, "local", "owner", "", now,
                            )
                            .and_then(|rel_id| {
                                crate::anima::relations::on_interaction(
                                    &guard,
                                    &rel_id,
                                    rel_valence * rel_confidence,
                                    true,
                                    now,
                                    &rel_cfg,
                                )
                            });
                            match evolved {
                                Ok(rel) => {
                                    let _ = app3.emit(
                                        crate::events::EVENT_ANIMA_RELATION_CHANGED,
                                        crate::events::RelationChangedPayload {
                                            relation_id: rel.id,
                                            intimacy: rel.intimacy,
                                            trust: rel.trust,
                                        },
                                    );
                                }
                                Err(e) => {
                                    crate::emit_log(
                                        &app3,
                                        "warn",
                                        "Anima",
                                        &format!("关系演化失败: {e}"),
                                    );
                                }
                            }
                        }
                        // 闭包返回值：本轮写入产出的**唯一** L2 候选（None = 无候选 / L1 降级）
                        conflict_candidate
                    },
                )
                .await
                .unwrap_or(None);
                // ── v1.6 L2 判定 + 修订落地（async 上下文，绝不在此直接碰连接）──
                if let Some(cand) = cand {
                    let cancel_l2 = cancel2;
                    let conf_cfg = crate::anima::immune::ConfidenceConfig::resolve(&app_l2);
                    // `tokio::spawn`：L2 是写入路径的**旁路任务**，绝不让一次 LLM 往返
                    // 拖住回合收尾（§16.9「L2 判定异步化」，关机路径 3s join 承诺）。
                    // 取消令牌为**既有令牌的克隆**，不新建（裁决 Q4 明文）。
                    tokio::spawn(async move {
                        run_conflict_revision(&app_l2, conn_l2, cand, &conf_cfg, &cancel_l2, None)
                            .await;
                    });
                }
            });
        }
    }
}

/// v1.6 矛盾→修订链路的 **L2 半段**：LLM 判定 → 修订落地 → 事件广播。
///
/// **为什么抽成独立函数而不是内联在 `persist_successful_turn` 里**：
/// ① 它是这条链路里唯一能"改数据"的一步，必须能被真实 SQLite + `MockLlmCaller`
///    端到端钉住（L2 灰度、置信度门槛、取消、事务原子性四个验收点都落在这里）；
/// ② 调用点（回合收尾）已经很长，内联会让"哪些是写入副作用、哪些是判定"分不开。
///
/// **参数约定**：
/// - `conn` 由调用点传入（`AnimaState.conn` 的克隆）——本函数**不在 async 段直接碰连接**，
///   只把 `apply_revision` 包进一个短 `spawn_blocking`（规则 4）。
/// - `judge_caller`：`Some` 为**测试注入点**；生产一律传 `None` → 走
///   [`crate::anima::llm_caller::resolve_judge_llm_caller`]（活动 provider + 判定专用 system）。
/// - `cancel`：**既有 `CancelToken` 的克隆**，不新建令牌；三个检查点分别位于
///   LLM 调用前 / 调用后 / `apply_revision` 前。
///
/// **返回**：`Some(revision)` = 本轮已修订（新记忆的新版本号）；`None` = 未动数据
/// （llmJudge 关闭 / 无 provider / LLM 失败 / 置信度不足 / 被取消 / 应用修订失败）。
/// 调用方**不需要**区分这几种"没做"——它们都不改数据，且都在日志里留了痕。
pub async fn run_conflict_revision<R: Runtime>(
    app: &AppHandle<R>,
    conn: std::sync::Arc<parking_lot::Mutex<rusqlite::Connection>>,
    candidate: crate::anima::immune::ConflictCandidate,
    cfg: &crate::anima::immune::ConfidenceConfig,
    cancel: &CancelToken,
    judge_caller: Option<std::sync::Arc<dyn crate::anima::llm_caller::LlmCaller>>,
) -> Option<i64> {
    // ── 门 1：llmJudge 关闭 → 只记日志、不动数据（docs/记忆系统.md §16.2 明文）──
    // 这条日志是灰度期的**唯一可观测面**：用户不开 L2 也要知道"她本来会改哪条"。
    if !cfg.llm_judge {
        crate::emit_log(
            app,
            "info",
            "Anima",
            &format!(
                "L1 命中矛盾候选（new={} old={} cosine={:.3}）但 anima.conflict.llmJudge 关闭，仅记录未动数据",
                candidate.new_id, candidate.old_id, candidate.cosine
            ),
        );
        return None;
    }
    // ── 取消检查点 1：LLM 调用前（不发一次注定要被丢弃的出站请求）──
    if cancel.is_cancelled() {
        return None;
    }
    let caller = match judge_caller {
        Some(c) => c,
        None => match crate::anima::llm_caller::resolve_judge_llm_caller(app) {
            Some(c) => c,
            None => {
                // 降级 = 不动数据（对齐 `扩展规格` 的「规则违背（rule_violations）」第 5 条「降级全部 emit_log + 状态事件双写」）。
                // ⚠️ 绝不能把"没有 provider"当成"判为无矛盾"——那会把配置缺失伪装成结论。
                crate::emit_log(
                    app,
                    "warn",
                    "Anima",
                    "anima.conflict.llmJudge 已开启但无可用 provider，L2 矛盾判定降级（不动数据）",
                );
                return None;
            }
        },
    };
    let verdict = match crate::anima::immune::judge_conflict(
        caller.as_ref(),
        &candidate.new_content,
        &candidate.old_content,
        candidate.new_valence,
        candidate.old_valence,
        cfg,
    )
    .await
    {
        Ok(v) => v,
        Err(e) => {
            crate::emit_log(
                app,
                "warn",
                "Anima",
                &format!(
                    "L2 矛盾判定失败（降级，不动数据；timed_out={}）: {}",
                    e.timed_out, e.message
                ),
            );
            return None;
        }
    };
    // ── 取消检查点 2：LLM 调用后（结果已拿到，但关机会话要求就此打住）──
    if cancel.is_cancelled() {
        return None;
    }
    if !verdict.conflict || verdict.confidence < cfg.llm_confidence {
        // 判为不冲突 / 置信度不足 → 静默不改数据，只留 info（这是**常态**，不是错误）
        crate::emit_log(
            app,
            "info",
            "Anima",
            &format!(
                "L2 判定不修订（conflict={} confidence={:.2} < 门槛 {:.2}）：new={} old={}",
                verdict.conflict,
                verdict.confidence,
                cfg.llm_confidence,
                candidate.new_id,
                candidate.old_id
            ),
        );
        return None;
    }
    // ── 取消检查点 3：apply_revision 前（最后一道——过了这里就真的改数据了）──
    if cancel.is_cancelled() {
        return None;
    }
    let new_id = candidate.new_id.clone();
    let old_id = candidate.old_id.clone();
    let old_revision = candidate.old_revision;
    let now = crate::runtime::history::now_secs();
    let new_revision = old_revision + 1;
    let conn2 = std::sync::Arc::clone(&conn);
    // 2026-12-02：归档命中时需要同步 ann 索引（见 immune::apply_revision 文档）；
    // best-effort 获取——测试/mock 场景未 manage AnimaState 时为 None，DB 侧归档照常生效。
    let ann = app
        .try_state::<crate::anima::commands::AnimaState>()
        .map(|s| s.ann.clone());
    let applied = tokio::task::spawn_blocking(move || {
        let guard = conn2.lock();
        crate::anima::immune::apply_revision(
            &guard,
            &new_id,
            &old_id,
            old_revision,
            now,
            ann.as_ref(),
        )
    })
    .await;
    match applied {
        Ok(Ok(())) => {
            // 事件在**提交成功之后**才发（`apply_revision` 自身不发事件：
            // 同步 `&Connection` 上下文无法可靠 emit，发了也可能先于提交到达前端）。
            let _ = app.emit(
                crate::events::EVENT_ANIMA_MEMORY_REVISED,
                crate::events::MemoryRevisedPayload {
                    memory_id: candidate.new_id.clone(),
                    superseded_id: candidate.old_id.clone(),
                    revision: new_revision,
                    confidence: verdict.confidence,
                },
            );
            // 星图需刷新：旧版降权 ×0.3、新版成为 latest，节点权重变了
            crate::anima::graph::emit_graph_changed(app);
            crate::emit_log(
                app,
                "info",
                "Anima",
                &format!(
                    "记忆已修订：{} supersedes {}（revision={}，L2 confidence={:.2}）",
                    candidate.new_id, candidate.old_id, new_revision, verdict.confidence
                ),
            );
            Some(new_revision)
        }
        Ok(Err(e)) => {
            // 修订失败 = 数据未被修改（apply_revision 事务已回滚），只留 warn
            crate::emit_log(
                app,
                "warn",
                "Anima",
                &format!("记忆修订失败（已回滚，数据未变）: {e}"),
            );
            None
        }
        Err(e) => {
            crate::emit_log(
                app,
                "warn",
                "Anima",
                &format!("记忆修订任务 join 失败（数据未变）: {e}"),
            );
            None
        }
    }
}

/// B6: 判断 child 是否位于 base 目录下（组件级前缀匹配；Windows 大小写不敏感）。
/// 自 app 壳 rpc.rs 下沉（fs_tools 等 core 模块依赖；rpc 经 re-export 复用）。
pub fn is_path_under(base: &std::path::Path, child: &std::path::Path) -> bool {
    #[cfg(windows)]
    fn norm(s: String) -> String {
        s.to_lowercase()
    }
    #[cfg(not(windows))]
    fn norm(s: String) -> String {
        s
    }
    let base_parts: Vec<String> = base
        .components()
        .map(|c| norm(c.as_os_str().to_string_lossy().into_owned()))
        .collect();
    let child_parts: Vec<String> = child
        .components()
        .map(|c| norm(c.as_os_str().to_string_lossy().into_owned()))
        .collect();
    child_parts.len() >= base_parts.len()
        && base_parts.iter().zip(&child_parts).all(|(a, b)| a == b)
}

/// 关系演化（词表降级路径，2026-08-19 起主路径迁入 persist_successful_turn 的
/// 回合后 LLM 分析——旁路调用一次产出事实+情感，反讽不再误判）。
/// 本函数保留给 real_machine_verify 独立验证用（原 turn_executor::evolve_local_relation
/// 迁入，2026-08-27 大爆炸重构随 TurnExecutor 删除）: ensure_relation(local, owner)
/// 落行（首次）+ on_interaction 演化亲密度/信任度。valence 从最后一条用户消息
/// 粗估（情感词典），回合成功 = reliable。成功后广播 relation-changed（前端
/// RelationsCard 刷新）。与 anima_relations 表查询（WorldState）打通：本地用户
/// 也有关系行可读。
#[cfg_attr(not(test), allow(dead_code))]
pub async fn evolve_local_relation<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    request: &crate::ai_chat::types::ChatRequest,
) {
    use tauri::Emitter;
    let Some(anima) = app.try_state::<crate::anima::commands::AnimaState>() else {
        return;
    };
    let Some(last_user) = request.messages.iter().rev().find(|m| m.role == "user") else {
        return;
    };
    let (valence, _) = crate::anima::soul::estimate_emotion(&last_user.content);
    // 2026-09-22：关系配置在调用点解析一次后 move 进阻塞任务
    let rel_cfg = crate::anima::relations::RelationsConfig::resolve(app);
    let conn = anima.conn.clone();
    let evolved = tokio::task::spawn_blocking(move || {
        let guard = conn.lock();
        let now = crate::runtime::history::now_secs();
        let rel_id = crate::anima::relations::ensure_relation(&guard, "local", "owner", "", now)?;
        crate::anima::relations::on_interaction(&guard, &rel_id, valence, true, now, &rel_cfg)
    })
    .await
    .ok()
    .and_then(|r| r.ok());
    if let Some(rel) = evolved {
        let _ = app.emit(
            crate::events::EVENT_ANIMA_RELATION_CHANGED,
            crate::events::RelationChangedPayload {
                relation_id: rel.id,
                intimacy: rel.intimacy,
                trust: rel.trust,
            },
        );
    }
}

// 供 persist 管线内 json! 宏与 Value 类型解析使用（显式引入避免 unused 告警误判）
#[allow(unused_imports)]
use Value as _;

// 单元测试自 app 壳 rpc.rs 迁入（2026-08-24 骨架对齐：被测函数本体已下沉本文件）。
#[cfg(test)]
mod immune_tests;
#[cfg(test)]
mod tests;
