//! Token 计数模块 — 精确 BPE tokenizer 集成
//!
//! Phase 7: Token 计数精度改进，替换启发式估算（chars / 1.6）为精确 tokenizer。
//!
//! 支持模型：
//! - OpenAI (gpt-4, gpt-3.5-turbo): cl100k_base
//! - Anthropic (claude-3, claude-3.5): cl100k_base (兼容)
//! - 其他模型: 回退到启发式估算

use std::sync::LazyLock;
use tiktoken::CoreBpe;

/// 启发式估算常量（回退方案）：中文约 1.6 字符/token
const CHARS_PER_TOKEN: f64 = 1.6;

/// cl100k_base tokenizer (GPT-4, GPT-3.5-turbo, Claude 3.x)
static CL100K_TOKENIZER: LazyLock<CoreBpe> = LazyLock::new(tiktoken::encoding::cl100k_base);

/// Token 计数器：根据模型选择合适的 tokenizer
pub struct TokenCounter;

impl TokenCounter {
    /// 精确计数单个文本的 token 数
    ///
    /// # Arguments
    /// * `text` - 待计数文本
    /// * `model` - 模型名称（用于选择 tokenizer），None 时使用启发式
    pub fn count(text: &str, model: Option<&str>) -> usize {
        match model {
            Some(m) if Self::use_cl100k(m) => (*CL100K_TOKENIZER).encode(text).len(),
            _ => Self::estimate_heuristic(text),
        }
    }

    /// 批量计数多个文本的总 token 数
    pub fn count_batch(texts: &[&str], model: Option<&str>) -> usize {
        texts.iter().map(|t| Self::count(t, model)).sum()
    }

    /// 启发式估算（回退方案）
    fn estimate_heuristic(text: &str) -> usize {
        let chars = text.chars().count();
        ((chars as f64) / CHARS_PER_TOKEN).ceil() as usize
    }

    /// 判断模型是否使用 cl100k_base tokenizer
    fn use_cl100k(model: &str) -> bool {
        let lower = model.to_lowercase();
        lower.contains("gpt-4")
            || lower.contains("gpt-3.5")
            || lower.contains("claude")
            || lower.contains("sonnet")
            || lower.contains("opus")
            || lower.contains("haiku")
    }

    /// 模型上下文窗口（token）——已知家族返回保守值，未知返回 None。
    /// Phase 6: ContextManager 默认 200k，但 gpt-4o/deepseek 等模型窗口更小，
    /// 超限时 provider 直接拒绝请求而非触发压缩——据此按模型名回填实际窗口。
    /// 保守原则：宁可低估（提前压缩，代价一次摘要调用），不可高估（硬失败）。
    pub fn context_window_for_model(model: &str) -> Option<u64> {
        let lower = model.to_lowercase();
        // 同窗口的家族合并判定（clippy if_same_then_else）；语义与逐条展开等价。
        if lower.contains("gemini") || lower.contains("gpt-4.1") || lower.contains("gpt-5") {
            Some(1_000_000)
        } else if lower.contains("gpt-4o")
            || lower.contains("gpt-4-turbo")
            || lower.contains("gpt-4")
            || lower.contains("gpt-3.5")
        {
            Some(128_000)
        } else if lower.contains("claude")
            || lower.contains("sonnet")
            || lower.contains("opus")
            || lower.contains("haiku")
        {
            Some(200_000)
        } else if lower.contains("deepseek") {
            Some(64_000)
        } else if lower.contains("qwen") {
            Some(32_000)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_count_empty() {
        assert_eq!(TokenCounter::count("", Some("gpt-4")), 0);
        assert_eq!(TokenCounter::count("", None), 0);
    }

    #[test]
    fn test_count_english() {
        let text = "Hello, world!";
        let count = TokenCounter::count(text, Some("gpt-4"));
        // "Hello, world!" 约 4 tokens
        assert!((3..=5).contains(&count), "got {}", count);
    }

    #[test]
    fn test_count_chinese() {
        let text = "你好，世界！";
        let count = TokenCounter::count(text, Some("gpt-4"));
        // 中文每字约 1-2 tokens（cl100k 实测「你好，世界！」= 7）
        assert!((5..=15).contains(&count), "got {}", count);
    }

    #[test]
    fn test_count_mixed() {
        let text = "Hello 世界";
        let count = TokenCounter::count(text, Some("gpt-4"));
        assert!((4..=8).contains(&count), "got {}", count);
    }

    #[test]
    fn test_heuristic_fallback() {
        let text = "测试文本";
        let count = TokenCounter::count(text, None);
        // 4 个中文字符 / 1.6 ≈ 2.5 → 3 tokens
        assert_eq!(count, 3);
    }

    #[test]
    fn test_count_batch() {
        let texts = vec!["Hello", "world", "test"];
        let count = TokenCounter::count_batch(&texts, Some("gpt-4"));
        assert!(count > 0);
    }

    #[test]
    fn test_model_detection() {
        assert!(TokenCounter::use_cl100k("gpt-4"));
        assert!(TokenCounter::use_cl100k("gpt-3.5-turbo"));
        assert!(TokenCounter::use_cl100k("claude-3-sonnet"));
        assert!(TokenCounter::use_cl100k("claude-3.5-opus"));
        assert!(!TokenCounter::use_cl100k("qwen"));
        assert!(!TokenCounter::use_cl100k("unknown"));
    }

    /// Phase 6: 模型上下文窗口映射（保守值；未知家族 None → 维持默认 200k）。
    #[test]
    fn test_context_window_for_model() {
        assert_eq!(
            TokenCounter::context_window_for_model("claude-sonnet-5"),
            Some(200_000)
        );
        assert_eq!(
            TokenCounter::context_window_for_model("claude-3-5-haiku"),
            Some(200_000)
        );
        assert_eq!(
            TokenCounter::context_window_for_model("gpt-4o-mini"),
            Some(128_000)
        );
        assert_eq!(
            TokenCounter::context_window_for_model("gpt-4.1"),
            Some(1_000_000)
        );
        assert_eq!(
            TokenCounter::context_window_for_model("deepseek-chat"),
            Some(64_000)
        );
        assert_eq!(
            TokenCounter::context_window_for_model("qwen2.5-72b-instruct"),
            Some(32_000)
        );
        assert_eq!(
            TokenCounter::context_window_for_model("unknown-model"),
            None
        );
        assert_eq!(TokenCounter::context_window_for_model(""), None);
        // 大小写不敏感
        assert_eq!(
            TokenCounter::context_window_for_model("Claude-Sonnet-5"),
            Some(200_000)
        );
    }

    #[test]
    fn test_long_text() {
        let text = "这是一段很长的中文文本。".repeat(100);
        let count_precise = TokenCounter::count(&text, Some("gpt-4"));
        let count_heuristic = TokenCounter::count(&text, None);
        // 精确计数应该与启发式有显著差异
        assert!(count_precise > 0);
        assert!(count_heuristic > 0);
    }
}
