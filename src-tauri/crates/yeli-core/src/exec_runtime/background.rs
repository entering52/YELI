//! 命令执行运行时 — 后台任务表
//! 职责: 超时转后台进程的注册/查询/终止（滚动缓冲防内存膨胀），由 exec_job 工具消费
//!
//! 与 orchestrator::ProcessManager 的区别：
//! ProcessManager 管委托子代理（agent 进程树，有 TaskBriefing 语义）；
//! 本表只管"bash/shell 工具超时转后台"的普通进程，语义简单不合并。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Local};
use serde::Serialize;
use tokio::process::Child;
use tokio::sync::Mutex as AsyncMutex;

use super::executor::decode_output;

/// 后台任务数量上限（含已退出未清理的；超过淘汰最旧已退出者）
const MAX_TASKS: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BackgroundStatus {
    Running,
    Exited,
    Killed,
}

#[derive(Debug, Clone, Serialize)]
pub struct BackgroundTask {
    pub task_id: String,
    pub command: String,
    pub started_at: DateTime<Local>,
    pub status: BackgroundStatus,
    pub exit_code: Option<i32>,
}

struct BackgroundEntry {
    meta: BackgroundTask,
    child: Option<Child>,
    /// stdout + stderr 合并缓冲（与 executor reader 任务共享）
    stdout_buf: Arc<Mutex<Vec<u8>>>,
    stderr_buf: Arc<Mutex<Vec<u8>>>,
    total: Arc<AtomicUsize>,
}

pub struct BackgroundTasks {
    inner: AsyncMutex<Vec<BackgroundEntry>>,
}

impl BackgroundTasks {
    pub fn new() -> Self {
        Self {
            inner: AsyncMutex::new(Vec::new()),
        }
    }

    /// 注册转后台进程。退出状态由 list()/output() 查询时惰性收割（try_wait）。
    /// 返回 task_id。
    pub async fn register(
        &self,
        child: Child,
        stdout_buf: Arc<Mutex<Vec<u8>>>,
        stderr_buf: Arc<Mutex<Vec<u8>>>,
        total: Arc<AtomicUsize>,
        command: &str,
    ) -> String {
        let task_id = uuid::Uuid::new_v4().simple().to_string();
        let entry = BackgroundEntry {
            meta: BackgroundTask {
                task_id: task_id.clone(),
                command: command.to_string(),
                started_at: Local::now(),
                status: BackgroundStatus::Running,
                exit_code: None,
            },
            child: Some(child),
            stdout_buf,
            stderr_buf,
            total,
        };
        let mut guard = self.inner.lock().await;
        evict_if_full(&mut guard);
        guard.push(entry);
        task_id
    }

    /// 惰性收割：try_wait 更新已退出任务的 status/exit_code（持锁内非阻塞）
    fn reap_locked(guard: &mut [BackgroundEntry]) {
        for entry in guard.iter_mut() {
            if entry.meta.status == BackgroundStatus::Running {
                if let Some(child) = entry.child.as_mut() {
                    if let Ok(Some(status)) = child.try_wait() {
                        entry.meta.status = BackgroundStatus::Exited;
                        entry.meta.exit_code = status.code();
                    }
                }
            }
        }
    }

    /// 查询输出。`tail_bytes`: 只取尾部 N 字节。
    /// 返回 (输出文本, 状态, 总字节)
    pub async fn output(
        &self,
        task_id: &str,
        tail_bytes: usize,
    ) -> Option<(String, BackgroundTask, usize)> {
        let mut guard = self.inner.lock().await;
        Self::reap_locked(&mut guard);
        let entry = guard.iter().find(|e| e.meta.task_id == task_id)?;
        let stdout_raw = entry.stdout_buf.lock().ok()?.clone();
        let stderr_raw = entry.stderr_buf.lock().ok()?.clone();
        let total = entry.total.load(Ordering::Relaxed);
        let stdout = decode_output(&stdout_raw);
        let stderr = decode_output(&stderr_raw);
        let combined = format!("--- stdout ---\n{}\n--- stderr ---\n{}", stdout, stderr);
        let tail = tail_from(&combined, tail_bytes);
        Some((tail, entry.meta.clone(), total))
    }

