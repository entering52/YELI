//! 命令执行运行时 — 策略（ExecPolicy）
//! 职责: 决定一条命令行是否可以**免确认直跑**（单程序白名单快路径），以及「始终允许此命令」
//! 能不能落盘。吸收自原 `bash_tools.rs` 的白名单语义，但执行体已是完整 shell，所以判据更严：
//!
//! 免确认快路径 = 命令形态是「单个程序 + 参数」，且二者之一成立：
//!   ① 首词命中内置程序白名单 `ALLOWED_PROGRAMS`（npm/npx/node/cargo/pnpm/yarn/git/python/python3）；
//!   ② 规范命令行命中用户命令白名单 `command_allowlist.txt`。
//! 「单程序形态」要求：非空、不含 shell 元字符（见 `SHELL_METACHARS`）、不是解释器内联代码
//! （`node -e` / `python -c`）。不满足一律走确认门——**包括白名单里带通配的条目**：
//! 完整 shell 下 `git status*` 若能匹配 `git status && rm -rf x`，白名单就成了后门。
//!
//! 确认门本身（auto 模式放行 / 确认模式弹窗）仍由 `runtime::agent_loop::dispatch_tool` 执行，
//! 本模块只回答「这条命令能不能跳过门」。

use std::path::Path;

use crate::ai_chat::tools::{command_allowlist, command_allowlist_hit};
use crate::orchestrator::commands::{
    reject_interpreter_inline, split_command_line, ALLOWED_PROGRAMS,
};

/// 出现即视为「不是单程序命令」的 shell 元字符：管道/后台/重定向/串联（`| & > < ;`）
/// 以及可嵌入子命令或展开的 `` ` `` `$` `(` `)` 与换行。比「`| & > < ;`」略严——宁可多问一次。
pub const SHELL_METACHARS: &[char] = &['|', '&', '>', '<', ';', '`', '$', '(', ')', '\n', '\r'];

pub struct ExecPolicy;

impl ExecPolicy {
    /// 命令行是否含 shell 元字符。
    pub fn has_shell_metachar(command: &str) -> bool {
        command.contains(SHELL_METACHARS)
    }

    /// 首词（程序名）。只剔除小写 `.exe`/`.cmd`/`.bat` 后缀，**大小写敏感**匹配（`GIT` 不等于 `git`，
    /// 多问一次比错放便宜）；带路径分隔符 / 环境变量前缀的首词不是「裸程序名」，返回 None
    /// （`./git`、`/tmp/node`、`FOO=1 git` 不得借内置白名单的名字过关）。
    fn bare_program(command: &str) -> Option<String> {
        let parts = split_command_line(command);
        let first = parts.first()?;
        if first.contains('/') || first.contains('\\') || first.contains('=') {
            return None;
        }
        let name = [".exe", ".cmd", ".bat"]
            .iter()
            .find_map(|ext| first.strip_suffix(*ext))
            .unwrap_or(first.as_str());
        (!name.is_empty()).then(|| name.to_string())
    }

    /// 「单程序 + 参数」形态：非空、无元字符、非解释器内联代码。
    pub fn is_single_program_shape(command: &str) -> bool {
        if command.trim().is_empty() || Self::has_shell_metachar(command) {
            return false;
        }
        let parts = split_command_line(command);
        let Some(program) = parts.first() else {
            return false;
        };
        let args: Vec<&str> = parts[1..].iter().map(String::as_str).collect();
        reject_interpreter_inline(program, &args).is_ok()
    }

    /// 首词是否命中内置程序白名单（纯判定，不查用户白名单文件）。
    pub fn is_builtin_whitelisted(command: &str) -> bool {
        Self::is_single_program_shape(command)
            && Self::bare_program(command).is_some_and(|p| ALLOWED_PROGRAMS.contains(&p.as_str()))
    }

    /// 免确认快路径判定：内置程序白名单，或（单程序形态下）命中用户命令白名单。
    /// 用户白名单读盘 + 日志走 `command_allowlist_hit`（唯一读取点，fail-closed）。
    pub fn fast_path<R: tauri::Runtime>(
        app: &tauri::AppHandle<R>,
        app_data: &Path,
        command: &str,
    ) -> bool {
        if !Self::is_single_program_shape(command) {
            return false;
        }
        if Self::bare_program(command).is_some_and(|p| ALLOWED_PROGRAMS.contains(&p.as_str())) {
            return true;
        }
        let canonical = command_allowlist::canonical_command_line(command);
        command_allowlist_hit(app, app_data, &canonical)
    }

    /// 该命令能否被「始终允许此命令」记住：必须是单程序形态（带元字符的命令即便记住，
    /// 下次也不会走快路径，写进去只会造成「点了始终允许却照样弹窗」的假象），
    /// 且不是本来就免确认的内置程序。
    pub fn rememberable(command: &str) -> bool {
        Self::is_single_program_shape(command) && !Self::is_builtin_whitelisted(command)
    }

