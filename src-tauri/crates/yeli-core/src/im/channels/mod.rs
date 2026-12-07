//! 内置 IM 渠道适配器（QQ / 微信）。
//!
//! 新增 IM 平台只需三步：
//! 1. `channels/<platform>/` 下实现 [`super::types::ImChannelAdapter`]（`boot` 自装配配置；
//!    需要扫码/授权登录则同时实现 `LoginCapableAdapter` 并在 `as_login_capable` 返回自身）；
//! 2. 在 [`register_builtin_factories`] 追加一行工厂注册；
//! 3. 设置页（`ImSettings.vue`）添加该平台的配置 UI。
//!
//! 配置键约定：`im.<channel>.enabled` / `im.<channel>.*`（owner 绑定默认 `im.<channel>.ownerId`）。

pub mod qq;
pub mod wechat;

use super::registry::{AdapterRegistry, ChannelFactory};

/// 注册内置渠道工厂（QQ / 微信）。幂等。
pub fn register_builtin_factories(registry: &AdapterRegistry) {
    registry.register_factory(ChannelFactory {
        channel_id: "qq",
        label: "QQ",
        create: qq::create_adapter,
    });
    registry.register_factory(ChannelFactory {
        channel_id: "wechat",
        label: "微信",
        create: wechat::create_adapter,
    });
}

/// 通用 HTTP 客户端（各渠道共享的构造参数；单次请求超时由调用点按需覆盖）。
pub(crate) fn build_http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| format!("HTTP 客户端构造失败: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn builtin_factories_register_qq_then_wechat_idempotently() {
        let reg = AdapterRegistry::new();
        register_builtin_factories(&reg);
        register_builtin_factories(&reg);
        let ids: Vec<&str> = reg.factories().iter().map(|f| f.channel_id).collect();
        assert_eq!(ids, vec!["qq", "wechat"]);
        for f in reg.factories() {
            let adapter = (f.create)().expect("adapter");
            assert_eq!(adapter.channel_id(), f.channel_id);
            assert_eq!(adapter.label(), f.label);
        }
    }
}