    /// 终止后台任务（Windows 上连同子进程树一起杀：Git Bash 的 bash.exe 是启动器，
    /// 只杀它会留下真正干活的子进程）
    pub async fn kill(&self, task_id: &str) -> Result<(), String> {
        let mut guard = self.inner.lock().await;
        let entry = guard
            .iter_mut()
            .find(|e| e.meta.task_id == task_id)
            .ok_or_else(|| format!("后台任务不存在: {}", task_id))?;
        if let Some(mut child) = entry.child.take() {
            if let Some(pid) = child.id() {
                kill_process_tree(pid).await;
            }
            let _ = child.kill().await;
        }
        entry.meta.status = BackgroundStatus::Killed;
        entry.meta.exit_code = None;
        Ok(())
    }

    /// 任务列表（按启动时间倒序；查询时惰性收割退出状态）
    pub async fn list(&self) -> Vec<BackgroundTask> {
        let mut guard = self.inner.lock().await;
        Self::reap_locked(&mut guard);
        let mut tasks: Vec<BackgroundTask> = guard.iter().map(|e| e.meta.clone()).collect();
        tasks.sort_by_key(|t| std::cmp::Reverse(t.started_at));
        tasks
    }

    /// 清理已退出任务
    pub async fn cleanup_finished(&self) -> usize {
        let mut guard = self.inner.lock().await;
        let before = guard.len();
        guard.retain(|e| e.meta.status == BackgroundStatus::Running);
        before - guard.len()
    }

    /// shutdown: 终止全部运行中任务
    pub async fn kill_all(&self) {
        let mut guard = self.inner.lock().await;
        for entry in guard.iter_mut() {
            if let Some(mut child) = entry.child.take() {
                if let Some(pid) = child.id() {
                    kill_process_tree(pid).await;
                }
                let _ = child.start_kill();
            }
            if entry.meta.status == BackgroundStatus::Running {
                entry.meta.status = BackgroundStatus::Killed;
            }
        }
        guard.clear();
    }
}

impl Default for BackgroundTasks {
    fn default() -> Self {
        Self::new()
    }
}

/// 淘汰策略：满员时优先淘汰最旧的已退出任务；全部运行中则拒新（弹最旧运行中——
/// 极端场景，新任务通常更重要，操作者刚发起）
fn evict_if_full(entries: &mut Vec<BackgroundEntry>) {
    if entries.len() < MAX_TASKS {
        return;
    }
    if let Some(pos) = entries
        .iter()
        .position(|e| e.meta.status != BackgroundStatus::Running)
    {
        entries.remove(pos);
    } else {
        entries.remove(0);
    }
}

/// Windows：`taskkill /T /F` 连子进程树一起终止；其它平台无操作（由 `Child::kill` 兜底）。
/// 尽力而为：失败只留 warn，不阻断终止流程。
async fn kill_process_tree(pid: u32) {
    if !cfg!(windows) {
        return;
    }
    let mut cmd = tokio::process::Command::new("taskkill");
    cmd.args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    if let Err(e) = cmd.status().await {
        tracing::warn!("taskkill 进程树终止失败（pid={pid}）: {e}");
    }
}

/// 取尾部 N 字节（UTF-8 边界安全）
fn tail_from(text: &str, n: usize) -> String {
    if text.len() <= n {
        return text.to_string();
    }
    let mut start = text.len() - n;
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    format!("[...前 {} 字节省略...]\n{}", text.len() - n, &text[start..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_from_respects_char_boundary() {
        let text = "abcdef你好";
        let tail = tail_from(text, 4);
        assert!(!tail.contains("abcdef"));
        assert!(tail.ends_with("你好") || tail.ends_with("好"));
    }

    #[test]
    fn tail_from_small_passthrough() {
        assert_eq!(tail_from("abc", 10), "abc");
    }
}