    /// 「始终允许此命令」落盘：规范命令行追加到 command_allowlist.txt（精确条目，不写通配）。
    /// 入参是**原始命令串**；不可记住的命令返回带原因的错误。
    pub fn remember(
        app_data: &Path,
        raw_command: &str,
    ) -> Result<command_allowlist::AppendOutcome, String> {
        if raw_command.trim().is_empty() {
            return Err("命令为空".to_string());
        }
        if Self::has_shell_metachar(raw_command) {
            return Err(
                "命令含 shell 元字符（| & > < ; ` $ ( ) 或换行），不能记入命令白名单——每次都需确认"
                    .to_string(),
            );
        }
        if !Self::is_single_program_shape(raw_command) {
            return Err("禁止记住解释器内联代码（node -e / python -c 等）".to_string());
        }
        if Self::is_builtin_whitelisted(raw_command) {
            let program = Self::bare_program(raw_command).unwrap_or_default();
            return Err(format!(
                "'{program}' 已在内置程序白名单内（本就免确认），无需写入命令白名单"
            ));
        }
        command_allowlist::append(
            app_data,
            &command_allowlist::canonical_command_line(raw_command),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn metachar_detection_covers_spec_set_and_more() {
        for c in [
            "a | b",
            "a & b",
            "a && b",
            "a > f",
            "a < f",
            "a; b",
            "echo `x`",
            "echo $HOME",
            "echo $(x)",
            "a\nb",
        ] {
            assert!(ExecPolicy::has_shell_metachar(c), "{c:?} 应判含元字符");
        }
        for c in [
            "git status",
            "npm run build --silent",
            "node script.js \"a b\"",
            "git log -n 5 --oneline",
        ] {
            assert!(!ExecPolicy::has_shell_metachar(c), "{c:?} 不应判含元字符");
        }
    }

    #[test]
    fn builtin_programs_are_fast_path_only_for_single_program_shape() {
        for c in [
            "git status",
            "npm run dev",
            "node script.js",
            "cargo test --workspace",
            "python3 a.py",
        ] {
            assert!(
                ExecPolicy::is_builtin_whitelisted(c),
                "{c:?} 应命中内置白名单"
            );
        }
        // 元字符 → 不是单程序，哪怕首词是 git
        for c in [
            "git status && rm -rf x",
            "git log | head",
            "git status; ls",
            "git log > out.txt",
            "git commit -m \"$(whoami)\"",
        ] {
            assert!(
                !ExecPolicy::is_builtin_whitelisted(c),
                "{c:?} 带元字符不得免确认"
            );
        }
        // 首词不在白名单 / 带路径 / 带环境变量前缀
        for c in [
            "rm -rf /tmp/x",
            "ls",
            "./git status",
            "/tmp/node a.js",
            "FOO=1 git status",
            "curl http://x",
            "GIT status",
        ] {
            assert!(
                !ExecPolicy::is_builtin_whitelisted(c),
                "{c:?} 不应命中内置白名单"
            );
        }
        // Windows 后缀写法
        assert!(ExecPolicy::is_builtin_whitelisted("git.exe status"));
        assert!(ExecPolicy::is_builtin_whitelisted("npm.cmd run build"));
    }

    #[test]
    fn inline_interpreter_code_is_never_fast_path() {
        for c in [
            "node -e console.log(1)",
            "python -c print(1)",
            "python3 -c x",
            "npx -c \"node -e x\"",
            "npm exec node -e x",
        ] {
            assert!(
                !ExecPolicy::is_single_program_shape(c),
                "{c:?} 内联代码不得免确认"
            );
            assert!(!ExecPolicy::is_builtin_whitelisted(c));
        }
        // 脚本文件执行不受影响
        assert!(ExecPolicy::is_single_program_shape("node script.js"));
        assert!(ExecPolicy::is_single_program_shape(
            "npx eslint -c config.json"
        ));
    }

    #[test]
    fn empty_command_is_not_single_program() {
        assert!(!ExecPolicy::is_single_program_shape(""));
        assert!(!ExecPolicy::is_single_program_shape("   "));
    }

    #[test]
    fn rememberable_requires_single_program_and_not_builtin() {
        assert!(ExecPolicy::rememberable("yeli-probe --x"));
        assert!(ExecPolicy::rememberable(
            "powershell -NoProfile -Command ls"
        ));
        assert!(
            !ExecPolicy::rememberable("git status"),
            "内置白名单本就免确认"
        );
        assert!(!ExecPolicy::rememberable("a | b"), "带元字符不可记住");
        assert!(!ExecPolicy::rememberable("node -e x"));
        assert!(!ExecPolicy::rememberable(""));
    }

    #[test]
    fn remember_appends_canonical_line_and_is_idempotent() {
        let tmp = tempdir().unwrap();
        let first =
            ExecPolicy::remember(tmp.path(), "powershell  -Command   \"Get-Date\"").unwrap();
        assert_eq!(first, command_allowlist::AppendOutcome::Appended);
        let text = std::fs::read_to_string(command_allowlist::allowlist_path(tmp.path())).unwrap();
        assert!(
            text.contains("\npowershell -Command \"Get-Date\"\n"),
            "应写入规范化后的精确命令行, got: {text}"
        );
        let again = ExecPolicy::remember(tmp.path(), "powershell -Command  \"Get-Date\"").unwrap();
        assert_eq!(again, command_allowlist::AppendOutcome::AlreadyPresent);
    }

    #[test]
    fn remember_rejects_unrememberable_commands_without_touching_disk() {
        let tmp = tempdir().unwrap();
        let cases = [
            ("git status", "内置程序白名单"),
            ("node -e x", "内联代码"),
            ("yeli-probe | tee out", "元字符"),
            ("yeli-probe && rm x", "元字符"),
            ("   ", "命令为空"),
        ];
        for (cmd, needle) in cases {
            let err = ExecPolicy::remember(tmp.path(), cmd).unwrap_err();
            assert!(err.contains(needle), "{cmd:?} → {err}");
        }
        assert!(!command_allowlist::allowlist_path(tmp.path()).exists());
    }

    #[test]
    fn remember_rejects_credential_like_command() {
        let tmp = tempdir().unwrap();
        let err = ExecPolicy::remember(
            tmp.path(),
            "powershell -Command \"curl -H 'Authorization: Bearer abcdefgh12345678' https://x\"",
        )
        .unwrap_err();
        assert!(err.contains("凭据"), "got: {err}");
        assert!(!command_allowlist::allowlist_path(tmp.path()).exists());
    }
}
