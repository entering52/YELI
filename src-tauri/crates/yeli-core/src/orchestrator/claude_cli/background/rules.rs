// src-tauri/crates/yeli-core/src/orchestrator/claude_cli/background/rules.rs
// 所属层级：L3 Agent 核心层
// 职责：Claude 后台委托的纯函数规则——会话关联（name/cwd/安全 id）、路径归一、deny 规则、文本截断。
//       自 background.rs 拆出（单文件 800 行上限），无 IO。

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

pub(super) fn contains_word(text: &str, word: &str) -> bool {
    let is_word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    text.match_indices(word).any(|(index, _)| {
        let before = text[..index].chars().next_back();
        let after = text[index + word.len()..].chars().next();
        !before.is_some_and(is_word) && !after.is_some_and(is_word)
    })
}

/// 按字符截断：`keep_tail` 保留尾部（logs），否则保留头部。
pub(crate) fn cap(text: &str, max: usize, keep_tail: bool) -> String {
    let count = text.chars().count();
    if count <= max {
        return text.to_string();
    }
    if keep_tail {
        text.chars().skip(count - max).collect()
    } else {
        text.chars().take(max).collect()
    }
}

pub(super) fn normalize_path(value: &str) -> String {
    let unified = value.replace('\\', "/");
    let trimmed = unified.trim_end_matches('/');
    if cfg!(windows) {
        trimmed.to_lowercase()
    } else {
        trimmed.to_string()
    }
}

pub(crate) fn same_path(reported: &str, cwd: &Path) -> bool {
    normalize_path(reported) == normalize_path(&cwd.to_string_lossy())
}

pub(super) fn is_safe_background_id(id: &str) -> bool {
    let mut chars = id.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && id.len() <= 256
        && !id.contains("..")
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// 新建、属于本任务（name + cwd）、id 安全且不在启动前快照里的后台会话。
pub(super) fn select_new_own(
    sessions: Vec<Value>,
    name: &str,
    cwd: &Path,
    baseline: &HashSet<String>,
) -> Vec<Value> {
    sessions
        .into_iter()
        .filter(|item| {
            let id = item.get("id").and_then(Value::as_str).unwrap_or("");
            let session = item.get("sessionId").and_then(Value::as_str);
            item.get("kind").and_then(Value::as_str) == Some("background")
                && is_safe_background_id(id)
                && !baseline.contains(id)
                && !session.is_some_and(|s| baseline.contains(s))
                && item.get("name").and_then(Value::as_str) == Some(name)
                && item
                    .get("cwd")
                    .and_then(Value::as_str)
                    .is_some_and(|reported| same_path(reported, cwd))
        })
        .collect()
}

/// Claude 文件规则在 Windows 上用 POSIX 路径（`C:\x` → `//c/x`）；Read deny 同时拦 Edit/Write，
/// Edit 覆盖 NotebookEdit。这是工具级 deny，不是 OS 沙箱。
pub(crate) fn claude_path_pattern(value: &Path, cwd: &Path) -> String {
    let absolute = if value.is_absolute() {
        value.to_path_buf()
    } else {
        cwd.join(value)
    };
    let mut text = absolute.to_string_lossy().replace('\\', "/");
    let bytes = text.as_bytes();
    if bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'/' {
        text = format!("/{}{}", (bytes[0] as char).to_ascii_lowercase(), &text[2..]);
    }
    format!("//{}", text.trim_start_matches('/').trim_end_matches('/'))
}

pub(crate) fn build_deny_settings(forbidden: &[PathBuf], cwd: &Path) -> Value {
    let mut deny: Vec<String> = Vec::new();
    for path in forbidden {
        if path.as_os_str().is_empty() {
            continue;
        }
        let base = claude_path_pattern(path, cwd);
        for rule in [
            format!("Read({base})"),
            format!("Read({base}/**)"),
            format!("Edit({base})"),
            format!("Edit({base}/**)"),
        ] {
            if !deny.contains(&rule) {
                deny.push(rule);
            }
        }
    }
    json!({"permissions": {"deny": deny}})
}
