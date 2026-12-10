//! yeli-protocol — 跨消费者纯契约层（对齐 codex-rs `protocol` crate 定位）
//!
//! 分层（2026-08-24 骨架对齐）：
//!   yeli-protocol（本 crate）→ yeli-core（agent 核心）→ yeli（Tauri app 壳）
//!
//! 收录标准：**零 tauri / 零 tokio / 零 IO** 的纯 serde 契约类型——任何 host
//! （Tauri 前端桥、A2A HTTP server、未来的 CLI/headless 测试驱动）都可消费。
//! 当前承载委托协议契约（TaskBriefing / DelegationResult 家族）。
//!
//! 注意：TS 绑定统一导出至 `src-tauri/bindings/`（前端唯一消费目录）——
//! 由 src-tauri/.cargo/config.toml 的 `[env] TS_RS_EXPORT_DIR` 全局指定。
//! 不用 `export_to` 相对路径：它相对 TS_RS_EXPORT_DIR 解析，未设变量时
//! （cargo test）会逃逸到 crates/bindings/，设变量后又会逃逸到仓库根 bindings/。

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Duration;
use ts_rs::TS;

// ─── 委托任务简报 ────────────────────────────────────────────────

/// 由 TS 侧组装、Rust 侧消费的委托任务描述
#[derive(Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct TaskBriefing {
    /// 任务 ID（如 "T1.2"）
    pub task_id: String,
    /// 会话 ID
    pub session_id: String,
    /// 任务目标（一句话）
    pub objective: String,
    /// 从 checkpoint/MEMORY 摘取的上下文摘要
    pub context_excerpt: String,
    /// 工作区根路径
    pub workspace_root: PathBuf,
    /// 禁止修改的路径列表
    pub forbidden_paths: Vec<PathBuf>,
    /// 超时时间（秒）
    #[ts(type = "number")] // u64 → TS number (JSON safe)
    pub timeout_secs: u64,
    /// adapter 可执行文件路径，非空时优先于环境变量
    pub adapter_cmd: Option<String>,
    /// 只读查询/统计/核实类任务：委派提示词改用轻量只读模板（省略并行告警、禁改列表与五段式汇报）。
    /// 不放宽权限：`forbidden_paths` 仍由权限策略强制执行。
    #[serde(default)]
    pub read_only: bool,
}

impl TaskBriefing {
    pub fn timeout(&self) -> Duration {
        Duration::from_secs(self.timeout_secs)
    }
}

// ─── 外部 Agent 原生会话引用 ─────────────────────────────────────

/// 外部 agent 自己维护的会话标识。由 SDK 桥接进程上报，**不含任何打开命令**——
/// 打开方式由 Rust 侧按 adapter 白名单推导，杜绝子进程注入任意可执行命令。
#[derive(Clone, Debug, Default, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct NativeSessionRef {
    /// 外部 agent 的原生 session/thread id（opencode sessionID / claude session_id /
    /// codex thread_id / dsh session id）。只接受受限字符集，见 `is_safe_native_id`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_id: Option<String>,
    /// 外部 agent 的原生日志/会话文件绝对路径（若可定位）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_path: Option<String>,
    /// 仅内存使用、**不落盘**的实时界面地址（opencode serve 的 127.0.0.1 URL）。
    /// 可能携带一次性配对 token，属于本机回环临时秘密；持久化记录里永不出现。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_url: Option<String>,
}

/// 原生 session id 白名单：防参数注入/路径穿越（该值随后会进 CLI 参数与文件路径）。
pub fn is_safe_native_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        // 首字符禁止 '-'（防被当成 CLI flag）与 '.'（防相对路径/隐藏文件语义）
        && !id.starts_with(['-', '.'])
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        && !id.contains("..")
}

/// 实时界面 URL 只接受本机回环 http(s)，避免把任意外部链接当成“任务界面”打开。
pub fn is_loopback_url(url: &str) -> bool {
    if url
        .chars()
        .any(|c| c == '\\' || c.is_control() || c.is_whitespace())
    {
        return false;
    }
    let lower = url.to_ascii_lowercase();
    let rest = match lower.strip_prefix("http://") {
        Some(r) => r,
        None => match lower.strip_prefix("https://") {
            Some(r) => r,
            None => return false,
        },
    };
    // 允许 userinfo（opencode 一次性 Basic 凭据），取 '@' 之后的 host 段。
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.rsplit('@').next().unwrap_or_default();
    let hostname = if let Some(bracketed) = host.strip_prefix('[') {
        bracketed.split(']').next().unwrap_or_default()
    } else {
        host.split(':').next().unwrap_or_default()
    };
    matches!(hostname, "127.0.0.1" | "localhost" | "::1")
}

