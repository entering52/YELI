// L3 Agent 核心 — bash 命令白名单（用户可编辑持久文件层）
// 职责: 解析 {appData}/command_allowlist.txt（每行一条、'#' 注释、'*' 通配）+
//       规范命令行匹配 + 精确追加（「始终允许此命令」落盘）
// 规则: R4.4.4（最小权限白名单）, R3.3.2（确认门放宽路径）, R5.4.1/5.4.2（降级契约）
//
// 设计要点（2026-09-12）：
// - **纯模块**：不持 AppHandle、不记日志——不可读/跳过的条目以返回值上报，由调用方
//   （`tools::command_allowlist_hit`）统一记 warn。纯 std + tempdir 即可单测。
// - **规范形单一来源**：`canonical_command_line` 是存储与比较两侧唯一的规范化入口。
//   不用 `split_command_line` 结果重拼——引号会丢（`node -e "npm run dev"` 重拼后
//   argv 变成 3 段，是另一条命令）。规范形**只用于存储/比较，绝不用于校验**：
//   `ExecPolicy`（exec_runtime/policy.rs）永远对原始命令串判定。
// - **fail-closed**：文件缺失 → 未命中（正常态，不记日志）；读失败/非 UTF-8/超限 →
//   `Unreadable`，调用方一律当未命中——坏文件永不构成放行。
// - 写盘为**追加**（`OpenOptions::append`），刻意不用 tmp+rename：本文件被明确邀请
//   手工编辑，rename 会覆盖并发编辑。R2.3.x 的原子写约束针对配置 JSON，不针对本文件。

use std::path::{Path, PathBuf};

/// 白名单文件名（单一真相源；wiki/11-数据存储与配置.md 的 appData 树须与此一致）。
pub const COMMAND_ALLOWLIST_FILE: &str = "command_allowlist.txt";
/// 单条目最大字符数——超长行跳过（防病态文件拖慢每次命令的匹配）。
pub const MAX_ENTRY_LEN: usize = 1024;
/// 文件最大字节数——超过整体视为不可读（每次执行命令都要读一次盘）。
pub const MAX_FILE_BYTES: u64 = 256 * 1024;

/// 首次创建文件时写入的格式说明（用户手改的唯一线索；设置页无 UI 是有意决策）。
const FILE_HEADER: &str = "\
# 夜璃 bash 命令白名单\n\
# 每行一条命令；'#' 开头为注释；空行忽略。\n\
# '*' 匹配任意字符（含空格）：`git status*` 匹配 `git status -s`。\n\
#   ⚠️ 对 git/npm/node/python 这类可执行子命令的程序，`git *` 等价于\n\
#      「该程序的任意参数」——可能被用于执行任意代码，请尽量写窄。\n\
# 大小写敏感；改完保存立即生效，无需重启应用。\n\
# ⚠️ 本文件是明文：请勿写入含 token / 密码 / Authorization 头的命令（会被拒绝）。\n";

/// 追加路径的串行锁（同一进程内防并发 bash 调用的读-改-写去重竞态；纯 std，无 await 跨越）。
static APPEND_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 匹配结果。`No` 携带被跳过的病态条目数（调用方据此记一条聚合 warn）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Matched {
    Yes { pattern: String },
    No { skipped: usize },
    Unreadable { reason: String },
}

impl Matched {
    /// 是否构成放行（`Unreadable` 一律不算——fail-closed）。
    pub fn is_hit(&self) -> bool {
        matches!(self, Matched::Yes { .. })
    }
}

/// 追加结果。`AlreadyPresent` 表示已存在同一条目（幂等，无写入）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppendOutcome {
    Appended,
    AlreadyPresent,
}

/// 白名单文件路径（唯一拼接点）。
pub fn allowlist_path(app_data: &Path) -> PathBuf {
    app_data.join(COMMAND_ALLOWLIST_FILE)
}

