// L3 Agent 核心 — ask 结构化提问工具（2026-09-13，Claude Code AskUserQuestion 风格）
// 职责: ask 参数的解析校验归一化（questions[] 表单 / legacy question+detail）
//       + 用户答案 JSON（AskAnswers）的格式化回传
// 规则: 题面唯一真相源在 Rust——前端只渲染 ToolConfirmRequiredPayload.askForm，
//       不解析 LLM 原始 args（与 sessionGrantable/canonicalCommand 同一纪律）
use crate::events::{AskForm, AskOption, AskQuestion};
// 字符边界安全截断（超长附 … 标记，与 ToolConfirmPopup 摘要同款口径）
use crate::runtime::history::truncate_str as truncate;

/// 单次提问的题数上限（超过说明该拆成多轮或自己拍板）
pub(crate) const MAX_QUESTIONS: usize = 4;
/// 每题选项数上限
pub(crate) const MAX_OPTIONS: usize = 6;
/// 表单态确认门等待上限（秒）：用户逐题阅读/选择远比二值确认慢，
/// 沿用 30s 会大量误超时（fail-closed 取消），放宽到 10 分钟。
pub(crate) const ASK_FORM_TIMEOUT_SECS: u64 = 600;

const MAX_QUESTION_LEN: usize = 500;
const MAX_HEADER_LEN: usize = 20;
const MAX_LABEL_LEN: usize = 80;
const MAX_DESCRIPTION_LEN: usize = 300;
const MAX_PREVIEW_LEN: usize = 4000;

fn opt_str<'a>(v: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    v.get(key)
        .and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// 解析 ask 工具参数：
/// - 含 `questions` 数组 → 校验归一化为 `AskForm`（Some），弹窗渲染表单态；
/// - 无 `questions`（legacy `{question, detail?}`）→ Ok(None)，走既有确认弹窗；
/// - `questions` 结构非法 → Err（**不弹窗**，错误回传 LLM 让其修正参数重试）。
pub(crate) fn parse_form(args: &str) -> Result<Option<AskForm>, String> {
    let v: serde_json::Value =
        serde_json::from_str(args).map_err(|e| format!("参数解析失败: {}", e))?;
    let Some(questions) = v.get("questions") else {
        return Ok(None);
    };
    let arr = questions
        .as_array()
        .ok_or_else(|| "ask: questions 必须是数组".to_string())?;
    if arr.is_empty() {
        return Err("ask: questions 至少包含一道题；简单确认请改用 question 参数".to_string());
    }
    if arr.len() > MAX_QUESTIONS {
        return Err(format!(
            "ask: 最多 {} 道题（当前 {} 道），请精简后重试",
            MAX_QUESTIONS,
            arr.len()
        ));
    }
    let mut out: Vec<AskQuestion> = Vec::with_capacity(arr.len());
    for (i, q) in arr.iter().enumerate() {
        let question = opt_str(q, "question")
            .ok_or_else(|| format!("ask: 第 {} 题缺少 question 文本", i + 1))?;
        // header 缺省取问题首段（tab 短标签），归一化后恒为 Some——前端不兜底
        let header = opt_str(q, "header")
            .map(|s| truncate(s, MAX_HEADER_LEN))
            .unwrap_or_else(|| truncate(question, MAX_HEADER_LEN));
        let multi_select = q
            .get("multiSelect")
            .and_then(|x| x.as_bool())
            .unwrap_or(false);
        let opts = q
            .get("options")
            .and_then(|x| x.as_array())
            .ok_or_else(|| format!("ask: 第 {} 题缺少 options 数组", i + 1))?;
        if opts.len() < 2 {
            return Err(format!("ask: 第 {} 题至少需要 2 个选项", i + 1));
        }
        if opts.len() > MAX_OPTIONS {
            return Err(format!(
                "ask: 第 {} 题最多 {} 个选项（当前 {} 个）",
                i + 1,
                MAX_OPTIONS,
                opts.len()
            ));
        }
        let mut options: Vec<AskOption> = Vec::with_capacity(opts.len());
        for (j, o) in opts.iter().enumerate() {
            let label = opt_str(o, "label")
                .ok_or_else(|| format!("ask: 第 {} 题第 {} 个选项缺少 label", i + 1, j + 1))?;
            options.push(AskOption {
                label: truncate(label, MAX_LABEL_LEN),
                description: opt_str(o, "description").map(|s| truncate(s, MAX_DESCRIPTION_LEN)),
                preview: opt_str(o, "preview").map(|s| truncate(s, MAX_PREVIEW_LEN)),
            });
        }
        out.push(AskQuestion {
            question: truncate(question, MAX_QUESTION_LEN),
            header: Some(header),
            multi_select,
            options,
        });
    }
    Ok(Some(AskForm { questions: out }))
}