// ─── 委托会话记录（落盘 + Agent 空间展示）─────────────────────────

/// 一次委托的持久化档案：YELI 会话记录 + 外部 agent 原生会话指针。
/// `live_url` 刻意不在本结构内——它是内存态临时秘密。
#[derive(Clone, Debug, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct DelegationSessionRecord {
    pub task_id: String,
    /// YELI 内部会话 id（不是外部 agent 的 session id）
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_thread_id: Option<String>,
    pub adapter_name: String,
    pub objective: String,
    pub workspace_root: String,
    /// running | completed | failed | timeout | cancelled
    pub status: String,
    #[ts(type = "number")]
    pub started_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number", optional)]
    pub finished_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_background_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_log_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// YELI 侧结构化实时记录（JSONL）绝对路径
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript_path: Option<String>,
    /// 终态错误列表（`DelegationResult.errors`）；运行中/成功为空
    #[serde(default)]
    pub errors: Vec<String>,
    /// 运行时失败归因（`DelegationResult.diagnostic`，已脱敏、≤4KB）；正常完成为 None
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub diagnostic: Option<String>,
    /// 终止阶段：dispatch（派发前校验失败，未拉起进程）| launch（进程/握手失败）|
    /// runtime（执行中失败）| timeout | cancelled；运行中/成功为 None
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub failure_stage: Option<String>,
}

/// “打开原生界面”动作描述。kind:
/// - terminal：前端在 agent-space 内嵌 PTY 中运行 program+args（agent 自带 TUI）
/// - url：前端用系统浏览器打开本机回环实时界面
/// - app：Rust 已直接拉起桌面应用（launched=true），前端只需提示
#[derive(Clone, Debug, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct OpenNativeHint {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default)]
    pub launched: bool,
    pub note: String,
}

// ─── 委托结果 ────────────────────────────────────────────────────

/// 外部助手执行结果
#[derive(Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct DelegationResult {
    pub status: DelegationStatus,
    pub summary: String,
    /// ⚠️ **ACP 路径当前恒为空**（从未被填充）。字段语义是「文件**确实**发生了变化」——
    /// 需要 diff / 快照 / 版本控制证据才能填。拿不到这种证据时**不得**用本字段承载
    /// 「agent 发起了对某目标的写操作」这类**意图**：那是另一层概念（Runtime 侧
    /// `MutationAttempt`，见 `orchestrator/subagent_attempts.rs`），两者不可互相冒充。
    /// 详见 `docs/Agent Loop 上移设计.md` §0.2 ①。
    pub file_changes: Vec<FileChange>,
    pub errors: Vec<String>,
    /// 原始日志文件路径（若有）
    pub raw_log_path: Option<String>,
    /// 物理越界文件列表（Rust 侧填充，TS 侧消费）
    ///
    /// 语义 = **越界的 mutation「尝试」目标**，**不保证文件真实发生了变化**（即与
    /// `file_changes` 是两种不同的断言）。名称为 TS 导出契约，历史上如此，**不重命名**。
    pub boundary_violations: Vec<String>,
    /// ACP stop reason："end_turn" | "cancelled" | "max_tokens" | ...（旧 adapter 路径为 None）
    pub stop_reason: Option<String>,
    /// 诊断信息（对齐 dsh SubagentResult.diagnostic）：harness 侧撰写的失败/异常详情，
    /// 已脱敏（token/密钥形态 → ***REDACTED***）且 ≤4096 字节。与 summary 的区别：
    /// summary 是 agent 的产出文本（给 LLM/用户看的汇报），diagnostic 是运行时的
    /// 失败归因（给排查者看的）——launch 失败、超时、协议错误、失败类 stop_reason
    /// 时填充；正常完成不填（None）。旧 payload 缺省为 None（serde default 兼容）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostic: Option<String>,
}

