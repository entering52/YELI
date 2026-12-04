// runtime rollout 记录器 — 完全照搬 codex-rs rollout crate 机制（2026-08-27）
// 对应 codex: rollout/src/recorder.rs（mpsc writer task + RolloutCmd）、compression.rs（zstd）。
// 职责: RolloutItem → JSONL 行（timestamp + ordinal）→ 后台 writer 串行追加；
//       shutdown 时 flush + 整文件 zstd 压缩（.jsonl → .jsonl.zst）；
//       读取侧透明解压（.zst 用 zstd 流式 Decoder，无需落盘物化）。
// 文件布局（对齐 codex sessions 子目录）:
//   <root>/rollouts/sessions/rollout-<ts>-<thread_id>.jsonl[.zst]

use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use tokio::sync::{mpsc, oneshot};

use super::history::{RolloutItem, RolloutLine, SessionMeta};

/// rollout 根目录下的会话子目录（对齐 codex SESSIONS_SUBDIR）。
pub const SESSIONS_SUBDIR: &str = "rollouts/sessions";
/// 归档子目录（对齐 codex ARCHIVED_SESSIONS_SUBDIR）。
pub const ARCHIVED_SESSIONS_SUBDIR: &str = "rollouts/archived_sessions";
/// zstd 压缩后缀（对齐 codex COMPRESSED_SUFFIX）。
pub const COMPRESSED_SUFFIX: &str = ".zst";

/// rollout 基础名解析（对应 codex RolloutFileName）。
/// 普通线程: rollout-<ts>-<thread_id>.jsonl（rollout_id ≡ thread_id）。
/// fork/revert 新段: rollout-<ts>-<thread_id>_<rollout_id>.jsonl（thread:rollout 1:N）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RolloutFileName {
    pub thread_id: String,
    pub rollout_id: String,
}

impl RolloutFileName {
    /// 渲染: rollout_id == thread_id 时省略后缀（与既有文件命名完全兼容）。
    pub fn render(thread_id: &str, rollout_id: &str) -> String {
        if thread_id == rollout_id {
            format!(
                "rollout-{}-{}.jsonl",
                chrono::Utc::now().timestamp_millis(),
                thread_id
            )
        } else {
            format!(
                "rollout-{}-{}_{}.jsonl",
                chrono::Utc::now().timestamp_millis(),
                thread_id,
                rollout_id
            )
        }
    }

    /// 解析文件名 → (thread_id, rollout_id)。非 rollout 文件返回 None。
    /// 时间戳段不校验格式（仅按分隔符切分）。
    pub fn parse(file_name: &str) -> Option<Self> {
        let stripped = file_name.strip_prefix("rollout-")?.strip_suffix(".jsonl")?;
        // rollout-<ts>-<id...> → 去掉 <ts>- 段（ts 为毫秒数字）。
        let rest = stripped.split_once('-')?.1;
        let (thread_id, rollout_id) = match rest.split_once('_') {
            Some((t, r)) if !t.is_empty() && !r.is_empty() => (t.to_string(), r.to_string()),
            _ => (rest.to_string(), rest.to_string()),
        };
        Some(Self {
            thread_id,
            rollout_id,
        })
    }
}

/// 从路径提取 rollout_id（.jsonl / .jsonl.zst 均可）。
pub fn rollout_id_from_path(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    // 剥 .zst 后再解析。
    let plain = name.strip_suffix(COMPRESSED_SUFFIX).unwrap_or(name);
    RolloutFileName::parse(plain).map(|f| f.rollout_id)
}

/// 按 rollout_id 定位 rollout 文件（对应 codex find_rollout_path_by_rollout_id）:
/// 扫描 sessions + archived_sessions 目录解析文件名。多条命中取字典序最大（最新时间戳）。
pub fn find_rollout_path_by_rollout_id(root: &Path, rollout_id: &str) -> Option<PathBuf> {
    let mut best: Option<PathBuf> = None;
    for dir in [
        root.join(SESSIONS_SUBDIR),
        root.join(ARCHIVED_SESSIONS_SUBDIR),
    ] {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(id) = rollout_id_from_path(&path) else {
                continue;
            };
            if id != rollout_id {
                continue;
            }
            let better = best.as_ref().map(|b| path > *b).unwrap_or(true);
            if better {
                best = Some(path);
            }
        }
    }
    best
}

/// 后台 writer 命令（对应 codex RolloutCmd）。
enum RolloutCmd {
    AddLines(Vec<String>),
    Flush {
        ack: oneshot::Sender<std::io::Result<()>>,
    },
    /// flush + 关闭 + zstd 压缩（压缩失败保留 .jsonl，文件不丢）。
    Shutdown {
        ack: oneshot::Sender<std::io::Result<()>>,
    },
}

