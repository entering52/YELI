//! 命令执行运行时 — 后端（ExecBackend）
//! 职责: 把「一行命令 + 起始 cwd」包成子进程规格（程序/参数/环境），并在命令末尾追加
//! cwd marker 回收段（见 marker.rs）。两个后端，**不再有 cmd**：
//!
//! - `GitBashBackend`（默认）: 完整 POSIX/Bash 语法（管道、重定向、`&&`、heredoc、常用 POSIX 工具）。
//!   本机探测 Git for Windows 的 `bash.exe`；找不到时给出明确错误并提示切换 PowerShell。
//! - `PowerShellBackend`: Windows PowerShell（`powershell.exe -NoProfile -NonInteractive -Command`），
//!   UTF-8 输出 + 等价的 cwd marker。
//!
//! 后端由配置键 `exec.backend`（`"git-bash"` | `"powershell"`）选择；工具层据此**互斥**注入
//! `bash` 或 `shell`（同一回合绝不同时暴露两者，见 `ai_chat::tools::select_exec_tool`）。

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use tauri::Manager;

use super::executor::ExecSpec;
use super::marker::{CWD_MARKER_BEGIN, CWD_MARKER_END};

/// 找不到 Git Bash 时的错误文案（工具结果直接回给模型/用户，须自带下一步）。
pub const GIT_BASH_NOT_FOUND: &str =
    "未找到 Git Bash（已查找 PATH 中的 git.exe/bash.exe 与常见 Git for Windows 安装位置）。\
请安装 Git for Windows，或在 设置 → 常规 → 命令行后端 切换为 PowerShell。";

/// 命令行后端种类。配置值与工具名一一对应：git-bash ↔ `bash`，powershell ↔ `shell`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExecBackendKind {
    #[default]
    GitBash,
    PowerShell,
}

impl ExecBackendKind {
    /// 严格解析配置值（无别名、不区分大小写以外的容错——零历史兼容）。
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "git-bash" => Some(Self::GitBash),
            "powershell" => Some(Self::PowerShell),
            _ => None,
        }
    }

    pub fn as_config_str(self) -> &'static str {
        match self {
            Self::GitBash => "git-bash",
            Self::PowerShell => "powershell",
        }
    }

    /// 该后端对应的命令行工具名。
    pub fn tool_name(self) -> &'static str {
        match self {
            Self::GitBash => "bash",
            Self::PowerShell => "shell",
        }
    }

    pub fn from_tool_name(name: &str) -> Option<Self> {
        match name {
            "bash" => Some(Self::GitBash),
            "shell" => Some(Self::PowerShell),
            _ => None,
        }
    }
}

/// 读取 `exec.backend`（缺省 / ConfigManager 不可用 / 值非法 → 默认 git-bash；非法值留 warn）。
pub fn resolve_backend_kind<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> ExecBackendKind {
    let Some(cm) = app.try_state::<crate::config::ConfigManager<R>>() else {
        return ExecBackendKind::default();
    };
    let raw = cm
        .get::<String>("exec.backend")
        .unwrap_or_else(|| "git-bash".into());
    ExecBackendKind::parse(&raw).unwrap_or_else(|| {
        crate::emit_log(
            app,
            "warn",
            "AI_Tool",
            &format!("exec.backend 值无效（{raw}），按默认 git-bash 处理"),
        );
        ExecBackendKind::default()
    })
}

/// 命令行后端：把一次执行翻译成子进程规格。
pub trait ExecBackend: Send + Sync {
    fn kind(&self) -> ExecBackendKind;

    /// 构造一次执行的子进程规格（含 cwd marker 回收段与前台预算）。
    /// `cwd` 是会话当前目录（调用方已校验）；失败（如本机无 Git Bash）返回可直接回给模型的错误。
    fn build_spec(&self, command: &str, cwd: &str, timeout_secs: u64) -> Result<ExecSpec, String>;
}

/// 按种类取后端（进程级静态实例，无状态）。
pub fn backend_for(kind: ExecBackendKind) -> &'static dyn ExecBackend {
    static GIT_BASH: GitBashBackend = GitBashBackend {
        bash_override: None,
    };
    static POWERSHELL: PowerShellBackend = PowerShellBackend;
    match kind {
        ExecBackendKind::GitBash => &GIT_BASH,
        ExecBackendKind::PowerShell => &POWERSHELL,
    }
}