// ponytail: constructor helpers reduce 10 identical struct literals to one-liners
impl DelegationResult {
    pub fn success(summary: impl Into<String>, file_changes: Vec<FileChange>) -> Self {
        Self {
            status: DelegationStatus::Success,
            summary: summary.into(),
            file_changes,
            errors: vec![],
            raw_log_path: None,
            boundary_violations: vec![],
            stop_reason: None,
            diagnostic: None,
        }
    }

    pub fn failure(summary: impl Into<String>, errors: Vec<String>) -> Self {
        Self {
            status: DelegationStatus::Failure,
            summary: summary.into(),
            file_changes: vec![],
            errors,
            raw_log_path: None,
            boundary_violations: vec![],
            stop_reason: None,
            diagnostic: None,
        }
    }

    /// 带 diagnostic 的失败构造：诊断文本调用方先经 process_manager::redact_diagnostic
    /// 脱敏（token/密钥 → ***REDACTED***，≤4096 字节）再传入。
    pub fn failure_with_diagnostic(
        summary: impl Into<String>,
        errors: Vec<String>,
        diagnostic: impl Into<String>,
    ) -> Self {
        let mut r = Self::failure(summary, errors);
        r.diagnostic = Some(diagnostic.into());
        r
    }

    pub fn timeout(message: impl Into<String>) -> Self {
        let msg = message.into();
        Self {
            status: DelegationStatus::Timeout,
            summary: msg.clone(),
            file_changes: vec![],
            errors: vec![msg],
            raw_log_path: None,
            boundary_violations: vec![],
            stop_reason: None,
            diagnostic: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, TS)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum DelegationStatus {
    Success,
    Failure,
    Timeout,
    Cancelled,
}

#[derive(Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct FileChange {
    pub path: String,
    pub change_type: ChangeType,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum ChangeType {
    Created,
    Modified,
    Deleted,
}

// ─── 外部任务句柄（TS 可见）──────────────────────────────────────

#[derive(Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct ExternalTaskHandle {
    pub task_id: String,
    pub adapter_name: String,
    pub session_id: String,
    #[ts(type = "number")] // u64 → TS number (JSON safe)
    pub started_at: u64,
}

// ─── 事件载荷（emit 给 TS）─────────────────────────────────────

#[derive(Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct TaskStatusEvent {
    pub task_id: String,
    pub adapter_name: String,
    pub session_id: String,
    /// 宿主在任务启动时捕获的真实逻辑线程；缺省表示未绑定，不从模型/IPC 参数推断。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub origin_thread_id: Option<String>,
    pub status: String,
    pub summary: Option<String>,
    pub result: Option<DelegationResult>,
    /// 取消来源（D8 2026-08-13）："user" | "system" | "shutdown"；非取消终态为 None。
    /// NotificationDrainer 过滤规则：`!(status == "cancelled" && cancel_source == "user")`——
    /// 用户主动取消不触发隐藏汇报（写历史但不生成 LLM 回合）。
    /// 超时路径不经过 "cancelled" 状态（走 timeout 事件），故过滤只作用于真正的取消终态。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancel_source: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_task_briefing_serde_roundtrip() {
        let briefing = TaskBriefing {
            task_id: "T1.2".into(),
            session_id: "sess-abc".into(),
            objective: "fix login page".into(),
            context_excerpt: "Login.vue has flex issue".into(),
            workspace_root: PathBuf::from("/home/user/project"),
            forbidden_paths: vec![PathBuf::from("/home/user/project/secrets")],
            timeout_secs: 300,
            adapter_cmd: Some("opencode".into()),
            read_only: true,
        };

        let json = serde_json::to_string(&briefing).unwrap();
        let parsed: TaskBriefing = serde_json::from_str(&json).unwrap();

