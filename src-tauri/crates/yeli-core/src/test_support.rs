//! 测试支撑 — mock app 数据目录隔离（2026-08-28）。
//!
//! 根因：`tauri::test::mock_context` 的 identifier 为空字符串 → `app_data_dir`
//! 解析为用户 Roaming 根目录本身，全部 mock 测试的 `yeli_rust.json` /
//! `data\yeli.db` 直接写入 `C:\Users\<u>\AppData\Roaming\`：
//! - 跨进程/跨测试二进制互相踩踏（Windows os error 32/5、「脏数据串场」型 flaky
//!   的根源——TEST_STORE_LOCK 只在单进程内串行化，管不到并行 cargo/IDE 进程）；
//! - 污染真实用户 profile（Roaming 根下的 yeli_rust.json / data\yeli.db 即测试垃圾）。
//!
//! 方案：每个 mock app 持唯一 identifier（`Roaming\yeli-test-<uuid>` 独占目录，
//! feature_verify.rs / real_machine_verify.rs 既有模式的推广）；`isolated_mock_context`
//! 顺手清扫超龄残留（best-effort，目录被在跑测试占用时静默跳过）。
//!
//! 可见性：本 crate 单测（cfg(test)）与 app 壳测试（test-helpers feature）。

use std::path::PathBuf;
use tauri::test::MockRuntime;

/// 唯一 identifier 前缀（清扫时识别本机制产生的目录）。
const DIR_PREFIX: &str = "yeli-test-";
/// 残留目录年龄阈值：超过视为陈旧可清（并行在跑的测试远小于该时长）。
const SWEEP_AGE: std::time::Duration = std::time::Duration::from_secs(3600);

/// 唯一 identifier 的 mock context（每个 mock app 独占一个 app_data 目录）。
/// 直接替换 `tauri::test::mock_context(tauri::test::noop_assets())` 调用点。
/// store/DB 落盘路径由调用方现有逻辑自建父目录（save_atomic / open_*_db 均有
/// create_dir_all），无需额外准备。
pub fn isolated_mock_context() -> tauri::Context<MockRuntime> {
    sweep_stale_dirs();
    let mut ctx = tauri::test::mock_context(tauri::test::noop_assets());
    ctx.config_mut().identifier = format!("{DIR_PREFIX}{}", uuid::Uuid::new_v4().simple());
    ctx
}

/// 陈旧残留清扫（best-effort）：删除 Roaming 下超龄的 `yeli-test-*` 目录。
/// 失败静默（目录被占用/权限——并行测试正在使用，属预期）。
fn sweep_stale_dirs() {
    let Some(roaming) = roaming_root() else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(&roaming) else {
        return;
    };
    let now = std::time::SystemTime::now();
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if !name.starts_with(DIR_PREFIX) {
            continue;
        }
        let stale = entry
            .metadata()
            .and_then(|m| m.modified())
            .map(|t| now.duration_since(t).unwrap_or_default() > SWEEP_AGE)
            .unwrap_or(false);
        if stale {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// Roaming 根（Windows APPDATA；其他平台返回 None——清扫仅为测试垃圾回收）。
fn roaming_root() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(PathBuf::from)
}

// 捕获窗口要**串行**：`tracing` 的 interest 是**按 callsite 全局缓存**的，而"当前线程装的是哪个订阅器"
// 只有 thread-local ⇒ 两个用例同时换订阅器时，其中一方会把 `Interest::never` 缓存下去，它的
// `captured_tracing` 就**捕到空串**（实测 10/200 ≈ 1/20，红在 `error.rs` 那两条上 ⇒ 账本 §7.221）。
#[cfg(test)]
static CAPTURE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 把一段代码产生的 tracing 日志接住返回（文件/stderr 那一层的**可观察终态**）。
///
/// 为什么需要它：只断"收口函数算出了那句带原因的文案"挡不住"算好了但没往日志层写"——
/// 第一百四十九批 #48 那一格的实际缺陷正是"原因压根没人写"，所以守卫必须看**日志通道收到了什么**。
/// 订阅器走 thread-local 的 `with_default` ⇒ 不**直接**抢全局分发器；但光靠 thread-local 不够
/// （interest 是按 callsite 全局缓存的），所以进来先拿 `CAPTURE_LOCK` 把捕获窗口串行化。
/// 与 app 壳 `src-tauri/src/ipc_error_log.rs` 里那份同名助手同构；那份在 `cfg(test)` 之外不可见，
/// 所以本 crate 自己也要有一份（`tracing-subscriber` 只进 dev-dependencies）。
#[cfg(test)]
pub fn captured_tracing(run: impl FnOnce()) -> String {
    use std::sync::{Arc, Mutex};
    // `into_inner()` 吃下中毒：某条用例 panic 过，不该让后续所有捕获一起坏掉。
    let _guard = CAPTURE_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    #[derive(Clone)]
    struct Sink(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Sink {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let shared = Arc::new(Mutex::new(Vec::new()));
    let for_writer = shared.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || Sink(for_writer.clone()))
        .finish();
    tracing::subscriber::with_default(subscriber, run);
    let bytes = shared.lock().unwrap().clone();
    String::from_utf8(bytes).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 隔离 context 的 identifier 唯一且带前缀（app_data_dir ≠ Roaming 根）。
    #[test]
    fn isolated_context_has_unique_prefixed_identifier() {
        use tauri::Manager;
        let ctx_a = isolated_mock_context();
        let ctx_b = isolated_mock_context();
        let id_a = ctx_a.config().identifier.clone();
        let id_b = ctx_b.config().identifier.clone();
        assert!(id_a.starts_with(DIR_PREFIX), "id_a={id_a}");
        assert_ne!(id_a, id_b, "两个 mock app 的 identifier 必须不同");

        // app_data_dir 解析到 Roaming\<identifier>（不再是 Roaming 根本身）
        let app = tauri::test::mock_builder()
            .build(ctx_a)
            .expect("mock app build failed");
        let dir = app.handle().path().app_data_dir().expect("app_data_dir");
        let expected = roaming_root().expect("APPDATA").join(&id_a);
        assert_eq!(dir, expected);
    }
}
