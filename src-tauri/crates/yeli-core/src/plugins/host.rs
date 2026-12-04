// L3 Agent 核心 — 插件后端进程宿主（PluginHost）
// 职责: 插件子进程生命周期（spawn/请求/关停）+ NDJSON JSON-RPC 收发 +
//       pending 请求表 + 进程退出失败传播。
// 设计参考: MCP stdio 客户端的握手/请求复用模型；输出收集参考 opencode pty 的
//           subscriber 模式（此处简化为 oneshot per request）。
// 规则: R2.7.1（异步锁）, R2.2.1（无 unwrap/expect）, R8.6.4

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{oneshot, Mutex};
use tokio::time::{timeout, Duration};

use super::manifest::BackendEntry;
use super::protocol::*;

/// 默认单请求超时（工具调用）
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// initialize 握手超时
pub const INITIALIZE_TIMEOUT: Duration = Duration::from_secs(15);
/// shutdown 通知后的退出宽限期
pub const SHUTDOWN_GRACE: Duration = Duration::from_secs(3);

/// 日志回调（plugin_id, line）——manager 注入以转发到 plugin://log 事件
pub type LogSink = Arc<dyn Fn(&str, &str) + Send + Sync>;

pub struct PluginHost {
    plugin_id: String,
    child: Mutex<Child>,
    stdin: Mutex<tokio::process::ChildStdin>,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<RpcResponse>>>>,
    next_id: AtomicU64,
    /// 进程已退出（reader EOF 置位；后续请求立即失败）
    exited: Arc<AtomicBool>,
}

