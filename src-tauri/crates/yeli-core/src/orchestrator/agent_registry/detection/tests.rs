use super::locator::*;
use super::*;
use std::fs;

fn write_fake_cli(dir: &Path, name: &str, exit_code: i32) -> PathBuf {
    #[cfg(windows)]
    {
        let path = dir.join(format!("{name}.cmd"));
        fs::write(&path, format!("@echo off\r\nexit /b {exit_code}\r\n")).unwrap();
        path
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        fs::write(&path, format!("#!/bin/sh\nexit {exit_code}\n")).unwrap();
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&path, permissions).unwrap();
        path
    }
}

#[test]
fn path_sdk_binary_and_shim_target_are_not_local_cli_installs() {
    let temp = tempfile::tempdir().unwrap();
    let sdk = temp
        .path()
        .join("node_modules/@anthropic-ai/claude-agent-sdk-win32-x64");
    fs::create_dir_all(&sdk).unwrap();
    let binary = write_fake_cli(&sdk, "claude", 0);
    assert!(find_cli_in_roots("claude", &[sdk.clone()]).is_none());
    assert!(!probe_cli_path(&binary, CLI_PROBE_TIMEOUT).available);
    #[cfg(windows)]
    {
        let shim = temp.path().join("claude.cmd");
        fs::write(&shim, "@echo off\r\n\"%dp0%node_modules\\@anthropic-ai\\claude-agent-sdk-win32-x64\\claude.cmd\" %*\r\n").unwrap();
        assert!(!probe_cli_path(&shim, CLI_PROBE_TIMEOUT).available);
    }
}

fn write_slow_cli(dir: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let path = dir.join("slow.cmd");
        fs::write(
            &path,
            "@echo off\r\nping -n 6 127.0.0.1 >nul\r\nexit /b 0\r\n",
        )
        .unwrap();
        path
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("slow");
        fs::write(&path, "#!/bin/sh\nsleep 5\n").unwrap();
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&path, permissions).unwrap();
        path
    }
}

#[cfg(windows)]
#[test]
fn windows_prefers_exe_then_cmd_and_ignores_extensionless() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("tool"), b"").unwrap();
    fs::write(dir.path().join("tool.cmd"), b"").unwrap();
    fs::write(dir.path().join("tool.exe"), b"").unwrap();
    let roots = vec![dir.path().to_path_buf()];

    let found = find_cli_in_roots("tool", &roots).unwrap();
    assert_eq!(
        found.file_name().and_then(|name| name.to_str()),
        Some("tool.exe")
    );

    fs::remove_file(dir.path().join("tool.exe")).unwrap();
    let found = find_cli_in_roots("tool", &roots).unwrap();
    assert_eq!(
        found.file_name().and_then(|name| name.to_str()),
        Some("tool.cmd")
    );

    fs::remove_file(dir.path().join("tool.cmd")).unwrap();
    assert!(
        find_cli_in_roots("tool", &roots).is_none(),
        "Windows 不得命中无扩展 POSIX shim"
    );
}

#[cfg(windows)]
#[test]
fn global_package_bin_exe_is_found() {
    let dir = tempfile::tempdir().unwrap();
    let modules = dir.path().join("node_modules");
    let bin = modules.join("@scope/tool/bin");
    fs::create_dir_all(&bin).unwrap();
    let exe = bin.join("tool.exe");
    fs::write(&exe, b"").unwrap();

    let found = find_package_bin("tool", &[modules], ".exe").unwrap();
    assert_eq!(
        found.file_name().and_then(|name| name.to_str()),
        Some("tool.exe")
    );
    assert!(found.is_file());
}

#[cfg(windows)]
#[test]
fn sdk_package_bin_is_not_counted_as_cli_install() {
    let dir = tempfile::tempdir().unwrap();
    let modules = dir.path().join("node_modules");
    let sdk_dir = modules.join("@anthropic-ai/claude-agent-sdk-win32-x64");
    fs::create_dir_all(&sdk_dir).unwrap();
    fs::write(sdk_dir.join("claude.exe"), b"").unwrap();

    assert!(find_package_bin("claude", &[modules], ".exe").is_none());
}

