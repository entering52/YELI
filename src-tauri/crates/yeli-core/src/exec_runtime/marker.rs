//! 命令执行运行时 — cwd marker
//! 职责: 持久 cwd 的回收协议。每个后端把用户命令包成「命令 + 末尾打印一行 marker」，
//! 执行完成后从 stdout 里抽出 marker 里的目录并剥离该行，下一条命令以它作为起始目录。
//!
//! marker 形态（后端各自生成，见 backend.rs）：
//! - Git Bash:   `echo "__YELI_CWD_BEGIN__$(pwd -W 2>/dev/null || echo "$PWD")__YELI_CWD_END__"`
//! - PowerShell: `Write-Output ("__YELI_CWD_BEGIN__" + (Get-Location).ProviderPath + "__YELI_CWD_END__")`
//!
//! 为什么 Git Bash 先试 `pwd -W`：MSYS 的 `$PWD` 是 POSIX 形态（`/c/Users/x`），`pwd -W` 直接给
//! Windows 形态（`C:/Users/x`）；不支持 `-W` 的 bash（非 Windows / 非 MSYS）回退 `$PWD`。
//! 即便拿到的是 `/c/...` 形态，`normalize_cwd` 也会在 Windows 上把它还原成盘符路径。

pub const CWD_MARKER_BEGIN: &str = "__YELI_CWD_BEGIN__";
pub const CWD_MARKER_END: &str = "__YELI_CWD_END__";

/// 从输出中提取 cwd marker 并剥离 marker 行。
/// 返回 (清理后的输出, Some(新cwd) / None=未找到)
pub fn extract_cwd_marker(output: &str) -> (String, Option<String>) {
    // marker 可能出现在 stdout 任意位置（命令自身 echo 不会撞 —— 随机性足够）
    if let Some(start) = output.find(CWD_MARKER_BEGIN) {
        if let Some(rel_end) = output[start..].find(CWD_MARKER_END) {
            let path_start = start + CWD_MARKER_BEGIN.len();
            let path_end = start + rel_end;
            if path_end >= path_start {
                let path = output[path_start..path_end].trim().to_string();
                // 剥离 marker 所在整行（含行首换行符——否则残留空行）
                let line_start = output[..start].rfind('\n').unwrap_or(0);
                let line_end = output[path_end + CWD_MARKER_END.len()..]
                    .find('\n')
                    .map(|i| path_end + CWD_MARKER_END.len() + i + 1)
                    .unwrap_or(output.len());
                let cleaned = format!(
                    "{}{}",
                    &output[..line_start],
                    &output[line_end.min(output.len())..]
                );
                let cleaned = cleaned.trim_start_matches('\n').to_string();
                if !path.is_empty() {
                    return (cleaned, Some(path));
                }
                return (cleaned, None);
            }
        }
    }
    (output.to_string(), None)
}

/// 把 marker 里回收到的目录规范成宿主可用的 cwd。
/// Windows 上 MSYS 形态 `/c/Users/x` → `C:/Users/x`（只认单字母盘符段，`/tmp` 之类无盘符的
/// POSIX 路径原样返回——它们对 Windows 进程无意义，后续 `validate_cwd` 会拒绝，cwd 保持不变）。
pub fn normalize_cwd(raw: &str) -> String {
    let raw = raw.trim();
    if cfg!(windows) {
        let mut chars = raw.chars();
        if chars.next() == Some('/') {
            if let Some(drive) = chars.next() {
                let rest = chars.as_str();
                if drive.is_ascii_alphabetic() && (rest.is_empty() || rest.starts_with('/')) {
                    let rest = if rest.is_empty() { "/" } else { rest };
                    return format!("{}:{}", drive.to_ascii_uppercase(), rest);
                }
            }
        }
    }
    raw.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_marker_recovers_cwd() {
        let out = format!(
            "hello\nworld\n{}C:\\new\\dir{}\n",
            CWD_MARKER_BEGIN, CWD_MARKER_END
        );
        let (cleaned, cwd) = extract_cwd_marker(&out);
        assert_eq!(cwd.as_deref(), Some("C:\\new\\dir"));
        assert_eq!(cleaned, "hello\nworld");
    }

    #[test]
    fn extract_marker_missing_returns_none() {
        let (cleaned, cwd) = extract_cwd_marker("plain output");
        assert_eq!(cleaned, "plain output");
        assert!(cwd.is_none());
    }

    #[test]
    fn extract_marker_inline_without_newline() {
        let out = format!(
            "result: {}D:/x{} trailing",
            CWD_MARKER_BEGIN, CWD_MARKER_END
        );
        let (cleaned, cwd) = extract_cwd_marker(&out);
        assert_eq!(cwd.as_deref(), Some("D:/x"));
        // 整行剥离（含 trailing）
        assert!(!cleaned.contains(CWD_MARKER_BEGIN));
    }

    #[test]
    fn extract_marker_empty_path_is_none_but_still_stripped() {
        let out = format!("a\n{}{}\n", CWD_MARKER_BEGIN, CWD_MARKER_END);
        let (cleaned, cwd) = extract_cwd_marker(&out);
        assert!(cwd.is_none());
        assert_eq!(cleaned, "a");
    }

    #[test]
    fn normalize_cwd_converts_msys_drive_paths_on_windows() {
        if cfg!(windows) {
            assert_eq!(normalize_cwd("/c/Users/x/proj"), "C:/Users/x/proj");
            assert_eq!(normalize_cwd("/d"), "D:/");
            assert_eq!(normalize_cwd("  /d/Files  "), "D:/Files");
            // 已是 Windows 形态 / 非盘符段：原样
            assert_eq!(normalize_cwd("C:/Users/x"), "C:/Users/x");
            assert_eq!(normalize_cwd("/tmp/work"), "/tmp/work");
            assert_eq!(normalize_cwd("/cd/x"), "/cd/x");
        } else {
            assert_eq!(normalize_cwd("/c/Users/x"), "/c/Users/x");
        }
    }
}
