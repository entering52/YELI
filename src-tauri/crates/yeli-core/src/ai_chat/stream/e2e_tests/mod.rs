//! `stream.rs` 真实网络 e2e 测试（自原内联 `mod e2e_tests` 迁出；全部 `#[ignore]`，测试体逐字未改）。

use super::*;
// 同 `integration_tests`：生产段已不再本模块内 emit agent 状态（随旧消费者删除），
// 该常量只剩测试在监听。
use crate::events::EVENT_AGENT_STATE;
mod basics;
mod flows;

/// Default test API key — dedicated for testing, no cost concerns.
const DEFAULT_API_KEY: &str = "sk-TEST_PLACEHOLDER_NOT_A_REAL_KEY";

const DEFAULT_BASE_URL: &str = "https://apihub.agnes-ai.com/v1";

const DEFAULT_MODEL: &str = "agnes-2.0-flash";

fn load_provider() -> Option<ProviderConfig> {
    let base_url = std::env::var("YELI_BASE_URL").unwrap_or_else(|_| DEFAULT_BASE_URL.into());
    let model_name = std::env::var("YELI_MODEL").unwrap_or_else(|_| DEFAULT_MODEL.into());
    let api_key = std::env::var("YELI_API_KEY").unwrap_or_else(|_| DEFAULT_API_KEY.into());

    Some(ProviderConfig {
        id: "e2e".into(),
        name: "E2E Test Provider".into(),
        provider: String::new(),
        base_url,
        model_name,
        api_key,
        temperature: None,
        thinking_level: None,
        max_tokens: None,
    })
}

/// Build an HTTP client, optionally configured with a proxy from YELI_PROXY env var.
/// Set `YELI_PROXY=http://127.0.0.1:7897` if you need a proxy.
fn build_e2e_client() -> reqwest::Client {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(30))
        .timeout(std::time::Duration::from_secs(120));

    if let Ok(proxy_url) = std::env::var("YELI_PROXY") {
        if let Ok(proxy) = reqwest::Proxy::all(&proxy_url) {
            builder = builder.proxy(proxy);
            eprintln!("   [e2e] using proxy: {proxy_url}");
        }
    }

    builder.build().expect("build e2e HTTP client")
}
