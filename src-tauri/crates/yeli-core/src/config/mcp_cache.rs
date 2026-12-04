// config/mcp_cache.rs — MCP 工具清单枚举缓存（2026-11-26 自 config.rs 拆出，内容未改）
// 调用方仍经 `crate::config::McpToolCache` 访问（父模块 pub use）。

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Instant;

// P2-4: MCP tool list cache — avoid spawning all MCP processes on every call
pub struct McpToolCache {
    cache: Mutex<HashMap<String, (Instant, String)>>,
}
impl Default for McpToolCache {
    fn default() -> Self {
        Self::new()
    }
}

impl McpToolCache {
    pub fn new() -> Self {
        Self {
            cache: Mutex::new(HashMap::new()),
        }
    }
    pub fn get(&self, key: &str) -> Option<String> {
        let map = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        map.get(key)
            .filter(|(t, _)| t.elapsed().as_secs() < 30)
            .map(|(_, v)| v.clone())
    }
    pub fn set(&self, key: String, value: String) {
        if let Ok(mut map) = self.cache.lock() {
            map.insert(key, (Instant::now(), value));
        }
    }
    /// 清空全部枚举缓存。server 推送 `tools/list_changed` 时调用——粗粒度失效
    /// 是安全的：下次枚举经持久连接重拉，代价远小于继续用过期工具表。
    pub fn clear(&self) {
        if let Ok(mut map) = self.cache.lock() {
            map.clear();
        }
    }
}
