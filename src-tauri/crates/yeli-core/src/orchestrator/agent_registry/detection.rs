// src-tauri/crates/yeli-core/src/orchestrator/agent_registry/detection.rs
// 职责：本机 CLI 可执行文件发现与有界 `--version` 探测（可用性唯一真相）。
// 设计：静态发现（PATH / npm 全局根）+ 实际版本探测；短 TTL 快照，文件消失立即失效。
// 约束：不依赖项目内 SDK / native vendor；不下载、不认证、不运行 npx。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use super::{AgentEntry, AGENT_WHITELIST};

mod locator;

pub use locator::find_cli;
use locator::{absolute, find_cli_avoiding_system, SelfExclusions};

/// 单次 `--version` 探测上限；超时即判不可用并杀进程树。
pub const CLI_PROBE_TIMEOUT: Duration = Duration::from_secs(3);
/// 可用性快照 TTL：过期后下一次 list/spawn 重新探测。
const AVAILABILITY_TTL: Duration = Duration::from_secs(30);

#[derive(Clone, Debug)]
pub struct CliAvailability {
    pub available: bool,
    pub path: Option<PathBuf>,
    /// npm .cmd/.bat shim 解析到的真实 target（存在才可继续视为可用）
    pub targets: Vec<PathBuf>,
    /// 实际检测结果（成功只说明 `--version` 成功，不推断登录态）
    pub detail: String,
    checked_at: Instant,
}

impl CliAvailability {
    fn unavailable(detail: String) -> Self {
        Self {
            available: false,
            path: None,
            targets: Vec::new(),
            detail,
            checked_at: Instant::now(),
        }
    }
}

#[derive(Debug)]
struct AvailabilityCache {
    ttl: Duration,
    entries: HashMap<&'static str, CliAvailability>,
    full_refresh_at: Option<Instant>,
}

impl AvailabilityCache {
    fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            entries: HashMap::new(),
            full_refresh_at: None,
        }
    }

    fn insert(&mut self, name: &'static str, availability: CliAvailability) {
        self.entries.insert(name, availability);
    }

    fn lookup(&self, name: &str, now: Instant) -> Option<CliAvailability> {
        let availability = self.entries.get(name)?;
        if now.saturating_duration_since(availability.checked_at) >= self.ttl {
            return None;
        }
        // 文件/ shim target 消失即失效，不等 TTL。
        if availability.available {
            let path_exists = availability
                .path
                .as_ref()
                .is_some_and(|path| path.is_file());
            let targets_exist = availability.targets.iter().all(|target| target.is_file());
            if !path_exists || !targets_exist {
                return None;
            }
        }
        Some(availability.clone())
    }

    fn needs_refresh(&self, now: Instant) -> bool {
        match self.full_refresh_at {
            None => true,
            Some(at) if now.saturating_duration_since(at) >= self.ttl => true,
            Some(_) => AGENT_WHITELIST
                .iter()
                .any(|entry| self.lookup(entry.name, now).is_none()),
        }
    }
}

fn global_cache() -> &'static Mutex<AvailabilityCache> {
    static CACHE: OnceLock<Mutex<AvailabilityCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(AvailabilityCache::new(AVAILABILITY_TTL)))
}

fn lock_cache() -> MutexGuard<'static, AvailabilityCache> {
    match global_cache().lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

static REFRESH_LOCK: Mutex<()> = Mutex::new(());

/// 后台预热：启动时调用，不依赖前端打开 Agent 空间。
pub fn spawn_prewarm() {
    let _ = std::thread::Builder::new()
        .name("yeli-cli-availability".to_string())
        .spawn(prewarm_availability);
}

