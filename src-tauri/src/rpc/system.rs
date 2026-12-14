//! 系统类：文件探测与拷贝、全量清除、窗口点击穿透、插件管理、PTY 终端。
//!
//! 自 `rpc.rs` 原样拆出（零行为变更）：分支体逐字搬迁；路由见 `mod.rs`。

use super::{resolve_app_data_dir, FrontendCmd};
use crate::config::ConfigManager;
use crate::error::{AppError, ErrorPayload};
use serde_json::Value;
use tauri::Manager;

pub(super) async fn dispatch<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    cmd: FrontendCmd,
) -> Result<Value, ErrorPayload> {
    match cmd {
        FrontendCmd::FileExists { path } => {
            // B6 (S1 P1-1): 限 app_data_dir 前缀，防任意路径存在性 oracle。
            // 当前无真实调用方（仅 TauriIpcBridge.ts:73-74 接口定义），收紧无回归。
            let app_data = resolve_app_data_dir(&app)?;
            let path_buf = std::path::PathBuf::from(&path);
            if !crate::ai_chat::turn_persist::is_path_under(&app_data, &path_buf) {
                return Err(
                    AppError::Config("FileExists 路径必须在 app_data_dir 内".into()).into(),
                );
            }
            let exists = tokio::task::spawn_blocking(move || {
                std::fs::metadata(&path_buf)
                    .map(|m| m.is_file())
                    .unwrap_or(false)
            })
            .await
            .map_err(|e| AppError::Internal(format!("FileExists task failed: {e}")))?;
            Ok(Value::Bool(exists))
        }
        FrontendCmd::CopyToAppData { source, filename } => {
            // B1 (S1 P0-3): 防路径穿越 — filename 归一化为 file_name()，拒绝含
            // 分隔符 / `..` / 盘符冒号等任何非纯文件名的输入。
            let safe_name = std::path::Path::new(&filename)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if safe_name.is_empty() || safe_name != filename {
                return Err(AppError::Config("CopyToAppData: 非法的 filename".into()).into());
            }
            if safe_name.contains(['\\', '/', ':']) {
                return Err(AppError::Config("CopyToAppData: filename 含非法字符".into()).into());
            }
            // 数据根目录跟随 tauri.conf.json `identifier` 解析（与前端 appDataDir()
            // 同源），避免手拼 %APPDATA% + APP_DATA_DIR_NAME 在 identifier 改动时
            // 与前端静默漂移（audit A5，drift_guard 守护）。
            let app_data = resolve_app_data_dir(&app)?;
            let dest = app_data.join("backgrounds").join(&safe_name);
            let parent = dest
                .parent()
                .ok_or_else(|| AppError::Internal("Invalid destination path".into()))?
                .to_path_buf();
            let dest_copy = dest.clone();
            let src = source.clone();
            let copy_result = tokio::task::spawn_blocking(move || {
                // B1: source 必须存在且为普通文件（dialog 返回路径；拒绝目录/非文件）
                let src_meta = std::fs::metadata(&src)
                    .map_err(|e| AppError::Config(format!("CopyToAppData: 源文件不可读: {e}")))?;
                if !src_meta.is_file() {
                    return Err(AppError::Config(
                        "CopyToAppData: source 不是普通文件".into(),
                    ));
                }
                std::fs::create_dir_all(&parent)?;
                std::fs::copy(&src, &dest_copy)?;
                Ok::<(), AppError>(())
            })
            .await
            .map_err(|e| AppError::Internal(format!("CopyToAppData task failed: {e}")))?;
            copy_result?;
            Ok(Value::String(dest.to_string_lossy().to_string()))
        }
        FrontendCmd::ClearAllData => {
            // 2026-12-03：Anima 清除放在**最前**且错误上抛（原实现在最后用 `let _ =` 吞掉结果 → 前端收到「成功」
            // 照样删聊天表，记忆库却没清；假成功）。clear_all 单事务，失败 = 一条都没删且配置/密钥还没动，可直接重试。
            // AnimaState 可能未 manage（初始化失败）——用 try_state 优雅降级。
            if let Some(anima_state) = app.try_state::<crate::anima::commands::AnimaState>() {
                let conn = anima_state.conn.clone();
                let mood = anima_state.mood.clone();
                // v1.7 向量索引同步：clear_all 清空 anima 表 → 索引一并清空（置 dirty 惰性重建）
                let ann = anima_state.ann.clone();
                tokio::task::spawn_blocking(move || -> Result<(), AppError> {
                    let guard = conn.lock();
                    crate::anima::repository::clear_all(&guard).map_err(AppError::Db)?;
                    ann.write().clear();
                    drop(guard);
                    // 与 anima_clear_all 对齐：清库后内存心境一并回到基线
                    mood.reset();
                    Ok(())
                })
                .await
                .map_err(|e| {
                    AppError::Internal(format!("ClearAllData anima clear task failed: {e}"))
                })??;
                crate::anima::graph::emit_graph_changed(&app);
            }
            // B4: ConfigManager 可能未初始化（from_app 失败降级）——跳过配置/密钥清理，
            // 其余清理（遗留旧库 / memory/ 目录）照常执行，不因配置缺失阻断。
            if let Some(cfg) = app.try_state::<ConfigManager<R>>() {
                // 限制 66: 一键清除须同时清理 OS 钥匙串中的 provider API key
                let provider_ids: Vec<String> = cfg
                    .get_providers()
                    .into_iter()
                    .map(|p| p.id.clone())
                    .collect();
                cfg.clear_all()?;
                for pid in provider_ids {
                    let _ = crate::keyring::log_revocation(
                        &app,
                        &pid,
                        "ClearAllData",
                        crate::keyring::KeychainManager::delete_api_key(&pid),
                    );
                }
            } else {
                crate::emit_log(
                    &app,
                    "warn",
                    "ClearAllData",
                    "配置存储不可用（ConfigManager 初始化失败），跳过配置与密钥清理",
                );
            }
            // 用户决策(2026-08-06): 一键清除须彻底删除遗留旧库 yeli_memory.db 及全部
            // .bak 备份（含旧版对话历史）。命名与 Database.ts ensureMerged 的备份名
            // (yeli_memory.db.bak-<ts>) 必须保持同步。best-effort: 失败仅日志，不阻断清除。
            // 数据根目录跟随 tauri.conf.json `identifier` 解析（与前端 appDataDir()
            // 同源）；在 spawn_blocking 之前解析出路径再 move 进闭包。
            let legacy_root = resolve_app_data_dir(&app)?;
            let legacy_clean = tokio::task::spawn_blocking(move || {
                if legacy_root.is_dir() {
                    for entry in std::fs::read_dir(&legacy_root)?.flatten() {
                        let name = entry.file_name().to_string_lossy().into_owned();
                        if (name == crate::LEGACY_MEMORY_DB_FILE
                            || name.starts_with(crate::LEGACY_BACKUP_PREFIX))
                            && entry.path().is_file()
                        {
                            crate::fs_discard::remove_file_logged(&entry.path(), "遗留旧库");
                        }
                    }
                }
                Ok::<(), std::io::Error>(())
            })
            .await
            .map_err(|e| {
                AppError::Internal(format!("ClearAllData legacy cleanup task failed: {e}"))
            })?;
            if let Err(e) = legacy_clean {
                crate::emit_log(
                    &app,
                    "warn",
                    "ClearAllData",
                    &format!("遗留旧库清理失败: {}", e),
                );
            }
            // A1 (R8.4.2): 一键清除须递归删除 memory/ 目录（含子目录与 persona 文件），
            // 否则首次 searchMemory 的 syncStaleFiles 会重新索引残留 .md → 记忆复活。
            // 默认按"一键清除=全删"处理（AUDIT 待决策项 4 默认全删，保留人设需另加白名单）。
            let memory_root = resolve_app_data_dir(&app)?.join("memory");
            let memory_clean = tokio::task::spawn_blocking(move || {
                if memory_root.is_dir() {
                    std::fs::remove_dir_all(&memory_root)?;
                }
                Ok::<(), std::io::Error>(())
            })
            .await
            .map_err(|e| {
                AppError::Internal(format!("ClearAllData memory cleanup task failed: {e}"))
            })?;
            if let Err(e) = memory_clean {
                crate::emit_log(
                    &app,
                    "warn",
                    "ClearAllData",
                    &format!("memory/ 目录清理失败: {}", e),
                );
            }
            Ok(Value::Null)
        }
        // ClearFrontendTables（阶段三 Commit 1）：“一键清除数据”里前端业务表的部分。
        // 响应是**未能清空的表名数组**（空 = 全清干净）——这是契约，不是错误通道：
        // 库打不开 / 路径解析失败 / 任务 panic 都按"一张都没清"返回全部表名，永不 `Err`。
        FrontendCmd::ClearFrontendTables => {
            let failed = crate::chat_history::clear_frontend_tables_for_app(&app).await;
            Ok(serde_json::json!(failed))
        }
        FrontendCmd::SetClickThrough { enabled } => {
            // L3-1: 只作用于 deskpet 自身 —— 此前同时设 hub+deskpet，光标落在桌宠空白处
            // 会把 hub 置为点击穿透（hub UI 全死），且穿透窗口收不到 mousemove 无法翻转回
            // isHit（自锁到重启）。点击穿透是桌宠专属语义，hub 不应被桌面宠物控制。
            // 2026-12-10：穿透期间由 Rust 轮询光标并在进入窗口时恢复（Windows 上穿透后窗口收不到任何
            // 鼠标事件，前端自己关不回来），状态机见 rpc/click_through.rs。
            super::click_through::set(&app, enabled);
            Ok(Value::Null)
        }

        // ── 插件系统（2026-08-18）──
        FrontendCmd::PluginList => {
            let pm = app
                .try_state::<std::sync::Arc<crate::plugins::PluginManager>>()
                .ok_or_else(|| AppError::Internal("插件系统不可用".into()))?;
            let app_data = resolve_app_data_dir(&app)?;
            let list = pm.list(&app, &app_data);
            // 权限字典随列表下发（单一真相源：前端审批面板不再维护镜像）
            let known_perms: serde_json::Map<String, Value> =
                crate::plugins::permission::KNOWN_PERMISSIONS
                    .iter()
                    .map(|(k, v)| (k.to_string(), Value::String(v.to_string())))
                    .collect();
            Ok(serde_json::json!({
                "plugins": list,
                "knownPermissions": known_perms,
            }))
        }
        FrontendCmd::PluginInstallFromDir { source_dir } => {
            // install_from_dir 是无状态关联函数（复制目录 + manifest 校验），无需 manager 实例
            let app_data = resolve_app_data_dir(&app)?;
            let manifest = crate::plugins::PluginManager::install_from_dir(
                &app_data,
                std::path::Path::new(&source_dir),
            )
            .map_err(AppError::Internal)?;
            Ok(serde_json::to_value(manifest).unwrap_or(Value::Null))
        }
        FrontendCmd::PluginApprove {
            plugin_id,
            permissions,
        } => {
            let pm = app
                .try_state::<std::sync::Arc<crate::plugins::PluginManager>>()
                .ok_or_else(|| AppError::Internal("插件系统不可用".into()))?;
            let app_data = resolve_app_data_dir(&app)?;
            pm.approve(&app, &app_data, &plugin_id, &permissions)
                .await
                .map_err(AppError::Internal)?;
            Ok(Value::Null)
        }
        FrontendCmd::PluginSetEnabled { plugin_id, enabled } => {
            let pm = app
                .try_state::<std::sync::Arc<crate::plugins::PluginManager>>()
                .ok_or_else(|| AppError::Internal("插件系统不可用".into()))?;
            let app_data = resolve_app_data_dir(&app)?;
            pm.set_enabled(&app, &app_data, &plugin_id, enabled)
                .await
                .map_err(AppError::Internal)?;
            Ok(Value::Null)
        }
        FrontendCmd::PluginUninstall { plugin_id } => {
            let pm = app
                .try_state::<std::sync::Arc<crate::plugins::PluginManager>>()
                .ok_or_else(|| AppError::Internal("插件系统不可用".into()))?;
            let app_data = resolve_app_data_dir(&app)?;
            pm.uninstall(&app, &app_data, &plugin_id)
                .await
                .map_err(AppError::Internal)?;
            Ok(Value::Null)
        }

        // ── PTY 终端（2026-08-18）：控制面 RPC；数据面走 terminal://output 事件 ──
        FrontendCmd::PtySpawn {
            prefer_shell,
            cwd,
            cols,
            rows,
        } => {
            let pty = app
                .try_state::<crate::exec_runtime::PtyService>()
                .ok_or_else(|| AppError::Internal("终端服务不可用".into()))?;
            let info = pty
                .spawn(
                    &app,
                    prefer_shell.as_deref(),
                    cwd.as_deref(),
                    cols.max(2),
                    rows.max(1),
                )
                .await
                .map_err(AppError::Internal)?;
            Ok(serde_json::to_value(info).unwrap_or(Value::Null))
        }
        FrontendCmd::PtyWrite { id, data } => {
            let pty = app
                .try_state::<crate::exec_runtime::PtyService>()
                .ok_or_else(|| AppError::Internal("终端服务不可用".into()))?;
            pty.write(&id, &data).await.map_err(AppError::Internal)?;
            Ok(Value::Null)
        }
        FrontendCmd::PtyResize { id, cols, rows } => {
            let pty = app
                .try_state::<crate::exec_runtime::PtyService>()
                .ok_or_else(|| AppError::Internal("终端服务不可用".into()))?;
            pty.resize(&id, cols.max(2), rows.max(1))
                .await
                .map_err(AppError::Internal)?;
            Ok(Value::Null)
        }
        FrontendCmd::PtyKill { id } => {
            let pty = app
                .try_state::<crate::exec_runtime::PtyService>()
                .ok_or_else(|| AppError::Internal("终端服务不可用".into()))?;
            pty.kill(&id).await.map_err(AppError::Internal)?;
            pty.evict_exited().await;
            Ok(Value::Null)
        }
        FrontendCmd::PtyList => {
            let pty = app
                .try_state::<crate::exec_runtime::PtyService>()
                .ok_or_else(|| AppError::Internal("终端服务不可用".into()))?;
            let list = pty.list().await;
            Ok(serde_json::to_value(list).unwrap_or(Value::Null))
        }
        FrontendCmd::PtyReadFrom { id, cursor } => {
            let pty = app
                .try_state::<crate::exec_runtime::PtyService>()
                .ok_or_else(|| AppError::Internal("终端服务不可用".into()))?;
            let (base, data) = pty
                .read_from(&id, cursor)
                .await
                .map_err(AppError::Internal)?;
            Ok(serde_json::json!({
                "base": base,
                "cursor": base + data.len(),
                // lossy：xterm.js 容忍断 UTF-8 的替换字符（与 reader 线程同策略）
                "data": String::from_utf8_lossy(&data).into_owned(),
            }))
        }

        // ── 前端本地日志上报（Step 3）：写入 Rust 内存环形缓冲（脱敏 + 2000 字截断）──
        FrontendCmd::PushConsoleLog {
            level,
            source,
            message,
        } => {
            crate::ai_chat::tools::read_console::push_log(&level, &source, &message);
            Ok(Value::Null)
        }
        // ── 线程管理（runtime/app_server.rs 透传层直调; UI 消费方待建）──
        // ListThreads: 返回 StoredThread[]（camelCase wire; codex thread/list 的 yeli 简化
        // ——无分页/过滤，仅 include_archived 开关）。
        other => Err(super::unrouted(&other)),
    }
}
