//! Shell 环境 — 一次性执行器
//! 职责: 子进程执行 + 输出解码（UTF-8→GBK 回退）+ 头尾保留截断 + 超时转后台
//!
//! 修复的旧缺陷（bash_tools 时代）:
//! 1. 30s 硬超时即杀 → cargo build 类长任务必失败 → 超时不 kill，转后台返回 task_id
//! 2. 无截断 → MB 级输出直接灌进 LLM 上下文 → 头尾保留 + 总量标注
//! 3. from_utf8_lossy → Windows cmd（GBK）输出乱码 → 严格 UTF-8 失败回退 GBK

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};
use tokio::time::{sleep, Duration, Instant};

use super::background::BackgroundTasks;
use super::truncate::{format_bytes, truncate_front_and_back};

/// 头尾保留总预算（字节）——错误在头部、结果在尾部，两头各半
pub const TAIL_KEEP_BYTES: usize = 30 * 1024;
/// 单任务后台滚动缓冲上限（超过保尾部 1MB）
const BG_BUFFER_CAP: usize = 2 * 1024 * 1024;
const BG_BUFFER_TAIL_KEEP: usize = 1024 * 1024;

/// 环境密钥名判定（2026-08-21，参照 dsh defensive-patterns
/// "Never hand untrusted output the ambient environment"）：
/// 环境名含 KEY/SECRET/TOKEN/PASSWORD（大小写不敏感）视为密钥类。
/// LLM 可驱动的 bash/shell 输出会回流模型上下文并落库（chat_history /
/// Anima 记忆）——若 yeli.exe 进程带着 API key 类变量启动，`env`/`set`/
/// 脚本 dump 即可把它们送进对话。PATH/TEMP/SYSTEMROOT 等常规变量不受影响。
pub fn is_secret_env_name(name: &str) -> bool {
    let n = name.to_ascii_uppercase();
    n.contains("KEY") || n.contains("SECRET") || n.contains("TOKEN") || n.contains("PASSWORD")
}

/// 清洗后的进程环境（剔除密钥类变量；保留 PATH 等常规变量）。
/// 注意：会话显式 env（ExecSpec.envs，用户/LLM 经 shell_env 配置）在清洗
/// **之后**注入——显式意图优先，用户给会话配 API key 跑脚本是合法用法。
fn scrubbed_env() -> Vec<(String, String)> {
    std::env::vars()
        .filter(|(k, _)| !is_secret_env_name(k))
        .collect()
}

/// 执行规格（纯数据 —— 拓展点：未来 sandbox/包装器只改 executor 一处）
#[derive(Debug, Clone)]
pub struct ExecSpec {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: String,
    /// 注入的环境变量（env_store 会话 env + 固定 UTF-8 提示变量）
    pub envs: HashMap<String, String>,
    /// 前台预算；到点未完成转后台（不 kill）
    pub timeout_secs: u64,
    /// Windows 专用：整个参数尾部原样传递（不经 MSVCRT 引号转义）。
    /// cmd /C 场景必须用 —— 内层 `set "K=V"` 的引号被 \" 转义后 cmd 无法解析。
    pub raw_tail_windows: Option<String>,
}

impl ExecSpec {
    pub fn new(program: impl Into<String>, cwd: impl Into<String>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            cwd: cwd.into(),
            envs: HashMap::new(),
            timeout_secs: 120,
            raw_tail_windows: None,
        }
    }

    pub fn with_args(mut self, args: Vec<String>) -> Self {
        self.args = args;
        self
    }

    pub fn with_raw_tail_windows(mut self, tail: String) -> Self {
        self.raw_tail_windows = Some(tail);
        self
    }

    pub fn with_envs(mut self, envs: HashMap<String, String>) -> Self {
        self.envs.extend(envs);
        self
    }

    pub fn with_timeout(mut self, secs: u64) -> Self {
        self.timeout_secs = secs;
        self
    }
}

/// 执行结果
#[derive(Debug)]
pub enum ExecOutcome {
    /// 前台完成
    Completed {
        exit_code: i32,
        stdout: String,
        stderr: String,
        truncated: bool,
        total_bytes: usize,
    },
    /// 超时转后台（进程仍存活，输出持续滚入后台缓冲）
    TimeoutBackgrounded { task_id: String, note: String },
}

