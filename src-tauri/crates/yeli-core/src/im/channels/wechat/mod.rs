//! 微信渠道（iLink 协议）：扫码登录 + 长轮询收消息 + `sendmessage` 发消息。
//!
//! - [`ilink`]：协议客户端（扫码状态机、`getupdates` 游标与 `context_token` 维护、发送）；
//! - [`adapter`]：`ImChannelAdapter` + `LoginCapableAdapter`（会话恢复、轮询循环、过期重登、
//!   二维码自动换码预算、配对验证码输入）。

pub mod adapter;
pub mod ilink;

use std::sync::Arc;

use crate::im::types::ImChannelAdapter;

pub use adapter::WeChatChannelAdapter;

/// 工厂入口（`channels::register_builtin_factories` 使用）。
pub fn create_adapter() -> Result<Arc<dyn ImChannelAdapter>, String> {
    Ok(Arc::new(WeChatChannelAdapter::new()?))
}