#[cfg(not(windows))]
#[test]
fn unix_finds_extensionless_cli() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_fake_cli(dir.path(), "tool", 0);
    let roots = vec![dir.path().to_path_buf()];
    let found = find_cli_in_roots("tool", &roots).unwrap();
    assert_eq!(
        found.file_name().and_then(|name| name.to_str()),
        path.file_name().and_then(|name| name.to_str())
    );
    assert!(found.is_file());
}

#[test]
fn fake_cli_passes_without_any_sdk() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_fake_cli(dir.path(), "cli", 0);
    assert!(!dir.path().join("node_modules").exists());
    let availability = probe_cli_path(&path, Duration::from_secs(2));
    assert!(availability.available, "{}", availability.detail);
    assert!(availability.path.is_some());
}

#[test]
fn version_failure_reports_exit_code() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_fake_cli(dir.path(), "cli", 1);
    let availability = probe_cli_path(&path, Duration::from_secs(2));
    assert!(!availability.available);
    assert!(
        availability.detail.contains("退出码 1"),
        "{}",
        availability.detail
    );
}

#[test]
fn version_timeout_is_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_slow_cli(dir.path());
    let started = Instant::now();
    let availability = probe_cli_path(&path, Duration::from_millis(150));
    assert!(!availability.available);
    assert!(
        availability.detail.contains("超时"),
        "{}",
        availability.detail
    );
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "探测必须在有界时间内返回"
    );
}

/// 静态解析出的 target 不存在不再提前否决：结论由 `--version` 实际结果给出。
#[cfg(windows)]
#[test]
fn missing_static_target_defers_to_version_probe() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("broken.cmd");
    fs::write(
        &path,
        "@echo off\r\n\"%~dp0node_modules\\missing\\bin\\cli.exe\" --version\r\n",
    )
    .unwrap();
    let availability = probe_cli_path(&path, Duration::from_secs(2));
    assert!(!availability.available);
    assert!(
        availability.detail.contains("--version 失败"),
        "{}",
        availability.detail
    );
    assert!(
        !availability.detail.contains("target 不存在"),
        "不得凭静态猜测否决: {}",
        availability.detail
    );
}

/// 桌面端生成的自定义批处理（DeepSeek Harness `dsh.CMD` 形态）：
/// `set "ROOT=%~dp0.."` 会被静态解析成目录，`%ROOT%\...` 是变量占位；
/// 只要 `--version` 成功且含版本号就必须判可用。
#[cfg(windows)]
#[test]
fn custom_batch_with_dp0_variables_is_available_when_version_succeeds() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("resources/runtime/cli/bin");
    fs::create_dir_all(&bin).unwrap();
    let path = bin.join("dsh.CMD");
    fs::write(
        &path,
        concat!(
            "@echo off\r\n",
            "setlocal\r\n",
            "set \"ROOT=%~dp0..\"\r\n",
            "set \"NODE=%~dp0..\\..\\node\\node.exe\"\r\n",
            "if /i \"%~1\"==\"--version\" goto :version\r\n",
            "\"%NODE%\" \"%ROOT%\\dist\\cli.js\" %*\r\n",
            "exit /b %ERRORLEVEL%\r\n",
            ":version\r\n",
            "echo 0.2.2-rc.5\r\n",
            "exit /b 0\r\n",
        ),
    )
    .unwrap();
    assert!(
        !npm_shim_targets(&path).is_empty(),
        "前提：静态解析会猜出不存在/非文件的 target"
    );

    let availability = probe_cli_path_checked(
        &path,
        Duration::from_secs(3),
        VersionCheck::RejectWindowsShell,
    );
    assert!(availability.available, "{}", availability.detail);
    assert_eq!(availability.path.as_deref(), Some(path.as_path()));
    assert!(
        availability.targets.iter().all(|target| target.is_file()),
        "只记录确实存在的文件: {:?}",
        availability.targets
    );

    let mut cache = AvailabilityCache::new(Duration::from_secs(60));
    cache.insert("deepseek", availability);
    assert!(
        cache.lookup("deepseek", Instant::now()).is_some(),
        "不存在的猜测 target 不得让缓存立即失效"
    );
}

