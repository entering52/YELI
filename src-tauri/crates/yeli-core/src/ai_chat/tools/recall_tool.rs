//! 单一回忆入口（`memory`）：语义蒸馏记忆 + 全量对话原文融合。
//!
//! 为什么合并：原先模型要在 `memory`（蒸馏结论）与 `history`（逐字原文）之间二选一，选错就空手而归
//! （问「我原话怎么说的」去查蒸馏库、问「她记住了什么偏好」去翻原文）。现在只有一个入口：
//! - 默认先查 Anima 语义记忆；
//! - **命中不足**（少于 [`FUSE_MIN_HITS`]）、显式 `exact:true`、或传了 `session` / `role` / `around`
//!   （这些参数只对原文有意义）、或记忆库不可用时，自动并入 `chat_history` 原文检索（FTS5 + LIKE 兜底）；
//! - 每条结果都带**绝对日期**（本地时区）与**来源**（`source`: `memory` | `history`），并附 `today`，
//!   模型不必再把「三天前」之类的相对说法换算成日期。
//!
//! `history` 作为**兼容别名**仍可执行（旧会话记录里的调用、模型沿用旧习惯），但不再注入给模型。
//! 本模块只做编排：语义这一路复用 `agent_loop::execute_anima_memory_tool`、原文这一路复用
//! `chat_index`，两者的行为与既有测试保持不变。

use std::collections::HashMap;

use serde_json::{json, Value};
use tauri::Manager;

use crate::ai_chat::types::{DangerLevel, ToolDefinition};

/// 蒸馏记忆命中少于这个数（且少于 `limit`）就自动并入对话原文。
pub(crate) const FUSE_MIN_HITS: usize = 3;

/// 回忆工具定义（**跨端单一真相源**：前端镜像 `chatRequest.ts` 逐字对齐，
/// 见 `drift_guard::test_recall_tool_definitions_match_frontend_mirror`）。
/// `limit` 缺省值 = 执行器真值 `retrieval::TOOL_DEFAULT_TOP_K`，**不是**随手写的数。
pub fn definitions() -> Vec<ToolDefinition> {
    vec![ToolDefinition {
        name: "memory".into(),
        description: "回忆工具（唯一入口）：默认检索语义蒸馏记忆库——对过往对话提炼、去重、合并后的结论，适合回忆「用户的偏好、共同的决定、稳定的长期事实」，但可能不是原话。命中不足，或传了 exact:true / session / role / around 时，会自动并入「全量对话记录」逐字原文（跨会话，不去重、不摘要）。每条结果都带绝对日期与来源（source=memory 蒸馏记忆 / source=history 对话原文）。查找顺序：先看自己上下文里已有的消息，再调用本工具；要找回逐字原话、确认某句话是谁在什么时候说的，就传 exact:true。想看最近聊了什么，直接看上下文，不要调本工具。".into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "query": {"type": "string", "description": "检索关键词（必填非空；找原文时建议 3 个字以上的实词）"},
                "limit": {"type": "number", "default": 5, "description": "每一路最多返回条数（默认 5；原文最多 50，带 around 时最多 5）"},
                "exact": {"type": "boolean", "description": "true=强制并入对话原文检索，要逐字原话时用"},
                "session": {"type": "string", "description": "限定原文检索范围：\"all\"=全部会话；\"current\"=仅当前会话；也可填具体 session id。传了就会并入原文检索"},
                "role": {"type": "string", "enum": ["user", "assistant"], "description": "只看某一方的原文（会并入原文检索）"},
                "around": {"type": "number", "default": 0, "description": "为原文命中附带同会话前后各 N 条（默认 0；最大 3；非 0 时 limit 上限降为 5）"}
            },
            "required": ["query"]
        }),
        output_schema: None,
        danger_level: DangerLevel::Safe,
    }]
}

/// 宽松取布尔：模型常把 `true` 写成字符串。
fn flag(v: &Value, key: &str) -> bool {
    match v.get(key) {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => s.trim().eq_ignore_ascii_case("true"),
        _ => false,
    }
}

fn has_text(v: &Value, key: &str) -> bool {
    v.get(key)
        .and_then(|x| x.as_str())
        .is_some_and(|s| !s.trim().is_empty())
}

/// 这次调用是否**明确要原文**（`exact` / 指定了 session / role / around）。
pub(crate) fn wants_transcript(v: &Value) -> bool {
    flag(v, "exact")
        || has_text(v, "session")
        || has_text(v, "role")
        || v.get("around").and_then(|x| x.as_u64()).unwrap_or(0) > 0
}

/// 要不要并入原文，以及原因（给模型看的 `fused_because`）。`None` = 只返回蒸馏记忆。
pub(crate) fn fuse_reason(
    v: &Value,
    memory_hits: usize,
    limit: usize,
    memory_unavailable: bool,
) -> Option<&'static str> {
    if flag(v, "exact") {
        Some("exact")
    } else if wants_transcript(v) {
        Some("scoped")
    } else if memory_unavailable {
        Some("memory_unavailable")
    } else if memory_hits < FUSE_MIN_HITS.min(limit.max(1)) {
        Some("few_hits")
    } else {
        None
    }
}

/// 本地日期 `YYYY-MM-DD`（秒级时间戳）。
fn date_of_secs(secs: i64) -> String {
    crate::anima::lifecycle::local_date(secs)
}

