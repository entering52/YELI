// src-tauri/crates/yeli-core/src/orchestrator/session_store.rs
// 所属层级：L3 Agent 核心层
// 职责：委托会话档案持久化 —— record.json（原子写）+ transcript.jsonl（有界追加）
// 设计约束：
//   1. 只依赖 std，不依赖 tauri/tokio，便于 headless 单测与任意 host 复用。
//   2. task_id 来自 LLM/前端，落盘前必须过文件名片段白名单（防 .. 穿越与非法字符）。
//   3. 记录里永不出现 live_url（一次性回环凭据），只有 native_session_id / log_path。
//   4. 写失败只记录日志、绝不让委托任务因此失败（观测性不得反噬主链路）。

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

use yeli_protocol::{DelegationResult, DelegationSessionRecord, NativeSessionRef};

use crate::events::TaskTranscriptEvent;

/// 单任务实时记录文件上限：超过后停止追加（record 仍更新），防病态 agent 写爆磁盘。
const TRANSCRIPT_CAP_BYTES: u64 = 4 * 1024 * 1024;
/// 单条文本/输入/输出上限，避免一条巨型事件挤爆 IPC 与记录文件。
pub const TRANSCRIPT_FIELD_CAP: usize = 4096;
/// 档案里保留的错误条数上限（每条另按 TRANSCRIPT_FIELD_CAP 截断）。
const RECORD_ERRORS_CAP: usize = 20;

/// 委托终态：写入档案的状态、摘要与失败归因。
pub struct RecordOutcome<'a> {
    pub status: &'a str,
    pub summary: Option<&'a str>,
    pub errors: &'a [String],
    pub diagnostic: Option<&'a str>,
    /// dispatch | launch | runtime | timeout | cancelled；成功为 None
    pub failure_stage: Option<&'a str>,
}

impl<'a> RecordOutcome<'a> {
    /// 从委托结果构造：summary / errors / diagnostic 全部取自 result。
    pub fn from_result(
        status: &'a str,
        result: &'a DelegationResult,
        failure_stage: Option<&'a str>,
    ) -> Self {
        Self {
            status,
            summary: Some(&result.summary),
            errors: &result.errors,
            diagnostic: result.diagnostic.as_deref(),
            failure_stage,
        }
    }
}

/// 档案里的 errors：条数与单条长度都有界，且先脱敏（launch 失败的 errors 是未经脱敏的原始报错）。
pub fn capped_errors(errors: &[String]) -> Vec<String> {
    errors
        .iter()
        .take(RECORD_ERRORS_CAP)
        .map(|e| truncate_field(&crate::redact_log_message(e)))
        .collect()
}

/// 把外部传入的 task_id 收敛成安全文件名片段（保留可读性，拒绝穿越）。
pub fn sanitize_task_segment(task_id: &str) -> String {
    let mut out: String = task_id
        .chars()
        .take(96)
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if out.is_empty() {
        out.push_str("task");
    }
    while out.contains("..") {
        out = out.replace("..", "_");
    }
    if !task_id.is_empty() && out != task_id {
        // FNV-1a：有损清理或 96 字符截断后仍保持不同 task_id 的目录隔离。
        let mut hash = 0xcbf29ce484222325u64;
        for byte in task_id.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        out = format!("{out}-{hash:016x}");
    }
    out
}

pub fn truncate_field(text: &str) -> String {
    if text.len() <= TRANSCRIPT_FIELD_CAP {
        return text.to_string();
    }
    let mut end = TRANSCRIPT_FIELD_CAP;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…[截断]", &text[..end])
}

#[derive(Clone)]
pub struct SessionStore {
    root: PathBuf,
}

impl SessionStore {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn task_dir(&self, task_id: &str) -> PathBuf {
        self.root.join(sanitize_task_segment(task_id))
    }

    pub fn start(&self, record: DelegationSessionRecord) -> Option<SessionRecorder> {
        let dir = self.task_dir(&record.task_id);
        if let Err(e) = fs::create_dir_all(&dir) {
            tracing::warn!("delegation record dir create failed: {e}");
            return None;
        }
        let mut record = record;
        record.transcript_path = Some(dir.join("transcript.jsonl").to_string_lossy().into_owned());
        let recorder = SessionRecorder {
            record_path: dir.join("record.json"),
            transcript_path: dir.join("transcript.jsonl"),
            record: Mutex::new(record),
            truncated: AtomicBool::new(false),
            seq: AtomicU64::new(0),
        };
        recorder.persist();
        Some(recorder)
    }

