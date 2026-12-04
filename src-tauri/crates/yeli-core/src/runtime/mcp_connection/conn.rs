// src-tauri/crates/yeli-core/src/runtime/mcp_connection/conn.rs
// 所属层级：L3 Agent 核心层
// 职责：单条 MCP 连接（自 mcp_connection.rs 拆出）——spawn 子进程、完成 initialize
//       握手、写请求并等 reader 按 id 投递的响应。
// 对应规则：限制.md #15（tokio 锁不跨 await 持有要留心死锁）
//
// 锁分工：`child` 只给 kill/is_alive；`stdin` 只圈住单次写；`pending` 是 std 锁，
// 只在插入/摘除 waiter 时短暂持有，绝不跨 await；`call` 串行化请求，保证有状态
// server（cua）看到的工具调用顺序与旧实现一致。stdout 不在这里——由 `reader`
// 的常驻任务独占（见 reader.rs 头注释）。

use std::collections::HashMap;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::Arc;

use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;
use tokio::process::{Child, ChildStdin, Command as AsyncCommand};
use tokio::sync::oneshot;
use tokio::time::Duration as TokioDuration;

use super::{reader, stderr};
use crate::config::{validate_mcp_command, McpConfig};
use crate::emit_log;

pub(super) type PendingMap = std::sync::Mutex<HashMap<i64, oneshot::Sender<(Value, String)>>>;
pub(super) type StdinHandle = Arc<tokio::sync::Mutex<ChildStdin>>;

/// 一条保活的 MCP server 连接：一个子进程 + 已完成 initialize 握手的 stdio 管道。
pub(super) struct McpConnection {
    /// 与请求路径分离——`shutdown_all` 靠这把锁独立 kill。
    child: tokio::sync::Mutex<Option<Child>>,
    stdin: StdinHandle,
    /// 请求 id → 等待该响应的 oneshot。reader 是唯一写入方（响应）与移除方（投递）；
    /// 请求超时/取消时由 `PendingGuard` 摘除。
    pending: Arc<PendingMap>,
    /// 请求串行化：有状态 server（cua）依赖工具调用的先后顺序。
    call: tokio::sync::Mutex<()>,
    /// stdout 已 EOF / 解析失败 / 连接被 kill——新请求直接失败，不再写一条注定
    /// 无人回应的消息。
    closed: Arc<AtomicBool>,
    pub(super) fingerprint: String,
    next_id: AtomicI64,
    /// 最近一次请求结束时刻——`pool::McpConnectionPool` 的空闲 janitor 据此回收。
    last_used: std::sync::Mutex<std::time::Instant>,
    stderr_tail: Arc<stderr::StderrTail>,
}