/// `chat_history.created_at`（SQLite `datetime('now')`，**UTC** 文本）→ 本地 `YYYY-MM-DD HH:MM`。
/// 解析失败原样返回，不丢信息。
pub(crate) fn utc_text_to_local(s: &str) -> String {
    use chrono::TimeZone;
    chrono::NaiveDateTime::parse_from_str(s.trim(), "%Y-%m-%d %H:%M:%S")
        .map(|n| {
            chrono::Utc
                .from_utc_datetime(&n)
                .with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_else(|_| s.to_string())
}

/// 给语义这一路的每条结果补 `source` + 绝对日期（`date`，本地时区）。
/// 日期从库里按 id 回查 `created_at`（走阻塞线程，不在 async 里持锁）；查不到就不写，不编造。
async fn stamp_memory_items<R: tauri::Runtime>(app: &tauri::AppHandle<R>, items: &mut [Value]) {
    let ids: Vec<String> = items
        .iter()
        .filter_map(|it| it["id"].as_str().map(str::to_owned))
        .collect();
    let created: HashMap<String, i64> = match app.try_state::<crate::anima::commands::AnimaState>()
    {
        Some(state) if !ids.is_empty() => {
            let conn = state.conn.clone();
            tokio::task::spawn_blocking(move || {
                let guard = conn.lock();
                ids.into_iter()
                    .filter_map(|id| {
                        crate::anima::repository::load_memory_by_id(&guard, &id)
                            .ok()
                            .flatten()
                            .map(|m| (id, m.created_at))
                    })
                    .collect()
            })
            .await
            .unwrap_or_default()
        }
        _ => HashMap::new(),
    };
    for it in items.iter_mut() {
        let Some(obj) = it.as_object_mut() else {
            continue;
        };
        obj.insert("source".into(), json!("memory"));
        let id = obj.get("id").and_then(|x| x.as_str()).unwrap_or("");
        if let Some(ts) = created.get(id) {
            obj.insert("date".into(), json!(date_of_secs(*ts)));
        }
    }
}

/// 把原文检索命中渲染成统一结构（`source: "history"`，带绝对日期）。
fn history_item(
    h: &crate::chat_index::ChatHit,
    ctx: &[(i64, String, String)],
    current_session: &str,
) -> Value {
    let context: Vec<Value> = ctx
        .iter()
        .map(|(_, role, content)| {
            json!({
                "role": role,
                "content": crate::runtime::history::truncate_str(content, 160),
            })
        })
        .collect();
    json!({
        "source": "history",
        "date": utc_text_to_local(&h.created_at),
        "role": h.role,
        "session": h.session_id,
        "this_session": h.session_id == current_session,
        "channel": h.source,
        "snippet": h.snippet,
        "context": context,
    })
}

/// 统一回忆入口（`memory` 工具）。
pub(crate) async fn execute_recall_tool<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    args: &str,
    subject: &str,
    session_id: &str,
) -> Result<String, String> {
    use crate::chat_index::{self, SessionScope};

    let v: Value = serde_json::from_str(args).unwrap_or_else(|_| json!({ "query": args }));
    if v["query"].as_str().unwrap_or("").trim().is_empty() {
        return Err(
            "query 不能为空（memory 按关键词检索）；想看最近聊了什么，直接看你上下文里已有的消息，不要调本工具"
                .into(),
        );
    }
    let limit = v["limit"]
        .as_u64()
        .map(|n| n as usize)
        .unwrap_or(crate::anima::retrieval::TOOL_DEFAULT_TOP_K);

    // ① 语义这一路（行为与原 memory 工具逐位一致）
    let (mut items, memory_error) =
        match crate::runtime::agent_loop::execute_anima_memory_tool(app, args, subject).await {
            Ok(out) => {
                let parsed: Value = serde_json::from_str(&out).unwrap_or(Value::Null);
                (
                    parsed["results"].as_array().cloned().unwrap_or_default(),
                    None,
                )
            }
            Err(e) => (Vec::new(), Some(e)),
        };
    stamp_memory_items(app, &mut items).await;

    // ② 要不要并入原文（记忆库不可用时一定并入：原文这一路不依赖 Anima）
    let reason = fuse_reason(&v, items.len(), limit, memory_error.is_some());
    let mut out = json!({
        "today": date_of_secs(crate::runtime::history::now_secs()),
        "count": items.len(),
        "results": items,
        "fused": reason.is_some(),
    });

    if let Some(reason) = reason {
        let mut q = chat_index::ChatQuery::from_tool_args(args, session_id);
        // 原 history 缺省 10 条；并入时与语义一路对齐用 5（显式 limit 不动）
        if v.get("limit").is_none() {
            q.limit = q.limit.min(crate::anima::retrieval::TOOL_DEFAULT_TOP_K);
        }
        let narrowed = !matches!(q.scope, SessionScope::All);
        let hits = chat_index::search_chat_history(app, q.clone()).await;
        let elsewhere = if hits.is_empty() && narrowed {
            chat_index::count_matches_across_all_sessions(app, q).await
        } else {
            None
        };
        let transcript: Vec<Value> = hits
            .iter()
            .map(|(h, ctx)| history_item(h, ctx, session_id))
            .collect();
        // 记忆库不可用且原文也空：把原因如实报出去，而不是返回一个看似成功的空结果
        if let (Some(e), true) = (&memory_error, transcript.is_empty()) {
            return Err(e.clone());
        }
        out["fused_because"] = json!(reason);
        out["transcript_count"] = json!(transcript.len());
        out["transcript"] = json!(transcript);
        if let Some(e) = memory_error {
            out["memory_error"] = json!(e);
        }
        if let Some(n) = elsewhere.filter(|n| *n > 0) {
            out["note"] = json!(format!(
                "限定范围内没有命中，全量对话记录里有 {n} 条，可去掉 session 或改用 session:\"all\" 再试。"
            ));
        }
    }
    serde_json::to_string(&out).map_err(|e| format!("serialize: {e}"))
}

#[cfg(test)]
mod tests;
