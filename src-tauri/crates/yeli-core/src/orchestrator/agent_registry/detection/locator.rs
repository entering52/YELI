// src-tauri/crates/yeli-core/src/orchestrator/agent_registry/detection/locator.rs
// 职责：CLI 路径定位（PATH/npm 全局根/包 bin）与 YELI 自有路径排除。
// 约束：Windows 只认 .exe/.cmd/.bat；不命中无扩展 POSIX shim；不读 SDK 元数据。
//       与系统命令撞名的条目（Command Code 的 `cmd`）跳过 %SystemRoot% 下的一切候选。

use std::path::{Path, PathBuf};

pub fn find_cli(command: &str) -> Option<PathBuf> {
    find_cli_with(command, false)
}

/// 撞名条目专用：npm 全局目录 / 用户路径优先，%SystemRoot%（System32、SysWOW64…）一律跳过。
pub(crate) fn find_cli_avoiding_system(command: &str) -> Option<PathBuf> {
    find_cli_with(command, true)
}

fn find_cli_with(command: &str, avoid_system: bool) -> Option<PathBuf> {
    if command.contains('/') || command.contains('\\') {
        let candidate = PathBuf::from(command);
        return candidate.is_file().then(|| absolute(candidate));
    }
    let exclusions = if avoid_system {
        SelfExclusions::current().with_system_roots(system_roots())
    } else {
        SelfExclusions::current()
    };
    let mut roots = cli_search_roots();
    if avoid_system {
        // npm 全局目录与用户路径排到 PATH 之前：PATH 里系统目录通常在最前。
        let preferred = npm_global_roots();
        roots.sort_by_key(|root| !preferred.iter().any(|p| same_dir(p, root)));
    }
    let packages = npm_modules_dirs();
    #[cfg(windows)]
    {
        // 真 exe 全局优先：PATH/npm shim 先找 .exe，再找全局包 bin 的 .exe；
        // 之后才接受 .cmd/.bat shim。无扩展 POSIX shim 永不参与。
        if let Some(path) = find_shim_with(command, &roots, ".exe", &exclusions) {
            return Some(path);
        }
        if let Some(path) = find_package_bin_with(command, &packages, ".exe", &exclusions) {
            return Some(path);
        }
        for suffix in [".cmd", ".bat"] {
            if let Some(path) = find_shim_with(command, &roots, suffix, &exclusions) {
                return Some(path);
            }
            if let Some(path) = find_package_bin_with(command, &packages, suffix, &exclusions) {
                return Some(path);
            }
        }
        None
    }
    #[cfg(not(windows))]
    {
        if let Some(path) = find_shim_with(command, &roots, "", &exclusions) {
            return Some(path);
        }
        find_package_bin_with(command, &packages, "", &exclusions)
    }
}

#[cfg(test)]
pub(crate) fn find_cli_in_roots(command: &str, roots: &[PathBuf]) -> Option<PathBuf> {
    let exclusions = SelfExclusions::current();
    find_cli_in_roots_with(command, roots, &exclusions)
}

#[cfg(test)]
pub(crate) fn find_cli_in_roots_with(
    command: &str,
    roots: &[PathBuf],
    exclusions: &SelfExclusions,
) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        for suffix in [".exe", ".cmd", ".bat"] {
            if let Some(path) = find_shim_with(command, roots, suffix, exclusions) {
                return Some(path);
            }
        }
        None
    }
    #[cfg(not(windows))]
    {
        find_shim_with(command, roots, "", exclusions)
    }
}

/// YELI 自有路径排除：开发仓任意层 node_modules（含 npm run tauri dev 注入的 .bin）
/// 与 SDK 包内置的平台二进制；撞名条目另排除 %SystemRoot%。用户其它项目/全局安装不受影响。
#[derive(Debug, Clone)]
pub(crate) struct SelfExclusions {
    repo_root: Option<PathBuf>,
    system_roots: Vec<PathBuf>,
}

