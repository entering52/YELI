// skill_evolution/llm.rs — 进化管线的生产 LLM 实现（OpenAI 兼容 + Anthropic 双格式）
//
// 请求模式与 compaction.rs / anima/dream_writer.rs 同源：非流式、一次请求一次回答。
// 管线只通过 `rsi::EvoLlm` 用它，测试注入脚本化假模型（见 tests.rs::ScriptedLlm）。

use super::rsi::EvoLlm;
use super::truncate_chars;
use crate::ai_chat::provider::{
    anthropic_messages_url, build_llm_client, chat_completions_url, is_anthropic, resolve_api_key,
};
use crate::ai_chat::types::ProviderConfig;

pub(super) struct ProviderLlm {
    pub(super) provider: ProviderConfig,
}

#[async_trait::async_trait]
impl EvoLlm for ProviderLlm {
    async fn complete(&self, system: &str, user: &str, max_tokens: u32) -> Result<String, String> {
        let provider = &self.provider;
        let anthropic = is_anthropic(&provider.provider);
        let api_key =
            resolve_api_key(provider).map_err(|e| format!("API key 解析失败: {}", e.message))?;
        let (url, body) = if anthropic {
            (
                anthropic_messages_url(&provider.base_url),
                serde_json::json!({
                    "model": provider.model_name,
                    "max_tokens": max_tokens,
                    "system": system,
                    "messages": [{"role": "user", "content": user}],
                    "stream": false,
                }),
            )
        } else {
            (
                chat_completions_url(&provider.base_url),
                serde_json::json!({
                    "model": provider.model_name,
                    "messages": [
                        {"role": "system", "content": system},
                        {"role": "user", "content": user}
                    ],
                    "temperature": 0.3,
                    "max_tokens": max_tokens,
                    "stream": false,
                }),
            )
        };

        let client =
            build_llm_client().map_err(|e| format!("LLM 客户端构建失败: {}", e.message))?;
        let mut req = client
            .post(&url)
            .header("Content-Type", "application/json")
            .timeout(std::time::Duration::from_secs(90));
        if anthropic {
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
            .map_err(|e| format!("请求失败: {}", e))?;
        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| format!("读取响应失败: {}", e))?;
        if !status.is_success() {
            return Err(format!("HTTP {status}: {}", truncate_chars(&text, 200)));
        }
        let parsed: serde_json::Value =
            serde_json::from_str(&text).map_err(|e| format!("JSON 解析失败: {}", e))?;
        let content = if anthropic {
            parsed["content"][0]["text"].as_str()
        } else {
            parsed["choices"][0]["message"]["content"].as_str()
        }
        .ok_or_else(|| "响应中无内容".to_string())?;
        Ok(content.trim().to_string())
    }
}
