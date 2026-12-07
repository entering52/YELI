//! rpc 测试：按领域拆分（自原 `rpc.rs` 内联 `mod tests` 迁出，测试体逐字未改）。

use tauri::Manager;

mod chat;
mod chat_history;
mod config;
mod files;
mod im;
mod media;
mod provider;
mod routing;
mod task_store;
mod wire;

/// 递归读出 `src/rpc/` 下全部 `.rs`（含本目录），按路径排序后拼接。
///
/// 给 `drift_guard` 用：它守护的是「rpc 里不得出现裸字面量 / 必须走 `app.path().app_data_dir()`」，
/// 拆分前读的是整个 `rpc.rs`（含内联测试）；拆成目录后必须读**全部**文件，否则新增的领域文件会逃过守护。
pub(crate) fn read_all_rpc_sources() -> String {
    use std::path::{Path, PathBuf};
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let entries = std::fs::read_dir(dir)
            .unwrap_or_else(|e| panic!("无法读取目录 {}——漂移守护需要它：{e}", dir.display()));
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                out.push(p);
            }
        }
    }
    let mut files = Vec::new();
    walk(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src/rpc"),
        &mut files,
    );
    files.sort();
    assert!(
        files.len() >= 8,
        "src/rpc/ 下只找到 {} 个 .rs ⇒ 目录被挪走或拆分结构变了，守护会读空",
        files.len()
    );
    files
        .iter()
        .map(|p| {
            std::fs::read_to_string(p)
                .unwrap_or_else(|e| panic!("无法读取 {}——漂移守护需要它：{e}", p.display()))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// 本 crate 测试专用 store 串行锁（镜像 yeli-core config::TEST_STORE_LOCK 语义：
/// mock runtime 的 app_data_dir 在并行测试间共享，Windows 下并发写同一
/// yeli_rust.json 会 os error 32。两 crate 测试进程独立，各自持锁即可）。
static TEST_STORE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// TEST_STORE_LOCK guard 包装：guard 需持有至测试结束（跨 await 正是串行化的
/// 目的），裸 MutexGuard 会触发 clippy::await_holding_lock 误报——newtype 隔离。
struct StoreGuard(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

fn store_guard() -> StoreGuard {
    StoreGuard(TEST_STORE_LOCK.lock().expect("store lock poisoned"))
}

// ---------- rpc_handler_impl 分发（R4.2.3 / R2.4.2 敏感拦截 / MCP 写入校验）----------
fn mock_app() -> (
    tauri::App<tauri::test::MockRuntime>,
    tauri::AppHandle<tauri::test::MockRuntime>,
    StoreGuard,
) {
    let _store_lock = store_guard();
    // 隔离 app_data 目录：裸 mock_context 的 identifier 为空串 → app_data_dir()
    // 解析为 Roaming 根目录本身，`yeli_rust.json` / `attachments/` / `backgrounds/`
    // 会写进用户 profile（2026-09-23 修复，原为裸 mock_context）。
    let app = tauri::test::mock_builder()
        .plugin(tauri_plugin_store::Builder::new().build())
        .build(crate::test_support::isolated_mock_context())
        .expect("mock app build failed");
    let handle = app.handle().clone();
    handle.manage(
        crate::config::ConfigManager::from_app(&handle)
            .expect("ConfigManager::from_app under mock runtime"),
    );
    // 每个 mock app 独占 app_data 目录 → store 天然为空；此处清空仅作幂等兜底
    use tauri_plugin_store::StoreExt;
    let store = handle.store("yeli_rust.json").expect("open store");
    store.clear();
    store.save().expect("save cleared store");
    handle.manage(crate::config::McpToolCache::new());
    handle.manage(crate::ai_chat::types::DelegationWaiters::new());
    handle.manage(crate::ai_chat::types::ToolConfirmationWaiters::new());
    handle.manage(crate::ai_chat::types::SessionGrants::new());
    (app, handle, _store_lock)
}
