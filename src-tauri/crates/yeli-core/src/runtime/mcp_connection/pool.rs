// src-tauri/crates/yeli-core/src/runtime/mcp_connection/pool.rs
// 所属层级：L3 Agent 核心层
// 职责：MCP 持久连接池（自 mcp_connection.rs 拆出）——按 server name 保活子进程 +
//       已完成 initialize 握手的连接，并带**空闲回收**：最后一次请求结束后闲置超过
//       idle_timeout 的连接由后台 janitor 定期清出池并 kill。
// 对应规则：限制.md #15（tokio 锁不跨 await 持有要留心死锁）
//
// 为什么需要空闲回收：持久连接把子进程保活到「崩溃/超时/关机」，但夜璃闲置（挂着
// 不聊、过夜）时没有调用，cua 这类 server 的子进程会一直占着内存/句柄/系统权限。
// 10 分钟无调用后回收，下一次调用按需重建；有状态会话只在连续操作里有意义。
//
// 锁序：`conns` 锁只在查找/判活/必要时 spawn+握手、以及清扫收集时持有。判断
// "是否有人正在用" 靠两层：Arc 强引用数（调用方持有连接期间必然 >1）+ 最近使用
// 时刻。kill 一律在释放 `conns` 锁之后做。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use tauri::Manager;
use tokio::time::Duration as TokioDuration;

use super::conn::McpConnection;
use crate::config::McpConfig;
use crate::emit_log;

/// 配置指纹：决定"是否要换一条新连接"。**不**直接 `serde_json::to_string(config)`——
/// `env: HashMap` 的序列化键序不保证稳定，会把"配置没变"误判成"配置变了"，
/// 造成连接池反复无意义重连。
fn config_fingerprint(c: &McpConfig) -> String {
    let mut env_pairs: Vec<(&str, &str)> = c
        .env
        .as_ref()
        .map(|m| m.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect())
        .unwrap_or_default();
    env_pairs.sort_unstable();
    format!(
        "{}\u{1}{}\u{1}{:?}",
        c.command,
        c.args.join("\u{1}"),
        env_pairs
    )
}

/// 闲置多久后回收。cua 等 server 的会话状态只对连续操作有意义；10 分钟没有任何
/// 调用还留着子进程，只会白占资源，下一次调用重建即可。
const DEFAULT_IDLE_TIMEOUT: TokioDuration = TokioDuration::from_secs(600);
/// janitor 扫描周期（不影响回收精度，只决定最晚多久发现空闲连接）。
const SWEEP_INTERVAL: TokioDuration = TokioDuration::from_secs(60);

/// 按 server name 保活的 MCP 连接池。Tauri managed state（非泛型，对齐
/// `config::McpToolCache` 的注册方式）。
pub struct McpConnectionPool {
    conns: tokio::sync::Mutex<HashMap<String, Arc<McpConnection>>>,
    shutting_down: AtomicBool,
    idle_timeout: TokioDuration,
    sweep_interval: TokioDuration,
    janitor_started: AtomicBool,
}

impl Default for McpConnectionPool {
    fn default() -> Self {
        Self::new()
    }
}

impl McpConnectionPool {
    pub fn new() -> Self {
        Self::with_timeouts(DEFAULT_IDLE_TIMEOUT, SWEEP_INTERVAL)
    }

    fn with_timeouts(idle_timeout: TokioDuration, sweep_interval: TokioDuration) -> Self {
        Self {
            conns: tokio::sync::Mutex::new(HashMap::new()),
            shutting_down: AtomicBool::new(false),
            idle_timeout,
            sweep_interval,
            janitor_started: AtomicBool::new(false),
        }
    }

    /// 测试专用：压缩空闲阈值与扫描周期，避免单测真等 10 分钟。
    #[cfg(test)]
    pub(super) fn with_idle_timeout(idle_timeout: TokioDuration) -> Self {
        let sweep = std::cmp::max(idle_timeout / 4, TokioDuration::from_millis(10));
        Self::with_timeouts(idle_timeout, sweep)
    }

