//! L3 Agent 核心层 — 后台 LLM 调用抽象（矛盾判定用）。
//!
//! 原先与梦境写作器同住 `dream_writer.rs`；梦境模块下线（docs/重点anima.md 阶段二）后，
//! 唯一仍在用的 LLM 调用方是 `immune::judge_conflict`（矛盾判定，`anima.conflict.llmJudge`）。
//! 本文件只保留这条路径需要的最小面：调用抽象 + HTTP 实现 + 测试 mock + 判定专用调用器解析。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use tauri::{AppHandle, Manager};

use crate::ai_chat::provider::{
    anthropic_messages_url, build_llm_client, chat_completions_url, is_anthropic, resolve_api_key,
};
use crate::ai_chat::types::ProviderConfig;

/// LLM 调用抽象 — 便于测试注入 fake（真实实现走 provider 模块，R63 模式）
#[async_trait]
pub trait LlmCaller: Send + Sync {
    async fn complete(
        &self,
        prompt: &str,
        max_tokens: u64,
        temperature: f32,
    ) -> Result<LlmResponse, LlmCallError>;
}

#[derive(Debug, Clone)]
pub struct LlmResponse {
    pub text: String,
    pub tokens_in: i64,
    pub tokens_out: i64,
}

#[derive(Debug, Clone)]
pub struct LlmCallError {
    pub timed_out: bool,
    pub message: String,
}

/// 真实 HTTP 调用器 — 复用 provider 模块（URL/头/超时/密钥解析全走 R63 既有路径）
pub struct HttpLlmCaller {
    pub config: ProviderConfig,
    pub timeout_secs: u64,
    /// 该调用器的 system 提示词（矛盾判定用 `immune::CONFLICT_JUDGE_SYSTEM`）。
    pub system: String,
}

impl HttpLlmCaller {
    /// 指定 system 的构造（L2 矛盾判定用）。
    pub fn with_system(config: ProviderConfig, timeout_secs: u64, system: String) -> Self {
        Self {
            config,
            timeout_secs,
            system,
        }
    }
}

#[async_trait]
impl LlmCaller for HttpLlmCaller {
    async fn complete(
        &self,
        prompt: &str,
        max_tokens: u64,
        temperature: f32,
    ) -> Result<LlmResponse, LlmCallError> {
        let client = build_llm_client().map_err(|e| LlmCallError {
            timed_out: false,
            message: format!("LLM 客户端构建失败: {}", e.message),
        })?;
        let api_key = resolve_api_key(&self.config).map_err(|e| LlmCallError {
            timed_out: false,
            message: format!("API key 解析失败: {}", e.message),
        })?;
        let anthropic = is_anthropic(&self.config.provider);
        let url = if anthropic {
            anthropic_messages_url(&self.config.base_url)
        } else {
            chat_completions_url(&self.config.base_url)
        };

        let system = self.system.as_str();
        let body = if anthropic {
            serde_json::json!({
                "model": self.config.model_name,
                "max_tokens": max_tokens,
                "temperature": temperature,
                "system": system,
                "messages": [{"role": "user", "content": prompt}],
                "stream": false,
            })
        } else {
            serde_json::json!({
                "model": self.config.model_name,
                "messages": [
                    {"role": "system", "content": system},
                    {"role": "user", "content": prompt},
                ],
                "temperature": temperature,
                "max_tokens": max_tokens,
                "stream": false,
            })
        };

        let mut req = client.post(&url).json(&body);
        req = if anthropic {
            req.header("x-api-key", &api_key)
                .header("anthropic-version", "2023-06-01")
        } else {
            req.bearer_auth(&api_key)
        };
        let resp = req
            .timeout(std::time::Duration::from_secs(self.timeout_secs))
            .send()
            .await
            .map_err(|e| LlmCallError {
                timed_out: e.is_timeout(),
                message: format!("请求失败: {e}"),
            })?;
        if !resp.status().is_success() {
            let status = resp.status().as_u16();
            let text = resp.text().await.unwrap_or_default();
            return Err(LlmCallError {
                timed_out: false,
                message: format!("LLM 状态码 {status}: {text}"),
            });
        }
        let v: serde_json::Value = resp.json().await.map_err(|e| LlmCallError {
            timed_out: false,
            message: format!("响应解析失败: {e}"),
        })?;
        let text = if anthropic {
            v["content"][0]["text"].as_str().unwrap_or("").to_string()
        } else {
            v["choices"][0]["message"]["content"]
                .as_str()
                .unwrap_or("")
                .to_string()
        };
        // usage 缺失时按文本长度估算（规格：缺失时按 (in+out)/4 估算）
        let tokens_in = v["usage"]["prompt_tokens"]
            .as_i64()
            .unwrap_or((prompt.len() / 4) as i64);
        let tokens_out = v["usage"]["completion_tokens"]
            .as_i64()
            .unwrap_or((text.len() / 4) as i64);
        Ok(LlmResponse {
            text,
            tokens_in,
            tokens_out,
        })
    }
}

/// 矛盾判定调用超时（秒）。
const JUDGE_TIMEOUT_SECS: u64 = 15;

/// 解析 L2 矛盾判定专用的 LLM 调用器（活动 provider + keyring 密钥），失败返回 None。
///
/// ① system = [`crate::anima::immune::CONFLICT_JUDGE_SYSTEM`]；
/// ② 超时 15s；
/// ③ temperature / max_tokens 不在这里 —— 由 `immune::judge_conflict` 固定传 0.0 / 64。
///
/// 返回 `None` 时调用点必须**降级为不动数据** + `emit_log(warn)`，不得当作"无矛盾"。
pub fn resolve_judge_llm_caller<R: tauri::Runtime>(
    app: &AppHandle<R>,
) -> Option<Arc<dyn LlmCaller>> {
    let cm = app.try_state::<crate::config::ConfigManager<R>>()?;
    let provider_id = cm.get_active_provider_id()?;
    let provider = cm.get_provider_by_id(&provider_id)?;
    Some(Arc::new(HttpLlmCaller::with_system(
        provider,
        JUDGE_TIMEOUT_SECS,
        crate::anima::immune::CONFLICT_JUDGE_SYSTEM.to_string(),
    )))
}

/// 测试用 fake LLM 调用器 — 按调用序号返回预设响应（便于模拟非法 JSON/超时/拒绝）
pub struct MockLlmCaller {
    responses: std::sync::Mutex<Vec<Result<LlmResponse, LlmCallError>>>,
    calls: AtomicUsize,
}

impl MockLlmCaller {
    pub fn new(responses: Vec<Result<LlmResponse, LlmCallError>>) -> Self {
        Self {
            responses: std::sync::Mutex::new(responses),
            calls: AtomicUsize::new(0),
        }
    }

    pub fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl LlmCaller for MockLlmCaller {
    async fn complete(
        &self,
        _prompt: &str,
        _max_tokens: u64,
        _temperature: f32,
    ) -> Result<LlmResponse, LlmCallError> {
        let idx = self.calls.fetch_add(1, Ordering::SeqCst);
        let guard = self.responses.lock().unwrap_or_else(|p| p.into_inner());
        if idx < guard.len() {
            guard[idx].clone()
        } else {
            Err(LlmCallError {
                timed_out: false,
                message: "无更多预设响应".to_string(),
            })
        }
    }
}
