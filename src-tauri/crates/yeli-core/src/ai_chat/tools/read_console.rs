// L3 Agent 核心 — `read_console` 日志自省工具（只读）
// 职责: 维护 Rust 侧有界日志环形缓冲（500 条），并把前端上报日志与 emit_log 汇入同一处，
//       供模型按 level / query / limit 检索最近日志。
// 约束: 写入前统一走 `sanitize_log_message`（redact_log_message + 2000 字截断）；环形缓冲全局线程安全。

use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};

use super::{ToolMeta, TOOL_TIMEOUT_FAST_SECS};
use crate::ai_chat::types::{DangerLevel, ToolDefinition};

/// 环形缓冲容量上限。
const RING_CAPACITY: usize = 500;
/// 单条日志字符上限（与 `sanitize_log_message` 的 MAX_LEN 对齐）。
const MESSAGE_MAX_CHARS: usize = 2000;
/// 默认返回条数 / 最大返回条数。
const DEFAULT_LIMIT: usize = 50;
const MAX_LIMIT: usize = 200;

#[derive(Clone, Debug)]
pub struct ConsoleLogEntry {
    pub time: String,
    pub level: String,
    pub source: String,
    pub message: String,
}

static CONSOLE_LOGS: OnceLock<Mutex<VecDeque<ConsoleLogEntry>>> = OnceLock::new();

fn ring() -> &'static Mutex<VecDeque<ConsoleLogEntry>> {
    CONSOLE_LOGS.get_or_init(|| Mutex::new(VecDeque::with_capacity(RING_CAPACITY)))
}

fn lock_ring() -> std::sync::MutexGuard<'static, VecDeque<ConsoleLogEntry>> {
    ring().lock().unwrap_or_else(|e| e.into_inner())
}

fn normalize_level(raw: &str) -> String {
    let l = raw.trim().to_ascii_lowercase();
    match l.as_str() {
        "" => "info".to_string(),
        "warning" => "warn".to_string(),
        other => other.to_string(),
    }
}

fn redact_and_truncate(message: &str) -> String {
    let s = crate::redact_log_message(message);
    if s.chars().count() > MESSAGE_MAX_CHARS {
        let mut out: String = s.chars().take(MESSAGE_MAX_CHARS).collect();
        out.push_str("...[truncated]");
        out
    } else {
        s
    }
}

/// 写入一条日志到全局环形缓冲（超出 500 条淘汰最旧条目）。
pub fn push_log(level: &str, source: &str, message: &str) {
    let entry = ConsoleLogEntry {
        time: chrono::Local::now().format("%H:%M:%S%.3f").to_string(),
        level: normalize_level(level),
        source: source.trim().to_string(),
        message: redact_and_truncate(message),
    };
    let mut logs = lock_ring();
    if logs.len() >= RING_CAPACITY {
        logs.pop_front();
    }
    logs.push_back(entry);
}

/// 读取环形缓冲当前快照（按时间正序）。
pub fn snapshot() -> Vec<ConsoleLogEntry> {
    lock_ring().iter().cloned().collect()
}

/// 测试用：清空环形缓冲。
#[cfg(test)]
pub(crate) fn clear_for_test() {
    lock_ring().clear();
}

#[cfg(test)]
pub(crate) static TEST_RING_LOCK: Mutex<()> = Mutex::new(());

pub(super) const META: ToolMeta = ToolMeta {
    name: "read_console",
    danger: DangerLevel::Safe,
    concurrent: true,
    report_safe: true,
    minimal: true,
    builtin: true,
    timeout_secs: TOOL_TIMEOUT_FAST_SECS,
    retry_on_timeout: false,
    irreversible: false,
};

pub fn tool_definition() -> ToolDefinition {
    ToolDefinition {
        name: "read_console".into(),
        description: "读取应用最近日志（Rust 运行时日志与前端 error/warning 合流，最多保留 500 条），用于排查报错原因。参数均可选：level 过滤级别（all/error/warn/info/debug，缺省 all，兼容 warning 写法）；query 对来源与消息做大小写不敏感子串过滤；limit 返回最近条数（缺省 50，最大 200）。按时间正序输出，末尾附命中/缓冲统计。".into(),
        input_schema: serde_json::json!({"type":"object","properties":{
            "level":{"type":"string","enum":["all","error","warn","info","debug"],"description":"日志级别过滤（缺省 all；warning 视同 warn）","default":"all"},
            "query":{"type":"string","description":"关键词过滤（匹配 source 与 message，大小写不敏感）"},
            "limit":{"type":"integer","minimum":1,"maximum":200,"description":"返回最近条数（缺省 50，最大 200）","default":50}
        },"required":[]}),
        output_schema: None,
        danger_level: DangerLevel::Safe,
    }
}

