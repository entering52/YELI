use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_store::StoreExt;
use ts_rs::TS;

use crate::ai_chat::types::ProviderConfig;
use crate::emit_log;
use crate::error::AppError;
use crate::events::EVENT_CONFIG_CHANGED;

/// Current config schema version. Bump this when the key layout changes
/// and add incremental migrations in `ConfigManager::run_config_version_migrations`.
const CURRENT_CONFIG_VERSION: u32 = 1;

#[derive(Serialize, Deserialize, Clone, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct ProviderInfo {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub provider: String,
    pub base_url: String,
    pub model_name: String,
    pub api_key_exists: bool,
    // `#[ts(optional = nullable)]`：serde 的 default + skip_serializing_if ↔ TS 的 `?: T | null`（前端直接用生成物）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub temperature: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub thinking_level: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional = nullable)]
    pub max_tokens: Option<u32>,
}

#[derive(Serialize, Deserialize, Clone, Default, TS)]
#[serde(rename_all = "camelCase", default)]
#[ts(export, rename_all = "camelCase")]
pub struct McpConfig {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: Option<HashMap<String, String>>,
    pub enabled: bool,
    /// MCP 服务器工具危险等级（对齐 opencode 默认宽松 / grok-build 无确认门）：
    /// 缺省/旧配置 → Safe 直执行；显式 "confirm" 仍走 30s 前端确认门。
    #[serde(default)]
    pub danger: crate::ai_chat::types::DangerLevel,
    /// 工具白名单（mcp.configs[].tools）：Some = 只注入名单内工具（收口
    /// tools/list 全量注入的上下文膨胀）；None/缺省 = 全量；空数组 = 显式清零。
    #[serde(default)]
    pub tools: Option<Vec<String>>,
}

// 命令校验迁至 mcp_policy（本文件钉在行数棘轮上）；原路径 re-export 保持调用点不变。
pub use crate::mcp_policy::validate_mcp_command;