// ─────────────────────────── Git Bash ───────────────────────────

/// Git Bash 后端。`bash_override` 仅供测试注入固定路径；生产恒为 None（探测）。
pub struct GitBashBackend {
    pub(crate) bash_override: Option<PathBuf>,
}

/// Git Bash 的脚本包装：用户命令原样放在前面（换行分隔——heredoc 与行尾注释才安全），
/// 随后保存退出码、打印 cwd marker、以原退出码退出。
/// `pwd -W` 给 Windows 形态路径；不支持 `-W` 的 bash 回退 `$PWD`。
pub fn bash_script(command: &str) -> String {
    format!(
        "{}\n__yeli_rc=$?\necho \"{CWD_MARKER_BEGIN}$(pwd -W 2>/dev/null || echo \"$PWD\"){CWD_MARKER_END}\"\nexit $__yeli_rc",
        command.trim_end()
    )
}

impl ExecBackend for GitBashBackend {
    fn kind(&self) -> ExecBackendKind {
        ExecBackendKind::GitBash
    }

    fn build_spec(&self, command: &str, cwd: &str, timeout_secs: u64) -> Result<ExecSpec, String> {
        let bash = match &self.bash_override {
            Some(p) => p.clone(),
            None => detect_git_bash()?,
        };
        // -l 登录 shell：补全 PATH（/usr/bin、/mingw64/bin）；CHERE_INVOKING=1 阻止登录脚本
        // 把目录切回 $HOME，保持我们传入的 cwd。
        Ok(ExecSpec::new(bash.to_string_lossy().into_owned(), cwd)
            .with_args(vec!["-l".into(), "-c".into(), bash_script(command)])
            .with_env("CHERE_INVOKING", "1")
            .with_timeout(timeout_secs))
    }
}

/// 进程级缓存：只缓存成功结果（用户装完 Git 之后无需重启即可探测到）。
static GIT_BASH_CACHE: Mutex<Option<PathBuf>> = Mutex::new(None);

/// 探测本机 Git Bash。
pub fn detect_git_bash() -> Result<PathBuf, String> {
    if let Ok(guard) = GIT_BASH_CACHE.lock() {
        if let Some(p) = guard.as_ref().filter(|p| p.is_file()) {
            return Ok(p.clone());
        }
    }
    let path_dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|v| std::env::split_paths(&v).collect())
        .unwrap_or_default();
    let found = find_git_bash(
        &path_dirs,
        &|k| std::env::var(k).ok(),
        cfg!(windows),
        &|p| p.is_file(),
    )
    .ok_or_else(|| GIT_BASH_NOT_FOUND.to_string())?;
    if let Ok(mut guard) = GIT_BASH_CACHE.lock() {
        *guard = Some(found.clone());
    }
    Ok(found)
}

/// 目录是否为 WSL 启动器所在处（`System32\bash.exe` / `WindowsApps\bash.exe` 不是 Git Bash，
/// 它会把命令送进 WSL 发行版——路径与语义都不对，必须排除）。
fn is_wsl_launcher_dir(dir: &Path) -> bool {
    let norm = dir.to_string_lossy().to_lowercase().replace('\\', "/");
    norm.contains("/windows/system32") || norm.contains("/windowsapps")
}

