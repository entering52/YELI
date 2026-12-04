// src-tauri/crates/yeli-core/src/runtime/mcp_connection/stderr.rs
// 所属层级：L3 Agent 核心层
// 职责：持续排空 MCP server 的 stderr 管道，只保留末尾若干行供报错时取证。
//
// 为什么必须持续读（批 231 红测试确证）：MCP server 约定用 stderr 打日志，而
// 管道容量有限（Linux 64KB / Windows 匿名管道同量级）。没人读时子进程写满即阻塞，
// 持久连接下这条连接此后所有请求都会超时——一次性进程模型下只影响单次调用，
// 保活后是"每次重连都卡死"。旧实现只在请求失败后读 300ms，正好错过握手阶段
// server 的启动日志；而且失败时读到的只是管道头部，不是最近的错误。
//
// 读法用固定块 + 自行切行，不用 `read_line`：server 可能只写不带换行的长行，
// `read_line` 会一直攒到换行才返回，内存随日志无限增长。块读保证管道始终被排空。
// 日志走 `tracing::debug`（不打扰用户），只有报错时才把末尾几行拼进错误消息。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt, BufReader};
use tokio::process::ChildStderr;
use tokio::sync::Notify;

/// 尾部保留行数上限——足够还原"server 为什么退出"，又不会把错误消息撑爆。
const TAIL_MAX_LINES: usize = 20;
/// 保留内容总字节上限：server 可能一行就写几百 KB（进度条/二进制转储）。
const TAIL_MAX_BYTES: usize = 4096;
/// 单行入日志/入尾部的截断长度。
const LINE_LOG_MAX: usize = 400;
/// 未遇到换行的待处理数据上限：超过即丢弃（纯堆积的日志没有诊断价值）。
const PENDING_MAX_BYTES: usize = 64 * 1024;
/// 崩溃取证的最长等待：node 等运行时退出时 stderr 的最后一行可能略晚于 stdout EOF。
const SETTLE_MAX_MS: u64 = 200;

pub(super) struct StderrTail {
    lines: Mutex<VecDeque<String>>,
    closed: AtomicBool,
    notify: Notify,
}

impl StderrTail {
    fn new() -> Self {
        Self {
            lines: Mutex::new(VecDeque::new()),
            closed: AtomicBool::new(false),
            notify: Notify::new(),
        }
    }

    fn push(&self, raw: impl AsRef<str>) {
        let line = raw.as_ref().trim_end();
        if line.is_empty() {
            return;
        }
        let line = truncate(line, LINE_LOG_MAX);
        let Ok(mut lines) = self.lines.lock() else {
            return;
        };
        lines.push_back(line.to_string());
        while lines.len() > TAIL_MAX_LINES {
            lines.pop_front();
        }
        let mut bytes: usize = lines.iter().map(|l| l.len() + 1).sum();
        while bytes > TAIL_MAX_BYTES && lines.len() > 1 {
            if let Some(front) = lines.pop_front() {
                bytes = bytes.saturating_sub(front.len() + 1);
            }
        }
    }

    fn mark_closed(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.notify.notify_one();
    }

    /// 报错用的 stderr 尾巴：最近至多 5 行按 ` | ` 拼接（单行，日志系统友好）。
    /// 若排空任务尚未见到 EOF，最多等 [`SETTLE_MAX_MS`]——server 崩溃时 stdout 的
    /// EOF 可能先到，不等就会恰好丢掉最后那行 "fatal: ..."。
    pub(super) async fn excerpt_settled(&self) -> String {
        if !self.closed.load(Ordering::SeqCst) {
            let _ = tokio::time::timeout(
                std::time::Duration::from_millis(SETTLE_MAX_MS),
                self.notify.notified(),
            )
            .await;
        }
        let Ok(lines) = self.lines.lock() else {
            return String::new();
        };
        let joined = lines
            .iter()
            .rev()
            .take(5)
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join(" | ");
        truncate(&joined, 1500).to_string()
    }
}

/// 起一个后台任务把 stderr 读空，返回共享尾部缓冲（供报错时取证）。
/// 子进程退出 / 管道关闭时任务自然结束；调用方无需 join。
pub(super) fn spawn_drain(stderr: ChildStderr, server_name: String) -> Arc<StderrTail> {
    let tail = Arc::new(StderrTail::new());
    let sink = tail.clone();
    tauri::async_runtime::spawn(async move {
        let mut reader = BufReader::new(stderr);
        let mut buf = [0u8; 8192];
        let mut pending: Vec<u8> = Vec::new();
        loop {
            let n = match reader.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => n,
                Err(_) => break,
            };
            pending.extend_from_slice(&buf[..n]);
            while let Some(pos) = pending.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = pending.drain(..=pos).collect();
                let line = String::from_utf8_lossy(&line).trim_end().to_string();
                if !line.is_empty() {
                    tracing::debug!(target: "mcp_stderr", server = %server_name, "{line}");
                    sink.push(&line);
                }
            }
            if pending.len() > PENDING_MAX_BYTES {
                pending.clear();
            }
        }
        if !pending.is_empty() {
            sink.push(String::from_utf8_lossy(&pending));
        }
        sink.mark_closed();
    });
    tail
}

fn truncate(s: &str, max: usize) -> &str {
    match s.char_indices().nth(max) {
        Some((idx, _)) => &s[..idx],
        None => s,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tail() -> Arc<StderrTail> {
        Arc::new(StderrTail::new())
    }

    #[tokio::test]
    async fn excerpt_keeps_only_recent_lines_and_stays_single_line() {
        let t = tail();
        for i in 0..30 {
            t.push(format!("line-{i}\n"));
        }
        t.mark_closed();
        let got = t.excerpt_settled().await;
        assert!(!got.contains("line-0"), "旧行应被淘汰: {got}");
        assert!(got.contains("line-29"), "最近一行必须保留: {got}");
        assert!(!got.contains('\n'), "excerpt 必须是单行片段");
    }

    #[tokio::test]
    async fn excerpt_truncates_overlong_line() {
        let t = tail();
        t.push("x".repeat(TAIL_MAX_BYTES * 2));
        t.mark_closed();
        let got = t.excerpt_settled().await;
        assert!(got.len() <= 1500, "报错片段必须有上限, got {}", got.len());
        assert!(got.starts_with("xxx"), "截断应保留行首");
    }

    #[tokio::test]
    async fn excerpt_waits_for_close_so_last_crash_line_is_not_lost() {
        let t = tail();
        t.push("fatal: before exit");
        let writer = t.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            writer.push("fatal: missing API key");
            writer.mark_closed();
        });
        let got = t.excerpt_settled().await;
        assert!(
            got.contains("missing API key"),
            "应等到 EOF 前的最后一行: {got}"
        );
    }
}
