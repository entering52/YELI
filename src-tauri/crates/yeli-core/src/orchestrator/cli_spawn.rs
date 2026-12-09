// src-tauri/crates/yeli-core/src/orchestrator/cli_spawn.rs
// 所属层级：L3 Agent 核心层
// 职责：本机编码智能体 CLI 子进程的统一启动/有界执行/进程树清理（ACP 与 Claude CLI 共用）。
// 对应规则：限制.md #73（文件头注释）、#12（禁 unwrap/expect/panic）、#16（长任务可取消）
//
// Windows 要点：
//   1. npm 全局安装的 `.cmd/.bat` shim 交给 std 的批处理参数转义（CVE-2024-24576 修复后的
//      安全实现：引号包裹元字符、`%` 防展开，无法安全转义时 spawn 直接报错而不是注入）。
//      cmd.exe 无法承载参数里的换行，批处理目标的 CR/LF 统一折成空格。
//   2. CREATE_NO_WINDOW：release（windows_subsystem="windows"）下不闪黑框。
//   3. 进程树清理：`taskkill /T /F`（cmd.exe → node 孙进程），再 kill 根进程。

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::process::Child;

use super::acp::client::AcpCancellation;

/// 目标是否为 Windows 批处理 shim（`.cmd` / `.bat`）。
pub(crate) fn is_batch(program: &Path) -> bool {
    program
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
}

/// 批处理目标的参数无法携带换行（cmd.exe 在换行处截断命令行）：CR/LF 折成空格。
pub(crate) fn batch_safe_arg(program: &Path, arg: &str) -> String {
    if is_batch(program) && (arg.contains('\n') || arg.contains('\r')) {
        arg.replace("\r\n", " ").replace(['\r', '\n'], " ")
    } else {
        arg.to_string()
    }
}

/// 组装 CLI 子进程命令（stdio 由调用方决定；kill_on_drop 为最后防线）。
pub(crate) fn command<S: AsRef<str>>(
    program: &Path,
    args: &[S],
    cwd: &Path,
) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(program);
    for arg in args {
        command.arg(batch_safe_arg(program, arg.as_ref()));
    }
    command.current_dir(cwd).kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    command
}

/// 终止子进程树：Windows 先 `taskkill /T /F`，再 kill 根进程并有界等待回收。
pub(crate) async fn kill_tree(child: &mut Child) {
    #[cfg(windows)]
    if let Some(pid) = child.id() {
        let killed = tokio::time::timeout(
            Duration::from_secs(2),
            tokio::process::Command::new("taskkill")
                .args(["/PID", &pid.to_string(), "/T", "/F"])
                .creation_flags(0x0800_0000)
                .kill_on_drop(true)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status(),
        )
        .await;
        if !matches!(killed, Ok(Ok(status)) if status.success()) {
            eprintln!("[yeli][cli] taskkill 未确认进程树终止: {killed:?}");
        }
    }
    if let Err(error) = child.start_kill() {
        eprintln!("[yeli][cli] kill 子进程失败: {error}");
    }
    if tokio::time::timeout(Duration::from_secs(2), child.wait())
        .await
        .is_err()
    {
        eprintln!("[yeli][cli] 子进程退出未确认");
    }
}

/// 一次有界 CLI 调用的结果（stdout/stderr 已按上限截断）。
#[derive(Debug, Default, Clone)]
pub(crate) struct CliOutput {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    pub cancelled: bool,
    /// 启动/等待失败或超时的描述；None 表示进程正常结束（退出码见 code）。
    pub error: Option<String>,
}

impl CliOutput {
    pub(crate) fn succeeded(&self) -> bool {
        self.error.is_none() && self.code == Some(0)
    }
}

/// 有界执行 CLI 调用的参数。
#[derive(Clone, Copy, Debug)]
pub(crate) struct RunLimits {
    pub timeout: Duration,
    pub max_bytes: usize,
    /// 超限时保留尾部（logs 类输出）而不是头部。
    pub keep_tail: bool,
}

/// 有界执行一次 CLI：超时/取消即杀进程树；stdout/stderr 并发读取并截断。
pub(crate) async fn run_cli(
    program: &Path,
    args: &[String],
    cwd: &Path,
    limits: RunLimits,
    cancel: Option<&AcpCancellation>,
) -> CliOutput {
    let mut command = command(program, args, cwd);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            return CliOutput {
                error: Some(format!("无法启动 {}: {error}", program.display())),
                ..CliOutput::default()
            }
        }
    };
    let stdout = child
        .stdout
        .take()
        .map(|pipe| tokio::spawn(read_capped(pipe, limits.max_bytes, limits.keep_tail)));
    let stderr = child.stderr.take().map(|pipe| {
        tokio::spawn(read_capped(
            pipe,
            limits.max_bytes.min(64 * 1024),
            limits.keep_tail,
        ))
    });
    let mut output = CliOutput::default();
    let never = AcpCancellation::default();
    let cancel = cancel.unwrap_or(&never);
    tokio::select! {
        biased;
        _ = cancel.cancelled() => {
            output.cancelled = true;
            output.error = Some("已取消".into());
            kill_tree(&mut child).await;
        }
        status = child.wait() => match status {
            Ok(status) => output.code = status.code(),
            Err(error) => output.error = Some(format!("等待进程失败: {error}")),
        },
        _ = tokio::time::sleep(limits.timeout) => {
            output.timed_out = true;
            output.error = Some(format!("timeout {}ms", limits.timeout.as_millis()));
            kill_tree(&mut child).await;
        }
    }
    output.stdout = collect(stdout).await;
    output.stderr = collect(stderr).await;
    output
}