#[cfg(windows)]
#[test]
fn repo_node_modules_bin_is_excluded_but_global_cli_still_works() {
    let repo = tempfile::tempdir().unwrap();
    let repo_bin = repo.path().join("node_modules/.bin");
    fs::create_dir_all(&repo_bin).unwrap();
    write_fake_cli(&repo_bin, "tool", 0);
    let global = tempfile::tempdir().unwrap();
    let global_cli = write_fake_cli(global.path(), "tool", 0);
    let exclusions = SelfExclusions::for_repo(repo.path());

    assert!(
        find_cli_in_roots_with("tool", &[repo_bin], &exclusions).is_none(),
        "YELI 开发 node_modules/.bin 不能当成用户安装"
    );
    let nested_bin = repo.path().join("packages/tool/node_modules/.bin");
    fs::create_dir_all(&nested_bin).unwrap();
    write_fake_cli(&nested_bin, "tool", 0);
    assert!(
        find_cli_in_roots_with("tool", &[nested_bin], &exclusions).is_none(),
        "仓库内嵌套 node_modules 也不能当成用户安装"
    );
    let found = find_cli_in_roots_with("tool", &[global.path().to_path_buf()], &exclusions)
        .expect("其它位置的全局 CLI 仍应可用");
    assert_eq!(
        found.file_name().and_then(|name| name.to_str()),
        global_cli.file_name().and_then(|name| name.to_str())
    );
    assert!(found.is_file());
}

#[cfg(windows)]
#[test]
fn repo_package_bin_is_excluded_but_global_package_bin_works() {
    let repo = tempfile::tempdir().unwrap();
    let repo_modules = repo.path().join("node_modules");
    let repo_bin = repo_modules.join("@scope/tool/bin");
    fs::create_dir_all(&repo_bin).unwrap();
    fs::write(repo_bin.join("tool.exe"), b"").unwrap();
    let exclusions = SelfExclusions::for_repo(repo.path());
    assert!(
        find_package_bin_with("tool", &[repo_modules.clone()], ".exe", &exclusions).is_none(),
        "自有 node_modules 包 bin 不能当成用户安装"
    );

    let global = tempfile::tempdir().unwrap();
    let global_modules = global.path().join("node_modules");
    let global_bin = global_modules.join("@scope/tool/bin");
    fs::create_dir_all(&global_bin).unwrap();
    fs::write(global_bin.join("tool.exe"), b"").unwrap();
    assert!(
        find_package_bin_with(
            "tool",
            &[global_modules],
            ".exe",
            &SelfExclusions::for_repo(repo.path())
        )
        .is_some(),
        "其他全局包 bin 仍应可用"
    );
}

#[cfg(windows)]
#[test]
fn symlink_target_under_repo_is_excluded() {
    let repo = tempfile::tempdir().unwrap();
    let target = repo.path().join("node_modules/pkg/tool.exe");
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    fs::write(&target, b"").unwrap();
    let global = tempfile::tempdir().unwrap();
    let link = global.path().join("tool.exe");
    if std::os::windows::fs::symlink_file(&target, &link).is_err() {
        return; // 无符号链接权限时跳过；逻辑由 canonical 路径排除覆盖
    }
    let exclusions = SelfExclusions::for_repo(repo.path());
    assert!(
        find_cli_in_roots_with("tool", &[global.path().to_path_buf()], &exclusions).is_none(),
        "符号链接 target 落在自有 node_modules 也必须排除"
    );
}