/// rollout 记录器（对应 codex RolloutRecorder）。Clone 廉价（mpsc sender + Arc 计数器）。
pub struct RolloutRecorder {
    tx: mpsc::Sender<RolloutCmd>,
    ordinal: Arc<AtomicU64>,
    path: PathBuf,
}

impl Clone for RolloutRecorder {
    fn clone(&self) -> Self {
        Self {
            tx: self.tx.clone(),
            ordinal: Arc::clone(&self.ordinal),
            path: self.path.clone(),
        }
    }
}

impl RolloutRecorder {
    /// 创建（或追加打开）一个 rollout 文件并启动 writer 任务（普通线程: ordinal 从 1 起）。
    pub fn create(path: PathBuf) -> std::io::Result<Self> {
        Self::create_seeded(path, None)
    }

    /// seed = 新文件首条 ordinal（reference-backed fork 段续号用，对应 codex
    /// RolloutOrdinalState::for_new_rollout: next = history_base.end_ordinal_exclusive）。
    /// 追加打开既有文件时: 补齐撕裂尾行的换行；ordinal 基线 = max(非空行数,
    /// 末条有效行 ordinal, seed-1)——行数兜底撕裂行占位；末条 ordinal 优先
    /// （fork 段 ordinal 不从 1 起，续号跟随文件实际末条而非行数）。
    /// writer 挂在 tokio spawn_blocking 之外——纯文件 IO 在专用任务内同步执行。
    pub fn create_seeded(path: PathBuf, seed: Option<u64>) -> std::io::Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .read(true)
            .open(&path)?;
        ensure_newline_terminated(&mut file)?;
        let (line_count, last_ordinal) = scan_line_ordinals(&mut file)?;
        let base_ordinal = line_count
            .max(last_ordinal.unwrap_or(0))
            .max(seed.map(|s| s.saturating_sub(1)).unwrap_or(0));
        // 有界通道（codex 同款 256 深度）: writer 停顿时发送端背压让出，而非无界堆内存。
        let (tx, mut rx) = mpsc::channel::<RolloutCmd>(256);
        let writer_path = path.clone();
        // writer 任务: 串行消费命令，追加写行，flush/shutdown 时冲刷。
        // 写失败行暂存 pending 待重试（codex pending_items 语义——不静默丢数据），
        // 错误经 flush/shutdown ack 上报调用方。
        let _handle = std::thread::spawn(move || {
            let mut writer = BufWriter::new(file);
            let mut pending: Vec<String> = Vec::new();
            while let Some(cmd) = rx.blocking_recv() {
                match cmd {
                    RolloutCmd::AddLines(lines) => {
                        pending.extend(lines);
                        // 错误留在 pending（下一次命令重试），经 flush/shutdown ack 上报。
                        let _ = drain_pending(&mut writer, &mut pending);
                    }
                    RolloutCmd::Flush { ack } => {
                        let result = drain_pending(&mut writer, &mut pending).and_then(|_| {
                            writer.flush().map_err(|e| {
                                std::io::Error::other(format!("rollout flush 失败: {e}"))
                            })
                        });
                        let _ = ack.send(result);
                    }
                    RolloutCmd::Shutdown { ack } => {
                        let result = drain_pending(&mut writer, &mut pending)
                            .and_then(|_| writer.flush())
                            .and_then(|_| compress_rollout(&writer_path));
                        let _ = ack.send(result);
                        return;
                    }
                }
            }
            // 通道关闭（所有 recorder 丢弃，未走显式 Shutdown）: 兜底排空 + flush +
            // 压缩——与 Shutdown 分支行为对齐，避免非正常退出路径遗留未压缩的
            // rollout 文件。
            let _ = drain_pending(&mut writer, &mut pending);
            if let Err(e) = writer.flush() {
                tracing::error!(path = %writer_path.display(), error = %e, "rollout writer 兜底 flush 失败");
            } else if let Err(e) = compress_rollout(&writer_path) {
                tracing::error!(path = %writer_path.display(), error = %e, "rollout writer 兜底压缩失败");
            }
        });
        Ok(Self {
            tx,
            ordinal: Arc::new(AtomicU64::new(base_ordinal)),
            path,
        })
    }

    /// 追加条目（构建 RolloutLine + JSON 序列化 → writer）。
    /// 序列化失败跳过该条目（单条坏数据不阻断主循环，但会记录日志以便定位）；
    /// 通道发送失败（writer 已退出）返回 Err。
    pub async fn add_items(&self, items: Vec<RolloutItem>) -> std::io::Result<()> {
        let mut lines = Vec::with_capacity(items.len());
        for item in items {
            let ordinal = self.ordinal.fetch_add(1, Ordering::Relaxed) + 1;
            let line = RolloutLine {
                timestamp: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                ordinal: Some(ordinal),
                item,
            };
            match serde_json::to_string(&line) {
                Ok(json) => lines.push(json),
                Err(e) => {
                    tracing::error!(
                        ordinal = ordinal,
                        error = %e,
                        "rollout 条目序列化失败，已跳过该条目"
                    );
                }
            }
        }
        if lines.is_empty() {
            return Ok(());
        }
        self.tx
            .send(RolloutCmd::AddLines(lines))
            .await
            .map_err(|_| std::io::Error::other("rollout writer 已退出"))
    }

    /// 当前 ordinal（fork 继承基线用）。
    pub fn next_ordinal(&self) -> u64 {
        self.ordinal.load(Ordering::Relaxed) + 1
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 冲刷（对应 codex persist/flush 语义）。
    pub async fn flush(&self) -> std::io::Result<()> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send(RolloutCmd::Flush { ack: tx })
            .await
            .map_err(|_| std::io::Error::other("rollout writer 已退出"))?;
        rx.await
            .map_err(|_| std::io::Error::other("rollout flush ack 丢失"))?
    }

    /// 关闭 + 压缩（对应 codex shutdown）。等待压缩完成（压缩在 writer 线程同步执行）。
    pub async fn shutdown(&self) -> std::io::Result<()> {
        let (tx, rx) = oneshot::channel();
        if self
            .tx
            .send(RolloutCmd::Shutdown { ack: tx })
            .await
            .is_err()
        {
            // writer 已退出: 文件已 flush，压缩可能已完成（幂等）。
            return compress_rollout_if_plain(&self.path);
        }
        rx.await
            .map_err(|_| std::io::Error::other("rollout shutdown ack 丢失"))?
    }
}

