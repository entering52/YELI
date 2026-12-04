//! 聊天工具 `memory_write` 的 `action=forget|correct`（见父模块文档）。

use tauri::AppHandle;

use super::{correct_by_id, forget_by_id, matches_by_query, snippet};
use crate::error::ErrorPayload;

fn tool_json(v: serde_json::Value) -> Result<String, String> {
    serde_json::to_string(&v).map_err(|e| format!("序列化失败: {e}"))
}

fn err_text(p: ErrorPayload) -> String {
    format!("{}: {}", p.code, p.message)
}

fn field<'a>(v: &'a serde_json::Value, key: &str) -> &'a str {
    v.get(key)
        .and_then(|x| x.as_str())
        .map(str::trim)
        .unwrap_or("")
}

/// `memory_write` 的 `action=forget|correct`。目标由 `id`（精确）或 `query`（子串，**必须唯一命中**）指定；
/// 多条命中只返回候选、不执行，由模型向用户消歧或改用 `id` 重试。仅 Normal 回合可用：
/// 汇报 / 目标步骤 / 感知等内部回合不得改动用户的记忆。
pub(crate) async fn tool_action<R: tauri::Runtime>(
    app: &AppHandle<R>,
    action: &str,
    v: &serde_json::Value,
    turn_kind: &crate::ai_chat::types::TurnKind,
) -> Result<String, String> {
    if !matches!(turn_kind, crate::ai_chat::types::TurnKind::Normal) {
        return Err(
            "只能在与用户的对话回合里忘掉或更正记忆；内部回合（汇报/目标/感知）不得修改用户记忆"
                .into(),
        );
    }
    let text = |k: &str| field(v, k);
    let new_content = text("content");
    if action == "correct" && new_content.is_empty() {
        return Err("action=correct 需要 content（更正后的完整内容）".into());
    }
    let id = if !text("id").is_empty() {
        text("id").to_string()
    } else if !text("query").is_empty() {
        let found = matches_by_query(app, text("query").to_string())
            .await
            .map_err(err_text)?;
        match found.as_slice() {
            [] => {
                return tool_json(serde_json::json!({
                    "status": "not_found",
                    "receipt": "",
                    "hint": "没有找到包含该关键词的记忆；换个关键词，或先用 memory 工具检索拿到 id。不要对用户说已经处理。",
                }));
            }
            [one] => one.id.clone(),
            many => {
                let candidates: Vec<_> = many
                    .iter()
                    .map(|m| serde_json::json!({"id": m.id, "content": snippet(&m.content, 80)}))
                    .collect();
                return tool_json(serde_json::json!({
                    "status": "ambiguous",
                    "receipt": "",
                    "candidates": candidates,
                    "hint": "命中多条，未做任何改动。请把候选读给用户确认是哪一条，再用 id 重试。",
                }));
            }
        }
    } else {
        return Err(format!(
            "action={action} 需要 id 或 query 指定要处理哪条记忆"
        ));
    };

    if action == "forget" {
        let res = forget_by_id(app, id, "assistant").await.map_err(err_text)?;
        return tool_json(match res.status.as_str() {
            "ok" => serde_json::json!({
                "status": "ok", "action": "forget", "id": res.id,
                "receipt": format!("已忘掉：「{}」（可在记忆册「已撤销」里恢复）", snippet(&res.content, 40)),
                "hint": "请向用户复述 receipt 的内容。",
            }),
            _ => {
                serde_json::json!({"status": "not_found", "receipt": "", "hint": "没有找到这条记忆（可能已被忘掉）。不要对用户说已经处理。"})
            }
        });
    }
    let res = correct_by_id(app, id, new_content.to_string())
        .await
        .map_err(err_text)?;
    tool_json(match res.status.as_str() {
        "ok" => serde_json::json!({
            "status": "ok", "action": "correct", "id": res.new_id,
            "receipt": format!("已更新为：「{}」（原：「{}」）", snippet(&res.new_content, 40), snippet(&res.old_content, 40)),
            "hint": "请向用户复述 receipt 的内容。",
        }),
        other => {
            serde_json::json!({"status": other, "receipt": "", "hint": format!("{}。不要对用户说已经更正。", res.hint)})
        }
    })
}