fn format_entries(
    entries: &[ConsoleLogEntry],
    level: &str,
    query: &str,
    limit: usize,
) -> Result<String, String> {
    let level_filter = match level.trim().to_ascii_lowercase().as_str() {
        "" | "all" => None,
        "warn" | "warning" => Some("warn"),
        "error" => Some("error"),
        "info" => Some("info"),
        "debug" => Some("debug"),
        other => {
            return Err(format!(
                "未知 level: {other}（支持 all / error / warn / info / debug）"
            ))
        }
    };
    let q = query.trim().to_lowercase();
    let matched: Vec<&ConsoleLogEntry> = entries
        .iter()
        .filter(|e| level_filter.is_none_or(|want| e.level == want))
        .filter(|e| {
            q.is_empty()
                || e.source.to_lowercase().contains(&q)
                || e.message.to_lowercase().contains(&q)
        })
        .collect();
    let total = entries.len();
    if matched.is_empty() {
        return Ok(format!("未找到匹配的日志（缓冲共 {total} 条）"));
    }
    let skip = matched.len().saturating_sub(limit);
    let shown = &matched[skip..];
    let mut out = String::new();
    for e in shown {
        out.push_str(&format!(
            "[{}] [{}] [{}] {}\n",
            e.time, e.level, e.source, e.message
        ));
    }
    out.push_str(&format!(
        "命中 {} 条 / 缓冲共 {} 条（返回最近 {} 条）",
        matched.len(),
        total,
        shown.len()
    ));
    Ok(out)
}

/// `read_console` 工具入口：`{level?, query?, limit?}`。
pub(crate) async fn execute_read_console_tool(args: &str) -> Result<String, String> {
    let v: serde_json::Value = if args.trim().is_empty() {
        serde_json::json!({})
    } else {
        serde_json::from_str(args).map_err(|e| format!("参数解析失败: {e}"))?
    };
    let level = v["level"].as_str().unwrap_or("all");
    let query = v["query"].as_str().unwrap_or("");
    let limit = v["limit"]
        .as_u64()
        .map(|n| n as usize)
        .unwrap_or(DEFAULT_LIMIT)
        .clamp(1, MAX_LIMIT);
    let entries = snapshot();
    format_entries(&entries, level, query, limit)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(level: &str, source: &str, message: &str) -> ConsoleLogEntry {
        ConsoleLogEntry {
            time: "12:00:00.000".into(),
            level: level.into(),
            source: source.into(),
            message: message.into(),
        }
    }

    #[test]
    fn ring_evicts_oldest_beyond_capacity() {
        let _guard = TEST_RING_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_for_test();
        for i in 0..(RING_CAPACITY + 1) {
            push_log("info", "test", &format!("msg-{i}"));
        }
        let logs = snapshot();
        assert_eq!(logs.len(), RING_CAPACITY);
        assert_eq!(logs.first().unwrap().message, "msg-1");
        assert_eq!(logs.last().unwrap().message, format!("msg-{RING_CAPACITY}"));
        clear_for_test();
    }

    #[test]
    fn push_redacts_credentials_and_keeps_long_reason() {
        let _guard = TEST_RING_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_for_test();
        let long_reason = format!("{} secret=leakyvalue123", "r".repeat(300));
        push_log("error", "IPC", &long_reason);
        let logs = snapshot();
        let msg = &logs.last().unwrap().message;
        assert!(!msg.contains("leakyvalue123"), "凭据不得残留: {msg}");
        assert!(msg.contains("***REDACTED***"), "凭据应被脱敏: {msg}");
        assert!(
            msg.contains(&"r".repeat(300)),
            "300 字原因不得被 200 字截断"
        );
        assert!(!msg.contains("[truncated]"), "未超 2000 字不应截断: {msg}");

        // 超过 2000 字才截断
        push_log("error", "IPC", &"z".repeat(2100));
        let logs = snapshot();
        let msg = &logs.last().unwrap().message;
        assert!(msg.ends_with("...[truncated]"));
        assert_eq!(
            msg.chars().count(),
            MESSAGE_MAX_CHARS + "...[truncated]".len()
        );
        clear_for_test();
    }

    #[test]
    fn level_query_and_limit_filters() {
        let entries = vec![
            entry("info", "Chat", "hello world"),
            entry("warn", "IPC", "disk almost full"),
            entry("error", "IPC", "request failed"),
            entry("warn", "Runtime", "slow response"),
        ];

        let out = format_entries(&entries, "warning", "", 50).unwrap();
        assert!(out.contains("[IPC] disk almost full"));
        assert!(out.contains("[Runtime] slow response"));
        assert!(!out.contains("request failed"));
        assert!(out.contains("命中 2 条 / 缓冲共 4 条"));

        let out = format_entries(&entries, "all", "IPC", 50).unwrap();
        assert!(out.contains("disk almost full"));
        assert!(out.contains("request failed"));
        assert!(!out.contains("hello world"));

        let out = format_entries(&entries, "all", "REQUEST", 1).unwrap();
        assert!(out.contains("request failed"));
        assert!(out.contains("返回最近 1 条"));

        let out = format_entries(&entries, "error", "no-such-keyword", 50).unwrap();
        assert!(out.contains("未找到匹配的日志"));
        assert!(format_entries(&entries, "bogus", "", 50).is_err());
    }
}
