//! L2 基础服务层 — 子进程管理
//! 职责: 安全执行外部命令; 流式输出处理; 超时/取消
//! 规则: R2.9, R8.6.4

use crate::events::{EVENT_SHELL_CLOSE, EVENT_SHELL_ERROR, EVENT_SHELL_STDERR, EVENT_SHELL_STDOUT};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;
use tauri::{Emitter, Manager};
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command as TokioCommand};
use tokio::sync::Mutex;

#[derive(Error, Debug)]
pub enum ShellError {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Other(String),
}

impl Serialize for ShellError {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(&self.to_string())
    }
}

struct ShellChildEntry {
    child: Child,
    stdin: Option<ChildStdin>,
}

pub struct ShellManager {
    children: Mutex<HashMap<u32, ShellChildEntry>>,
}

impl Default for ShellManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ShellManager {
    pub fn new() -> Self {
        Self {
            children: Mutex::new(HashMap::new()),
        }
    }

    pub async fn spawn(
        &self,
        app: &tauri::AppHandle,
        pid: u32,
        command: &str,
        args: &[String],
        cwd: Option<&str>,
    ) -> Result<(), ShellError> {
        let mut cmd = TokioCommand::new(command);
        cmd.args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }

        let mut child = cmd.spawn()?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        self.children
            .lock()
            .await
            .insert(pid, ShellChildEntry { child, stdin });

        let done_count = Arc::new(AtomicU8::new(0));

        if let Some(out) = stdout {
            let app = app.clone();
            let dc = Arc::clone(&done_count);
            tokio::spawn(async move {
                let mut reader = BufReader::new(out);
                let mut line = String::new();
                loop {
                    line.clear();
                    match reader.read_line(&mut line).await {
                        Ok(0) => break,
                        Ok(_) => {
                            let _ = app.emit(
                                EVENT_SHELL_STDOUT,
                                serde_json::json!({ "pid": pid, "data": line }),
                            );
                        }
                        Err(e) => {
                            let _ = app.emit(
                                EVENT_SHELL_ERROR,
                                serde_json::json!({ "pid": pid, "error": e.to_string() }),
                            );
                            break;
                        }
                    }
                }
                let count = dc.fetch_add(1, Ordering::SeqCst);
                if count == 1 {
                    // First reader to finish: emit close signal, don't reap yet
                    let _ = app.emit(
                        EVENT_SHELL_CLOSE,
                        serde_json::json!({ "pid": pid, "exitCode": null }),
                    );
                } else {
                    // Second reader to finish: auto-reap to prevent HashMap leak
                    if let Some(shell_mgr) = app.try_state::<crate::shell::ShellManager>() {
                        let exit_code = shell_mgr.auto_reap(pid).await;
                        let _ = app.emit(
                            EVENT_SHELL_CLOSE,
                            serde_json::json!({
                                "pid": pid,
                                "exitCode": exit_code,
                            }),
                        );
                    }
                }
            });
        } else {
            done_count.fetch_add(1, Ordering::SeqCst);
        }

        if let Some(err) = stderr {
            let app = app.clone();
            let dc = Arc::clone(&done_count);
            tokio::spawn(async move {
                let mut reader = BufReader::new(err);
                let mut line = String::new();
                loop {
                    line.clear();
                    match reader.read_line(&mut line).await {
                        Ok(0) => break,
                        Ok(_) => {
                            let _ = app.emit(
                                EVENT_SHELL_STDERR,
                                serde_json::json!({ "pid": pid, "data": line }),
                            );
                        }
                        Err(e) => {
                            let _ = app.emit(
                                EVENT_SHELL_ERROR,
                                serde_json::json!({ "pid": pid, "error": e.to_string() }),
                            );
                            break;
                        }
                    }
                }
                let count = dc.fetch_add(1, Ordering::SeqCst);
                if count == 1 {
                    // First reader to finish: emit close signal, don't reap yet
                    let _ = app.emit(
                        EVENT_SHELL_CLOSE,
                        serde_json::json!({ "pid": pid, "exitCode": null }),
                    );
                } else {
                    // Second reader to finish: auto-reap to prevent HashMap leak
                    if let Some(shell_mgr) = app.try_state::<crate::shell::ShellManager>() {
                        let exit_code = shell_mgr.auto_reap(pid).await;
                        let _ = app.emit(
                            EVENT_SHELL_CLOSE,
                            serde_json::json!({
                                "pid": pid,
                                "exitCode": exit_code,
                            }),
                        );
                    }
                }
            });
        }

        Ok(())
    }

    pub async fn write(&self, pid: u32, data: &str) -> Result<(), ShellError> {
        let mut guard = self.children.lock().await;
        let entry = guard
            .get_mut(&pid)
            .ok_or_else(|| ShellError::Other(format!("process {} not found", pid)))?;
        if let Some(ref mut stdin) = entry.stdin {
            stdin.write_all(data.as_bytes()).await?;
            stdin.flush().await?;
            Ok(())
        } else {
            Err(ShellError::Other(
                "stdin closed or not available".to_string(),
            ))
        }
    }

    pub async fn kill(&self, pid: u32) -> Result<(), ShellError> {
        let mut guard = self.children.lock().await;
        let entry = guard
            .get_mut(&pid)
            .ok_or_else(|| ShellError::Other(format!("process {} not found", pid)))?;
        entry.stdin.take();
        entry.child.kill().await?;
        Ok(())
    }

    pub async fn reap(&self, pid: u32) -> Result<i32, ShellError> {
        let mut guard = self.children.lock().await;
        let mut entry = guard
            .remove(&pid)
            .ok_or_else(|| ShellError::Other(format!("process {} not found", pid)))?;
        let status = entry.child.wait().await?;
        Ok(status.code().unwrap_or(-1))
    }

    pub async fn is_running(&self, pid: u32) -> bool {
        self.children.lock().await.contains_key(&pid)
    }

    /// Kill all managed children. Called during ordered shutdown.
    pub async fn kill_all(&self) {
        let mut guard = self.children.lock().await;
        for entry in guard.values_mut() {
            let _ = entry.child.kill().await;
        }
        guard.clear();
    }

    /// Auto-reap a child process entry. Called by reader tasks when both
    /// stdout and stderr streams have ended.
    pub async fn auto_reap(&self, pid: u32) -> Option<i32> {
        let mut guard = self.children.lock().await;
        if let Some(mut entry) = guard.remove(&pid) {
            entry.child.wait().await.ok().and_then(|s| s.code())
        } else {
            None
        }
    }
}

impl Drop for ShellManager {
    fn drop(&mut self) {
        // Best-effort: kill all managed children on drop
        if let Ok(mut guard) = self.children.try_lock() {
            for entry in guard.values_mut() {
                let _ = entry.child.start_kill();
            }
            guard.clear();
        }
    }
}