/// 修复撕裂尾行: 文件非空且末字节非换行时补一个。
/// 崩溃残留的半行 JSON 不会与续写的新行粘连（读侧坏行跳过，可容忍半行损失）。
fn ensure_newline_terminated(file: &mut File) -> std::io::Result<()> {
    let len = file.metadata()?.len();
    if len == 0 {
        return Ok(());
    }
    file.seek(std::io::SeekFrom::Start(len - 1))?;
    let mut last = [0u8; 1];
    file.read_exact(&mut last)?;
    if last[0] != b'\n' {
        file.write_all(b"\n")?;
    }
    Ok(())
}

/// 既有行扫描: (非空行数, 末条有效行 ordinal)。
/// 行数兜底撕裂行占位（撕裂行算一行）；末条 ordinal 供 fork 段续号
/// （ordinal 不从 1 起的文件，行数 ≠ 末条 ordinal）。
fn scan_line_ordinals(file: &mut File) -> std::io::Result<(u64, Option<u64>)> {
    file.seek(std::io::SeekFrom::Start(0))?;
    let reader = BufReader::new(file.try_clone()?);
    let mut count = 0u64;
    let mut last_ordinal = None;
    for line in reader.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        count += 1;
        if let Ok(parsed) = serde_json::from_str::<RolloutLine>(&line) {
            last_ordinal = parsed.ordinal;
        }
    }
    Ok((count, last_ordinal))
}

/// 读 rollout 首行 SessionMeta（对应 codex read_session_meta_line）。
/// lineage 解析 / 引用扫描用——只读首行，不加载全文件。
pub fn read_session_meta_line(path: &Path) -> std::io::Result<SessionMeta> {
    let mut reader = RolloutLineReader::open(path)?;
    let Some(line) = reader.next_line()? else {
        return Err(std::io::Error::other(format!(
            "rollout 为空: {}",
            path.display()
        )));
    };
    let parsed: RolloutLine = serde_json::from_str(&line).map_err(|e| {
        std::io::Error::other(format!("rollout 首行解析失败 {}: {e}", path.display()))
    })?;
    match parsed.item {
        RolloutItem::SessionMeta(meta) => Ok(meta),
        _ => Err(std::io::Error::other(format!(
            "rollout 首行不是 SessionMeta: {}",
            path.display()
        ))),
    }
}