impl McpConnection {
    /// spawn 子进程 + 完成 initialize → notifications/initialized 握手。
    /// 握手失败（写入失败 / 响应超时 / 连接关闭）→ 杀掉刚起的子进程并返回 Err
    /// （等价于旧代码"这个 config 握手不过，continue 试下一个"的语义）。
    pub(super) async fn spawn<R: tauri::Runtime>(
        app: &tauri::AppHandle<R>,
        config: &McpConfig,
        workspace_path: &str,
        fingerprint: String,
    ) -> Result<Self, String> {
        validate_mcp_command(&config.command)?;

        let mut cmd = AsyncCommand::new(&config.command);
        cmd.args(&config.args);
        if !workspace_path.is_empty() {
            cmd.current_dir(workspace_path);
        }
        if let Some(env) = &config.env {
            cmd.envs(env);
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("无法启动插件进程: {}", e))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| format!("插件 [{}] 无 stdin", config.name))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| format!("插件 [{}] 无 stdout", config.name))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| format!("插件 [{}] 无 stderr", config.name))?;

        let stdin: StdinHandle = Arc::new(tokio::sync::Mutex::new(stdin));
        let pending: Arc<PendingMap> = Arc::new(std::sync::Mutex::new(HashMap::new()));
        let closed = Arc::new(AtomicBool::new(false));
        // reader 必须在握手前启动：initialize 的响应也经它按 id 投递。
        reader::spawn(
            stdout,
            stdin.clone(),
            pending.clone(),
            closed.clone(),
            app.clone(),
            config.name.clone(),
        );

        let conn = Self {
            child: tokio::sync::Mutex::new(Some(child)),
            stdin,
            pending,
            call: tokio::sync::Mutex::new(()),
            closed,
            fingerprint,
            next_id: AtomicI64::new(1),
            last_used: std::sync::Mutex::new(std::time::Instant::now()),
            stderr_tail: stderr::spawn_drain(stderr, config.name.clone()),
        };

        let init_params = json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "夜璃", "version": "1.0"}
        });
        match conn
            .request_raw("initialize", init_params, 10, &config.name)
            .await
        {
            Ok((parsed, _raw)) => {
                if parsed.get("result").is_none() {
                    emit_log(
                        app,
                        "warning",
                        "MCP",
                        &format!(
                            "MCP [{}] initialize 响应异常（继续尝试 tools/list）",
                            config.name
                        ),
                    );
                }
            }
            Err(e) => {
                conn.kill().await;
                return Err(e);
            }
        }

        if let Err(e) = conn
            .notify(&format!(
                "{}",
                json!({"jsonrpc": "2.0", "method": "notifications/initialized"})
            ))
            .await
        {
            conn.kill().await;
            return Err(format!(
                "插件 [{}] 写入 initialized 失败: {}",
                config.name, e
            ));
        }

        Ok(conn)
    }

    /// 发一条不要响应的通知（如 `notifications/initialized`）。
    async fn notify(&self, line: &str) -> Result<(), String> {
        self.write_line(line).await
    }

    /// 写一行到 stdin。`stdin` 锁只覆盖一次写入，不跨请求等待。
    async fn write_line(&self, line: &str) -> Result<(), String> {
        let mut stdin = self.stdin.lock().await;
        stdin
            .write_all(format!("{}\n", line).as_bytes())
            .await
            .map_err(|e| e.to_string())
    }

    /// 发一条请求并等待匹配 id 的响应（`params` 为 `Value::Null` 时省略 `params`
    /// 字段——对齐原 `tools/list` 请求不带 `params` 的 wire 形态）。
    ///
    /// 响应由 `reader` 常驻读取并按 id 投递；这里只负责写入与等待。任何环节失败
    /// （写失败 / 超时 / 连接已关闭）都返回 Err——调用方必须把这条连接整条驱逐。
    /// 超时/取消时 `PendingGuard` 会摘除 waiter，迟到的响应按 id 找不到接收者，
    /// 被 reader 直接丢弃，不会污染下一次调用。
    pub(super) async fn request_raw(
        &self,
        method: &str,
        params: Value,
        timeout_secs: u64,
        server_name: &str,
    ) -> Result<(Value, String), String> {
        // 进入即算使用，Drop 再刷新一次——成功/失败/提前返回都不会被 janitor
        // 当成"闲置"（回收判定另有 Arc 强引用数兜底）。
        let _use = UseGuard(self);
        self.touch();
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let mut req = json!({"jsonrpc": "2.0", "id": id, "method": method});
        if !params.is_null() {
            req["params"] = params;
        }

        let _serialized = self.call.lock().await;
        let (tx, rx) = oneshot::channel();
        // 与 reader 收尾的「持锁置 closed 再清空」配对：插入前在同一把锁下
        // 检查 closed，避免请求插进即将被清空的表里永远等不到响应。
        let already_closed = {
            let mut waiting = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            if self.closed.load(Ordering::SeqCst) {
                true
            } else {
                waiting.insert(id, tx);
                false
            }
        };
        if already_closed {
            return Err(self
                .with_stderr(format!("插件 [{}] 连接已关闭", server_name))
                .await);
        }
        let _pending = PendingGuard {
            pending: &self.pending,
            id,
        };

        if let Err(e) = self.write_line(&req.to_string()).await {
            return Err(self
                .with_stderr(format!(
                    "插件 [{}] 写入 {} 失败: {}",
                    server_name, method, e
                ))
                .await);
        }

        match tokio::time::timeout(TokioDuration::from_secs(timeout_secs), rx).await {
            Ok(Ok((parsed, line))) => Ok((parsed, line)),
            Ok(Err(_)) => Err(self
                .with_stderr(format!("插件 [{}] 连接已关闭", server_name))
                .await),
            Err(_) => Err(self
                .with_stderr(format!(
                    "插件 [{}] {} 响应超时 ({}s)",
                    server_name, method, timeout_secs
                ))
                .await),
        }
    }

    /// 失败消息统一附上 stderr 尾巴（后台排空任务保留的最近几行）。
    async fn with_stderr(&self, msg: String) -> String {
        let tail = self.stderr_tail.excerpt_settled().await;
        if tail.is_empty() {
            msg
        } else {
            format!("{}; stderr: {}", msg, tail)
        }
    }

    /// 刷新最近使用时刻。std 锁只在读/写一个 `Instant` 时短暂持有，不跨 await。
    fn touch(&self) {
        if let Ok(mut t) = self.last_used.lock() {
            *t = std::time::Instant::now();
        }
    }

    /// 距最近一次请求结束的空闲时长（锁中毒时按 0 计，宁可晚回收也不误杀）。
    pub(super) fn idle_for(&self) -> TokioDuration {
        self.last_used
            .lock()
            .map(|t| t.elapsed())
            .unwrap_or_default()
    }

    /// 连接是否仍能用：stdout 未断且子进程还活着（`try_wait` 非阻塞判活）。
    pub(super) async fn is_alive(&self) -> bool {
        if self.closed.load(Ordering::SeqCst) {
            return false;
        }
        let mut guard = self.child.lock().await;
        matches!(guard.as_mut().map(|c| c.try_wait()), Some(Ok(None)))
    }

    /// kill 子进程——走独立的 `child` 锁，不触碰请求路径（`shutdown_all` 依赖这点
    /// 在有调用卡在 30s tools/call 里时也能立刻 kill）。
    pub(super) async fn kill(&self) {
        self.closed.store(true, Ordering::SeqCst);
        if let Some(mut c) = self.child.lock().await.take() {
            let _ = c.kill().await;
        }
    }
}

/// 请求结束（成功/超时/取消/写失败）时摘除 waiter：迟到的响应找不到接收者，
/// reader 直接丢弃。
struct PendingGuard<'a> {
    pending: &'a PendingMap,
    id: i64,
}
impl Drop for PendingGuard<'_> {
    fn drop(&mut self) {
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.id);
    }
}

/// 兜底：连接被丢弃而没人调用 `kill`（如 spawn 后提前返回）时也要收走子进程。
/// reader 持有 stdin 的 Arc，子进程不会因管道关闭自行退出，必须显式 kill。
impl Drop for McpConnection {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::SeqCst);
        if let Ok(mut guard) = self.child.try_lock() {
            if let Some(mut child) = guard.take() {
                let _ = child.start_kill();
            }
        }
    }
}

/// 请求期间的空闲计时守卫：进入时由调用方 `touch`，Drop 时再刷新一次。
struct UseGuard<'a>(&'a McpConnection);
impl Drop for UseGuard<'_> {
    fn drop(&mut self) {
        self.0.touch();
    }
}