/// 全量刷新（全部 entry 并行探测，最坏耗时 ≈ 单次超时）。
pub fn prewarm_availability() {
    let _guard = match REFRESH_LOCK.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    let needs_refresh = {
        let cache = lock_cache();
        cache.needs_refresh(Instant::now())
    };
    if !needs_refresh {
        return;
    }
    let handles: Vec<_> = AGENT_WHITELIST
        .iter()
        .map(|entry| {
            std::thread::spawn(move || (entry.name, probe_entry(entry, CLI_PROBE_TIMEOUT)))
        })
        .collect();
    let mut results = Vec::with_capacity(handles.len());
    for handle in handles {
        if let Ok(result) = handle.join() {
            results.push(result);
        }
    }
    let refreshed_at = Instant::now();
    let mut cache = lock_cache();
    for (name, availability) in results {
        cache.insert(name, availability);
    }
    cache.full_refresh_at = Some(refreshed_at);
}

/// list 前调用：快照失效时阻塞刷新一次（通常已被 startup 预热命中）。
pub fn ensure_availability() {
    let needs_refresh = {
        let cache = lock_cache();
        cache.needs_refresh(Instant::now())
    };
    if needs_refresh {
        prewarm_availability();
    }
}

fn availability_for(entry: &AgentEntry) -> CliAvailability {
    let now = Instant::now();
    let cached = {
        let cache = lock_cache();
        cache.lookup(entry.name, now)
    };
    if let Some(availability) = cached {
        return availability;
    }
    ensure_availability();
    lock_cache()
        .lookup(entry.name, Instant::now())
        .unwrap_or_else(|| CliAvailability::unavailable("本机 CLI 检测快照失效，请重新检查".into()))
}

/// 执行前取可执行绝对路径：命中快照仍复核文件存在；文件消失则重新探测一次。
pub fn resolved_executable(entry: &AgentEntry) -> Result<PathBuf, String> {
    if let Some(reason) = entry.unsupported_reason {
        return Err(reason.to_string());
    }
    let availability = availability_for(entry);
    if availability.available {
        if let Some(path) = availability.path {
            if path.is_file() && targets_exist(&availability.targets) {
                return Ok(path);
            }
            let retry = probe_entry(entry, CLI_PROBE_TIMEOUT);
            if retry.available {
                if let Some(path) = retry.path.clone() {
                    if path.is_file() && targets_exist(&retry.targets) {
                        lock_cache().insert(entry.name, retry);
                        return Ok(path);
                    }
                }
            }
            return Err(availability_error(entry, &retry.detail));
        }
    }
    Err(availability_error(entry, &availability.detail))
}

fn targets_exist(targets: &[PathBuf]) -> bool {
    targets.iter().all(|target| target.is_file())
}

fn availability_error(entry: &AgentEntry, detail: &str) -> String {
    if let Some(reason) = entry.unsupported_reason {
        return reason.to_string();
    }
    if detail.trim().is_empty() {
        entry.install_hint.to_string()
    } else {
        format!("{detail}。{}", entry.install_hint)
    }
}

fn probe_entry(entry: &AgentEntry, timeout: Duration) -> CliAvailability {
    if let Some(reason) = entry.unsupported_reason {
        return CliAvailability::unavailable(reason.to_string());
    }
    let Some(command) = entry.cli else {
        return CliAvailability::unavailable("未配置 CLI 命令".to_string());
    };
    let (found, check) = if entry.shadows_system_command {
        (
            find_cli_avoiding_system(command),
            VersionCheck::RejectWindowsShell,
        )
    } else {
        (find_cli(command), VersionCheck::ExitCodeOnly)
    };
    let Some(path) = found else {
        let skipped = if entry.shadows_system_command {
            "；已跳过 %SystemRoot% 下的同名系统命令"
        } else {
            ""
        };
        return CliAvailability::unavailable(format!(
            "未找到 {command} 可执行文件（已搜索 PATH、%APPDATA%\\npm、NPM_CONFIG_PREFIX、Program Files\\nodejs 与存在的 D:\\software\\npm\\node_global{skipped}）"
        ));
    };
    probe_cli_path_checked(&path, timeout, check)
}

/// `--version` 输出校验口径。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VersionCheck {
    /// 只看退出码（未撞名条目）。
    ExitCodeOnly,
    /// 撞名条目：输出须含版本号，且不得是 Windows 命令处理器横幅（`cmd.exe --version`
    /// 会打印 "Microsoft Windows [Version …]" 后读到 stdin EOF 以 0 退出）。
    RejectWindowsShell,
}

