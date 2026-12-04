//! Shell 环境 — 会话包装（cmd 语义）
//! 职责: 把用户命令行包装成"命令 + cwd marker 回收"的 cmd /V:ON 调用
//!
//! env 注入不走 `set "K=V"` 前缀：cmd 的 `%VAR%` 在**解析期**展开，
//! `set X=1 & echo %X%` 输出的是 `%X%`（set 尚未执行）——经典陷阱。
//! 会话 env 由 executor 通过子进程环境块注入（Command::envs），
//! cmd/bash 解析 %VAR%/$VAR 时从环境块读取，任何时序下都正确。
//!
//! Windows cwd 回收机制（参考 grok 的 marker 方案，适配 cmd）:
//! `cmd /V:ON /C "<command> & echo __YELI_CWD_BEGIN__!CD!__YELI_CWD_END__"`
//! /V:ON 开启延迟扩展，`!CD!` 在执行时展开（%CD% 会在解析时展开成启动目录——拿不到 cd 后的值）。
//! 代价：用户命令中的字面 `!` 会被延迟扩展吃掉 —— 在输出文档中注明，LLM 需要 `^^!` 转义。
//!
//! Unix（未来跨平台）: bash -c '<command>; echo "__YELI_CWD_BEGIN__$PWD__YELI_CWD_END__"'

pub const CWD_MARKER_BEGIN: &str = "__YELI_CWD_BEGIN__";
pub const CWD_MARKER_END: &str = "__YELI_CWD_END__";

/// 构造会话包装命令行（Windows cmd 语义）
///
/// 结构：`<command> & echo <marker>!CD!<marker>`
/// - 初始 cwd 由 executor 的 current_dir 原生注入（无需 cd /d，规避路径引号转义）
/// - 会话 env 由 executor 环境块注入（见模块注释）
/// - 用 `&` 而非 `&&` 连接 marker 段：命令失败也要回收 cwd
/// - 不加括号分组：`(cmd)` 遇用户命令未平衡 `)` 会提前断块，`&` 顶层链式最稳
pub fn build_windows_command_line(command: &str) -> String {
    format!(
        "{} & echo {}!CD!{}",
        command, CWD_MARKER_BEGIN, CWD_MARKER_END
    )
}

/// Unix 变体（跨平台预留）
pub fn build_unix_command_line(command: &str) -> String {
    format!(
        "{}; echo \"{}$PWD{}\"",
        command, CWD_MARKER_BEGIN, CWD_MARKER_END
    )
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_line_wraps_with_marker() {
        let line = build_windows_command_line("echo hi");
        assert!(line.starts_with("echo hi & echo"));
        assert!(line.contains("!CD!"));
        assert!(line.ends_with(CWD_MARKER_END));
    }

    #[test]
    fn windows_line_plain_command() {
        let line = build_windows_command_line("dir");
        assert!(line.starts_with("dir & echo"));
    }

    #[test]
    fn extract_marker_recovers_cwd() {
        // cmd echo !CD! 输出单反斜杠路径（Rust 字面 "C:\\new\\dir" 即 C:\new\dir）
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
}