    /// 取或建连接：命中且指纹未变且进程仍存活 → 复用；否则（未命中/配置漂移/已死）
    /// kill 旧的（如果有）→ spawn 新的 → 存回。
    pub(super) async fn get_or_spawn<R: tauri::Runtime>(
        &self,
        app: &tauri::AppHandle<R>,
        config: &McpConfig,
        workspace_path: &str,
    ) -> Result<Arc<McpConnection>, String> {
        if self.shutting_down.load(Ordering::SeqCst) {
            return Err("MCP 连接池已关闭".into());
        }
        self.ensure_janitor(app);
        let fp = config_fingerprint(config);
        let mut map = self.conns.lock().await;
        if let Some(existing) = map.get(&config.name) {
            if existing.fingerprint == fp && existing.is_alive().await {
                return Ok(existing.clone());
            }
            if let Some(old) = map.remove(&config.name) {
                old.kill().await;
            }
        }
        let conn = Arc::new(McpConnection::spawn(app, config, workspace_path, fp).await?);
        map.insert(config.name.clone(), conn.clone());
        Ok(conn)
    }

    /// 调用失败后驱逐该连接——半读/错位的响应不能留着污染下一次调用。
    pub(super) async fn evict(&self, name: &str) {
        let mut map = self.conns.lock().await;
        if let Some(old) = map.remove(name) {
            old.kill().await;
        }
    }

    /// 关机路径：拒绝新连接 + kill 池内全部子进程。只经各自的 `child` 锁，
    /// 不等任何正在进行的 `tools/call`（可能卡到 30s）——3s 关机预算扛不住等它。
    pub async fn shutdown_all(&self) {
        self.shutting_down.store(true, Ordering::SeqCst);
        let drained: Vec<Arc<McpConnection>> = {
            let mut map = self.conns.lock().await;
            map.drain().map(|(_, v)| v).collect()
        };
        for conn in drained {
            conn.kill().await;
        }
    }

    /// 全局只启一个 janitor；池销毁/关机后自行退出。
    fn ensure_janitor<R: tauri::Runtime>(&self, app: &tauri::AppHandle<R>) {
        if self.janitor_started.swap(true, Ordering::SeqCst) {
            return;
        }
        let app = app.clone();
        let sweep_interval = self.sweep_interval;
        tauri::async_runtime::spawn(async move {
            loop {
                tokio::time::sleep(sweep_interval).await;
                let Some(pool) = app.try_state::<McpConnectionPool>() else {
                    break;
                };
                if pool.shutting_down.load(Ordering::SeqCst) {
                    break;
                }
                pool.sweep_idle(&app).await;
            }
        });
    }

    /// 回收闲置连接：强引用数 == 1（池里这一份之外没人持有）且空闲达标才清。
    /// 先收集再移除，kill 留在锁外——不能让 `conns` 锁等子进程退出。
    async fn sweep_idle<R: tauri::Runtime>(&self, app: &tauri::AppHandle<R>) {
        let mut reclaimed: Vec<(String, Arc<McpConnection>, u64)> = Vec::new();
        {
            let mut map = self.conns.lock().await;
            let stale: Vec<(String, u64)> = map
                .iter()
                .filter(|(_, conn)| {
                    Arc::strong_count(conn) == 1 && conn.idle_for() >= self.idle_timeout
                })
                .map(|(name, conn)| (name.clone(), conn.idle_for().as_secs()))
                .collect();
            for (name, idle_secs) in stale {
                if let Some(conn) = map.remove(&name) {
                    reclaimed.push((name, conn, idle_secs));
                }
            }
        }
        for (name, conn, idle_secs) in reclaimed {
            emit_log(
                app,
                "info",
                "MCP",
                &format!(
                    "MCP [{}] 已空闲 {}s，回收连接（下次调用按需重建）",
                    name, idle_secs
                ),
            );
            conn.kill().await;
        }
    }

    #[cfg(test)]
    pub(super) async fn connection_count(&self) -> usize {
        self.conns.lock().await.len()
    }
}