async fn collect(handle: Option<tokio::task::JoinHandle<String>>) -> String {
    let Some(handle) = handle else {
        return String::new();
    };
    // 孙进程可能继承管道迟迟不关：有界等待，超时即放弃剩余输出。
    match tokio::time::timeout(Duration::from_secs(1), handle).await {
        Ok(Ok(text)) => text,
        _ => String::new(),
    }
}

async fn read_capped<R: tokio::io::AsyncRead + Unpin>(
    mut pipe: R,
    max: usize,
    keep_tail: bool,
) -> String {
    let mut kept: Vec<u8> = Vec::new();
    let mut buffer = [0u8; 8192];
    loop {
        match pipe.read(&mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                kept.extend_from_slice(&buffer[..read]);
                if kept.len() > max {
                    if keep_tail {
                        let excess = kept.len() - max;
                        kept.drain(..excess);
                    } else {
                        kept.truncate(max);
                    }
                }
            }
        }
    }
    String::from_utf8_lossy(&kept).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_targets_fold_newlines_but_exe_keeps_them() {
        let cmd = Path::new("C:/npm/claude.CMD");
        let exe = Path::new("C:/npm/claude.exe");
        assert!(is_batch(cmd) && is_batch(Path::new("x.bat")) && !is_batch(exe));
        assert_eq!(batch_safe_arg(cmd, "a\r\nb\nc\rd"), "a b c d");
        assert_eq!(batch_safe_arg(exe, "a\nb"), "a\nb");
    }

    #[test]
    fn read_capped_keeps_head_or_tail() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let head = rt.block_on(read_capped(&b"0123456789"[..], 4, false));
        let tail = rt.block_on(read_capped(&b"0123456789"[..], 4, true));
        assert_eq!((head.as_str(), tail.as_str()), ("0123", "6789"));
    }

    /// Windows `.cmd` shim：cmd 元字符作为参数原样传入，不得执行第二条命令（原 Node 对抗测试迁入）。
    #[cfg(windows)]
    #[tokio::test]
    async fn batch_shim_metacharacters_do_not_inject_commands() {
        let dir = tempfile::tempdir().unwrap();
        let shim = dir.path().join("fake.cmd");
        std::fs::write(&shim, "@echo off\r\necho %*\r\n").unwrap();
        let marker = dir.path().join("injected.txt");
        let hostile = format!(
            "只读 & echo INJECTED > \"{}\" & %PATH% !COMSPEC! ^ | < > \"\\",
            marker.display()
        );
        let limits = RunLimits {
            timeout: Duration::from_secs(10),
            max_bytes: 64 * 1024,
            keep_tail: false,
        };
        let output = run_cli(&shim, &[hostile], dir.path(), limits, None).await;
        eprintln!("[batch-shim] {output:?}");
        // std 拒绝无法安全转义的参数时 spawn 报错同样安全；能执行时必须原样回显且无副作用。
        if output.error.is_none() {
            assert_eq!(output.code, Some(0), "{output:?}");
            assert!(output.stdout.contains("INJECTED"), "{output:?}");
        }
        assert!(
            !marker.exists(),
            "参数里的 & 不得执行第二条命令: {output:?}"
        );
    }

    #[tokio::test]
    async fn run_cli_timeout_kills_and_reports() {
        let dir = tempfile::tempdir().unwrap();
        #[cfg(windows)]
        let program = {
            let path = dir.path().join("slow.cmd");
            std::fs::write(&path, "@echo off\r\nping -n 30 127.0.0.1 >nul\r\n").unwrap();
            path
        };
        #[cfg(not(windows))]
        let program = {
            use std::os::unix::fs::PermissionsExt;
            let path = dir.path().join("slow");
            std::fs::write(&path, "#!/bin/sh\nsleep 30\n").unwrap();
            let mut permissions = std::fs::metadata(&path).unwrap().permissions();
            permissions.set_mode(0o755);
            std::fs::set_permissions(&path, permissions).unwrap();
            path
        };
        let started = std::time::Instant::now();
        let limits = RunLimits {
            timeout: Duration::from_millis(300),
            max_bytes: 1024,
            keep_tail: false,
        };
        let output = run_cli(&program, &[], dir.path(), limits, None).await;
        assert!(output.timed_out && !output.succeeded(), "{output:?}");
        assert!(started.elapsed() < Duration::from_secs(8));
    }
}