/// 排空 pending: 全部写入成功则清空；中途失败把剩余行放回队首待重试
/// （codex pending_items 语义——不静默丢数据，错误经 flush/shutdown ack 上报）。
fn drain_pending(writer: &mut BufWriter<File>, pending: &mut Vec<String>) -> std::io::Result<()> {
    let mut idx = 0;
    while idx < pending.len() {
        let line = &pending[idx];
        let result = writer
            .write_all(line.as_bytes())
            .and_then(|_| writer.write_all(b"\n"));
        match result {
            Ok(()) => idx += 1,
            Err(e) => {
                pending.drain(..idx);
                return Err(e);
            }
        }
    }
    pending.clear();
    Ok(())
}

/// 整文件 zstd 压缩: .jsonl → .jsonl.zst，成功后删除原文件（对齐 codex materialize 反向）。
fn compress_rollout(path: &Path) -> std::io::Result<()> {
    compress_rollout_if_plain(path)
}

fn compress_rollout_if_plain(path: &Path) -> std::io::Result<()> {
    if path.extension().and_then(|e| e.to_str()) == Some("zst") {
        return Ok(()); // 已压缩（幂等）
    }
    if !path.exists() {
        return Ok(()); // 无内容文件（未写过）: 无需压缩
    }
    let zst_path = zstd_compressed_path(path);
    let tmp_path = {
        let mut p = zst_path.clone().into_os_string();
        p.push(".tmp");
        PathBuf::from(p)
    };
    {
        let input = BufReader::new(File::open(path)?);
        let mut encoder = zstd::stream::write::Encoder::new(File::create(&tmp_path)?, 3)?;
        std::io::copy(&mut { input }, &mut encoder)?;
        encoder.finish()?;
    }
    std::fs::rename(&tmp_path, &zst_path)?;
    let _ = std::fs::remove_file(path);
    Ok(())
}

fn zstd_compressed_path(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(COMPRESSED_SUFFIX);
    PathBuf::from(s)
}

/// 归档: 把 rollout 移入 archived_sessions 并压缩。
pub fn archive_rollout(path: &Path, root: &Path) -> std::io::Result<PathBuf> {
    let file_name = path
        .file_name()
        .map(|n| n.to_os_string())
        .ok_or_else(|| std::io::Error::other("rollout 路径无文件名"))?;
    let archived_dir = root.join(ARCHIVED_SESSIONS_SUBDIR);
    std::fs::create_dir_all(&archived_dir)?;
    let target = archived_dir.join(&file_name);
    std::fs::rename(path, &target)?;
    let _ = compress_rollout_if_plain(&target);
    Ok(target)
}

/// 行读取器（对应 codex RolloutLineReader）。透明处理 .jsonl / .jsonl.zst。
pub struct RolloutLineReader {
    lines: Box<dyn Iterator<Item = std::io::Result<String>> + Send>,
}

impl RolloutLineReader {
    pub fn open(path: &Path) -> std::io::Result<Self> {
        let file = File::open(path)?;
        let is_zst = path.extension().and_then(|e| e.to_str()) == Some("zst");
        let lines: Box<dyn Iterator<Item = _> + Send> = if is_zst {
            let decoder = zstd::stream::read::Decoder::new(file)?;
            Box::new(BufReader::new(decoder).lines())
        } else {
            Box::new(BufReader::new(file).lines())
        };
        Ok(Self { lines })
    }

    /// 逐行解析为 RolloutLine；坏行跳过（JSONL 容错——codex 同策略）。
    pub fn read_all(path: &Path) -> std::io::Result<Vec<RolloutLine>> {
        let mut reader = Self::open(path)?;
        let mut out = Vec::new();
        while let Some(line) = reader.next_line()? {
            if let Ok(parsed) = serde_json::from_str::<RolloutLine>(&line) {
                out.push(parsed);
            }
        }
        Ok(out)
    }