    pub fn get(&self, task_id: &str) -> Option<DelegationSessionRecord> {
        let path = self.task_dir(task_id).join("record.json");
        let text = fs::read_to_string(path).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// 全量档案（按 started_at 倒序）。损坏/不兼容的记录跳过并记日志，不拖垮列表。
    pub fn list(&self, limit: usize) -> Vec<DelegationSessionRecord> {
        let mut records = Vec::new();
        let entries = match fs::read_dir(&self.root) {
            Ok(e) => e,
            Err(_) => return records,
        };
        for entry in entries.flatten() {
            let path = entry.path().join("record.json");
            let text = match fs::read_to_string(&path) {
                Ok(t) => t,
                Err(_) => continue,
            };
            match serde_json::from_str::<DelegationSessionRecord>(&text) {
                Ok(r) => records.push(r),
                Err(e) => tracing::warn!("skip damaged delegation record {:?}: {e}", path),
            }
        }
        records.sort_by(|a, b| b.started_at.cmp(&a.started_at));
        records.truncate(limit);
        records
    }

    pub fn read_transcript(&self, task_id: &str, max_bytes: usize) -> Option<String> {
        let path = self.task_dir(task_id).join("transcript.jsonl");
        let data = fs::read(&path).ok()?;
        let start = data.len().saturating_sub(max_bytes);
        let slice = &data[start..];
        Some(String::from_utf8_lossy(slice).into_owned())
    }
}

pub struct SessionRecorder {
    record_path: PathBuf,
    transcript_path: PathBuf,
    record: Mutex<DelegationSessionRecord>,
    truncated: AtomicBool,
    seq: AtomicU64,
}

impl SessionRecorder {
    pub fn next_seq(&self) -> u64 {
        self.seq.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn snapshot(&self) -> DelegationSessionRecord {
        self.record
            .lock()
            .map(|r| r.clone())
            .unwrap_or_else(|poison| poison.into_inner().clone())
    }

    pub fn set_native(&self, native: &NativeSessionRef) {
        {
            let mut guard = match self.record.lock() {
                Ok(g) => g,
                Err(poison) => poison.into_inner(),
            };
            if let Some(id) = &native.native_session_id {
                if yeli_protocol::is_safe_native_id(id) {
                    guard.native_session_id = Some(id.clone());
                } else {
                    tracing::warn!("reject unsafe native session id from bridge");
                }
            }
            if let Some(id) = &native.background_id {
                if yeli_protocol::is_safe_native_id(id) {
                    guard.native_background_id = Some(id.clone());
                }
            }
            if let Some(path) = &native.log_path {
                guard.native_log_path = Some(truncate_field(path));
            }
            if guard.transcript_path.is_none() {
                guard.transcript_path = Some(self.transcript_path.to_string_lossy().into_owned());
            }
        }
        self.persist();
    }

    pub fn append_transcript(&self, event: &TaskTranscriptEvent) {
        if self.truncated.load(Ordering::Relaxed) {
            return;
        }
        if let Ok(meta) = fs::metadata(&self.transcript_path) {
            if meta.len() >= TRANSCRIPT_CAP_BYTES {
                self.truncated.store(true, Ordering::Relaxed);
                tracing::warn!("delegation transcript cap reached, stop appending");
                return;
            }
        }
        let mut line = match serde_json::to_string(event) {
            Ok(l) => l,
            Err(_) => return,
        };
        // 一次写整行（含换行）：分两次写时第二次失败会留下没有换行的半行，下一条被粘到同一行。
        line.push('\n');
        if let Ok(mut file) = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.transcript_path)
        {
            if let Err(e) = file.write_all(line.as_bytes()) {
                tracing::warn!("delegation transcript append failed: {e}");
            }
        }
    }

    pub fn set_status(&self, status: &str) {
        {
            let mut guard = match self.record.lock() {
                Ok(g) => g,
                Err(poison) => poison.into_inner(),
            };
            guard.status = status.to_string();
            if guard.transcript_path.is_none() {
                guard.transcript_path = Some(self.transcript_path.to_string_lossy().into_owned());
            }
        }
        self.persist();
    }