/// 输出解码：严格 UTF-8 优先，失败回退 GBK（Windows 中文系统 ANSI 代码页）。
/// 二进制输出（图片等）解码为替换字符 —— bash 工具场景可接受。
pub fn decode_output(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => {
            let (decoded, _, had_errors) = encoding_rs::GBK.decode(bytes);
            if had_errors {
                String::from_utf8_lossy(bytes).into_owned()
            } else {
                decoded.into_owned()
            }
        }
    }
}

/// 头尾保留截断（grok truncate_front_and_back + 总量 footer）:
/// 头尾各半预算 + 分隔符，另附原始总量（format_bytes 人类可读）。
/// UTF-8 安全。编译输出类"两头重要"（错误在头、结果在尾）场景的主策略。
pub fn truncate_keep_ends(text: &str) -> (String, bool, usize) {
    let total = text.len();
    let (mut out, truncated) = truncate_front_and_back(text, TAIL_KEEP_BYTES);
    if truncated {
        out.push_str(&format!("\n[原始输出共 {}]", format_bytes(total as u64)));
    }
    (out, truncated, total)
}

/// 流式读取 accumulate 目标：tokio select 循环里共享的缓冲
type SharedBuf = Arc<Mutex<Vec<u8>>>;

async fn drain_into<R: tokio::io::AsyncRead + Unpin>(
    mut reader: R,
    buf: SharedBuf,
    counter: Arc<AtomicUsize>,
) {
    let mut chunk = vec![0u8; 16 * 1024];
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                counter.fetch_add(n, Ordering::Relaxed);
                if let Ok(mut guard) = buf.lock() {
                    guard.extend_from_slice(&chunk[..n]);
                    // 滚动截断：防长跑任务撑爆内存
                    if guard.len() > BG_BUFFER_CAP {
                        let keep = guard.len() - BG_BUFFER_TAIL_KEEP;
                        guard.drain(..keep);
                    }
                }
            }
        }
    }
}

/// 执行：前台等待至 timeout，未完成转后台（进程保留）。
/// 返回 (stdout 缓冲, stderr 缓冲, 总字节, child=转后台 / exit_code=前台完成)
async fn run_with_budget(
    spec: &ExecSpec,
) -> Result<
    (
        SharedBuf,
        SharedBuf,
        Arc<AtomicUsize>,
        Option<Child>,
        Option<i32>,
    ),
    String,
> {
    let mut cmd = Command::new(&spec.program);
    cmd.current_dir(&spec.cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    // 环境清洗（2026-08-21，dsh 契约）：env_clear 重建——密钥类环境变量
    // 不透传给子进程（其输出会回流 LLM 上下文并落库）；PATH 等常规变量保留。
    // 会话显式 env（spec.envs）在下方其后注入——显式意图优先。
    cmd.env_clear();
    for (k, v) in scrubbed_env() {
        cmd.env(k, v);
    }
    // Windows: cmd /C 尾部必须 raw_arg（MSVCRT \" 转义会破坏 cmd 内层引号）
    // tokio::process::Command 在 Windows 上有原生 raw_arg 方法
    #[cfg(windows)]
    match &spec.raw_tail_windows {
        Some(tail) => {
            cmd.raw_arg(tail);
        }
        None => {
            cmd.args(&spec.args);
        }
    }
    #[cfg(not(windows))]
    cmd.args(&spec.args);
    // Windows 中文乱码缓解：解释器类程序尊重这些变量输出 UTF-8
    if cfg!(windows) {
        cmd.env("PYTHONUTF8", "1")
            .env("PYTHONIOENCODING", "utf-8")
            .env("LANG", "C.UTF-8")
            .env("LC_ALL", "C.UTF-8");
    }
    for (k, v) in &spec.envs {
        cmd.env(k, v);
    }

    let mut child = cmd.spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            format!(
                "命令启动失败：找不到程序 '{}'（请确认已安装并加入 PATH）",
                spec.program
            )
        } else {
            format!("命令启动失败: {}", e)
        }
    })?;

    let stdout_pipe = child.stdout.take().ok_or("stdout 不可用")?;
    let stderr_pipe = child.stderr.take().ok_or("stderr 不可用")?;

    let stdout_buf: SharedBuf = Arc::new(Mutex::new(Vec::new()));
    let stderr_buf: SharedBuf = Arc::new(Mutex::new(Vec::new()));
    let total = Arc::new(AtomicUsize::new(0));

    let t1 = tokio::spawn(drain_into(
        stdout_pipe,
        Arc::clone(&stdout_buf),
        Arc::clone(&total),
    ));
    let t2 = tokio::spawn(drain_into(
        stderr_pipe,
        Arc::clone(&stderr_buf),
        Arc::clone(&total),
    ));

    // 等待完成或预算耗尽（单趟 select：两个分支各自终态返回，无需循环——
    // clippy::never_loop 指出旧 loop 包装的每个分支都 return，永不重入）
    let deadline = Instant::now() + Duration::from_secs(spec.timeout_secs.max(1));
    if Instant::now() >= deadline {
        // 超时：不 kill，转后台。reader 任务继续滚缓冲。
        return Ok((stdout_buf, stderr_buf, total, Some(child), None));
    }
    let remaining = deadline - Instant::now();
    tokio::select! {
        _ = sleep(remaining) => {
            Ok((stdout_buf, stderr_buf, total, Some(child), None))
        }
        status = child.wait() => {
            let _ = t1.await;
            let _ = t2.await;
            let code = status.map_err(|e| format!("等待进程失败: {}", e))?.code().unwrap_or(-1);
            Ok((stdout_buf, stderr_buf, total, None, Some(code)))
        }
    }
}