#[cfg(windows)]
#[test]
fn npm_shim_target_participates_in_cache_invalidation() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("node_modules/pkg/bin/tool.js");
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    fs::write(&target, "process.exit(0)").unwrap();
    let shim_dir = dir.path().join("node_modules/.bin");
    fs::create_dir_all(&shim_dir).unwrap();
    let shim = shim_dir.join("tool.cmd");
    fs::write(
        &shim,
        "@ECHO off\r\nendLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & \"%_prog%\"  \"%dp0%\\..\\pkg\\bin\\tool.js\" %*\r\n",
    )
    .unwrap();

    let targets = npm_shim_targets(&shim);
    assert_eq!(targets.len(), 1, "必须解析出 npm shim target");
    assert!(targets[0].is_file());

    let mut cache = AvailabilityCache::new(Duration::from_secs(60));
    cache.insert(
        "x",
        CliAvailability {
            available: true,
            path: Some(shim),
            targets: targets.clone(),
            detail: "ok".into(),
            checked_at: Instant::now(),
        },
    );
    assert!(cache.lookup("x", Instant::now()).is_some());
    fs::remove_file(&target).unwrap();
    assert!(
        cache.lookup("x", Instant::now()).is_none(),
        "shim 存在但 target 被卸载必须立即失效"
    );
}

#[test]
fn cache_expires_and_invalidates_deleted_path() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cli");
    fs::write(&path, b"").unwrap();
    let mut cache = AvailabilityCache::new(Duration::from_millis(10));
    cache.insert(
        "x",
        CliAvailability {
            available: true,
            path: Some(path.clone()),
            targets: Vec::new(),
            detail: "ok".into(),
            checked_at: Instant::now(),
        },
    );
    assert!(cache.lookup("x", Instant::now()).is_some());

    std::thread::sleep(Duration::from_millis(30));
    assert!(
        cache.lookup("x", Instant::now()).is_none(),
        "TTL 过期必须失效"
    );

    let mut cache = AvailabilityCache::new(Duration::from_secs(60));
    cache.insert(
        "x",
        CliAvailability {
            available: true,
            path: Some(path.clone()),
            targets: Vec::new(),
            detail: "ok".into(),
            checked_at: Instant::now(),
        },
    );
    fs::remove_file(&path).unwrap();
    assert!(
        cache.lookup("x", Instant::now()).is_none(),
        "文件消失必须立即失效"
    );
}

#[test]
fn whitelist_is_exactly_four_agents_with_declared_transports() {
    use super::super::{validate_agent, AgentTransport};
    let names: Vec<_> = AGENT_WHITELIST.iter().map(|entry| entry.name).collect();
    assert_eq!(names, ["opencode", "claude", "deepseek", "command_code"]);
    for entry in AGENT_WHITELIST {
        assert!(entry.cli.is_some(), "{} 缺少 CLI", entry.name);
        assert!(
            entry.unsupported_reason.is_none(),
            "{} 不应标记不支持",
            entry.name
        );
    }
    let expect = [
        (
            "opencode",
            "opencode",
            AgentTransport::Acp { args: &["acp"] },
            false,
        ),
        ("claude", "claude", AgentTransport::ClaudeCli, false),
        (
            "deepseek",
            "dsh",
            AgentTransport::Acp {
                args: &["--profile", "acp"],
            },
            false,
        ),
        (
            "command_code",
            "cmd",
            AgentTransport::Acp { args: &["acp"] },
            true,
        ),
    ];
    for (name, cli, transport, shadows) in expect {
        let entry = validate_agent(name, None).unwrap();
        assert_eq!(entry.cli, Some(cli));
        assert_eq!(entry.transport, transport, "{name} 传输协议");
        assert_eq!(entry.shadows_system_command, shadows, "{name} 撞名标记");
    }
    for removed in ["codex", "qoder", "trae", "workbuddy", "pi"] {
        assert!(
            validate_agent(removed, None).is_err(),
            "{removed} 必须移出白名单"
        );
    }
}

