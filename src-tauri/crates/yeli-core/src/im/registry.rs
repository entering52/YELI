//! 渠道工厂 + 运行实例注册表（移植自前端 `channelRegistry.ts`，阶段四 Commit 1）。
//!
//! - **工厂**：静态声明（`manager` 在构造时注册 qq / wechat）；新增 IM 平台只需实现
//!   [`ImChannelAdapter`] 并追加一行工厂注册；
//! - **实例**：manager 启动渠道时经工厂创建并登记；router 按 `channel_id` 取用。

use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::RwLock;

use super::types::ImChannelAdapter;

/// 渠道工厂。
#[derive(Clone)]
pub struct ChannelFactory {
    pub channel_id: &'static str,
    /// 展示名（设置页/会话标题/日志用）
    pub label: &'static str,
    /// 创建适配器实例（HTTP 客户端构造可能失败，故返回 `Result`）
    pub create: fn() -> Result<Arc<dyn ImChannelAdapter>, String>,
}

#[derive(Default)]
pub struct AdapterRegistry {
    factories: RwLock<Vec<ChannelFactory>>,
    adapters: RwLock<HashMap<String, Arc<dyn ImChannelAdapter>>>,
}

impl AdapterRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// 注册渠道工厂（幂等：首注册优先，重复注册不覆盖）。
    pub fn register_factory(&self, factory: ChannelFactory) {
        let mut list = self.factories.write();
        if list.iter().any(|f| f.channel_id == factory.channel_id) {
            return;
        }
        list.push(factory);
    }

    pub fn factory(&self, channel_id: &str) -> Option<ChannelFactory> {
        self.factories
            .read()
            .iter()
            .find(|f| f.channel_id == channel_id)
            .cloned()
    }

    /// 全部工厂（注册顺序）。
    pub fn factories(&self) -> Vec<ChannelFactory> {
        self.factories.read().clone()
    }

    /// 登记运行实例（同 channel_id 覆盖）。
    pub fn register_adapter(&self, adapter: Arc<dyn ImChannelAdapter>) {
        self.adapters
            .write()
            .insert(adapter.channel_id().to_string(), adapter);
    }

    pub fn adapter(&self, channel_id: &str) -> Option<Arc<dyn ImChannelAdapter>> {
        self.adapters.read().get(channel_id).cloned()
    }

    pub fn adapters(&self) -> Vec<Arc<dyn ImChannelAdapter>> {
        self.adapters.read().values().cloned().collect()
    }

    pub fn remove_adapter(&self, channel_id: &str) -> Option<Arc<dyn ImChannelAdapter>> {
        self.adapters.write().remove(channel_id)
    }

    pub fn clear_adapters(&self) {
        self.adapters.write().clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::im::test_doubles::StubAdapter;

    fn make_stub() -> Result<Arc<dyn ImChannelAdapter>, String> {
        Ok(Arc::new(StubAdapter::new("qq", "QQ")))
    }

    #[test]
    fn first_factory_registration_wins() {
        let reg = AdapterRegistry::new();
        reg.register_factory(ChannelFactory {
            channel_id: "qq",
            label: "QQ",
            create: make_stub,
        });
        reg.register_factory(ChannelFactory {
            channel_id: "qq",
            label: "OVERWRITE",
            create: make_stub,
        });
        assert_eq!(reg.factories().len(), 1);
        assert_eq!(reg.factory("qq").map(|f| f.label), Some("QQ"));
        assert!(reg.factory("wechat").is_none());
    }

    #[test]
    fn adapters_are_looked_up_by_channel_id() {
        let reg = AdapterRegistry::new();
        assert!(reg.adapter("qq").is_none());
        reg.register_adapter(make_stub().expect("stub"));
        assert_eq!(
            reg.adapter("qq").map(|a| a.label().to_string()),
            Some("QQ".into())
        );
        assert_eq!(reg.adapters().len(), 1);
        assert!(reg.remove_adapter("qq").is_some());
        assert!(reg.adapter("qq").is_none());
        reg.register_adapter(make_stub().expect("stub"));
        reg.clear_adapters();
        assert!(reg.adapters().is_empty());
    }
}