/// 一次性执行入口。
/// `bg`: 转后台目标表；`command_desc`: 后台任务展示名。
pub async fn run(
    spec: &ExecSpec,
    bg: &BackgroundTasks,
    command_desc: &str,
) -> Result<ExecOutcome, String> {
    let (stdout_buf, stderr_buf, total, maybe_child, exit_code) = run_with_budget(spec).await?;

    match maybe_child {
        None => {
            // 前台完成
            let stdout_raw = stdout_buf.lock().map(|g| g.clone()).unwrap_or_default();
            let stderr_raw = stderr_buf.lock().map(|g| g.clone()).unwrap_or_default();
            let stdout = decode_output(&stdout_raw);
            let stderr = decode_output(&stderr_raw);
            let combined = total.load(Ordering::Relaxed);
            let (stdout_t, stdout_tr, _) = truncate_keep_ends(&stdout);
            let (stderr_t, stderr_tr, _) = truncate_keep_ends(&stderr);
            Ok(ExecOutcome::Completed {
                exit_code: exit_code.unwrap_or(-1),
                stdout: stdout_t,
                stderr: stderr_t,
                truncated: stdout_tr || stderr_tr,
                total_bytes: combined,
            })
        }
        Some(child) => {
            // 转后台
            let task_id = bg
                .register(child, stdout_buf, stderr_buf, total, command_desc)
                .await;
            let note = format!(
                "命令超过 {}s 前台预算，已转入后台继续执行（task_id: {}）。可用 bash_output 查询输出，bash_kill 终止",
                spec.timeout_secs, task_id
            );
            Ok(ExecOutcome::TimeoutBackgrounded { task_id, note })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_utf8_passthrough() {
        assert_eq!(decode_output("你好".as_bytes()), "你好");
    }

    #[test]
    fn decode_gbk_fallback() {
        // "你好" 的 GBK 编码
        let gbk_bytes = [0xC4, 0xE3, 0xBA, 0xC3];
        assert_eq!(decode_output(&gbk_bytes), "你好");
    }

    #[test]
    fn truncate_keeps_head_and_tail() {
        let text = "A".repeat(100) + &"M".repeat(100 * 1024) + &"Z".repeat(100);
        let (out, truncated, total) = truncate_keep_ends(&text);
        assert!(truncated);
        assert_eq!(total, text.len());
        assert!(out.starts_with('A'), "头部 A 块应保留");
        assert!(out.contains(&"Z".repeat(50)), "尾部 Z 块应保留");
        assert!(out.contains("output truncated"), "应有中间省略分隔符");
        // footer 收尾：总量标注在末尾（对齐 format!("[原始输出共 {}]")）
        assert!(
            out.ends_with(']'),
            "应以总量 footer 结尾, got: ...{}",
            &out[out.len().saturating_sub(40)..]
        );
    }

    #[test]
    fn truncate_noop_for_small() {
        let (out, truncated, total) = truncate_keep_ends("hello");
        assert_eq!(out, "hello");
        assert!(!truncated);
        assert_eq!(total, 5);
    }

    // ─── 环境密钥清洗（2026-08-21，dsh defensive-patterns）───

    #[test]
    fn secret_env_name_classification() {
        // 密钥类（大小写不敏感，含常见形态）
        for name in [
            "OPENAI_API_KEY",
            "ANTHROPIC_API_KEY",
            "api_key",
            "GITHUB_TOKEN",
            "ACCESS_TOKEN",
            "CLIENT_SECRET",
            "DB_PASSWORD",
            "PASSWORD",
            "MY_SERVICE_SECRET",
            "session_token",
        ] {
            assert!(is_secret_env_name(name), "{name} 应判定为密钥类");
        }
        // 常规变量不受影响（PATH 解析 / 系统 / 编码 / 终端类）
        for name in [
            "PATH",
            "Path",
            "TEMP",
            "TMP",
            "SYSTEMROOT",
            "COMSPEC",
            "APPDATA",
            "USERPROFILE",
            "USERNAME",
            "HOME",
            "LANG",
            "LC_ALL",
            "TERM",
            "PYTHONUTF8",
            "PYTHONIOENCODING",
            "COLORTERM",
            "ProgramFiles",
        ] {
            assert!(!is_secret_env_name(name), "{name} 不应误判为密钥类");
        }
    }

    /// 唯一命名避免并行测试互扰；直接验证 scrubbed_env 的过滤结果。
    #[test]
    fn scrubbed_env_filters_secret_vars_keeps_path() {
        let secret_key = format!("YELI_TEST_SECRET_{}", std::process::id());
        let normal_key = format!("YELI_TEST_NORMAL_{}", std::process::id());
        std::env::set_var(&secret_key, "sk-super-secret-value");
        std::env::set_var(&normal_key, "visible-value");

        let env = scrubbed_env();
        let names: Vec<&str> = env.iter().map(|(k, _)| k.as_str()).collect();
        assert!(!names.contains(&secret_key.as_str()), "密钥类变量应被剔除");
        assert!(names.contains(&normal_key.as_str()), "常规变量应保留");
        assert!(
            names.iter().any(|k| k.eq_ignore_ascii_case("path")),
            "PATH 必须保留（子进程程序解析依赖）"
        );
    }

    #[tokio::test]
    async fn exec_completes_foreground() {
        let spec = ExecSpec::new(if cfg!(windows) { "cmd" } else { "echo" }, ".").with_args(
            if cfg!(windows) {
                vec!["/C".into(), "echo hello".into()]
            } else {
                vec!["hello".into()]
            },
        );
        let bg = BackgroundTasks::new();
        let out = run(&spec, &bg, "test").await.unwrap();
        match out {
            ExecOutcome::Completed { stdout, .. } => {
                assert!(stdout.contains("hello"), "got: {stdout}");
            }
            other => panic!("应前台完成, got: {other:?}"),
        }
    }

    #[tokio::test]
    async fn exec_timeout_moves_to_background() {
        let spec = ExecSpec::new(if cfg!(windows) { "cmd" } else { "sleep" }, ".")
            .with_args(if cfg!(windows) {
                // ping 约 5s —— 超过 1s 预算
                vec!["/C".into(), "ping -n 5 127.0.0.1".into()]
            } else {
                vec!["5".into()]
            })
            .with_timeout(1);
        let bg = BackgroundTasks::new();
        let out = run(&spec, &bg, "slow-test").await.unwrap();
        match out {
            ExecOutcome::TimeoutBackgrounded { task_id, .. } => {
                assert!(!task_id.is_empty());
                let _ = bg.kill(&task_id).await;
            }
            other => panic!("应转后台, got: {other:?}"),
        }
    }
}
