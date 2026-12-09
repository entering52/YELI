// src-tauri/src/orchestrator/acp/frame.rs
// 所属层级：L3 Agent 核心层
// 职责：ACP v1 行协议（\n 定界 JSON-RPC 2.0 帧）读写 + 子进程 stderr 排空后台任务
// 对应规则：限制.md #73（文件头注释）、#12（禁 unwrap/expect/panic）、#15（tokio 锁不跨 await 持有）
//
// 设计说明（相对设计文档的偏离）：
//   AcpTransport 采用「每流一把 tokio::sync::Mutex」而不是把整个 transport 装进一把大锁。
//   原因：read_message 在持锁状态下 .await 阻塞读管道，若 shutdown 需要同一把锁去 kill 子进程，
//   会形成死锁（send_prompt 持有锁等消息，shutdown 等锁 kill）。拆成 stdin/stdout/child 三把
//   独立锁后，shutdown 先锁 child 杀掉进程（解除阻塞读），再接管 stdin/stdout 管道，无死锁。
//   stdin/stdout 字段放宽为 trait 对象仅为了可测性（from_duplex 假管道），生产路径
//   （new + read_message/write_message）行为不变。

use std::fmt;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, BufWriter};
use tokio::process::{Child, ChildStderr};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::types::RawMessage;