    fn next_line(&mut self) -> std::io::Result<Option<String>> {
        self.lines.next().transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::history::{ResponseItem, ResponseItemEnvelope, SessionMeta};

    #[test]
    fn rollout_file_name_parse_and_render() {
        // 普通线程: rollout_id ≡ thread_id。
        let plain = RolloutFileName::parse("rollout-1787888800000-th-abc.jsonl").unwrap();
        assert_eq!(plain.thread_id, "th-abc");
        assert_eq!(plain.rollout_id, "th-abc");
        // fork 段: 双 id。
        let forked = RolloutFileName::parse("rollout-1787888800000-th-abc_ro-xyz.jsonl").unwrap();
        assert_eq!(forked.thread_id, "th-abc");
        assert_eq!(forked.rollout_id, "ro-xyz");
        // 非 rollout 文件 / 压缩后缀剥除。
        assert!(RolloutFileName::parse("notes.txt").is_none());
        assert_eq!(
            rollout_id_from_path(Path::new("rollout-1-th-a_ro-b.jsonl.zst")).as_deref(),
            Some("ro-b")
        );
    }

    #[test]
    fn find_rollout_path_by_rollout_id_scans_dirs() {
        let dir = tmp_dir();
        let sessions = dir.join(SESSIONS_SUBDIR);
        std::fs::create_dir_all(&sessions).unwrap();
        let target = sessions.join("rollout-1787888800000-th-a_ro-b.jsonl");
        std::fs::write(&target, "").unwrap();
        // 同 thread 不同 rollout_id 的干扰项。
        std::fs::write(sessions.join("rollout-1787888800001-th-a.jsonl"), "").unwrap();
        let found = find_rollout_path_by_rollout_id(&dir, "ro-b").unwrap();
        assert_eq!(found, target);
        assert!(find_rollout_path_by_rollout_id(&dir, "ro-missing").is_none());
        std::fs::remove_dir_all(&dir).ok();
    }

    fn tmp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("yeli_rollout_test_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn recorder_write_flush_shutdown_compress_roundtrip() {
        let dir = tmp_dir();
        let path = dir.join("rollout-123-th-test.jsonl");
        let recorder = RolloutRecorder::create(path.clone()).unwrap();
        recorder
            .add_items(vec![
                RolloutItem::SessionMeta(SessionMeta {
                    version: 1,
                    thread_id: "th-test".into(),
                    session_id: "default".into(),
                    originator: "main".into(),
                    forked_from: None,
                    parent_thread: None,
                    rollout_id: None,
                    history_base: None,
                    created_at_ms: 0,
                }),
                RolloutItem::ResponseItem(ResponseItemEnvelope {
                    item: ResponseItem::message("user", "你好"),
                    turn_id: Some("t1".into()),
                }),
            ])
            .await
            .unwrap();
        recorder.flush().await.unwrap();
        // shutdown → 压缩
        recorder.shutdown().await.unwrap();
        let zst = zstd_compressed_path(&path);
        assert!(zst.exists(), "压缩文件应存在");
        assert!(!path.exists(), "原文件应被删除");
        // 透明解压读取
        let lines = RolloutLineReader::read_all(&zst).unwrap();
        assert_eq!(lines.len(), 2);
        assert!(matches!(&lines[0].item, RolloutItem::SessionMeta(m) if m.thread_id == "th-test"));
        assert!(
            matches!(&lines[1].item, RolloutItem::ResponseItem(e) if e.item.as_message().is_some())
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn bad_jsonl_lines_skipped() {
        let dir = tmp_dir();
        let path = dir.join("bad.jsonl");
        std::fs::write(&path, "not json\n{\"timestamp\":\"t\",\"ordinal\":1,\"type\":\"session_meta\",\"version\":1,\"thread_id\":\"x\",\"session_id\":\"s\",\"originator\":\"m\",\"created_at_ms\":0}\n\n").unwrap();
        let lines = RolloutLineReader::read_all(&path).unwrap();
        assert_eq!(lines.len(), 1, "坏行与空行应被跳过");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[tokio::test]
    async fn resume_appends_after_torn_line_and_recovers_ordinal() {
        let dir = tmp_dir();
        let path = dir.join("rollout-456-th-resume.jsonl");
        let good = |n: u64| {
            format!("{{\"timestamp\":\"t\",\"ordinal\":{n},\"type\":\"session_meta\",\"version\":1,\"thread_id\":\"x\",\"session_id\":\"s\",\"originator\":\"m\",\"created_at_ms\":0}}")
        };
        // 崩溃残留: 2 条完整行 + 1 条撕裂半行（无换行、无闭合 JSON）。
        std::fs::write(
            &path,
            format!(
                "{}\n{}\n{{\"timestamp\":\"t\",\"ordinal\":3",
                good(1),
                good(2)
            ),
        )
        .unwrap();
        let recorder = RolloutRecorder::create(path.clone()).unwrap();
        assert_eq!(
            recorder.next_ordinal(),
            4,
            "撕裂行补换行后计 1 行，基线 = 3"
        );
        recorder
            .add_items(vec![RolloutItem::ResponseItem(ResponseItemEnvelope {
                item: ResponseItem::message("user", "续写"),
                turn_id: Some("t2".into()),
            })])
            .await
            .unwrap();
        recorder.flush().await.unwrap();
        let lines = RolloutLineReader::read_all(&path).unwrap();
        assert_eq!(lines.len(), 3, "2 好行 + 新行；撕裂坏行被跳过");
        assert_eq!(
            lines.last().unwrap().ordinal,
            Some(4),
            "续写行 ordinal 续号不归零"
        );
        std::fs::remove_dir_all(&dir).ok();
    }
}