        assert_eq!(parsed.task_id, "T1.2");
        assert_eq!(parsed.session_id, "sess-abc");
        assert_eq!(parsed.timeout_secs, 300);
        assert_eq!(parsed.adapter_cmd, Some("opencode".into()));
        assert_eq!(parsed.forbidden_paths.len(), 1);
        assert!(parsed.read_only);
    }

    #[test]
    fn test_delegation_result_serde_roundtrip() {
        let result = DelegationResult {
            status: DelegationStatus::Success,
            summary: "all done".into(),
            file_changes: vec![FileChange {
                path: "src/Login.vue".into(),
                change_type: ChangeType::Modified,
            }],
            errors: vec![],
            raw_log_path: Some("/tmp/log.txt".into()),
            boundary_violations: vec![],
            stop_reason: Some("end_turn".into()),
            diagnostic: None,
        };

        let json = serde_json::to_string(&result).unwrap();
        let parsed: DelegationResult = serde_json::from_str(&json).unwrap();

        assert_eq!(parsed.status, DelegationStatus::Success);
        assert_eq!(parsed.file_changes.len(), 1);
        assert_eq!(parsed.raw_log_path, Some("/tmp/log.txt".into()));
        assert_eq!(parsed.stop_reason, Some("end_turn".into()));
        assert_eq!(parsed.diagnostic, None);
    }

    /// diagnostic wire 兼容（对齐 dsh）：旧 payload 无 diagnostic 字段 → 反序列化为 None；
    /// 新 payload skip_serializing_if(none) 不产生字段；有值时 roundtrip 保留。
    #[test]
    fn test_delegation_result_diagnostic_wire_compat() {
        let legacy: DelegationResult = serde_json::from_value(serde_json::json!({
            "status": "failure",
            "summary": "boom",
            "file_changes": [],
            "errors": ["boom"],
            "raw_log_path": null,
            "boundary_violations": [],
            "stop_reason": null
        }))
        .unwrap();
        assert_eq!(legacy.diagnostic, None, "旧 payload 缺省字段应为 None");

        let with_diag = DelegationResult::failure_with_diagnostic(
            "stop_reason: max_tokens",
            vec!["max_tokens".into()],
            "budget exhausted at turn 7",
        );
        assert_eq!(
            with_diag.diagnostic.as_deref(),
            Some("budget exhausted at turn 7")
        );
        let json = serde_json::to_string(&with_diag).unwrap();
        assert!(json.contains("diagnostic"), "有值时序列化应含字段: {json}");
        let parsed: DelegationResult = serde_json::from_str(&json).unwrap();
        assert_eq!(
            parsed.diagnostic.as_deref(),
            Some("budget exhausted at turn 7")
        );

        let none_json = serde_json::to_string(&DelegationResult::success("ok", vec![])).unwrap();
        assert!(
            !none_json.contains("diagnostic"),
            "None 时不应序列化字段: {none_json}"
        );
    }

    #[test]
    fn test_delegation_status_snake_case() {
        let json = serde_json::to_string(&DelegationStatus::Success).unwrap();
        assert_eq!(json, "\"success\"");
        let json = serde_json::to_string(&DelegationStatus::Failure).unwrap();
        assert_eq!(json, "\"failure\"");
    }

    #[test]
    fn test_task_status_event_cancel_source_wire_compat() {
        // 前端/下游缺省字段 → cancel_source = None（旧 payload 兼容）
        let ev: TaskStatusEvent = serde_json::from_value(serde_json::json!({
            "task_id": "T1",
            "adapter_name": "opencode",
            "session_id": "s1",
            "status": "cancelled",
            "summary": null,
            "result": null
        }))
        .unwrap();
        assert_eq!(ev.cancel_source, None);

        // 显式 cancel_source（D8 过滤：用户主动取消不触发隐藏汇报）
        let ev_user: TaskStatusEvent = serde_json::from_value(serde_json::json!({
            "task_id": "T1",
            "adapter_name": "opencode",
            "session_id": "s1",
            "status": "cancelled",
            "summary": null,
            "result": null,
            "cancel_source": "user"
        }))
        .unwrap();
        assert_eq!(ev_user.cancel_source.as_deref(), Some("user"));
    }

    #[test]
    fn test_task_status_event_origin_thread_id_wire_compat() {
        let legacy = serde_json::json!({
            "task_id": "T1",
            "adapter_name": "opencode",
            "session_id": "shared-session",
            "status": "completed",
            "summary": null,
            "result": null
        });
        let mut event: TaskStatusEvent = serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!(event.origin_thread_id, None, "旧 payload 缺省为 None");
        assert_eq!(serde_json::to_value(&event).unwrap(), legacy);

        let mut explicit_null = legacy.clone();
        explicit_null["origin_thread_id"] = serde_json::Value::Null;
        let parsed: TaskStatusEvent = serde_json::from_value(explicit_null).unwrap();
        assert_eq!(parsed.origin_thread_id, None);
        assert_eq!(serde_json::to_value(parsed).unwrap(), legacy);

        event.origin_thread_id = Some("logical-thread-a".into());
        let wire = serde_json::to_value(&event).unwrap();
        assert_eq!(wire["origin_thread_id"], "logical-thread-a");
        let parsed: TaskStatusEvent = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(parsed.origin_thread_id.as_deref(), Some("logical-thread-a"));
        assert_eq!(parsed.session_id, "shared-session");
        assert_eq!(serde_json::to_value(parsed).unwrap(), wire);
    }

    #[test]
    fn test_task_status_event_origin_thread_id_is_optional_in_ts() {
        let declaration = TaskStatusEvent::decl();
        assert!(
            declaration.contains("origin_thread_id?: string"),
            "{declaration}"
        );
    }

    #[test]
    fn test_task_briefing_does_not_accept_origin_thread_id() {
        let briefing: TaskBriefing = serde_json::from_value(serde_json::json!({
            "task_id": "T1",
            "session_id": "shared-session",
            "objective": "test",
            "context_excerpt": "",
            "workspace_root": "/tmp",
            "forbidden_paths": [],
            "timeout_secs": 60,
            "adapter_cmd": null,
            "origin_thread_id": "forged-by-caller"
        }))
        .unwrap();
        assert!(!briefing.read_only, "缺省 read_only 即写改任务");
        assert!(serde_json::to_value(briefing)
            .unwrap()
            .get("origin_thread_id")
            .is_none());
        assert!(!TaskBriefing::decl().contains("origin_thread_id"));
    }

    #[test]
    fn test_task_briefing_timeout_duration() {
        let b = TaskBriefing {
            task_id: "T1".into(),
            session_id: "s1".into(),
            objective: "test".into(),
            context_excerpt: String::new(),
            workspace_root: PathBuf::from("/tmp"),
            forbidden_paths: vec![],
            timeout_secs: 60,
            adapter_cmd: None,
            read_only: false,
        };
        assert_eq!(b.timeout(), std::time::Duration::from_secs(60));
    }

    #[test]
    fn native_id_rejects_injection_and_traversal() {
        for ok in ["ses_01", "abc-DEF.123", "6ae8257c5385e241ac9aff94"] {
            assert!(is_safe_native_id(ok), "应接受: {ok}");
        }
        for bad in [
            "",
            "a b",
            "--resume",
            "../etc",
            "a/b",
            "a\\b",
            "id;rm -rf",
            "id\"--flag",
            &"x".repeat(129),
        ] {
            assert!(!is_safe_native_id(bad), "应拒绝: {bad}");
        }
    }

    #[test]
    fn live_url_only_loopback() {
        assert!(is_loopback_url("http://127.0.0.1:4096/"));
        assert!(is_loopback_url(
            "http://opencode:secret@127.0.0.1:4096/?session=abc"
        ));
        assert!(is_loopback_url("https://localhost:8443/ui"));
        assert!(is_loopback_url("http://[::1]:4096/ui"));
        assert!(is_loopback_url("http://opencode:secret@[::1]:4096/ui"));
        for bad in [
            "http://evil.example.com/",
            "file:///C:/Windows/system.ini",
            "javascript:alert(1)",
            "http://127.0.0.1.evil.com/",
            "http://127.0.0.1@evil.com/",
            "http://evil.example.com/path@127.0.0.1/",
            "http://evil.example.com/?next=@localhost/",
            "http://evil.example.com\\\\@127.0.0.1/",
            "http://127.0.0.1/\n",
            "not a url",
        ] {
            assert!(!is_loopback_url(bad), "应拒绝: {bad}");
        }
    }

    #[test]
    fn session_record_never_serializes_live_url() {
        // NativeSessionRef.live_url 只走内存事件，DelegationSessionRecord 无该字段。
        let record = DelegationSessionRecord {
            task_id: "T1".into(),
            session_id: "s".into(),
            origin_thread_id: None,
            adapter_name: "opencode".into(),
            objective: "o".into(),
            workspace_root: "D:/w".into(),
            status: "running".into(),
            started_at: 1,
            finished_at: None,
            native_session_id: Some("abc".into()),
            native_background_id: Some("bg_123".into()),
            native_log_path: None,
            summary: None,
            transcript_path: None,
            errors: vec![],
            diagnostic: None,
            failure_stage: None,
        };
        let json = serde_json::to_string(&record).unwrap();
        assert!(!json.contains("live_url"));
        assert!(!DelegationSessionRecord::decl().contains("live_url"));
    }
}
