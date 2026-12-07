//! IM 渠道配置读取 + 渠道控制面（启停 / 扫码登录 / 配对确认）。
//!
//! 配置读取自 `rpc.rs` 原样拆出（零行为变更）；控制面是阶段四 Commit 3 新增：取代设置页经
//! `im://start|stop|restart|request-status|login|login-poll|login-input|login-cancel|
//! pairing-confirm` 事件向前端 IMLifecycle 发命令的旧通道。执行体全在 Rust `ImManager`，
//! 结果仍经 `im://status-changed` / `im://login*` / `im://pairing*` 事件回传（线格式不变）。
//! 路由见 `mod.rs`；仅 settings 窗口可调（`acl.rs`）。

use super::{config_unavailable, FrontendCmd};
use crate::config::ConfigManager;
use crate::error::{AppError, ErrorPayload};
use crate::im::manager::ImManager;
use serde_json::Value;
use tauri::Manager;

fn manager<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> Result<ImManager<R>, ErrorPayload> {
    app.try_state::<ImManager<R>>()
        .map(|m| m.inner().clone())
        .ok_or_else(|| {
            ErrorPayload::from(AppError::Internal(
                "IM 管理器未就绪（应用仍在启动或已在关闭）".into(),
            ))
        })
}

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

        // ── 渠道控制面：启停类命令失败只留痕、不抛（设置页以随后的 status-changed 事件为准，
        //    与旧事件通道行为一致）；状态事后一律补发一次。──
        FrontendCmd::ImStart { channel } => {
            let mgr = manager(&app)?;
            if let Err(e) = mgr.start_channel(&channel).await {
                tracing::error!("IM start {channel} 失败: {e}");
            }
            mgr.emit_status(&channel);
            Ok(Value::Null)
        }
        FrontendCmd::ImStop { channel } => {
            let mgr = manager(&app)?;
            mgr.stop_channel(&channel).await;
            mgr.emit_status(&channel);
            Ok(Value::Null)
        }
        FrontendCmd::ImRestart { channel } => {
            let mgr = manager(&app)?;
            if let Err(e) = mgr.restart(&channel).await {
                tracing::error!("IM restart {channel} 失败: {e}");
            }
            mgr.emit_status(&channel);
            Ok(Value::Null)
        }
        FrontendCmd::ImRequestStatus { channel } => {
            manager(&app)?.emit_status(&channel);
            Ok(Value::Null)
        }
        // 登录/轮询是长耗时（轮询最长 ~35s）：后台执行，结果经 im://login-* 事件回传，RPC 立即返回
        FrontendCmd::ImLogin { channel } => {
            let mgr = manager(&app)?;
            tauri::async_runtime::spawn(async move { mgr.login(&channel).await });
            Ok(Value::Null)
        }
        FrontendCmd::ImLoginPoll { channel } => {
            let mgr = manager(&app)?;
            tauri::async_runtime::spawn(async move { mgr.poll_login(&channel).await });
            Ok(Value::Null)
        }
        FrontendCmd::ImLoginInput { channel, input } => {
            manager(&app)?.submit_login_input(&channel, &input);
            Ok(Value::Null)
        }
        FrontendCmd::ImLoginCancel { channel } => {
            manager(&app)?.cancel_login(&channel);
            Ok(Value::Null)
        }
        // 配对码确认：结果同时经 im://pairing-result 广播并作为返回值（强类型）
        FrontendCmd::ImPairingConfirm { channel, code } => {
            let result = manager(&app)?.confirm_pairing(&channel, &code);
            Ok(serde_json::to_value(result).map_err(AppError::Serde)?)
        }
        other => Err(super::unrouted(&other)),
    }
}