/// 探测规则（纯函数，文件系统与环境变量由参数注入，便于单测）：
/// - Windows: ① PATH 里的 `git.exe` 推导安装根下 `bin|usr/bin/bash.exe`；
///   ② `%ProgramFiles%` / `%ProgramW6432%` / `%ProgramFiles(x86)%` / `%LOCALAPPDATA%\Programs` 下的 `Git`；
///   ③ PATH 里非 WSL 启动器的 `bash.exe`。
/// - 其它平台: PATH 里的 `bash`，再 `/bin/bash`、`/usr/bin/bash`。
pub(crate) fn find_git_bash(
    path_dirs: &[PathBuf],
    env: &dyn Fn(&str) -> Option<String>,
    windows: bool,
    is_file: &dyn Fn(&Path) -> bool,
) -> Option<PathBuf> {
    if !windows {
        let mut cands: Vec<PathBuf> = path_dirs.iter().map(|d| d.join("bash")).collect();
        cands.push(PathBuf::from("/bin/bash"));
        cands.push(PathBuf::from("/usr/bin/bash"));
        return cands.into_iter().find(|p| is_file(p));
    }
    let mut cands: Vec<PathBuf> = Vec::new();
    // ① git.exe → 安装根（`Git\cmd`、`Git\bin` → Git；`Git\mingw64\bin` → 再上一层）
    for dir in path_dirs {
        if !is_file(&dir.join("git.exe")) {
            continue;
        }
        let mut roots: Vec<&Path> = Vec::new();
        if let Some(p1) = dir.parent() {
            roots.push(p1);
            if let Some(p2) = p1.parent() {
                roots.push(p2);
            }
        }
        for root in roots {
            cands.push(root.join("bin").join("bash.exe"));
            cands.push(root.join("usr").join("bin").join("bash.exe"));
        }
    }
    // ② 常见安装位置
    for var in ["ProgramFiles", "ProgramW6432", "ProgramFiles(x86)"] {
        if let Some(base) = env(var) {
            cands.push(PathBuf::from(base).join("Git").join("bin").join("bash.exe"));
        }
    }
    if let Some(local) = env("LOCALAPPDATA") {
        cands.push(
            PathBuf::from(local)
                .join("Programs")
                .join("Git")
                .join("bin")
                .join("bash.exe"),
        );
    }
    // ③ PATH 上的 bash.exe（排除 WSL 启动器）
    for dir in path_dirs {
        if !is_wsl_launcher_dir(dir) {
            cands.push(dir.join("bash.exe"));
        }
    }
    cands.into_iter().find(|p| is_file(p))
}

// ─────────────────────────── PowerShell ───────────────────────────

/// PowerShell 后端：`-NoProfile -NonInteractive -Command <script>`。
pub struct PowerShellBackend;

/// PowerShell 脚本包装：UTF-8 输出 → 用户命令 → 退出状态 → cwd marker → 退出码。
/// 退出码：用户最后一条语句成功 → 0；失败 → 原生程序的 `$LASTEXITCODE`（非零整数）否则 1。
pub fn powershell_script(command: &str) -> String {
    format!(
        "try {{ [Console]::OutputEncoding = [System.Text.Encoding]::UTF8 }} catch {{}}\n\
         $OutputEncoding = [System.Text.Encoding]::UTF8\n\
         $ProgressPreference = 'SilentlyContinue'\n\
         {}\n\
         $__yeli_ok = $?\n\
         $__yeli_code = $LASTEXITCODE\n\
         Write-Output (\"{CWD_MARKER_BEGIN}\" + (Get-Location).ProviderPath + \"{CWD_MARKER_END}\")\n\
         if ($__yeli_ok) {{ exit 0 }}\n\
         if ($__yeli_code -is [int] -and $__yeli_code -ne 0) {{ exit $__yeli_code }}\n\
         exit 1",
        command.trim_end()
    )
}

/// PowerShell 可执行名：Windows 用自带的 Windows PowerShell 5.1；其它平台用 pwsh。
fn powershell_program() -> &'static str {
    if cfg!(windows) {
        "powershell.exe"
    } else {
        "pwsh"
    }
}

impl ExecBackend for PowerShellBackend {
    fn kind(&self) -> ExecBackendKind {
        ExecBackendKind::PowerShell
    }