/// 规范命令行：trim + 内部空白（含 \t \r \n）折叠为单个空格。
/// 幂等（`f(f(x)) == f(x)`），保留引号，仅用于存储与比较。
pub fn canonical_command_line(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 整行锚定的 `*` glob：`*` 匹配任意字符序列（含空格）；`?`/`[`/`]` 按字面量；
/// 大小写敏感。迭代双指针 + 单回溯点（无递归、不引 regex——R8.1.2，且避免
/// 用户可编辑文件触发灾难性回溯），最坏 O(n·m)。
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut star_mark = 0usize;
    while ti < t.len() {
        if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            star_mark = ti;
            pi += 1;
        } else if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if let Some(s) = star {
            // 回溯：让最近的 '*' 多吞一个字符
            pi = s + 1;
            star_mark += 1;
            ti = star_mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// 解析后的条目（已规范化）。`skipped` = 被跳过的病态行数（控制字符/超长）。
struct ParsedEntries {
    entries: Vec<String>,
    skipped: usize,
}

/// 逐行解析：空行与 '#' 注释跳过；规范化后再校验控制字符/长度（规范化已剔除空白类控制符）。
fn parse_entries(text: &str) -> ParsedEntries {
    let mut entries = Vec::new();
    let mut skipped = 0usize;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let canonical = canonical_command_line(trimmed);
        if canonical.is_empty()
            || canonical.chars().count() > MAX_ENTRY_LEN
            || canonical.chars().any(char::is_control)
        {
            skipped += 1;
            continue;
        }
        entries.push(canonical);
    }
    ParsedEntries { entries, skipped }
}

/// 查询规范命令行是否在白名单内（**每次调用现读盘**——手工编辑立即生效，决策 1）。
/// 文件缺失 → `No`（未使用本功能的正常态，调用方不记日志）。
pub fn is_allowed(app_data: &Path, canonical_cmd: &str) -> Matched {
    let path = allowlist_path(app_data);
    let meta = match std::fs::metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Matched::No { skipped: 0 },
        Err(e) => {
            return Matched::Unreadable {
                reason: format!("stat 失败: {e}"),
            }
        }
    };
    if !meta.is_file() {
        return Matched::Unreadable {
            reason: "路径不是普通文件".to_string(),
        };
    }
    if meta.len() > MAX_FILE_BYTES {
        return Matched::Unreadable {
            reason: format!("文件过大（{} bytes > {MAX_FILE_BYTES}）", meta.len()),
        };
    }
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) => {
            return Matched::Unreadable {
                reason: format!("读取失败: {e}"),
            }
        }
    };
    // 严格 UTF-8（不用 from_utf8_lossy——有损解码会悄悄改写条目，与手改内容不一致）
    let text = match String::from_utf8(bytes) {
        Ok(t) => t,
        Err(_) => {
            return Matched::Unreadable {
                reason: "非 UTF-8 文本".to_string(),
            }
        }
    };
    let parsed = parse_entries(&text);
    for entry in &parsed.entries {
        // 无通配的条目 walk glob_match 等价于精确相等
        if glob_match(entry, canonical_cmd) {
            return Matched::Yes {
                pattern: entry.clone(),
            };
        }
    }
    Matched::No {
        skipped: parsed.skipped,
    }
}