pub(crate) fn validate_version_output(check: VersionCheck, output: &str) -> Result<(), String> {
    if check == VersionCheck::ExitCodeOnly {
        return Ok(());
    }
    let lower = output.to_ascii_lowercase();
    if lower.contains("microsoft windows") || lower.contains("microsoft corporation") {
        return Err(
            "输出是 Windows 命令处理器横幅（命中了系统 cmd.exe，不是 Command Code）".into(),
        );
    }
    if !output.chars().any(|c| c.is_ascii_digit()) {
        return Err("输出不含版本号，无法确认是目标 CLI".into());
    }
    Ok(())
}

#[cfg(test)]
fn probe_cli_path(path: &Path, timeout: Duration) -> CliAvailability {
    probe_cli_path_checked(path, timeout, VersionCheck::ExitCodeOnly)
}

fn probe_cli_path_checked(path: &Path, timeout: Duration, check: VersionCheck) -> CliAvailability {
    let checked_at = Instant::now();
    let exclusions = SelfExclusions::current();
    if exclusions.contains(path) {
        return CliAvailability::unavailable(format!(
            "{} 属于 YELI 自有依赖，不能视为用户安装",
            path.display()
        ));
    }
    let targets = npm_shim_targets(path);
    if let Some(target) = targets
        .iter()
        .find(|target| exclusions.contains(target.as_path()))
    {
        return CliAvailability::unavailable(format!(
            "{} 的 shim target 属于 YELI 自有依赖: {}",
            path.display(),
            target.display()
        ));
    }
    if let Some(missing) = targets.iter().find(|target| !target.is_file()) {
        let detail = format!(
            "{} 的 shim target 不存在: {}",
            path.display(),
            missing.display()
        );
        return CliAvailability {
            available: false,
            path: None,
            targets,
            detail,
            checked_at,
        };
    }
    match run_version_probe(path, timeout)
        .and_then(|output| validate_version_output(check, &output))
    {
        Ok(()) => CliAvailability {
            available: true,
            path: Some(path.to_path_buf()),
            targets,
            detail: format!("{} --version 成功", path.display()),
            checked_at,
        },
        Err(error) => CliAvailability {
            available: false,
            path: None,
            targets: Vec::new(),
            detail: format!("{} --version 失败：{error}", path.display()),
            checked_at,
        },
    }
}

/// 解析 npm `.cmd/.bat` shim 中的 `%dp0%` 真实 target；
/// target 参与缓存失效，卸载包但 shim 残留时不会继续报 available。
fn npm_shim_targets(path: &Path) -> Vec<PathBuf> {
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if extension != "cmd" && extension != "bat" {
        return Vec::new();
    }
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let base = path.parent().unwrap_or_else(|| Path::new("."));
    let mut targets = Vec::new();
    for line in text.lines() {
        if line.to_ascii_lowercase().contains("%_prog%") {
            collect_dp0_targets(line, base, &mut targets);
        }
    }
    if targets.is_empty() {
        for line in text.lines() {
            collect_dp0_targets(line, base, &mut targets);
        }
    }
    let mut seen = std::collections::HashSet::new();
    targets.retain(|target| {
        seen.insert(if cfg!(windows) {
            target.to_string_lossy().to_lowercase()
        } else {
            target.to_string_lossy().into_owned()
        })
    });
    targets
}

fn collect_dp0_targets(line: &str, base: &Path, out: &mut Vec<PathBuf>) {
    let lower = line.to_ascii_lowercase();
    let mut cursor = 0usize;
    while cursor < lower.len() {
        let Some((position, marker_len)) = ["%dp0%", "%~dp0"]
            .iter()
            .filter_map(|marker| {
                lower[cursor..]
                    .find(*marker)
                    .map(|offset| (cursor + offset, marker.len()))
            })
            .min_by_key(|(position, _)| *position)
        else {
            break;
        };
        let quoted = line[..position].ends_with('"');
        let rest = &line[position + marker_len..];
        let rest = rest.trim_start();
        cursor = position + marker_len;
        if rest.is_empty()
            || rest.starts_with('"')
            || rest.starts_with(')')
            || rest.starts_with('=')
        {
            continue;
        }
        let end = if quoted {
            rest.find('"').unwrap_or(rest.len())
        } else {
            rest.find(|character: char| {
                character == '"'
                    || character == '&'
                    || character == ')'
                    || character.is_whitespace()
            })
            .unwrap_or(rest.len())
        };
        let relative =
            rest[..end].trim_start_matches(|character| character == '\\' || character == '/');
        if relative.is_empty() || relative.to_ascii_lowercase().ends_with("node.exe") {
            continue;
        }
        out.push(absolute(base.join(relative)));
    }
}