    pub fn finish(&self, outcome: &RecordOutcome<'_>, finished_at: u64) {
        {
            let mut guard = match self.record.lock() {
                Ok(g) => g,
                Err(poison) => poison.into_inner(),
            };
            guard.status = outcome.status.to_string();
            guard.finished_at = Some(finished_at);
            if let Some(s) = outcome.summary {
                // 正常终态的 summary 已在 delegation_report 脱敏；launch 失败传的是原始报错，这里统一兜住
                guard.summary = Some(truncate_field(&crate::redact_log_message(s)));
            }
            guard.errors = capped_errors(outcome.errors);
            guard.diagnostic = outcome.diagnostic.map(truncate_field);
            guard.failure_stage = outcome.failure_stage.map(str::to_owned);
            if guard.transcript_path.is_none() {
                guard.transcript_path = Some(self.transcript_path.to_string_lossy().into_owned());
            }
        }
        self.persist();
    }

    fn persist(&self) {
        let snapshot = self.snapshot();
        let json = match serde_json::to_string_pretty(&snapshot) {
            Ok(j) => j,
            Err(e) => {
                tracing::warn!("delegation record serialize failed: {e}");
                return;
            }
        };
        let tmp = self.record_path.with_extension("json.tmp");
        if let Err(e) = fs::write(&tmp, json) {
            tracing::warn!("delegation record tmp write failed: {e}");
            return;
        }
        if let Err(e) = fs::rename(&tmp, &self.record_path) {
            // rename 失败（std rename 本会直接替换已存在的目标；失败多半是别的句柄不让删）→ 退化为先删后改名。
            crate::fs_discard::remove_file_logged(&self.record_path, "旧 record.json ");
            if let Err(e2) = fs::rename(&tmp, &self.record_path) {
                tracing::warn!("delegation record rename failed: {e} / {e2}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(task_id: &str) -> DelegationSessionRecord {
        DelegationSessionRecord {
            task_id: task_id.into(),
            session_id: "s".into(),
            origin_thread_id: None,
            adapter_name: "opencode".into(),
            objective: "obj".into(),
            workspace_root: "D:/w".into(),
            status: "running".into(),
            started_at: 1,
            finished_at: None,
            native_session_id: None,
            native_background_id: None,
            native_log_path: None,
            summary: None,
            transcript_path: None,
            errors: vec![],
            diagnostic: None,
            failure_stage: None,
        }
    }

    #[test]
    fn task_segment_blocks_traversal() {
        let evil = sanitize_task_segment("../../etc");
        assert!(!evil.contains(".."), "不得保留穿越片段: {evil}");
        assert!(!evil.contains('/') && !evil.contains('\\'));
        assert_eq!(sanitize_task_segment(""), "task");
        assert!(sanitize_task_segment(&"x".repeat(500)).len() <= 113);
        assert_ne!(sanitize_task_segment("a/b"), sanitize_task_segment("a_b"));
        assert_ne!(sanitize_task_segment("a/b"), sanitize_task_segment("a\\b"));
        assert_eq!(sanitize_task_segment("normal-task_1"), "normal-task_1");
    }

    #[test]
    fn record_roundtrip_and_native_binding() {
        let tmp = tempfile::tempdir().unwrap();
        let store = SessionStore::new(tmp.path().to_path_buf());
        let rec = store.start(record("T1")).unwrap();
        rec.set_native(&NativeSessionRef {
            native_session_id: Some("ses_123".into()),
            background_id: Some("bg_123".into()),
            log_path: Some("D:/log.jsonl".into()),
            live_url: Some("http://opencode:pw@127.0.0.1:1/".into()),
        });
        rec.append_transcript(&TaskTranscriptEvent {
            task_id: "T1".into(),
            session_id: "s".into(),
            seq: 1,
            kind: "text".into(),
            text: Some("hello".into()),
            tool_call_id: None,
            title: None,
            status: None,
            input: None,
            output: None,
        });
        rec.finish(
            &RecordOutcome {
                status: "completed",
                summary: Some("done"),
                errors: &[],
                diagnostic: None,
                failure_stage: None,
            },
            2,
        );

        let loaded = store.get("T1").unwrap();
        assert_eq!(loaded.status, "completed");
        assert!(loaded.errors.is_empty());
        assert_eq!(loaded.failure_stage, None);
        assert_eq!(loaded.native_session_id.as_deref(), Some("ses_123"));
        assert_eq!(loaded.native_background_id.as_deref(), Some("bg_123"));
        assert_eq!(loaded.summary.as_deref(), Some("done"));
        // live_url 绝不落盘
        let raw = std::fs::read_to_string(store.task_dir("T1").join("record.json")).unwrap();
        assert!(!raw.contains("live_url"));
        assert!(!raw.contains("opencode:pw"));
        let transcript = store.read_transcript("T1", 4096).unwrap();
        assert!(transcript.contains("hello"));
        assert_eq!(store.list(10).len(), 1);
    }

    #[test]
    fn failed_finish_persists_errors_diagnostic_and_stage() {
        let tmp = tempfile::tempdir().unwrap();
        let store = SessionStore::new(tmp.path().to_path_buf());
        let rec = store.start(record("T3")).unwrap();
        let mut result = DelegationResult::failure_with_diagnostic(
            "Claude CLI 未返回 result 即退出（exit code: 1）",
            (0..30).map(|i| format!("err-{i}")).collect(),
            "stderr: not logged in",
        );
        result
            .errors
            .insert(0, "x".repeat(TRANSCRIPT_FIELD_CAP + 10));
        result
            .errors
            .insert(1, "auth failed: token=not-a-real-value".into());
        rec.finish(
            &RecordOutcome::from_result("failed", &result, Some("runtime")),
            9,
        );

        let loaded = store.get("T3").unwrap();
        assert_eq!(loaded.status, "failed");
        assert_eq!(loaded.finished_at, Some(9));
        assert_eq!(loaded.failure_stage.as_deref(), Some("runtime"));
        assert_eq!(loaded.diagnostic.as_deref(), Some("stderr: not logged in"));
        assert_eq!(loaded.errors.len(), RECORD_ERRORS_CAP, "错误条数有界");
        assert!(loaded.errors[0].ends_with("…[截断]"), "单条长度有界");
        assert!(
            !loaded.errors[1].contains("not-a-real-value"),
            "errors 落盘前脱敏: {}",
            loaded.errors[1]
        );
        assert_eq!(loaded.errors[2], "err-0");
        assert!(loaded.summary.unwrap().contains("exit code: 1"));
    }

    #[test]
    fn record_without_failure_fields_still_parses() {
        // 字段全部 serde default：本版本之前落盘的 record.json 仍能列出。
        let tmp = tempfile::tempdir().unwrap();
        let store = SessionStore::new(tmp.path().to_path_buf());
        std::fs::create_dir_all(store.task_dir("old")).unwrap();
        std::fs::write(
            store.task_dir("old").join("record.json"),
            r#"{"task_id":"old","session_id":"s","adapter_name":"claude","objective":"o","workspace_root":"D:/w","status":"failed","started_at":1}"#,
        )
        .unwrap();
        let loaded = store.get("old").unwrap();
        assert!(loaded.errors.is_empty());
        assert_eq!(loaded.diagnostic, None);
        assert_eq!(loaded.failure_stage, None);
    }

    #[test]
    fn unsafe_native_id_is_ignored() {
        let tmp = tempfile::tempdir().unwrap();
        let store = SessionStore::new(tmp.path().to_path_buf());
        let rec = store.start(record("T2")).unwrap();
        rec.set_native(&NativeSessionRef {
            native_session_id: Some("../evil".into()),
            background_id: Some("bad;command".into()),
            log_path: None,
            live_url: None,
        });
        assert_eq!(store.get("T2").unwrap().native_session_id, None);
        assert_eq!(store.get("T2").unwrap().native_background_id, None);
    }

    #[test]
    fn damaged_record_is_skipped_not_fatal() {
        let tmp = tempfile::tempdir().unwrap();
        let store = SessionStore::new(tmp.path().to_path_buf());
        std::fs::create_dir_all(store.task_dir("bad")).unwrap();
        std::fs::write(store.task_dir("bad").join("record.json"), "{not json").unwrap();
        store.start(record("good")).unwrap();
        let list = store.list(10);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].task_id, "good");
    }
}