impl SelfExclusions {
    pub(crate) fn current() -> Self {
        Self {
            repo_root: yeli_repo_root(),
            system_roots: Vec::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn for_repo(repo_root: &Path) -> Self {
        Self {
            repo_root: Some(absolute(repo_root.to_path_buf())),
            system_roots: Vec::new(),
        }
    }

    pub(crate) fn with_system_roots(mut self, roots: Vec<PathBuf>) -> Self {
        self.system_roots = roots;
        self
    }

    pub(crate) fn contains(&self, path: &Path) -> bool {
        if is_sdk_dependency(path) || is_sdk_dependency(&absolute(path.to_path_buf())) {
            return true;
        }
        if self
            .system_roots
            .iter()
            .any(|root| is_within(path, root) || is_within(&absolute(path.to_path_buf()), root))
        {
            return true;
        }
        let Some(repo_root) = &self.repo_root else {
            return false;
        };
        let resolved = absolute(path.to_path_buf());
        // 开发仓任意层级的 node_modules 不算用户安装。
        resolved.starts_with(repo_root)
            && resolved
                .components()
                .any(|component| component.as_os_str() == std::ffi::OsStr::new("node_modules"))
    }
}

fn yeli_repo_root() -> Option<PathBuf> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .find(|root| root.join("src-tauri").is_dir())
        .map(|root| absolute(root.to_path_buf()))
}

/// Windows 系统目录根（%SystemRoot% / %windir%，缺省 C:\Windows）；非 Windows 为空。
pub(crate) fn system_roots() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        let mut roots: Vec<PathBuf> = ["SystemRoot", "windir"]
            .iter()
            .filter_map(std::env::var_os)
            .map(PathBuf::from)
            .collect();
        if roots.is_empty() {
            roots.push(PathBuf::from(r"C:\Windows"));
        }
        roots.dedup_by(|a, b| same_dir(a, b));
        roots
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// 大小写不敏感（Windows）的目录前缀判定；只按路径组件比较，`C:\Windows2` 不算 `C:\Windows` 之内。
pub(crate) fn is_within(path: &Path, root: &Path) -> bool {
    if cfg!(windows) {
        let lower = |p: &Path| PathBuf::from(p.to_string_lossy().to_lowercase());
        lower(path).starts_with(lower(root))
    } else {
        path.starts_with(root)
    }
}

fn same_dir(a: &Path, b: &Path) -> bool {
    is_within(a, b) && is_within(b, a)
}

fn is_sdk_dependency(path: &Path) -> bool {
    path.ancestors().any(|package| {
        let Some(parent) = package.parent() else {
            return false;
        };
        let is_modules = |dir: &Path| dir.file_name().is_some_and(|n| n == "node_modules");
        let scoped = parent
            .file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with('@'))
            && parent.parent().is_some_and(is_modules);
        (is_modules(parent) || scoped)
            && package
                .file_name()
                .is_some_and(|n| n.to_string_lossy().to_lowercase().contains("sdk"))
    })
}

fn find_shim_with(
    command: &str,
    roots: &[PathBuf],
    suffix: &str,
    exclusions: &SelfExclusions,
) -> Option<PathBuf> {
    for root in roots {
        if exclusions.contains(root) {
            continue;
        }
        let candidate = root.join(format!("{command}{suffix}"));
        if !candidate.is_file() {
            continue;
        }
        let resolved = absolute(candidate);
        if exclusions.contains(&resolved) {
            continue;
        }
        return Some(resolved);
    }
    None
}

/// npm 全局包 bin（如 .../node_modules/@opencode/cli/bin/opencode.exe）。
/// 只扫有限全局 node_modules 的一层/两层，不遍历任意 PATH 目录。
#[cfg(test)]
pub(crate) fn find_package_bin(
    command: &str,
    modules_dirs: &[PathBuf],
    suffix: &str,
) -> Option<PathBuf> {
    find_package_bin_with(command, modules_dirs, suffix, &SelfExclusions::current())
}