/// Command Code 的 `cmd` 与 System32\cmd.exe 撞名：系统根下的候选一律跳过，用户目录的 shim 仍可命中。
#[cfg(windows)]
#[test]
fn system_root_candidates_are_skipped_for_shadowing_entries() {
    let fake_system = tempfile::tempdir().unwrap();
    let system32 = fake_system.path().join("System32");
    fs::create_dir_all(&system32).unwrap();
    fs::write(system32.join("cmd.exe"), b"").unwrap();
    let npm = tempfile::tempdir().unwrap();
    write_fake_cli(npm.path(), "cmd", 0);
    let roots = vec![system32.clone(), npm.path().to_path_buf()];

    let plain = find_cli_in_roots_with("cmd", &roots, &SelfExclusions::current()).unwrap();
    assert_eq!(
        plain.file_name().and_then(|n| n.to_str()),
        Some("cmd.exe"),
        "未打撞名标记时 .exe 优先（复现撞名）"
    );
    let exclusions =
        SelfExclusions::current().with_system_roots(vec![fake_system.path().to_path_buf()]);
    let found = find_cli_in_roots_with("cmd", &roots, &exclusions).unwrap();
    assert_eq!(found.file_name().and_then(|n| n.to_str()), Some("cmd.cmd"));
    assert!(find_cli_in_roots_with("cmd", &[system32], &exclusions).is_none());
}

#[test]
fn path_component_prefix_is_not_a_system_root_match() {
    let root = Path::new("C:/Windows");
    assert!(is_within(Path::new("C:/Windows/System32/cmd.exe"), root));
    assert!(!is_within(Path::new("C:/Windows2/cmd.exe"), root));
    #[cfg(windows)]
    assert!(is_within(Path::new("c:/WINDOWS/SysWOW64/cmd.exe"), root));
}

#[test]
fn windows_shell_banner_is_not_a_command_code_version() {
    let banner =
        "Microsoft Windows [版本 10.0.19045.5131]\r\n(c) Microsoft Corporation。保留所有权利。";
    assert!(validate_version_output(VersionCheck::RejectWindowsShell, banner).is_err());
    assert!(validate_version_output(VersionCheck::RejectWindowsShell, "").is_err());
    assert!(
        validate_version_output(VersionCheck::RejectWindowsShell, "command-code 0.4.2\n").is_ok()
    );
    assert!(validate_version_output(VersionCheck::ExitCodeOnly, banner).is_ok());
}

/// 真实系统 cmd.exe 走撞名校验：`--version` 退出码 0 也必须判不可用。
#[cfg(windows)]
#[test]
fn real_system_cmd_exe_is_rejected_by_version_check() {
    let system = locator::system_roots();
    let cmd = system[0].join("System32").join("cmd.exe");
    if !cmd.is_file() {
        return;
    }
    let availability = probe_cli_path_checked(
        &cmd,
        Duration::from_secs(5),
        VersionCheck::RejectWindowsShell,
    );
    assert!(!availability.available, "{}", availability.detail);
    assert!(
        availability.detail.contains("Windows"),
        "{}",
        availability.detail
    );
}

#[test]
fn version_output_is_captured_for_validation() {
    let dir = tempfile::tempdir().unwrap();
    #[cfg(windows)]
    let path = {
        let path = dir.path().join("ver.cmd");
        fs::write(
            &path,
            "@echo off\r\necho Microsoft Windows [Version 10.0]\r\n",
        )
        .unwrap();
        path
    };
    #[cfg(not(windows))]
    let path = {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.path().join("ver");
        fs::write(
            &path,
            "#!/bin/sh\necho 'Microsoft Windows [Version 10.0]'\n",
        )
        .unwrap();
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&path, permissions).unwrap();
        path
    };
    let plain = probe_cli_path(&path, Duration::from_secs(3));
    assert!(plain.available, "{}", plain.detail);
    let checked = probe_cli_path_checked(
        &path,
        Duration::from_secs(3),
        VersionCheck::RejectWindowsShell,
    );
    assert!(
        !checked.available,
        "横幅必须被捕获并拒绝: {}",
        checked.detail
    );
}
