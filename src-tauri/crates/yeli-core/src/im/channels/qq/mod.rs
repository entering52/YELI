//! QQ 渠道（官方机器人 OpenAPI v2）：HTTP（token / 发送）走 `reqwest`，网关走 WebSocket。
//!
//! - [`gateway`]：网关会话（Hello/Identify/Resume/心跳/指数退避重连），**WebSocket 出站强制
//!   经 `ws::validate_ws_url`**；
//! - [`adapter`]：`ImChannelAdapter` 实现（OAuth token、C2C/Group 发送、富媒体表情、去重）。

pub mod adapter;
pub mod gateway;

use std::sync::Arc;

use super::super::types::ImChannelAdapter;

pub use adapter::QqChannelAdapter;

/// 工厂入口（`channels::register_builtin_factories` 使用）。
pub fn create_adapter() -> Result<Arc<dyn ImChannelAdapter>, String> {
    Ok(Arc::new(QqChannelAdapter::new()?))
}

#[cfg(test)]
mod tests;