pub(crate) fn find_package_bin_with(
    command: &str,
    modules_dirs: &[PathBuf],
    suffix: &str,
    exclusions: &SelfExclusions,
) -> Option<PathBuf> {
    for modules in modules_dirs {
        if exclusions.contains(modules) {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(modules) else {
            continue;
        };
        for entry in entries.flatten() {
            let package_dir = entry.path();
            if exclusions.contains(&package_dir) {
                continue;
            }
            let package_name = entry.file_name().to_string_lossy().to_lowercase();
            if package_name.starts_with('@') {
                let Ok(scoped_entries) = std::fs::read_dir(&package_dir) else {
                    continue;
                };
                for scoped_entry in scoped_entries.flatten() {
                    if exclusions.contains(&scoped_entry.path()) {
                        continue;
                    }
                    // SDK / 平台运行时残留不算 CLI 安装。
                    let name = scoped_entry.file_name().to_string_lossy().to_lowercase();
                    if is_runtime_package(&name) {
                        continue;
                    }
                    if let Some(found) =
                        package_bin_candidate(&scoped_entry.path(), command, suffix, exclusions)
                    {
                        return Some(found);
                    }
                }
            } else if !is_runtime_package(&package_name) {
                if let Some(found) =
                    package_bin_candidate(&package_dir, command, suffix, exclusions)
                {
                    return Some(found);
                }
            }
        }
    }
    None
}

fn is_runtime_package(name: &str) -> bool {
    name.contains("sdk")
        || name.contains("-win32-")
        || name.contains("-linux-")
        || name.contains("-darwin-")
}

fn package_bin_candidate(
    package_dir: &Path,
    command: &str,
    suffix: &str,
    exclusions: &SelfExclusions,
) -> Option<PathBuf> {
    for candidate in [
        package_dir.join("bin").join(format!("{command}{suffix}")),
        package_dir.join(format!("{command}{suffix}")),
    ] {
        if candidate.is_file() {
            let resolved = absolute(candidate);
            if exclusions.contains(&resolved) {
                continue;
            }
            return Some(resolved);
        }
    }
    None
}

fn npm_modules_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    #[cfg(windows)]
    {
        if let Some(dir) = std::env::var_os("APPDATA") {
            dirs.push(PathBuf::from(dir).join("npm/node_modules"));
        }
        if let Some(prefix) = std::env::var_os("NPM_CONFIG_PREFIX") {
            dirs.push(PathBuf::from(prefix).join("node_modules"));
        }
        if let Some(dir) = std::env::var_os("ProgramFiles") {
            dirs.push(PathBuf::from(dir).join("nodejs/node_modules"));
        }
        let user_global = PathBuf::from(r"D:\software\npm\node_global\node_modules");
        if user_global.is_dir() {
            dirs.push(user_global);
        }
    }
    #[cfg(not(windows))]
    {
        dirs.push(PathBuf::from("/usr/local/lib/node_modules"));
        if let Some(home) = std::env::var_os("HOME") {
            dirs.push(PathBuf::from(home).join(".npm-global/lib/node_modules"));
        }
        if let Some(prefix) = std::env::var_os("NPM_CONFIG_PREFIX") {
            dirs.push(PathBuf::from(prefix).join("lib/node_modules"));
        }
    }
    let mut seen = std::collections::HashSet::new();
    dirs.retain(|dir| {
        dir.is_dir()
            && seen.insert(if cfg!(windows) {
                dir.to_string_lossy().to_lowercase()
            } else {
                dir.to_string_lossy().into_owned()
            })
    });
    dirs
}

/// npm 全局 bin 目录与用户级路径（不含 PATH）；撞名条目以此为优先搜索面。
fn npm_global_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    #[cfg(windows)]
    {
        if let Some(dir) = std::env::var_os("APPDATA") {
            roots.push(PathBuf::from(dir).join("npm"));
        }
        if let Some(prefix) = std::env::var_os("NPM_CONFIG_PREFIX") {
            let prefix = PathBuf::from(prefix);
            roots.push(prefix.clone());
            roots.push(prefix.join("bin"));
        }
        if let Some(home) = std::env::var_os("USERPROFILE") {
            roots.push(PathBuf::from(home).join(".local/bin"));
        }
        // 用户实际全局包目录：存在才加入，不把 D 盘当唯一真相。
        let user_global = PathBuf::from(r"D:\software\npm\node_global");
        if user_global.is_dir() {
            roots.push(user_global);
        }
    }
    #[cfg(not(windows))]
    {
        if let Some(prefix) = std::env::var_os("NPM_CONFIG_PREFIX") {
            roots.push(PathBuf::from(prefix).join("bin"));
        }
        if let Some(home) = std::env::var_os("HOME") {
            roots.push(PathBuf::from(home).join(".npm-global/bin"));
            roots.push(PathBuf::from(home).join(".local/bin"));
        }
    }
    roots
}

fn cli_search_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Ok(path) = std::env::var("PATH") {
        roots.extend(std::env::split_paths(&path));
    }
    roots.extend(npm_global_roots());
    #[cfg(windows)]
    if let Some(dir) = std::env::var_os("ProgramFiles") {
        roots.push(PathBuf::from(dir).join("nodejs"));
    }
    let mut seen = std::collections::HashSet::new();
    roots.retain(|root| {
        if root.as_os_str().is_empty() {
            return false;
        }
        let key = if cfg!(windows) {
            root.to_string_lossy().to_lowercase()
        } else {
            root.to_string_lossy().into_owned()
        };
        seen.insert(key)
    });
    roots
}

pub(crate) fn absolute(path: PathBuf) -> PathBuf {
    let full = if path.is_absolute() {
        path
    } else {
        match std::env::current_dir() {
            Ok(cwd) => cwd.join(path),
            Err(_) => return path,
        }
    };
    dunce::canonicalize(&full).unwrap_or(full)
}