    fn build_spec(&self, command: &str, cwd: &str, timeout_secs: u64) -> Result<ExecSpec, String> {
        Ok(ExecSpec::new(powershell_program(), cwd)
            .with_args(vec![
                "-NoProfile".into(),
                "-NonInteractive".into(),
                "-Command".into(),
                powershell_script(command),
            ])
            .with_timeout(timeout_secs))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn files(paths: &[&str]) -> HashSet<PathBuf> {
        paths.iter().map(PathBuf::from).collect()
    }

    fn no_env(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn kind_parse_is_strict_and_roundtrips() {
        assert_eq!(
            ExecBackendKind::parse("git-bash"),
            Some(ExecBackendKind::GitBash)
        );
        assert_eq!(
            ExecBackendKind::parse(" powershell "),
            Some(ExecBackendKind::PowerShell)
        );
        for bad in ["", "cmd", "bash", "Git-Bash", "PowerShell", "pwsh"] {
            assert_eq!(ExecBackendKind::parse(bad), None, "{bad:?} 不是合法后端值");
        }
        for kind in [ExecBackendKind::GitBash, ExecBackendKind::PowerShell] {
            assert_eq!(ExecBackendKind::parse(kind.as_config_str()), Some(kind));
            assert_eq!(
                ExecBackendKind::from_tool_name(kind.tool_name()),
                Some(kind)
            );
        }
        assert_eq!(ExecBackendKind::default(), ExecBackendKind::GitBash);
        assert_eq!(ExecBackendKind::GitBash.tool_name(), "bash");
        assert_eq!(ExecBackendKind::PowerShell.tool_name(), "shell");
        assert_eq!(ExecBackendKind::from_tool_name("exec_job"), None);
    }

    #[test]
    fn bash_script_wraps_marker_after_command_on_new_line() {
        let s = bash_script("cd sub && ls\n");
        assert!(s.starts_with("cd sub && ls\n__yeli_rc=$?\n"), "{s}");
        assert!(s.contains(CWD_MARKER_BEGIN) && s.contains(CWD_MARKER_END));
        assert!(s.contains("pwd -W"), "Windows 形态路径优先: {s}");
        assert!(
            s.ends_with("exit $__yeli_rc"),
            "必须保留用户命令的退出码: {s}"
        );
    }

    #[test]
    fn bash_script_keeps_heredoc_intact() {
        let cmd = "cat <<'EOF'\nhello\nEOF";
        let s = bash_script(cmd);
        assert!(s.starts_with(cmd), "heredoc 原样在前: {s}");
        // 终止符 EOF 独占一行之后才是我们的收尾，heredoc 不会吞掉收尾段
        assert!(s.contains("EOF\n__yeli_rc=$?"), "{s}");
    }

    #[test]
    fn powershell_script_wraps_utf8_marker_and_exit_code() {
        let s = powershell_script("Get-ChildItem | Select-Object -First 3");
        assert!(s.contains("OutputEncoding"), "UTF-8 输出: {s}");
        assert!(s.contains("Get-ChildItem | Select-Object -First 3\n$__yeli_ok = $?"));
        assert!(s.contains(CWD_MARKER_BEGIN) && s.contains(CWD_MARKER_END));
        assert!(s.contains("(Get-Location).ProviderPath"));
        assert!(s.contains("exit $__yeli_code"), "原生程序退出码透传: {s}");
    }

    #[test]
    fn backends_never_use_cmd() {
        let gb = GitBashBackend {
            bash_override: Some(PathBuf::from("C:/Git/bin/bash.exe")),
        }
        .build_spec("echo hi", "C:/ws", 30)
        .unwrap();
        let ps = PowerShellBackend
            .build_spec("echo hi", "C:/ws", 30)
            .unwrap();
        for spec in [&gb, &ps] {
            let all = format!("{} {}", spec.program, spec.args.join(" ")).to_lowercase();
            assert!(!all.contains("cmd"), "后端不得走 cmd: {all}");
            assert!(!all.contains("/v:on"), "不得残留延迟扩展包装: {all}");
            assert_eq!(spec.cwd, "C:/ws");
            assert_eq!(spec.timeout_secs, 30);
        }
        assert_eq!(gb.args[..2], ["-l".to_string(), "-c".to_string()]);
        assert_eq!(gb.envs.get("CHERE_INVOKING").map(String::as_str), Some("1"));
        assert_eq!(
            ps.args[..3],
            [
                "-NoProfile".to_string(),
                "-NonInteractive".to_string(),
                "-Command".to_string()
            ]
        );
    }

    #[test]
    fn backend_for_maps_kind() {
        assert_eq!(
            backend_for(ExecBackendKind::GitBash).kind(),
            ExecBackendKind::GitBash
        );
        assert_eq!(
            backend_for(ExecBackendKind::PowerShell).kind(),
            ExecBackendKind::PowerShell
        );
    }

    #[test]
    fn find_git_bash_derives_root_from_git_exe_on_path() {
        let fs = files(&[
            "C:/Program Files/Git/cmd/git.exe",
            "C:/Program Files/Git/bin/bash.exe",
        ]);
        let got = find_git_bash(
            &[
                PathBuf::from("C:/Windows"),
                PathBuf::from("C:/Program Files/Git/cmd"),
            ],
            &no_env,
            true,
            &|p| fs.contains(p),
        );
        assert_eq!(
            got,
            Some(PathBuf::from("C:/Program Files/Git/bin/bash.exe"))
        );
    }

    #[test]
    fn find_git_bash_handles_mingw_bin_git_location() {
        let fs = files(&[
            "D:/Tools/Git/mingw64/bin/git.exe",
            "D:/Tools/Git/bin/bash.exe",
        ]);
        let got = find_git_bash(
            &[PathBuf::from("D:/Tools/Git/mingw64/bin")],
            &no_env,
            true,
            &|p| fs.contains(p),
        );
        assert_eq!(got, Some(PathBuf::from("D:/Tools/Git/bin/bash.exe")));
    }

    #[test]
    fn find_git_bash_falls_back_to_common_install_dirs() {
        let fs = files(&["C:/Program Files/Git/bin/bash.exe"]);
        let env = |k: &str| match k {
            "ProgramFiles" => Some("C:/Program Files".to_string()),
            _ => None,
        };
        let got = find_git_bash(&[], &env, true, &|p| fs.contains(p));
        assert_eq!(
            got,
            Some(PathBuf::from("C:/Program Files/Git/bin/bash.exe"))
        );
        // 用户级安装
        let fs2 = files(&["C:/Users/u/AppData/Local/Programs/Git/bin/bash.exe"]);
        let env2 = |k: &str| match k {
            "LOCALAPPDATA" => Some("C:/Users/u/AppData/Local".to_string()),
            _ => None,
        };
        assert_eq!(
            find_git_bash(&[], &env2, true, &|p| fs2.contains(p)),
            Some(PathBuf::from(
                "C:/Users/u/AppData/Local/Programs/Git/bin/bash.exe"
            ))
        );
    }

    #[test]
    fn find_git_bash_never_picks_wsl_launcher() {
        // 只有 System32 / WindowsApps 下的 bash.exe（WSL 启动器）→ 视为未找到
        let fs = files(&[
            "C:/Windows/System32/bash.exe",
            "C:/Users/u/AppData/Local/Microsoft/WindowsApps/bash.exe",
        ]);
        let dirs = [
            PathBuf::from("C:/Windows/System32"),
            PathBuf::from("C:/Users/u/AppData/Local/Microsoft/WindowsApps"),
        ];
        assert_eq!(
            find_git_bash(&dirs, &no_env, true, &|p| fs.contains(p)),
            None
        );
        // 同时有真 Git Bash 时选 Git
        let fs2 = files(&["C:/Windows/System32/bash.exe", "C:/Git/bin/bash.exe"]);
        let dirs2 = [
            PathBuf::from("C:/Windows/System32"),
            PathBuf::from("C:/Git/bin"),
        ];
        assert_eq!(
            find_git_bash(&dirs2, &no_env, true, &|p| fs2.contains(p)),
            Some(PathBuf::from("C:/Git/bin/bash.exe"))
        );
    }

    #[test]
    fn find_git_bash_none_gives_actionable_error_text() {
        assert!(
            GIT_BASH_NOT_FOUND.contains("PowerShell"),
            "要提示可切换 PowerShell"
        );
        assert!(GIT_BASH_NOT_FOUND.contains("设置"));
        assert_eq!(find_git_bash(&[], &no_env, true, &|_| false), None);
    }

    #[test]
    fn find_git_bash_unix_uses_path_bash() {
        let fs = files(&["/opt/tools/bash"]);
        let got = find_git_bash(&[PathBuf::from("/opt/tools")], &no_env, false, &|p| {
            fs.contains(p)
        });
        assert_eq!(got, Some(PathBuf::from("/opt/tools/bash")));
    }
}
