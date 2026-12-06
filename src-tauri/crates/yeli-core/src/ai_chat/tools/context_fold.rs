// context_fold 工具 — 模型自主折叠上下文窗口（取代 new_context_window）
// 职责: 只登记折叠请求（Session ContextManager.pending_context_fold），窗口推进由 turn 循环 /
//       pre-sampling 消费（runtime::compact::run_context_fold，下一轮采样生效）。
// - 带 summary: 旧历史折叠为模型写的交接摘要，直接落盘，零额外 LLM 摘要调用；
// - 不带 summary: 无摘要重置，从干净窗口开始。
// 两条路径原始记录都整体归档进 rollout（memory exact:true 可检索），文件/任务/待办状态不受影响。

use serde_json::Value;
use tauri::Manager;

use crate::runtime::app_server::RuntimeState;

/// 交接摘要字数上限（字符）。折叠的目的是省上下文，摘要本身不能再成为新负担；
/// 超限直接报错让模型精简重投，不静默截断（截断会丢掉它想保留的结论）。
const MAX_SUMMARY_CHARS: usize = 8_000;

/// 解析参数 → 可选交接摘要（缺省/空白 = 无摘要重置）。
pub(crate) fn parse_fold_summary(args: &str) -> Result<Option<String>, String> {
    let v: Value = if args.trim().is_empty() {
        Value::Null
    } else {
        serde_json::from_str(args).map_err(|e| format!("参数解析失败: {e}"))?
    };
    let raw = match v.get("summary") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::String(s)) => s.trim(),
        Some(_) => return Err("summary 必须是字符串".into()),
    };
    if raw.is_empty() {
        return Ok(None);
    }
    let chars = raw.chars().count();
    if chars > MAX_SUMMARY_CHARS {
        return Err(format!(
            "summary 过长（{chars} 字，上限 {MAX_SUMMARY_CHARS}）：请精简为关键结论、文件路径与待决事项后重试"
        ));
    }
    Ok(Some(raw.to_string()))
}

/// context_fold 工具执行入口（execute_builtin_tool 路由；Safe 级，只写会话窗口标志）。
pub(crate) async fn execute_context_fold<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    args: &str,
    session_id: &str,
) -> Result<String, String> {
    let summary = parse_fold_summary(args)?;
    let rt = app
        .try_state::<RuntimeState>()
        .ok_or_else(|| "RuntimeState 未初始化".to_string())?;
    let thread = rt
        .find_live_thread(session_id)
        .await
        .ok_or_else(|| format!("会话 {session_id} 无活跃线程，无法登记上下文折叠请求"))?;
    let folded_with_summary = summary.is_some();
    thread.session().request_context_fold(summary).await;
    Ok(if folded_with_summary {
        "上下文将在下一轮采样折叠为你写的交接摘要（零额外摘要开销）；原始记录仍可用 memory 工具（exact:true）检索，文件与任务状态不受影响。".to_string()
    } else {
        "上下文将在下一轮采样重置为干净窗口（无摘要）；原始记录仍可用 memory 工具（exact:true）检索，文件与任务状态不受影响。".to_string()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_summary_variants() {
        assert_eq!(parse_fold_summary("{}").unwrap(), None, "省略 = 无摘要重置");
        assert_eq!(parse_fold_summary("").unwrap(), None, "空参数 = 无摘要重置");
        assert_eq!(parse_fold_summary(r#"{"summary":null}"#).unwrap(), None);
        assert_eq!(
            parse_fold_summary(r#"{"summary":"  \n "}"#).unwrap(),
            None,
            "空白摘要等同省略"
        );
        assert_eq!(
            parse_fold_summary(r#"{"summary":" 结论A；路径 src/x.rs "}"#).unwrap(),
            Some("结论A；路径 src/x.rs".into())
        );
    }

    #[test]
    fn parse_summary_rejects_bad_input() {
        assert!(parse_fold_summary("{bad")
            .unwrap_err()
            .contains("参数解析失败"));
        assert!(parse_fold_summary(r#"{"summary":3}"#)
            .unwrap_err()
            .contains("必须是字符串"));
        let long = format!(r#"{{"summary":"{}"}}"#, "字".repeat(MAX_SUMMARY_CHARS + 1));
        assert!(parse_fold_summary(&long).unwrap_err().contains("过长"));
        let edge = format!(r#"{{"summary":"{}"}}"#, "字".repeat(MAX_SUMMARY_CHARS));
        assert!(parse_fold_summary(&edge).unwrap().is_some(), "恰好上限放行");
    }
}