/// 追加一条精确条目（「始终允许此命令」；决策 2：不写通配，通配仅供手改）。
/// 校验：空/超长/控制字符/疑似凭据（复用 `redact_log_message` 做检测——白名单是
/// 明文永久落盘，比日志更该拒绝 `Bearer …` 这类命令）。
pub fn append(app_data: &Path, canonical_cmd: &str) -> Result<AppendOutcome, String> {
    let canonical = canonical_command_line(canonical_cmd);
    if canonical.is_empty() {
        return Err("命令为空".to_string());
    }
    if canonical.chars().count() > MAX_ENTRY_LEN {
        return Err(format!("命令过长（> {MAX_ENTRY_LEN} 字符）"));
    }
    if canonical.chars().any(char::is_control) {
        return Err("命令含控制字符".to_string());
    }
    if crate::redact_log_message(&canonical) != canonical {
        return Err("命令含疑似凭据（token/secret/Bearer 等），拒绝写入明文白名单".to_string());
    }

    let _guard = APPEND_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    std::fs::create_dir_all(app_data).map_err(|e| format!("创建目录失败: {e}"))?;
    let path = allowlist_path(app_data);
    let existing: Option<String> = match std::fs::read(&path) {
        Ok(b) => Some(
            String::from_utf8(b)
                .map_err(|_| "白名单文件非 UTF-8，拒绝追加（请手工修复）".to_string())?,
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("读取白名单失败: {e}")),
    };
    if let Some(text) = &existing {
        if parse_entries(text).entries.iter().any(|e| e == &canonical) {
            return Ok(AppendOutcome::AlreadyPresent);
        }
    }

    let mut to_write = String::new();
    match &existing {
        None => to_write.push_str(FILE_HEADER),
        // 手改文件末行常无换行——直接追加会拼到用户那行上，先补一个
        Some(text) if !text.is_empty() && !text.ends_with('\n') => to_write.push('\n'),
        Some(_) => {}
    }
    to_write.push_str(&canonical);
    to_write.push('\n');

    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("打开白名单失败: {e}"))?;
    file.write_all(to_write.as_bytes())
        .map_err(|e| format!("写入白名单失败: {e}"))?;
    Ok(AppendOutcome::Appended)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn write_allowlist(dir: &Path, content: &str) {
        std::fs::write(allowlist_path(dir), content).expect("写入测试白名单");
    }

    fn entries_of(base: &Path) -> Vec<String> {
        let text = std::fs::read_to_string(allowlist_path(base)).expect("读白名单");
        parse_entries(&text).entries
    }

    // ── 规范形 ──

    #[test]
    fn test_canonical_collapses_whitespace_and_is_idempotent() {
        let once = canonical_command_line("  git \t status \r\n");
        assert_eq!(once, "git status");
        assert_eq!(canonical_command_line(&once), once);
    }

    #[test]
    fn test_canonical_keeps_quotes() {
        // 引号必须保留：重拼 split_command_line 结果会把一条命令拆成两条
        assert_eq!(
            canonical_command_line("node -e \"npm run dev\""),
            "node -e \"npm run dev\""
        );
    }

    // ── glob ──

    #[test]
    fn test_glob_exact_and_case_sensitive() {
        assert!(glob_match("git status", "git status"));
        assert!(!glob_match("git status", "git status -s"));
        assert!(!glob_match("Git Status", "git status"));
    }

    #[test]
    fn test_glob_star_spans_spaces() {
        assert!(glob_match("git *", "git commit -m \"a b\""));
        assert!(glob_match("git status*", "git status -s"));
        assert!(glob_match("*", "anything at all"));
    }

    #[test]
    fn test_glob_is_whole_line_anchored() {
        assert!(!glob_match("git *", "npm run git status"));
        assert!(!glob_match("node *", "nodejs foo"));
        assert!(!glob_match("git *", "git"));
    }

    #[test]
    fn test_glob_question_mark_is_literal() {
        assert!(!glob_match("git?", "git "));
        assert!(glob_match("git?", "git?"));
    }

    #[test]
    fn test_glob_deep_pattern_terminates() {
        // 病态模式：64 个 '*' vs 512 字符——单回溯点算法必须快速返回
        let pattern = "*".repeat(64);
        let text = "a".repeat(512);
        assert!(glob_match(&pattern, &text));
        let pattern2 = format!("{}b", "*a".repeat(32));
        assert!(!glob_match(&pattern2, &text));
    }

    // ── 解析 ──

    #[test]
    fn test_parse_skips_comments_and_blank_lines() {
        let parsed = parse_entries("# 注释\n\n  npm run build  \r\ngit status\n");
        assert_eq!(parsed.entries, vec!["npm run build", "git status"]);
        assert_eq!(parsed.skipped, 0);
    }

    #[test]
    fn test_parse_skips_overlong_and_control_char_entries() {
        let long = "x".repeat(MAX_ENTRY_LEN + 1);
        let parsed = parse_entries(&format!("{long}\ngit \u{7}status\nnpm run build\n"));
        assert_eq!(parsed.entries, vec!["npm run build"]);
        assert_eq!(parsed.skipped, 2);
    }

    // ── 查询 ──

    #[test]
    fn test_missing_file_is_not_matched() {
        let dir = tempdir().unwrap();
        assert_eq!(
            is_allowed(dir.path(), "git status"),
            Matched::No { skipped: 0 }
        );
    }

    #[test]
    fn test_exact_and_wildcard_entries_match() {
        let dir = tempdir().unwrap();
        write_allowlist(dir.path(), "# c\nnpm run build\ngit status*\n");
        assert!(is_allowed(dir.path(), "npm run build").is_hit());
        assert!(is_allowed(dir.path(), "git status -s").is_hit());
        assert!(!is_allowed(dir.path(), "git push").is_hit());
    }

    #[test]
    fn test_hand_written_spacing_is_canonicalized() {
        let dir = tempdir().unwrap();
        write_allowlist(dir.path(), "git   status\n");
        assert!(is_allowed(dir.path(), "git status").is_hit());
    }

    #[test]
    fn test_invalid_utf8_is_unreadable() {
        let dir = tempdir().unwrap();
        std::fs::write(allowlist_path(dir.path()), b"\xff\xfe\x00").unwrap();
        assert!(matches!(
            is_allowed(dir.path(), "git status"),
            Matched::Unreadable { .. }
        ));
        // fail-closed：坏文件永不构成放行
        assert!(!is_allowed(dir.path(), "git status").is_hit());
    }

    #[test]
    fn test_oversized_file_is_unreadable() {
        let dir = tempdir().unwrap();
        let mut content = String::from("# pad\n");
        while content.len() as u64 <= MAX_FILE_BYTES {
            content.push_str("# padding padding padding padding padding\n");
        }
        write_allowlist(dir.path(), &content);
        assert!(matches!(
            is_allowed(dir.path(), "git status"),
            Matched::Unreadable { .. }
        ));
    }

    #[test]
    fn test_directory_in_place_of_file_is_unreadable() {
        let dir = tempdir().unwrap();
        std::fs::create_dir_all(allowlist_path(dir.path())).unwrap();
        assert!(matches!(
            is_allowed(dir.path(), "git status"),
            Matched::Unreadable { .. }
        ));
    }

    // ── 追加 ──

    #[test]
    fn test_append_creates_file_with_header() {
        let dir = tempdir().unwrap();
        assert_eq!(
            append(dir.path(), "  powershell\t-Command \"x\"").unwrap(),
            AppendOutcome::Appended
        );
        let text = std::fs::read_to_string(allowlist_path(dir.path())).unwrap();
        assert!(text.starts_with("# 夜璃 bash 命令白名单"));
        assert_eq!(
            entries_of(dir.path()),
            vec!["powershell -Command \"x\"".to_string()]
        );
    }

    #[test]
    fn test_append_is_idempotent() {
        let dir = tempdir().unwrap();
        assert_eq!(
            append(dir.path(), "git push origin main").unwrap(),
            AppendOutcome::Appended
        );
        assert_eq!(
            append(dir.path(), "git   push   origin main").unwrap(),
            AppendOutcome::AlreadyPresent
        );
        assert_eq!(entries_of(dir.path()).len(), 1);
    }

    #[test]
    fn test_append_repairs_missing_trailing_newline() {
        let dir = tempdir().unwrap();
        write_allowlist(dir.path(), "npm run build"); // 无结尾换行（手改常态）
        append(dir.path(), "npm test").unwrap();
        assert_eq!(
            entries_of(dir.path()),
            vec!["npm run build".to_string(), "npm test".to_string()]
        );
    }

    #[test]
    fn test_append_preserves_user_comments() {
        let dir = tempdir().unwrap();
        write_allowlist(dir.path(), "# 我的注释\nnpm run build\n");
        append(dir.path(), "npm test").unwrap();
        let text = std::fs::read_to_string(allowlist_path(dir.path())).unwrap();
        assert!(text.contains("# 我的注释"));
    }

    #[test]
    fn test_append_rejects_empty_overlong_and_control_chars() {
        let dir = tempdir().unwrap();
        assert!(append(dir.path(), "   ").is_err());
        assert!(append(dir.path(), &"x".repeat(MAX_ENTRY_LEN + 1)).is_err());
        assert!(append(dir.path(), "git \u{7}status").is_err());
        assert!(!allowlist_path(dir.path()).exists());
    }

    #[test]
    fn test_append_rejects_credential_like_command() {
        let dir = tempdir().unwrap();
        let err = append(
            dir.path(),
            "curl -H \"Authorization: Bearer abcdefgh12345678\" https://x",
        )
        .unwrap_err();
        assert!(err.contains("凭据"));
        // 明文白名单不得落盘
        assert!(!allowlist_path(dir.path()).exists());
    }

    #[test]
    fn test_append_surfaces_unreadable_existing_file() {
        let dir = tempdir().unwrap();
        std::fs::write(allowlist_path(dir.path()), b"\xff\xfe").unwrap();
        assert!(append(dir.path(), "git status").is_err());
    }
}
