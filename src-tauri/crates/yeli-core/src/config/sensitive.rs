// config/sensitive.rs — 敏感键前缀与 MCP env 掩码（2026-11-26 自 config.rs 拆出，内容未改）
// 调用方仍经 `crate::config::{SENSITIVE_KEY_PREFIXES, MASK_PREFIX, mask_env_value, mask_mcp_envs}` 访问（父模块 pub use）。

use serde_json::Value;

// --- Sensitive keys (R3: 密钥只在 Rust 内存) ---

/// Keys that MUST NOT be returned to the frontend via `config action=get`.
/// Each entry is a prefix match — any key starting with one of these is blocked.
pub const SENSITIVE_KEY_PREFIXES: &[&str] = &[
    "providers.list", // contains api_key in ProviderConfig array
    "tts.list",       // contains apiKey in TtsConfigEntry array
    "tts.api_key",
    "im.qq",     // QQ bot credentials
    "im.wechat", // WeChat bot credentials
    // C2 修复：MCP env 中含 API token 等凭据——get_mcp_configs 的掩码只保护
    // mcp action=list 展示层，config action=get 直读存储 JSON 必须同样拦截。
    // agent 需读 MCP 清单时走 mcp action=list（掩码版本）。
    "mcp.configs",
];

/// S1 P2-2: 掩码占位符前缀 —— 单一真相来源，回写路径（rpc.rs merge_mcp_envs）据此识别。
/// 旧实现用固定 "****"，真实 env 值恰为 "****" 时回写会误判为掩码而错误还原旧值。
/// 新前缀对真实值几乎不可能碰撞。
pub const MASK_PREFIX: &str = "__YELI_MASK__";

pub fn mask_env_value(key: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(key.as_bytes());
    let digest = hasher.finalize();
    let hash: String = digest[..8].iter().map(|b| format!("{:02x}", b)).collect();
    format!("__YELI_MASK__{hash}")
}

/// Mask McpConfig array `env` values before returning to the frontend
/// (env often carries MCP server tokens/keys; keys names stay visible).
pub fn mask_mcp_envs(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| {
                    let mut item = item.clone();
                    if let Some(env) = item.get_mut("env") {
                        if let Value::Object(map) = env {
                            let masked = map
                                .keys()
                                .map(|k| (k.clone(), Value::String(mask_env_value(k))))
                                .collect();
                            *env = Value::Object(masked);
                        }
                    }
                    item
                })
                .collect(),
        ),
        other => other.clone(),
    }
}