/// 测试串行锁：mock runtime 的 app_data_dir 在并行测试间共享（tauri 2.x 无 per-test path 注入），
/// `ConfigManager::from_app` 的迁移写与测试内 `store.save()` 并发写同一 yeli_rust.json → Windows os error 32。
/// 所有使用 store 的 mock 测试须持有此锁（经各自 mock_app 返回 guard）串行执行。
#[cfg(test)]
pub(crate) static TEST_STORE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// TEST_STORE_LOCK guard 包装：guard 需持有至测试结束（跨 await 正是串行化的目的），
/// 裸 MutexGuard 会触发 clippy::await_holding_lock 误报——newtype 隔离（该 lint 按类型路径匹配）。
#[cfg(test)]
pub(crate) struct TestStoreGuard(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

/// TEST_STORE_LOCK 中毒标志（置位后不复位：std Mutex 一旦中毒保持中毒态）。
/// 2026-11-02 深夜全量 lib 2026/81 连锁的首因即 config.rs:74 expect——某个持锁测试
/// panic 一次，锁中毒后所有碰 store 的测试连锁全灭（账本 §7.296 在册③）。
#[cfg(test)]
pub(crate) static TEST_STORE_POISONED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// 获取测试串行锁 guard（所有 mock store 测试经 mock_app 间接使用）。
/// 中毒恢复：持锁 panic 的毒被绕过（PoisonError::into_inner）而非连锁失败，
/// 与生产 save_lock 的同款恢复口径一致；绕过时留一次警告（eprintln 走测试捕获，
/// 该测试失败时可见）并置 POISONED 标志供回归测试断言。绕毒后可能读到中间态，
/// 属测试侧可接受的代价——真会踩中间态的断言本就该红，不该被"连锁 81 挂"淹没。
#[cfg(test)]
pub(crate) fn test_store_lock() -> TestStoreGuard {
    match TEST_STORE_LOCK.lock() {
        Ok(guard) => TestStoreGuard(guard),
        Err(poisoned) => {
            if !TEST_STORE_POISONED.swap(true, std::sync::atomic::Ordering::SeqCst) {
                eprintln!(
                    "[test-store-lock] 有测试持锁 panic，锁已中毒；绕过继续，后续测试可能读到中间态"
                );
            }
            TestStoreGuard(poisoned.into_inner())
        }
    }
}

pub struct ConfigManager<R: tauri::Runtime = tauri::Wry> {
    store: Arc<tauri_plugin_store::Store<R>>,
    store_path: std::path::PathBuf,
    app: AppHandle<R>,
    /// 单一 managed ConfigManager 的提交锁：覆盖读取、更新、保存与失败回滚。
    /// 不跨 await；禁止从 update 闭包递归读写。
    save_lock: Mutex<()>,
}

/// Windows 瞬时文件锁判定：ERROR_SHARING_VIOLATION(32) / ERROR_ACCESS_DENIED(5)。
/// 杀软实时扫描、搜索索引器等会在文件刚写入后短暂持有句柄，随后自动释放。
fn is_transient_lock(e: &std::io::Error) -> bool {
    matches!(e.raw_os_error(), Some(32) | Some(5))
}

/// 插件保存错误 → 瞬时锁判定（store.save() 的 fs::write 直写主文件，
/// 同样会撞上扫描窗口）。
fn is_transient_store_error(e: &tauri_plugin_store::Error) -> bool {
    matches!(e, tauri_plugin_store::Error::Io(io) if is_transient_lock(io))
}

/// 带指数退避的瞬时锁重试：仅当错误判定为瞬时文件锁时重试（写操作幂等——
/// 整文件重写），其余错误立即返回。attempts 至少为 1。
/// 上架纪律（2026-08-26）：生产代码禁 `unreachable!`/`panic!` 兜底——原实现以
/// `unreachable!` 满足返回类型，改写为 loop 结构后编译器可见唯一出口即 return，
/// 不存在 panic 路径（Rust 的 assert/unreachable 与 C 不同，release 构建不会剔除）。
fn retry_transient<T, E, F, P>(mut op: F, attempts: u32, is_transient: P) -> Result<T, E>
where
    F: FnMut() -> Result<T, E>,
    P: Fn(&E) -> bool,
{
    let max_attempts = attempts.max(1);
    let mut delay = std::time::Duration::from_millis(50);
    let mut attempt = 1u32;
    loop {
        match op() {
            Ok(v) => return Ok(v),
            Err(e) => {
                if attempt >= max_attempts || !is_transient(&e) {
                    return Err(e);
                }
                std::thread::sleep(delay);
                delay *= 2;
                attempt += 1;
            }
        }
    }
}

impl<R: tauri::Runtime> ConfigManager<R> {
    pub fn from_app(app: &AppHandle<R>) -> Result<Self, String> {
        let store_path = app
            .path()
            .app_data_dir()
            .map_err(|e| format!("Failed to resolve app data dir: {}", e))?
            .join("yeli_rust.json");
        // B3: crash recovery — must run BEFORE app.store() opens/reads the file
        Self::recover_from_bak(app, &store_path);
        let store = app
            .store_builder("yeli_rust.json")
            .disable_auto_save()
            .build()
            .map_err(|e| format!("Failed to open store: {}", e))?;
        let slf = Self {
            store,
            store_path,
            app: app.clone(),
            save_lock: Mutex::new(()),
        };
        slf.run_config_version_migrations()
            .map_err(|e| e.to_string())?;
        Ok(slf)
    }

    /// B3: 崩溃恢复 — save_atomic() 是 backup-then-save，若在 store.save() 中途崩溃，
    /// 主文件会被写坏；.bak 只在同一 save 调用的错误路径里恢复，重启后不会自动处理。
    /// 这里在 Store 打开之前检测主文件 JSON 有效性；损坏且 .bak 有效则用 .bak 覆盖恢复。
    fn recover_from_bak(app: &AppHandle<R>, store_path: &std::path::Path) {
        let bak = store_path.with_extension("json.bak");
        if !store_path.exists() || !bak.exists() {
            return;
        }
        let main_valid = std::fs::read_to_string(store_path)
            .map(|s| serde_json::from_str::<serde_json::Value>(&s).is_ok())
            .unwrap_or(false);
        if main_valid {
            return;
        }
        let bak_valid = std::fs::read_to_string(&bak)
            .map(|s| serde_json::from_str::<serde_json::Value>(&s).is_ok())
            .unwrap_or(false);
        if !bak_valid {
            return;
        }
        emit_log(
            app,
            "warn",
            "ConfigManager",
            &format!("recovering config from .bak after crash: {}", bak.display()),
        );
        if let Err(e) = std::fs::copy(&bak, store_path) {
            emit_log(
                app,
                "error",
                "ConfigManager",
                &format!("config recovery failed: {e}"),
            );
        }
    }

    /// 初始化迁移同样遵守提交契约；失败时 from_app 不提供伪可用状态。
    fn run_config_version_migrations(&self) -> Result<(), AppError> {
        let version = self.get::<u32>("config_version").unwrap_or(0);
        if version < CURRENT_CONFIG_VERSION {
            self.set("config_version", CURRENT_CONFIG_VERSION)?;
        } else if version > CURRENT_CONFIG_VERSION {
            emit_log(
                &self.app,
                "warn",
                "ConfigManager",
                "config_version newer than current; not touching",
            );
        }
        Ok(())
    }

    pub fn migrate_from_legacy(&self, app: &AppHandle<R>) -> Result<(), String> {
        self.commit("*", |store| {
            if store.get("_migrated").is_some() {
                return Ok(());
            }

            // Open old store; if file doesn't exist, Store creates an empty one — no crash
            let old_store = app
                .store(".yuki_config.json")
                .map_err(|e| AppError::Config(format!("Failed to open legacy store: {}", e)))?;

            // ponytail: simple static mapping, add a registry if this list grows past ~20 entries
            let mappings: &[(&str, &str)] = &[
                ("yuki_active_ai", "providers.activeId"),
                ("yuki_ai_list", "providers.list"),
                ("yuki_persona", "persona"),
                ("yuki_tts_enabled", "tts.enabled"),
                ("yuki_tts_list", "tts.list"),
                ("yuki_tts_active_id", "tts.activeId"),
                ("yuki_theme", "theme"),
                ("yuki_active_session", "session.activeId"),
                ("yuki_agent_skills", "skills.list"),
                ("yuki_workspace_path", "workspace.path"),
                ("yuki_mcp_configs", "mcp.configs"),
                ("yuki_chat_sessions", "chat.sessions"),
                ("yeli_chat_sessions", "chat.sessions"),
                ("yuki_model_motions", "motion_aliases"),
                ("adapters.mimocode.cmd", "adapter.mimocode.path"),
                ("adapters.codex.cmd", "adapter.codex.path"),
                ("adapters.opencode.cmd", "adapter.opencode.path"),
            ];

            let mut count = 0u32;
            for (old_key, new_key) in mappings {
                if let Some(value) = old_store.get(*old_key) {
                    store.set(new_key.to_string(), value);
                    count += 1;
                }
            }

            store.set("_migrated".to_string(), serde_json::json!(true));

            if count > 0 {
                emit_log(
                    app,
                    "info",
                    "ConfigManager",
                    &format!(
                        "migrated {} keys from .yuki_config.json → yeli_rust.json",
                        count
                    ),
                );
            }
            Ok(())
        })
        .map_err(|e| e.to_string())
    }

    /// save_lock 取锁的统一入口：中毒绕过（into_inner，口径不变）但**必须留痕**——
    /// 静默绕毒会让后续读/写读到中间态却无迹可查（2026-11-03 补可观测性）。
    /// 毒不会自愈，故每进程只警一次（WARNED 原子标志），避免每把锁刷屏。
    fn lock_save(&self) -> std::sync::MutexGuard<'_, ()> {
        static WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        match self.save_lock.lock() {
            Ok(g) => g,
            Err(poisoned) => {
                if !WARNED.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    emit_log(
                        &self.app,
                        "warn",
                        "ConfigManager",
                        "save_lock 曾因持锁 panic 中毒，已绕过继续；后续配置读/写可能读到中间态，请留意异常并考虑重启",
                    );
                }
                poisoned.into_inner()
            }
        }
    }

    pub fn get<T: serde::de::DeserializeOwned>(&self, key: &str) -> Option<T> {
        let value = {
            let _guard = self.lock_save();
            self.store.get(key)
        };
        value.and_then(|v| {
            serde_json::from_value(v)
                .map_err(|e| {
                    emit_log(
                        &self.app,
                        "error",
                        "ConfigManager",
                        &format!("deserialize failed for key '{}': {}", key, e),
                    );
                })
                .ok()
        })
    }

    /// Return the raw JSON value for a key without typed deserialization.
    /// Used by batch reads to avoid per-key deserialization overhead.
    pub fn get_raw(&self, key: &str) -> Value {
        let _guard = self.lock_save();
        self.store.get(key).unwrap_or(Value::Null)
    }

    pub fn set<T: Serialize>(&self, key: &str, value: T) -> Result<(), AppError> {
        let val = serde_json::to_value(value).map_err(|e| {
            emit_log(
                &self.app,
                "error",
                "ConfigManager",
                &format!("serialize failed for {key}: {e}"),
            );
            AppError::Serde(e)
        })?;
        self.set_raw(key, val)
    }

    pub fn set_raw(&self, key: &str, value: Value) -> Result<(), AppError> {
        self.commit(key, |store| {
            store.set(key.to_string(), value);
            Ok(())
        })
    }

    /// 单 key 读改写：闭包只操作传入的值，不可递归调用 ConfigManager。
    /// 与普通 setter 共用提交锁，避免并发合并覆盖其他条目。
    pub fn update<T, F>(&self, key: &str, update: F) -> Result<(), AppError>
    where
        T: Serialize + serde::de::DeserializeOwned + Default,
        F: FnOnce(T) -> Result<T, AppError>,
    {
        self.commit(key, |store| {
            let old = store
                .get(key)
                .map(serde_json::from_value)
                .transpose()?
                .unwrap_or_default();
            store.set(key.to_string(), serde_json::to_value(update(old)?)?);
            Ok(())
        })
    }

    /// 更新/保存/回滚同一同步锁（不跨 await）。失败恢复完整内存快照；
    /// get/get_raw 不可见未提交值。关闭 store 自动保存以免绕过提交边界。
    /// 事件仅在成功后、释放锁后发出，允许同步监听器重入读取。
    fn commit<F>(&self, key: &str, update: F) -> Result<(), AppError>
    where
        F: FnOnce(&tauri_plugin_store::Store<R>) -> Result<(), AppError>,
    {
        let guard = self.lock_save();
        let before = self.store.entries();
        let result =
            update(&self.store).and_then(|()| self.save_atomic_locked().map_err(AppError::Config));
        if let Err(error) = result {
            self.store.clear();
            for (key, value) in before {
                self.store.set(key, value);
            }
            drop(guard);
            emit_log(
                &self.app,
                "error",
                "ConfigManager",
                &format!("config commit failed ({key}): {error}"),
            );
            return Err(error);
        }
        drop(guard);
        if let Err(error) = self
            .app
            .emit(EVENT_CONFIG_CHANGED, serde_json::json!({ "key": key }))
        {
            // 已持久化，不得把通知失败误报为保存失败。
            emit_log(
                &self.app,
                "error",
                "ConfigManager",
                &format!("config notification failed: {error}"),
            );
        }
        Ok(())
    }

    /// Backup-then-save（非崩溃严格原子）；调用者必须持有 save_lock。
    fn save_atomic_locked(&self) -> Result<(), String> {
        // DEVIATION(R28): 本轮沿用 backup-then-save + 有限重试，非 tmp+rename。
        // Store 2.4.2 entries() 可用于内存回滚；磁盘崩溃原子性仍属既有局限。
        let bak = self.store_path.with_extension("json.bak");
        let mut backed_up = false;
        if self.store_path.exists() {
            // 备份仅为崩溃恢复保护（B3），其失败不应中止主保存：
            // a) 瞬时文件锁（杀软实时扫描/索引器）由重试抚平；
            // b) 重试仍失败 → 告警并继续 store.save()——主文件未被锁时保存照常成功，
            //    配置不因备份不可用而丢失（旧逻辑在此直接 return Err，写入全丢）。
            if let Err(e) = retry_transient(
                || std::fs::copy(&self.store_path, &bak),
                3,
                |e: &std::io::Error| is_transient_lock(e),
            ) {
                emit_log(
                    &self.app,
                    "warn",
                    "ConfigManager",
                    &format!("save_atomic backup skipped ({}), continuing with save", e),
                );
            } else {
                backed_up = true;
            }
        }
        // 主保存同样可能撞上外部瞬时锁（fs::write 直接截断主文件），失败即缓存与
        // 磁盘不一致 → 同样给瞬时锁重试。
        match retry_transient(|| self.store.save(), 3, is_transient_store_error) {
            Ok(()) => {
                let _ = std::fs::remove_file(&bak);
                Ok(())
            }
            Err(e) => {
                if backed_up {
                    if let Err(restore) = retry_transient(
                        || std::fs::copy(&bak, &self.store_path),
                        3,
                        is_transient_lock,
                    ) {
                        emit_log(
                            &self.app,
                            "error",
                            "ConfigManager",
                            &format!("config backup restore failed: {restore}"),
                        );
                    }
                }
                Err(format!("save_atomic: {}", e))
            }
        }
    }

    // --- Adapter paths ---

    pub fn get_adapter_path(&self, name: &str) -> Option<String> {
        self.get(&format!("adapter.{}.path", name))
    }

    pub fn set_adapter_path(&self, name: &str, path: &str) -> Result<(), AppError> {
        self.set_raw(
            &format!("adapter.{}.path", name),
            Value::String(path.to_string()),
        )
    }

    // --- Workspace ---

    pub fn get_workspace_path(&self) -> String {
        self.get::<String>("workspace.path").unwrap_or_default()
    }

    pub fn set_workspace_path(&self, path: &str) -> Result<(), AppError> {
        self.set_raw("workspace.path", Value::String(path.to_string()))
    }

    // --- SessionLoop（L1-L2）---
    // sessionLoop.enabled 开关已移除（2026-08-26，设置 UI 同步下线）：B4 收口后
    // SessionLoop 是唯一对话回路，goal/隐藏汇报门控随之撤销，此键不再被读取。

    /// Return the Tauri app resource_dir (production) or fall back to current dir (dev).
    pub fn app_path_resource_dir(&self) -> std::path::PathBuf {
        self.app
            .path()
            .resource_dir()
            .unwrap_or_else(|_| std::env::current_dir().unwrap_or_default())
    }

    // --- Provider ---

    pub fn get_providers(&self) -> Vec<ProviderConfig> {
        let mut providers: Vec<ProviderConfig> = self.get("providers.list").unwrap_or_default();
        for p in &mut providers {
            if p.api_key.is_empty() {
                match crate::keyring::KeychainManager::get_api_key(&p.id) {
                    Ok(Some(key)) => p.api_key = key,
                    Ok(None) => {
                        // No key in config or keychain — will fail downstream with clear error
                    }
                    Err(e) => emit_log(
                        &self.app,
                        "error",
                        "ConfigManager",
                        &format!("keychain read failed for '{}': {}", p.id, e),
                    ),
                }
            } else {
                // B4 (R2.4.1): 历史明文 api_key 迁移 —— 消除 DEVIATION 明文使用路径。
                // 写入 DPAPI secrets 文件（持久化、机器绑定）+ 清除 config 明文，
                // 随后按 keyring/DPAPI 读回。迁移失败保留现状并 warn（下次再试，不丢数据）。
                let migrated = self.migrate_legacy_plaintext_key(&p.id, &p.api_key);
                match crate::keyring::KeychainManager::get_api_key(&p.id) {
                    Ok(Some(key)) => p.api_key = key,
                    Ok(None) => {
                        if migrated {
                            // 迁移成功但读回为空（极不可能：DPAPI 文件写入成功而读回失败）——
                            // 视为无 key，下次再走迁移。
                            p.api_key = String::new();
                        }
                        // 迁移失败 → 保留 config 明文本次会话继续可用（不丢数据）
                    }
                    Err(e) => emit_log(
                        &self.app,
                        "error",
                        "ConfigManager",
                        &format!("keychain read failed for '{}': {}", p.id, e),
                    ),
                }
            }
        }
        providers
    }

    /// B4 (R2.4.1)：把 config 里的历史明文 api_key 迁移到 DPAPI secrets 文件。
    /// 返回是否迁移成功。成功 → 清除 config 明文；失败 → 保留明文待下次重试。
    ///
    /// L6-4: 迁移前先查 keyring——keyring 已有更新 key 时（用户换 key 后旧明文残留），
    /// 只清除 config 明文，不再写 DPAPI 文件（否则同 key 双处且文件是旧值，
    /// 破坏 B4 同 key 单处不变式）。
    fn migrate_legacy_plaintext_key(&self, provider_id: &str, plaintext: &str) -> bool {
        if let Ok(Some(_)) = crate::keyring::KeychainManager::get_api_key(provider_id) {
            // keyring 是更新的真相来源：旧明文作废，仅清 config 明文。
            if self.clear_provider_api_key_plaintext(provider_id).is_err() {
                return false;
            }
            emit_log(
                &self.app,
                "info",
                "ConfigManager",
                &format!(
                    "api_key for '{}' 已从 config 明文清除（keyring 已有新 key，跳过 DPAPI 迁移）",
                    provider_id
                ),
            );
            return true;
        }
        match crate::keyring::KeychainManager::write_dpapi_secret(provider_id, plaintext) {
            Ok(()) => {
                if self.clear_provider_api_key_plaintext(provider_id).is_err() {
                    return false;
                }
                emit_log(
                    &self.app,
                    "info",
                    "ConfigManager",
                    &format!(
                        "api_key for '{}' 已从 config 明文迁移到 DPAPI secrets（R2.4.1）",
                        provider_id
                    ),
                );
                true
            }
            Err(e) => {
                // 不丢数据：保留 config 明文，下次 get_providers 再试。
                emit_log(
                    &self.app,
                    "warn",
                    "ConfigManager",
                    &format!(
                        "明文 api_key 迁移到 DPAPI secrets 失败，保留 config 明文待下次重试: {}",
                        e
                    ),
                );
                false
            }
        }
    }

    /// 清除单个 provider 在 config 中的明文 api_key（迁移成功后的收尾）。
    fn clear_provider_api_key_plaintext(&self, provider_id: &str) -> Result<(), AppError> {
        self.update("providers.list", |mut providers: Vec<ProviderConfig>| {
            for p in &mut providers {
                if p.id == provider_id {
                    p.api_key.clear();
                }
            }
            Ok(providers)
        })
    }

    pub fn get_provider_by_id(&self, id: &str) -> Option<ProviderConfig> {
        self.get_providers().into_iter().find(|p| p.id == id)
    }

    pub fn set_providers(&self, mut providers: Vec<ProviderConfig>) -> Result<(), AppError> {
        // B8: 丢弃前端 key；永远不把 get_providers 的钥匙串回填值写回 JSON。
        for p in &mut providers {
            p.api_key.clear();
        }
        let mut removed_ids = Vec::new();
        self.commit("providers.list", |store| {
            let old: Vec<ProviderConfig> = store
                .get("providers.list")
                .map(serde_json::from_value)
                .transpose()?
                .unwrap_or_default();
            // 历史明文先转安全存储；迁移失败则拒绝覆盖，避免丢唯一凭据。
            for p in &old {
                if !p.api_key.is_empty()
                    && crate::keyring::KeychainManager::get_api_key(&p.id)?.is_none()
                {
                    crate::keyring::KeychainManager::write_dpapi_secret(&p.id, &p.api_key)?;
                }
            }
            removed_ids = old
                .iter()
                .filter(|old| !providers.iter().any(|new| new.id == old.id))
                .map(|old| old.id.clone())
                .collect();
            store.set("providers.list", serde_json::to_value(&providers)?);
            Ok(())
        })?;
        // JSON 已提交。重新持锁并核对当前列表，避免重加同 id 后误删凭据。
        // 清理失败仅记日志：不能把已提交的配置谎报为已回滚，无跨存储事务。
        let _guard = self.lock_save();
        let current: Vec<ProviderConfig> = self
            .store
            .get("providers.list")
            .and_then(|value| serde_json::from_value(value).ok())
            .unwrap_or_default();
        for id in removed_ids {
            if !current.iter().any(|provider| provider.id == id) {
                let _ = crate::keyring::log_revocation(
                    &self.app,
                    &id,
                    "ConfigManager",
                    crate::keyring::KeychainManager::delete_api_key(&id),
                );
            }
        }
        Ok(())
    }

    /// 独立保存单个 provider 的 API key（B8 回归修复：set_providers 已忽略前端 apiKey，
    /// 前端无法再经该路径写入 key）。只写 keychain + 读回校验；失败返回错误、**不落明文
    /// config**。B4 (R2.4.1)：KeychainManager 内部已做 keyring 为主 + DPAPI secrets 文件
    /// 兜底（keyring 不可用时），本方法签名与逻辑不变。空 api_key = 删除该 key。
    pub fn set_provider_api_key(&self, provider_id: &str, api_key: &str) -> Result<(), AppError> {
        let _guard = self.lock_save();
        if api_key.is_empty() {
            // 三值经 log_revocation：只有"确认还读得到"才向上抛，"问不到"= 成功 + warn
            return crate::keyring::log_revocation(
                &self.app,
                provider_id,
                "ConfigManager",
                crate::keyring::KeychainManager::delete_api_key(provider_id),
            );
        }
        crate::keyring::KeychainManager::set_api_key(provider_id, api_key)?;
        // R3.2.1 旧逻辑：Windows CredWrite 可能假成功但读不回 —— 立即读回校验。
        match crate::keyring::KeychainManager::get_api_key(provider_id) {
            Ok(Some(readback)) if readback == api_key => {
                emit_log(
                    &self.app,
                    "info",
                    "ConfigManager",
                    &format!(
                        "api_key for '{}' stored in keychain (verified)",
                        provider_id
                    ),
                );
                Ok(())
            }
            // 两臂同构（写入没成功 ⇒ 撤销刚写进去的）⇒ 合成一臂，补偿删除失败只留痕一份（留痕不能省）。
            other => {
                if let Some((lv, de)) = crate::keyring::revocation_problem(
                    provider_id,
                    &crate::keyring::KeychainManager::delete_api_key(provider_id),
                ) {
                    emit_log(
                        &self.app,
                        lv,
                        "ConfigManager",
                        &format!("写入未成功后的补偿删除未证实/失败，旧凭据可能残留: {de}"),
                    );
                }
                Err(AppError::Config(match other {
                    Ok(_) => {
                        format!("keychain 写入校验失败（读回不一致），凭据未保存: {provider_id}")
                    }
                    Err(e) => format!("keychain 写入后无法读回（keyring 可能不可用）: {e}"),
                }))
            }
        }
    }

    pub fn get_provider_info_list(&self) -> Vec<ProviderInfo> {
        self.get_providers()
            .into_iter()
            .map(|p| ProviderInfo {
                id: p.id,
                name: p.name,
                provider: p.provider,
                base_url: p.base_url,
                model_name: p.model_name,
                api_key_exists: !p.api_key.is_empty(),
                temperature: p.temperature,
                thinking_level: p.thinking_level,
                max_tokens: p.max_tokens,
            })
            .collect()
    }

    pub fn get_active_provider_id(&self) -> Option<String> {
        self.get("providers.activeId")
    }

    pub fn set_active_provider_id(&self, id: &str) -> Result<(), AppError> {
        self.set_raw("providers.activeId", Value::String(id.to_string()))
    }

    // --- TTS ---

    pub fn get_tts_info_list(&self) -> Vec<Value> {
        let list: Vec<Value> = self.get("tts.list").unwrap_or_default();
        list.into_iter()
            .map(|mut entry| {
                if let Some(obj) = entry.as_object_mut() {
                    obj.remove("apiKey");
                }
                entry
            })
            .collect()
    }

    // --- MCP ---

    pub fn clear_all(&self) -> Result<(), AppError> {
        self.commit("*", |store| {
            store.clear();
            Ok(())
        })
    }

    pub fn get_mcp_configs(&self) -> Vec<McpConfig> {
        self.get("mcp.configs").unwrap_or_default()
    }

    pub fn set_mcp_configs(&self, configs: Vec<McpConfig>) -> Result<(), AppError> {
        self.set("mcp.configs", configs)
    }
}

// 敏感键前缀 / MCP env 掩码、MCP 枚举缓存分别在 config/sensitive.rs、config/mcp_cache.rs（2026-11-26 拆出）
mod mcp_cache;
mod sensitive;
pub use mcp_cache::McpToolCache;
pub use sensitive::{mask_env_value, mask_mcp_envs, MASK_PREFIX, SENSITIVE_KEY_PREFIXES};

// --- Tauri commands（已删除 2026-08-03：config action=get/config action=set/config_get_providers/
// config_set_providers/motion_alias_set 均未注册进 invoke_handler 且前端零调用，
// 前端统一走 rpc_handler；详见 docs/AUDIT_20260802.md）---

#[cfg(test)]
mod tests;
