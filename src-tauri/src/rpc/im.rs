//! IM 渠道配置读取。
//!
//! 自 `rpc.rs` 原样拆出（零行为变更）：分支体逐字搬迁；路由见 `mod.rs`。

use super::{config_unavailable, FrontendCmd};
use crate::config::ConfigManager;
use crate::error::{AppError, ErrorPayload};
use serde_json::Value;
use tauri::Manager;

pub(super) async fn dispatch<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    cmd: FrontendCmd,
) -> Result<Value, ErrorPayload> {
    match cmd {
        FrontendCmd::ImGetConfig => {
            let Some(cfg) = app.try_state::<ConfigManager<R>>() else {
                return Err(config_unavailable());
            };
            Ok(serde_json::to_value(crate::im::ImConfig::load(&cfg)).map_err(AppError::Serde)?)
        }
        FrontendCmd::ImGetChannelSecrets => {
            let Some(cfg) = app.try_state::<ConfigManager<R>>() else {
                return Err(config_unavailable());
            };
            Ok(
                serde_json::to_value(crate::im::ImChannelSecrets::load(&cfg))
                    .map_err(AppError::Serde)?,
            )
        }
        other => Err(super::unrouted(&other)),
    }
}