/// 帧层错误。
#[derive(Debug)]
pub enum FrameError {
    /// IO 读写失败。
    Io(std::io::Error),
    /// JSON 序列化失败。
    Json(serde_json::Error),
    /// stdout 读到 EOF（子进程退出或管道被关闭）。
    Eof,
    /// 管道已被关闭（shutdown 之后）。
    Closed,
    /// 其他错误。
    Other(String),
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FrameError::Io(e) => write!(f, "IO 错误: {e}"),
            FrameError::Json(e) => write!(f, "JSON 错误: {e}"),
            FrameError::Eof => write!(f, "子进程 stdout EOF"),
            FrameError::Closed => write!(f, "管道已关闭"),
            FrameError::Other(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for FrameError {}

/// ACP 行协议传输层。
pub struct AcpTransport {
    stdin: tokio::sync::Mutex<Option<BufWriter<Box<dyn tokio::io::AsyncWrite + Send + Unpin>>>>,
    stdout: tokio::sync::Mutex<
        Option<tokio::io::Lines<BufReader<Box<dyn tokio::io::AsyncRead + Send + Unpin>>>>,
    >,
    closed: CancellationToken,
    /// 子进程句柄；测试（from_duplex）时无真实子进程，为 None。
    child: tokio::sync::Mutex<Option<Child>>,
    /// 后台 stderr 排空任务句柄；测试（from_duplex）时无该任务，为 None。
    stderr_handle: Option<JoinHandle<()>>,
    /// stderr 最近 8KB（失败归因用：CLI 未返回结果就退出时把真实报错带给用户）。
    stderr_tail: std::sync::Arc<std::sync::Mutex<String>>,
}

impl AcpTransport {
    /// 由已 spawn 的子进程构造 transport，并启动 stderr 排空任务。
    pub fn new(mut child: Child) -> Result<Self, FrameError> {
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| FrameError::Other("子进程 stdin 管道未建立".to_string()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| FrameError::Other("子进程 stdout 管道未建立".to_string()))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| FrameError::Other("子进程 stderr 管道未建立".to_string()))?;

        let stderr_tail = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let stderr_handle = tokio::spawn(drain_stderr(stderr, stderr_tail.clone()));

        Ok(Self {
            stdin: tokio::sync::Mutex::new(Some(BufWriter::new(
                Box::new(stdin) as Box<dyn tokio::io::AsyncWrite + Send + Unpin>
            ))),
            stdout: tokio::sync::Mutex::new(Some(
                BufReader::new(Box::new(stdout) as Box<dyn tokio::io::AsyncRead + Send + Unpin>)
                    .lines(),
            )),
            closed: CancellationToken::new(),
            child: tokio::sync::Mutex::new(Some(child)),
            stderr_handle: Some(stderr_handle),
            stderr_tail,
        })
    }

    /// 仅供测试：用两条内存 duplex 流构造可回环的假管道，避开真实子进程。
    /// 参数 `stdin` 是 client 侧写入端（agent 侧读），`stdout` 是 agent 侧写入端
    /// （client 侧读），方向与 `new` 的 ChildStdin/ChildStdout 一致。生产路径不使用。
    #[cfg(test)]
    pub fn from_duplex(stdin: tokio::io::DuplexStream, stdout: tokio::io::DuplexStream) -> Self {
        Self {
            stdin: tokio::sync::Mutex::new(Some(BufWriter::new(
                Box::new(stdin) as Box<dyn tokio::io::AsyncWrite + Send + Unpin>
            ))),
            stdout: tokio::sync::Mutex::new(Some(
                BufReader::new(Box::new(stdout) as Box<dyn tokio::io::AsyncRead + Send + Unpin>)
                    .lines(),
            )),
            closed: CancellationToken::new(),
            child: tokio::sync::Mutex::new(None),
            stderr_handle: None,
            stderr_tail: Default::default(),
        }
    }

    /// stderr 最近的输出（最多 8KB）。
    pub fn stderr_tail(&self) -> String {
        self.stderr_tail
            .lock()
            .map(|tail| tail.clone())
            .unwrap_or_default()
    }

    /// 关闭子进程 stdin（写端 EOF）：stream-json 输入模式靠它告诉 CLI 不再有后续输入。
    pub async fn close_stdin(&self) {
        if let Some(mut writer) = self.stdin.lock().await.take() {
            if let Err(e) = writer.shutdown().await {
                eprintln!("[yeli][acp] 关闭子进程 stdin 失败: {e}");
            }
        }
    }

    /// 仅测试观察本 transport 持有的真实进程，不按名称扫描或操作其它进程。
    #[cfg(test)]
    pub(crate) async fn test_child_state(&self) -> (Option<u32>, Option<std::process::ExitStatus>) {
        let mut guard = self.child.lock().await;
        let child = guard.as_mut().expect("test requires a real child");
        let pid = child.id();
        (pid, child.try_wait().expect("query child exit"))
    }

    /// 崩溃 vs 主动杀（2026-11-02 看护三件套）：`closed` token **只在** `kill_and_close`
    /// （主动杀）里取消——它未取消时观察到子进程已退出，即为「非主动杀的死亡」= 崩溃。
    /// 必须在 shutdown 之前调用：kill_and_close 之后的一切死亡都算主动杀，不可再区分。
    /// 测试管道（from_duplex，无真实子进程）恒为 false。
    pub async fn child_died_unexpectedly(&self) -> bool {
        if self.closed.is_cancelled() {
            return false;
        }
        let mut guard = self.child.lock().await;
        match guard.as_mut() {
            None => false,
            Some(c) => c.try_wait().ok().flatten().is_some(),
        }
    }

    /// 有界等待子进程**自然退出**（不 kill、不关管道、不取消 closed）：
    /// 超时内退出返回 Some(退出状态)；无真实子进程（测试 duplex）或超时返回 None。
    /// 供 shutdown「先 cancel → 等原生清理 → 最后强杀」使用；child.wait 可安全取消，
    /// 超时丢弃 future 不会丢失退出状态（tokio 内部保留 reap 结果）。
    pub async fn wait_for_exit(
        &self,
        timeout: std::time::Duration,
    ) -> Option<std::process::ExitStatus> {
        let mut guard = self.child.lock().await;
        let child = guard.as_mut()?;
        tokio::time::timeout(timeout, child.wait()).await.ok()?.ok()
    }

    /// 读一行 JSON。空行跳过，非 JSON 行丢弃到 stderr 日志并继续。
    pub async fn read_value(&self) -> Result<serde_json::Value, FrameError> {
        let mut guard = self.stdout.lock().await;
        let reader = guard.as_mut().ok_or(FrameError::Closed)?;
        loop {
            // Lines::next_line 是 cancellation-safe；内部缓冲归 transport 所有，
            // select 丢弃读取 future 也不会丢半帧（read_line + 局部 String 不安全）。
            let line = tokio::select! {
                biased;
                _ = self.closed.cancelled() => return Err(FrameError::Closed),
                line = reader.next_line() => line.map_err(FrameError::Io)?.ok_or(FrameError::Eof)?,
            };
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            match serde_json::from_str::<serde_json::Value>(trimmed) {
                Ok(msg) => return Ok(msg),
                Err(e) => {
                    eprintln!(
                        "{}",
                        crate::sanitize_log_message(&format!(
                            "[yeli][ndjson] 丢弃无法解析的行: {e}: {trimmed}"
                        ))
                    );
                    continue;
                }
            }
        }
    }

    pub async fn read_message(&self) -> Result<RawMessage, FrameError> {
        let value = self.read_value().await?;
        serde_json::from_value(value).map_err(FrameError::Json)
    }

    /// 写一行（序列化 + 追加 \n + flush）。写入串行由 stdin 锁保证。
    pub async fn write_message(&self, msg: &serde_json::Value) -> Result<(), FrameError> {
        let mut guard = self.stdin.lock().await;
        let writer = guard.as_mut().ok_or(FrameError::Closed)?;
        let line = serde_json::to_string(msg).map_err(FrameError::Json)?;
        tokio::select! {
            biased;
            _ = self.closed.cancelled() => Err(FrameError::Closed),
            result = async {
                writer.write_all(line.as_bytes()).await?;
                writer.write_all(b"\n").await?;
                writer.flush().await
            } => result.map_err(FrameError::Io),
        }
    }

    /// 杀死子进程并关闭管道：Windows 先 `taskkill /T /F` 终止进程树（claude/codex 经
    /// npx 启动，真实 ACP 适配器 node 进程是孙进程，仅 start_kill 杀 npx 会泄漏），
    /// 再 kill 根进程（解除阻塞的读），最后接管 stdin/stdout，abort stderr 任务。
    pub async fn kill_and_close(&self) {
        self.closed.cancel();
        {
            let mut child = self.child.lock().await;
            if let Some(c) = child.as_mut() {
                #[cfg(windows)]
                if let Some(pid) = c.id() {
                    // /T 连同子进程树一起终止、/F 强制。结果不校验：树已退出（exit 128）、
                    // 与进程退出竞态、taskkill 缺失（spawn 报错）与 POSIX ESRCH 同等容忍。
                    // 参考 deepseek-harness subprocess-local spawn.ts taskkillProcessTree。
                    let killed = tokio::time::timeout(
                        std::time::Duration::from_secs(1),
                        tokio::process::Command::new("taskkill")
                            .args(["/PID", &pid.to_string(), "/T", "/F"])
                            .creation_flags(0x0800_0000)
                            .kill_on_drop(true)
                            .stdout(std::process::Stdio::null())
                            .stderr(std::process::Stdio::null())
                            .status(),
                    )
                    .await;
                    if !matches!(killed, Ok(Ok(status)) if status.success()) {
                        eprintln!(
                            "[yeli][acp] taskkill did not confirm tree termination: {killed:?}"
                        );
                    }
                }
                if let Err(e) = c.start_kill() {
                    eprintln!("[yeli][acp] killing child failed: {e}");
                }
                match tokio::time::timeout(std::time::Duration::from_secs(1), c.wait()).await {
                    Ok(Ok(_)) => {}
                    outcome => eprintln!("[yeli][acp] child exit not confirmed: {outcome:?}"),
                }
            }
        }
        // 注：本方法签名是 &self（shutdown 从 &self 路径调用），无法 Option::take；
        // as_ref().abort() 与生产原语义一致（abort 即停止 stderr 排空任务，句柄随后随结构体丢弃）。
        if let Some(h) = self.stderr_handle.as_ref() {
            h.abort();
        }
        self.stdin.lock().await.take();
        self.stdout.lock().await.take();
    }
}

/// 后台任务：持续排空子进程 stderr，读到的一行行 eprintln 输出并保留最近 8KB，防止 stderr 管道阻塞子进程。
async fn drain_stderr(mut stderr: ChildStderr, tail: std::sync::Arc<std::sync::Mutex<String>>) {
    let mut reader = BufReader::new(&mut stderr);
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line).await {
            Ok(0) => break,
            Ok(_) => {
                let trimmed = line.trim_end();
                if !trimmed.is_empty() {
                    if let Ok(mut kept) = tail.lock() {
                        kept.push_str(trimmed);
                        kept.push('\n');
                        if kept.len() > 8192 {
                            let mut cut = kept.len() - 8192;
                            while !kept.is_char_boundary(cut) {
                                cut += 1;
                            }
                            kept.drain(..cut);
                        }
                    }
                    // A2 / R2.4.4: 透传 agent 子进程 stderr，输出可能含密钥，先脱敏再写 stderr。
                    eprintln!(
                        "{}",
                        crate::sanitize_log_message(&format!("[yeli][acp][stderr] {trimmed}"))
                    );
                }
            }
            Err(e) => {
                eprintln!("[yeli][acp] 读取子进程 stderr 失败: {e}");
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Stdio;
    use std::time::Duration;

    #[tokio::test]
    async fn interrupted_read_preserves_partial_ndjson() {
        let (stdin, _agent_reader) = tokio::io::duplex(1024);
        let (mut writer, stdout) = tokio::io::duplex(1024);
        let transport = AcpTransport::from_duplex(stdin, stdout);
        writer
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,")
            .await
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(20), transport.read_message())
                .await
                .is_err()
        );
        writer.write_all(b"\"result\":{}}\n").await.unwrap();
        let message =
            tokio::time::timeout(Duration::from_millis(200), transport.read_message()).await;
        assert!(
            message.is_ok(),
            "dropping read_message must not lose a partial frame"
        );
        assert!(message.unwrap().unwrap().result.is_some());
    }

