// src-tauri/crates/yeli-core/src/orchestrator/claude_cli/background/rules.rs
// 所属层级：L3 Agent 核心层
// 职责：Claude 后台委托的纯函数规则——会话关联（name/cwd/安全 id）、路径归一、deny 规则、文本截断、
//       终端控制序列剥离（`claude logs` 输出是 TTY 渲染文本）。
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

/// 剥离终端控制序列，只留可读文本：
/// - CSI：`ESC [`（或 8 位 `0x9B`）+ 参数/中间字节 + 终结字节 `0x40..=0x7E`（颜色、光标、清行）；
/// - OSC / DCS / SOS / PM / APC：`ESC ]`、`ESC P` 等至 BEL、`ESC \` 或 `0x9C`（标题、超链接）；
/// - 其它 ESC 转义：`ESC =`、`ESC >`、`ESC 7` 等双字节，以及 `ESC ( B` 这类带中间字节的；
/// - 换行：`\r\n` 与孤立 `\r` 统一为 `\n`（不模拟回车覆盖，保证同一窗口快照的前缀稳定，
///   增量 `strip_prefix` 去重仍成立）；其余 C0/C1 控制字符（BEL、退格等）丢弃，保留 `\t`。
///
/// 快照末尾被截断的半个序列直接丢弃。
pub(crate) fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                Some('[') => skip_csi(&mut chars),
                Some(']' | 'P' | 'X' | '^' | '_') => skip_control_string(&mut chars),
                Some(' '..='/') => {
                    while chars.next_if(|n| (' '..='/').contains(n)).is_some() {}
                    chars.next_if(|n| ('0'..='~').contains(n));
                }
                // ESC + 单字节（= > 7 8 M c …）或末尾孤立 ESC
                _ => {}
            },
            '\u{9b}' => skip_csi(&mut chars),
            '\u{90}' | '\u{9d}' | '\u{98}' | '\u{9e}' | '\u{9f}' => skip_control_string(&mut chars),
            '\r' => {
                chars.next_if_eq(&'\n');
                out.push('\n');
            }
            '\n' | '\t' => out.push(c),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

type Chars<'a> = std::iter::Peekable<std::str::Chars<'a>>;

fn skip_csi(chars: &mut Chars<'_>) {
    while chars.next_if(|n| (' '..='?').contains(n)).is_some() {}
    // 终结字节；畸形序列（下一个字符不在范围内）不吞掉正文
    chars.next_if(|n| ('@'..='~').contains(n));
}

fn skip_control_string(chars: &mut Chars<'_>) {
    while let Some(n) = chars.peek().copied() {
        match n {
            '\u{7}' | '\u{9c}' => {
                chars.next();
                return;
            }
            '\u{1b}' => {
                chars.next();
                chars.next_if_eq(&'\\');
                return;
            }
            // 未终结的控制串不跨行吞文本
            '\n' => return,
            _ => {
                chars.next();
            }
        }
    }
}