impl PluginHost {
    /// 启动插件后端进程。cwd 默认插件根目录；环境 = 父进程 env + entry.env +
    /// YELI_PLUGIN_ID / YELI_PLUGIN_DIR（插件自我定位）。
    pub async fn spawn(
        plugin_id: &str,
        backend: &BackendEntry,
        plugin_dir: &Path,
        log_sink: Option<LogSink>,
    ) -> Result<Self, String> {
        let cwd = match &backend.cwd {
            Some(rel) => plugin_dir.join(rel),
            None => plugin_dir.to_path_buf(),
        };
        let cwd_str = cwd
            .to_str()
            .ok_or_else(|| "插件工作目录含非法字符".to_string())?
            .to_string();

        let mut cmd = Command::new(&backend.command);
        cmd.args(&backend.args)
            .current_dir(&cwd_str)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        for (k, v) in backend.env.iter() {
            cmd.env(k, v);
        }
        cmd.env("YELI_PLUGIN_ID", plugin_id);
        if let Some(dir_str) = plugin_dir.to_str() {
            cmd.env("YELI_PLUGIN_DIR", dir_str);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("插件进程启动失败（{}）: {}", backend.command, e))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "插件进程 stdin 不可用".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "插件进程 stdout 不可用".to_string())?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| "插件进程 stderr 不可用".to_string())?;

        let pending: Arc<Mutex<HashMap<u64, oneshot::Sender<RpcResponse>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let exited = Arc::new(AtomicBool::new(false));

        // stdout reader：NDJSON 行 → 按 id 分发到 pending
        {
            let pending = Arc::clone(&pending);
            let exited = Arc::clone(&exited);
            tokio::spawn(async move {
                let mut reader = BufReader::new(stdout);
                let mut line = String::new();
                loop {
                    line.clear();
                    match reader.read_line(&mut line).await {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            let trimmed = line.trim();
                            if trimmed.is_empty() {
                                continue;
                            }
                            let resp: RpcResponse = match serde_json::from_str(trimmed) {
                                Ok(r) => r,
                                Err(_) => continue, // 非 JSON 行（插件 stdout 调试输出）忽略
                            };
                            if let Some(id) = resp.id {
                                let mut guard = pending.lock().await;
                                if let Some(tx) = guard.remove(&id) {
                                    let _ = tx.send(resp);
                                }
                            }
                        }
                    }
                }
                // EOF：进程退出，fail 所有 pending
                exited.store(true, Ordering::SeqCst);
                let mut guard = pending.lock().await;
                for (_, tx) in guard.drain() {
                    let _ = tx.send(RpcResponse {
                        id: None,
                        result: None,
                        error: Some(RpcErrorObj {
                            code: -32000,
                            message: "插件进程已退出".to_string(),
                        }),
                    });
                }
            });
        }

        // stderr reader：逐行转发日志（tracing 始终记录；log_sink 附加转发到前端）
        {
            let pid = plugin_id.to_string();
            tokio::spawn(async move {
                let mut reader = BufReader::new(stderr);
                let mut line = String::new();
                loop {
                    line.clear();
                    match reader.read_line(&mut line).await {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            let msg = line.trim_end();
                            if msg.is_empty() {
                                continue;
                            }
                            tracing::info!("[plugin:{pid}] {msg}");
                            if let Some(sink) = log_sink.as_ref() {
                                sink(&pid, msg);
                            }
                        }
                    }
                }
            });
        }

        Ok(Self {
            plugin_id: plugin_id.to_string(),
            child: Mutex::new(child),
            stdin: Mutex::new(stdin),
            pending,
            next_id: AtomicU64::new(1),
            exited,
        })
    }

    pub fn plugin_id(&self) -> &str {
        &self.plugin_id
    }

    pub fn is_exited(&self) -> bool {
        self.exited.load(Ordering::SeqCst)
    }

    /// 发送 JSON-RPC 请求并等待响应（带超时）。
    pub async fn request(
        &self,
        method: &str,
        params: serde_json::Value,
        timeout_dur: Duration,
    ) -> Result<serde_json::Value, String> {
        if self.is_exited() {
            return Err(format!("插件 '{}' 进程已退出", self.plugin_id));
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let req = RpcRequest {
            jsonrpc: JSONRPC_VERSION,
            id,
            method: method.to_string(),
            params,
        };
        let mut line = serde_json::to_string(&req).map_err(|e| format!("请求编码失败: {}", e))?;
        line.push('\n');

        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);

        {
            let mut stdin = self.stdin.lock().await;
            stdin
                .write_all(line.as_bytes())
                .await
                .map_err(|e| format!("写入插件 stdin 失败（进程可能已退出）: {}", e))?;
            stdin
                .flush()
                .await
                .map_err(|e| format!("flush 插件 stdin 失败: {}", e))?;
        }

        match timeout(timeout_dur, rx).await {
            Ok(Ok(resp)) => {
                if let Some(err) = resp.error {
                    return Err(format!("插件返回错误 [{}]: {}", err.code, err.message));
                }
                resp.result.ok_or_else(|| "插件响应缺少 result".to_string())
            }
            Ok(Err(_)) => {
                // sender dropped（EOF 清空 pending 时已发过错误响应，此处为竞态兜底）
                self.pending.lock().await.remove(&id);
                Err(format!("插件 '{}' 响应通道关闭", self.plugin_id))
            }
            Err(_) => {
                self.pending.lock().await.remove(&id);
                Err(format!(
                    "插件 '{}' 响应超时（{}ms）",
                    self.plugin_id,
                    timeout_dur.as_millis()
                ))
            }
        }
    }

    /// initialize 握手：返回插件声明的工具与 hook。
    pub async fn initialize(&self, plugin_dir: &Path) -> Result<InitializeResult, String> {
        let params = serde_json::to_value(InitializeParams {
            protocol_version: super::manifest::PLUGIN_API_VERSION.to_string(),
            plugin_dir: plugin_dir.to_str().unwrap_or_default().to_string(),
            granted_permissions: Vec::new(),
        })
        .map_err(|e| format!("initialize 参数编码失败: {}", e))?;
        let value = self
            .request(METHOD_INITIALIZE, params, INITIALIZE_TIMEOUT)
            .await?;
        serde_json::from_value(value).map_err(|e| format!("initialize 响应解析失败: {}", e))
    }

    /// tools/call：本地工具名 + 参数对象 → 文本结果。
    pub async fn call_tool(
        &self,
        local_name: &str,
        arguments: serde_json::Value,
    ) -> Result<String, String> {
        let params = serde_json::to_value(ToolCallParams {
            name: local_name.to_string(),
            arguments,
        })
        .map_err(|e| format!("工具参数编码失败: {}", e))?;
        let value = self
            .request(METHOD_TOOLS_CALL, params, DEFAULT_REQUEST_TIMEOUT)
            .await?;
        let result: ToolCallResult =
            serde_json::from_value(value).map_err(|e| format!("工具结果解析失败: {}", e))?;
        let text = result.text();
        if result.is_error {
            Err(if text.is_empty() {
                format!("插件工具 '{}' 返回错误", local_name)
            } else {
                text
            })
        } else {
            Ok(text)
        }
    }

    /// hooks/call：事件名 + 负载 → 裁决结果。
    pub async fn call_hook(
        &self,
        event: &str,
        payload: serde_json::Value,
    ) -> Result<HookResult, String> {
        let params = serde_json::to_value(HookCallParams {
            event: event.to_string(),
            payload,
        })
        .map_err(|e| format!("hook 参数编码失败: {}", e))?;
        let value = self
            .request(METHOD_HOOKS_CALL, params, DEFAULT_REQUEST_TIMEOUT)
            .await?;
        serde_json::from_value(value).map_err(|e| format!("hook 结果解析失败: {}", e))
    }

    /// 优雅关停：发 shutdown 通知 → 宽限等待 → 强杀（幂等：已退出则 no-op）。
    /// 不消耗 self——卸载路径持有 Arc 时可直接调用。
    pub async fn shutdown(&self) {
        let note = RpcNotification {
            jsonrpc: JSONRPC_VERSION,
            method: METHOD_SHUTDOWN.to_string(),
            params: serde_json::json!({}),
        };
        if let Ok(mut line) = serde_json::to_string(&note) {
            line.push('\n');
            let mut stdin = self.stdin.lock().await;
            if let Err(e) = stdin.write_all(line.as_bytes()).await {
                tracing::warn!(target: "Plugin", "shutdown 通知写入 stdin 失败（插件可能收不到退出指令）: {e}");
            }
            if let Err(e) = stdin.flush().await {
                tracing::warn!(target: "Plugin", "shutdown 通知 flush 失败: {e}");
            }
        }
        let _ = timeout(SHUTDOWN_GRACE, async {
            let mut child = self.child.lock().await;
            let _ = child.wait().await;
        })
        .await;
        // 宽限期后强杀（已退出时 no-op，错误忽略）
        let mut child = self.child.lock().await;
        let _ = child.kill().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 最小 echo 插件脚本（node）：initialize / tools/call（echo）
    fn echo_plugin_script() -> String {
        r#"
const readline = require('readline');
const rl = readline.createInterface({ input: process.stdin });
rl.on('line', (line) => {
  let msg; try { msg = JSON.parse(line); } catch { return; }
  if (msg.id === undefined) return;
  let result = null, error = null;
  if (msg.method === 'initialize') {
    result = { tools: [{ name: 'echo', description: '回声', inputSchema: {type:'object'}, dangerLevel: 'safe' }], hooks: [] };
  } else if (msg.method === 'tools/call') {
    result = { content: [{ type: 'text', text: 'echo:' + JSON.stringify(msg.params.arguments) }] };
  } else if (msg.method === 'hooks/call') {
    result = { decision: 'continue' };
  } else if (msg.method === 'shutdown') { return; }
  else { error = { code: -32601, message: 'unknown method ' + msg.method }; }
  const resp = { jsonrpc: '2.0', id: msg.id };
  if (error) resp.error = error; else resp.result = result;
  process.stdout.write(JSON.stringify(resp) + '\n');
});
"#
        .to_string()
    }

    /// node 不可用时跳过（CI 环境保险）
    fn node_available() -> bool {
        std::process::Command::new("node")
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    #[tokio::test]
    async fn spawn_initialize_and_call_tool() {
        if !node_available() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("main.js"), echo_plugin_script()).unwrap();
        let backend = BackendEntry {
            command: "node".into(),
            args: vec!["main.js".into()],
            ..Default::default()
        };
        let host = PluginHost::spawn("test.echo", &backend, dir.path(), None)
            .await
            .unwrap();
        let init = host.initialize(dir.path()).await.unwrap();
        assert_eq!(init.tools.len(), 1);
        assert_eq!(init.tools[0].name, "echo");
        let out = host
            .call_tool("echo", serde_json::json!({"x": 1}))
            .await
            .unwrap();
        assert!(out.contains("echo:"), "got: {out}");
        host.shutdown().await;
    }

    #[tokio::test]
    async fn request_timeout_fails_cleanly() {
        if !node_available() {
            return;
        }
        // 脚本收到请求但不回应 → 超时
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("main.js"),
            r#"require('readline').createInterface({input: process.stdin}).on('line', () => {});"#,
        )
        .unwrap();
        let backend = BackendEntry {
            command: "node".into(),
            args: vec!["main.js".into()],
            ..Default::default()
        };
        let host = PluginHost::spawn("test.slow", &backend, dir.path(), None)
            .await
            .unwrap();
        let err = host
            .request(
                "initialize",
                serde_json::json!({}),
                Duration::from_millis(300),
            )
            .await
            .unwrap_err();
        assert!(err.contains("超时"), "got: {err}");
        host.shutdown().await;
    }
}
