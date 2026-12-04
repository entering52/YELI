//! 回合分析器的容错 JSON 提取（2026-10-22）。
//!
//! 真实日志里出现过 `MemoryExtract: LLM analysis failed (No facts extracted from response),
//! falling back to raw text`：分析器把 JSON 包在「好的，分析如下：…」这类说明文字里时，
//! 直接 `from_str` 失败，逐行兜底会把说明行当成事实写进记忆。这里先整体解析，
//! 失败再取首尾花括号之间的切片重试；仍失败才交回原来的逐行兜底。

use serde_json::Value;

pub(crate) fn parse_json_lenient(raw: &str) -> Option<Value> {
    if let Ok(v) = serde_json::from_str::<Value>(raw) {
        return Some(v);
    }
    let start = raw.find('{')?;
    let end = raw.rfind('}')?;
    if end <= start {
        return None;
    }
    serde_json::from_str::<Value>(&raw[start..=end]).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai_chat::turn_persist::{parse_facts_from_llm_response, parse_turn_analysis};

    #[test]
    fn test_lenient_direct_json() {
        let v = parse_json_lenient(r#"{"facts": []}"#).expect("direct JSON should parse");
        assert!(v.get("facts").is_some());
    }

    #[test]
    fn test_lenient_prose_wrapped_object() {
        let raw = "好的，分析如下：\n{\"facts\": [\"用户喜欢猫\"]}\n希望有帮助";
        let v = parse_json_lenient(raw).expect("prose-wrapped JSON should parse");
        assert_eq!(v["facts"][0], "用户喜欢猫");
    }

    #[test]
    fn test_lenient_without_braces_is_none() {
        assert!(parse_json_lenient("完全无法解析的单行").is_none());
    }

    #[test]
    fn test_lenient_malformed_braces_is_none() {
        assert!(parse_json_lenient("前缀 {\"facts\": [} 后缀").is_none());
    }

    #[test]
    fn test_turn_analysis_prose_wrapped_does_not_store_prose_as_facts() {
        let raw = "好的，分析如下：\n{\"facts\": [{\"content\": \"用户养了两只英短\", \"kind\": \"fact\", \"weight\": 0.4}], \"user_valence\": 0.1, \"user_arousal\": 0.2, \"confidence\": 0.8}\n希望有帮助";
        let a = parse_turn_analysis(raw).expect("prose-wrapped analysis should parse");
        assert_eq!(a.facts.len(), 1, "说明文字不得被当成事实");
        assert_eq!(a.facts[0].content, "用户养了两只英短");
        assert!(a.emotion.is_some());
    }

    #[test]
    fn test_turn_analysis_prose_wrapped_empty_facts_is_ok() {
        let raw = "分析：\n{\"facts\": [], \"confidence\": 0.0}\n完毕";
        let a = parse_turn_analysis(raw).expect("prose-wrapped empty facts should parse");
        assert!(a.facts.is_empty(), "说明文字不得被当成事实");
    }

    #[test]
    fn test_facts_prose_wrapped_json() {
        let raw = "结果：\n{\"facts\": [\"用户喜欢猫\"]}\n以上";
        let facts = parse_facts_from_llm_response(raw).expect("prose-wrapped facts should parse");
        assert_eq!(facts, vec!["用户喜欢猫".to_string()]);
    }
}