/// 解析 CLI 可执行文件：Windows 只认 .exe/.cmd/.bat（不命中无扩展 POSIX shim），
/// 且全部根目录中 .exe 优先于 .cmd/.bat。
#[cfg(windows)]
fn version_command(path: &Path) -> Command {
    use std::os::windows::process::CommandExt;
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let mut command = if extension == "cmd" || extension == "bat" {
        let comspec = std::env::var_os("ComSpec").unwrap_or_else(|| "cmd.exe".into());
        let mut command = Command::new(comspec);
        // cmd /s /c ""C:\path\cli.cmd" --version" —— 外层引号由 cmd /s 剥掉。
        command.raw_arg(format!(" /d /s /c \"\"{}\" --version\"", path.display()));
        command
    } else {
        let mut command = Command::new(path);
        command.arg("--version");
        command
    };
    command.creation_flags(0x0800_0000);
    command
}

#[cfg(not(windows))]
fn version_command(path: &Path) -> Command {
    let mut command = Command::new(path);
    command.arg("--version");
    command
}

/// 有界 `--version`：成功返回 stdout+stderr 文本（各自最多 8KB）供撞名校验。
/// 读取在独立线程进行（管道写满不会卡住子进程），退出后最多再等 500ms 收尾。
fn run_version_probe(path: &Path, timeout: Duration) -> Result<String, String> {
    let mut command = version_command(path);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|error| format!("无法启动: {error}"))?;
    let readers = [
        child
            .stdout
            .take()
            .map(|s| spawn_capped_reader(Box::new(s))),
        child
            .stderr
            .take()
            .map(|s| spawn_capped_reader(Box::new(s))),
    ];
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    let mut output = String::new();
                    for reader in readers.into_iter().flatten() {
                        if let Ok(text) = reader.recv_timeout(Duration::from_millis(500)) {
                            output.push_str(&text);
                        }
                    }
                    return Ok(output);
                }
                return Err(match status.code() {
                    Some(code) => format!("退出码 {code}"),
                    None => "异常退出".to_string(),
                });
            }
            Ok(None) => {}
            Err(error) => {
                kill_child_tree(&mut child);
                return Err(format!("等待进程失败: {error}"));
            }
        }
        if Instant::now() >= deadline {
            kill_child_tree(&mut child);
            return Err(format!("超时（{}ms）", timeout.as_millis()));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn spawn_capped_reader(
    mut source: Box<dyn std::io::Read + Send>,
) -> std::sync::mpsc::Receiver<String> {
    use std::io::Read;
    let (tx, rx) = std::sync::mpsc::channel();
    let _ = std::thread::Builder::new()
        .name("yeli-cli-version-read".into())
        .spawn(move || {
            let mut kept = Vec::new();
            let mut buffer = [0u8; 1024];
            while let Ok(read) = source.read(&mut buffer) {
                if read == 0 {
                    break;
                }
                let room = 8192usize.saturating_sub(kept.len());
                kept.extend_from_slice(&buffer[..read.min(room)]);
            }
            let _ = tx.send(String::from_utf8_lossy(&kept).into_owned());
        });
    rx
}

fn kill_child_tree(child: &mut Child) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let pid = child.id();
        if pid != 0 {
            let pid = pid.to_string();
            let mut taskkill = Command::new("taskkill");
            taskkill
                .args(["/pid", pid.as_str(), "/T", "/F"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            taskkill.creation_flags(0x0800_0000);
            let _ = taskkill.status();
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(test)]
mod tests;