    #[tokio::test]
    async fn shutdown_wakes_silent_reader_without_eof() {
        let (stdin, _agent_reader) = tokio::io::duplex(1024);
        let (_writer, stdout) = tokio::io::duplex(1024);
        let transport = AcpTransport::from_duplex(stdin, stdout);
        tokio::time::timeout(Duration::from_millis(200), async {
            let (read, _) = tokio::join!(transport.read_message(), async {
                tokio::time::sleep(Duration::from_millis(10)).await;
                transport.kill_and_close().await;
            });
            assert!(read.is_err());
        })
        .await
        .expect("shutdown must wake reads even when descendants retain stdout");
    }

    /// L4-2: 真实子进程生命周期回归 —— kill_and_close 必须真正终止子进程。
    /// 此前 ACP 任务终结（成功/失败/取消）从不调用 shutdown，opencode 子进程
    /// 残留泄漏；本测试验证统一 shutdown 的底层 kill 语义确实杀进程。
    /// 进程本身由进程主表持有，测试只断言被 AcpTransport 管理的子进程消亡，
    /// 不依赖外部命令（tasklist/ps），跨平台可用。
    #[tokio::test]
    async fn kill_and_close_terminates_real_child() {
        #[cfg(windows)]
        let mut cmd = tokio::process::Command::new("ping");
        #[cfg(windows)]
        let cmd = cmd.args(["-t", "127.0.0.1"]); // ping -t 持续运行，不会自退
        #[cfg(not(windows))]
        let mut cmd = tokio::process::Command::new("sleep");
        #[cfg(not(windows))]
        let cmd = cmd.args(["1000"]); // 长驻 sleep

        let child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn 长驻 dummy 进程失败");

        let transport = AcpTransport::new(child).expect("构造 transport 失败");
        let pid = transport
            .child
            .lock()
            .await
            .as_ref()
            .expect("transport 应持有子进程")
            .id()
            .expect("应能读取子进程 pid");

        transport.kill_and_close().await;

        // 轮询 try_wait：进程应已被 kill 并 reap（Windows TerminateProcess 同步，
        // Unix SIGKILL 后简单进程很快退出）
        let mut guard = transport.child.lock().await;
        let child_ref = guard.as_mut().expect("child 仍在 transport 中");
        let mut exited = false;
        for _ in 0..100 {
            if let Some(status) = child_ref.try_wait().unwrap_or(None) {
                exited = true;
                assert!(status.code().is_some(), "子进程应带退出码结束");
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            exited,
            "子进程 pid={pid} 在 kill_and_close 后 2s 内仍未退出"
        );
    }

    /// 2026-11-02 看护三件套：崩溃 vs 主动杀的判定语义——
    /// 子进程自行退出（未经 kill_and_close）→ true（崩溃）；
    /// kill_and_close 之后 → false（主动杀；之后的一切死亡不可再区分）。
    #[tokio::test]
    async fn child_died_unexpectedly_distinguishes_crash_and_intentional_kill() {
        // 立即退出的进程 = 模拟"崩溃"（未经我们 kill 就死）
        #[cfg(windows)]
        let mut cmd = tokio::process::Command::new("cmd");
        #[cfg(windows)]
        cmd.args(["/C", "exit", "0"]);
        #[cfg(not(windows))]
        let mut cmd = tokio::process::Command::new("true");

        let child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn 短命 dummy 进程失败");
        let transport = AcpTransport::new(child).expect("构造 transport 失败");

        let mut crashed = false;
        for _ in 0..100 {
            if transport.child_died_unexpectedly().await {
                crashed = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(crashed, "非主动杀的自行退出必须判为崩溃");

        // 主动杀之后：closed 已取消 → 一律视为主动杀，不得再报崩溃
        transport.kill_and_close().await;
        assert!(
            !transport.child_died_unexpectedly().await,
            "kill_and_close 之后的死亡是主动杀，不是崩溃"
        );
    }

    /// wait_for_exit：测试 duplex 无真实子进程，必须立即 None，不得挂死。
    #[tokio::test]
    async fn wait_for_exit_on_duplex_returns_none_immediately() {
        let (stdin, _agent_reader) = tokio::io::duplex(1024);
        let (_writer, stdout) = tokio::io::duplex(1024);
        let transport = AcpTransport::from_duplex(stdin, stdout);
        let started = std::time::Instant::now();
        assert!(transport
            .wait_for_exit(Duration::from_secs(30))
            .await
            .is_none());
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    /// wait_for_exit：子进程自然退出 → Some(退出码)，且不算主动杀（closed 未取消）。
    #[tokio::test]
    async fn wait_for_exit_observes_natural_exit_without_killing() {
        #[cfg(windows)]
        let mut cmd = tokio::process::Command::new("cmd");
        #[cfg(windows)]
        cmd.args(["/C", "exit", "0"]);
        #[cfg(not(windows))]
        let mut cmd = tokio::process::Command::new("true");
        let child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn 短命 dummy 进程失败");
        let transport = AcpTransport::new(child).expect("构造 transport 失败");
        let status = transport
            .wait_for_exit(Duration::from_secs(5))
            .await
            .expect("自然退出必须在超时内观察到");
        assert_eq!(status.code(), Some(0));
        assert!(
            !transport.closed.is_cancelled(),
            "wait_for_exit 不得取消 closed（自然退出不是主动杀）"
        );
        transport.kill_and_close().await;
    }

    /// wait_for_exit：长驻子进程超时 → None 且进程仍活着，随后 kill_and_close 兜底。
    #[tokio::test]
    async fn wait_for_exit_times_out_without_killing_then_force_kill_works() {
        #[cfg(windows)]
        let mut cmd = tokio::process::Command::new("ping");
        #[cfg(windows)]
        let cmd = cmd.args(["-t", "127.0.0.1"]);
        #[cfg(not(windows))]
        let mut cmd = tokio::process::Command::new("sleep");
        #[cfg(not(windows))]
        let cmd = cmd.args(["1000"]);
        let child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn 长驻 dummy 进程失败");
        let transport = AcpTransport::new(child).expect("构造 transport 失败");
        assert!(
            transport
                .wait_for_exit(Duration::from_millis(150))
                .await
                .is_none(),
            "长驻进程在短超时内不得被报为已退出"
        );
        assert!(
            !transport.child_died_unexpectedly().await,
            "超时等待不得杀死子进程"
        );
        transport.kill_and_close().await;
        let mut guard = transport.child.lock().await;
        let child_ref = guard.as_mut().expect("child 仍在 transport 中");
        let mut exited = false;
        for _ in 0..100 {
            if child_ref.try_wait().unwrap_or(None).is_some() {
                exited = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(exited, "超时后的兜底强杀必须真正终止子进程");
    }
}