/// 答案 JSON（前端 AskAnswers：`{answers:[{question, selected:[label…]}], notes?}`）
/// 格式化为回传 LLM 的文本。None / 解析失败 / 空 answers → legacy 固定文案（向后兼容：
/// 旧弹窗「允许一次」不带 answers，行为与升级前完全一致）。
pub(crate) fn format_result(answers: Option<&str>) -> String {
    const LEGACY: &str = "用户已确认（肯定回答）";
    let Some(raw) = answers else {
        return LEGACY.to_string();
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(raw) else {
        return LEGACY.to_string();
    };
    let Some(items) = v.get("answers").and_then(|a| a.as_array()) else {
        return LEGACY.to_string();
    };
    if items.is_empty() {
        return LEGACY.to_string();
    }
    let mut lines = vec!["用户已回答提问：".to_string()];
    for (i, item) in items.iter().enumerate() {
        let q = item
            .get("question")
            .and_then(|x| x.as_str())
            .unwrap_or("（未知问题）");
        let selected: Vec<&str> = item
            .get("selected")
            .and_then(|x| x.as_array())
            .map(|a| a.iter().filter_map(|s| s.as_str()).collect())
            .unwrap_or_default();
        let sel = if selected.is_empty() {
            "（未选择）".to_string()
        } else {
            selected.join("、")
        };
        lines.push(format!("Q{} {} → {}", i + 1, q, sel));
    }
    if let Some(notes) = opt_str(&v, "notes") {
        lines.push(format!("备注：{notes}"));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_form_legacy_returns_none() {
        assert!(parse_form(r#"{"question":"继续吗？"}"#).unwrap().is_none());
        assert!(parse_form(r#"{"question":"q","detail":"d"}"#)
            .unwrap()
            .is_none());
    }

    #[test]
    fn test_parse_form_normalizes_and_defaults() {
        let args = r#"{"questions":[
            {"question":"界面布局选哪种？","options":[
                {"label":"左右分栏","description":"Side-by-side","preview":"| 侧栏 | 主区 |"},
                {"label":"上下堆叠"}
            ]},
            {"question":"主题？","header":"主题","multiSelect":true,"options":[
                {"label":"深色"},{"label":"浅色"}
            ]}
        ]}"#;
        let form = parse_form(args).unwrap().expect("应为表单态");
        assert_eq!(form.questions.len(), 2);
        // header 缺省截问题首段
        assert_eq!(
            form.questions[0].header.as_deref(),
            Some("界面布局选哪种？")
        );
        assert!(!form.questions[0].multi_select);
        assert!(form.questions[1].multi_select);
        assert_eq!(form.questions[0].options.len(), 2);
        assert_eq!(
            form.questions[0].options[0].preview.as_deref(),
            Some("| 侧栏 | 主区 |")
        );
        assert!(form.questions[0].options[1].description.is_none());
    }

    #[test]
    fn test_parse_form_rejects_invalid() {
        // 空数组
        assert!(parse_form(r#"{"questions":[]}"#).is_err());
        // 超题数
        let too_many = format!(
            "{{\"questions\":[{}]}}",
            (0..5)
                .map(|_| r#"{"question":"q","options":[{"label":"a"},{"label":"b"}]}"#)
                .collect::<Vec<_>>()
                .join(",")
        );
        assert!(parse_form(&too_many).is_err());
        // 缺 question
        assert!(
            parse_form(r#"{"questions":[{"options":[{"label":"a"},{"label":"b"}]}]}"#).is_err()
        );
        // 选项不足 2 个
        assert!(
            parse_form(r#"{"questions":[{"question":"q","options":[{"label":"a"}]}]}"#).is_err()
        );
        // 选项缺 label
        assert!(
            parse_form(r#"{"questions":[{"question":"q","options":[{"label":"a"},{}]}]}"#).is_err()
        );
        // questions 非数组
        assert!(parse_form(r#"{"questions":"x"}"#).is_err());
    }

    #[test]
    fn test_format_result_legacy_fallback() {
        assert_eq!(format_result(None), "用户已确认（肯定回答）");
        assert_eq!(format_result(Some("not json")), "用户已确认（肯定回答）");
        assert_eq!(
            format_result(Some(r#"{"answers":[]}"#)),
            "用户已确认（肯定回答）"
        );
    }

    #[test]
    fn test_format_result_full() {
        let answers = r#"{"answers":[
            {"question":"界面布局选哪种？","selected":["左右分栏"]},
            {"question":"主题？","selected":["深色","高对比"]}
        ],"notes":"先做布局"}"#;
        let out = format_result(Some(answers));
        assert!(out.contains("用户已回答提问"), "{out}");
        assert!(out.contains("Q1 界面布局选哪种？ → 左右分栏"), "{out}");
        assert!(out.contains("Q2 主题？ → 深色、高对比"), "{out}");
        assert!(out.contains("备注：先做布局"), "{out}");
    }
}
