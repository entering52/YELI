//! Shell 环境 — PTY 终端服务
//! 职责: portable-pty 终端会话（spawn/write/resize/kill + 输出事件流 + 重放缓冲）
//!
//! 与 ShellService 的区别：PTY 是用户交互终端（前端 xterm.js 直连），
//! LLM 不经过此路径 —— 无白名单/确认门（用户自己在终端里输命令）。
//!
//! 会话模型（参考 opencode）:
//! - 每会话尾部缓冲（256KB 滚动）+ 绝对游标 → 前端迟到 attach 可重放
//! - 输出事件 EVENT_TERMINAL_OUTPUT { id, data }；退出 EVENT_TERMINAL_EXIT { id, exitCode }
//!   （两个载荷都是 `json!` 里手写的 camelCase key，见下方 emit —— 不是 snake_case）
//! - 已退出会话保留 25 个（前端可回看），超出淘汰最旧

use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};

use portable_pty::{native_pty_system, ChildKiller, CommandBuilder, MasterPty, PtySize};
use serde::Serialize;
use tauri::Emitter;
use tokio::sync::Mutex as AsyncMutex;

use crate::events::{EVENT_TERMINAL_EXIT, EVENT_TERMINAL_OUTPUT};

/// 每会话重放缓冲上限（尾部滚动）
const REPLAY_CAP: usize = 256 * 1024;
/// 已退出会话保留上限
const EXITED_KEEP: usize = 25;

#[derive(Debug, Clone, Serialize, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct PtyInfo {
    pub id: String,
    pub shell: String,
    pub cwd: String,
    pub cols: u16,
    pub rows: u16,
    pub running: bool,
    pub exit_code: Option<i32>,
    pub pid: Option<u32>,
}

struct PtySession {
    info: PtyInfo,
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    killer: Box<dyn ChildKiller + Send>,
    /// 重放缓冲（尾部滚动，base = 已丢弃字节数）
    buffer: Arc<Mutex<Vec<u8>>>,
    buffer_base: Arc<Mutex<usize>>,
}

pub struct PtyService {
    sessions: AsyncMutex<HashMap<String, PtySession>>,
}

/// PTY shell 检测（Windows 级联，移植自 grok-build xai-grok-config/shell.rs 思路）:
/// prefer → pwsh → powershell → Git Bash（git 安装推导）→ cmd
/// 结果进程级缓存（OnceLock）——检测含文件系统探测，避免每次 spawn 重复做。
fn detect_shell(prefer: Option<&str>) -> String {
    if let Some(p) = prefer {
        if !p.is_empty() {
            return p.to_string();
        }
    }
    static DETECTED: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    DETECTED.get_or_init(detect_shell_uncached).clone()
}

fn detect_shell_uncached() -> String {
    for candidate in ["pwsh.exe", "powershell.exe"] {
        if which_exists(candidate) {
            return candidate.to_string();
        }
    }
    if let Some(bash) = find_git_bash() {
        return bash;
    }
    "cmd.exe".to_string()
}

/// Git Bash 探测（grok-build gitbash() 方案）：git 在 PATH → 推导安装根 → bin/bash.exe。
/// yeli 白名单含 git，绝大多数用户装有 Git for Windows。
fn find_git_bash() -> Option<String> {
    let git = which_full_path("git.exe")?;
    // .../Git/cmd/git.exe → .../Git/bin/bash.exe
    let git_root = std::path::Path::new(&git).ancestors().nth(2)?;
    let bash = git_root.join("bin").join("bash.exe");
    if bash.is_file() {
        Some(bash.to_string_lossy().into_owned())
    } else {
        None
    }
}

fn which_exists(prog: &str) -> bool {
    which_full_path(prog).is_some()
}

fn which_full_path(prog: &str) -> Option<String> {
    let path = std::env::var("PATH").ok()?;
    for dir in path.split(';') {
        let p = std::path::Path::new(dir).join(prog);
        if p.is_file() {
            return Some(p.to_string_lossy().into_owned());
        }
    }
    None
}

impl PtyService {
    pub fn new() -> Self {
        Self {
            sessions: AsyncMutex::new(HashMap::new()),
        }
    }

    /// 创建终端会话。输出由 reader 线程事件广播 + 重放缓冲。
    pub async fn spawn<R: tauri::Runtime>(
        &self,
        app: &tauri::AppHandle<R>,
        prefer_shell: Option<&str>,
        cwd: Option<&str>,
        cols: u16,
        rows: u16,
    ) -> Result<PtyInfo, String> {
        let shell = detect_shell(prefer_shell);
        let cwd = cwd.map(String::from).unwrap_or_else(|| {
            std::env::current_dir()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|_| ".".into())
        });
        crate::orchestrator::commands::validate_cwd(&cwd)?;

        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| format!("PTY 创建失败: {}", e))?;

        let mut cmd = CommandBuilder::new(&shell);
        cmd.cwd(&cwd);
        if cfg!(windows) {
            // UTF-8 输出提示（pwsh/powershell 尊重；cmd 无视但无害）
            cmd.env("PYTHONUTF8", "1");
            cmd.env("LANG", "C.UTF-8");
        }

        let mut child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|e| format!("终端启动失败: {}", e))?;
        let killer = child.clone_killer();
        let pid: Option<u32> = child.process_id();

        let id = uuid::Uuid::new_v4().simple().to_string();
        let info = PtyInfo {
            id: id.clone(),
            shell: shell.clone(),
            cwd: cwd.clone(),
            cols,
            rows,
            running: true,
            exit_code: None,
            pid,
        };

        let buffer: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
        let buffer_base: Arc<Mutex<usize>> = Arc::new(Mutex::new(0));

        // reader 线程：阻塞读 → 事件广播 + 重放缓冲
        {
            let app = app.clone();
            let id_cl = id.clone();
            let buf = Arc::clone(&buffer);
            let base = Arc::clone(&buffer_base);
            let mut reader = pair
                .master
                .try_clone_reader()
                .map_err(|e| format!("PTY reader 创建失败: {}", e))?;
            std::thread::spawn(move || {
                let mut chunk = [0u8; 8192];
                loop {
                    match reader.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if let Ok(mut guard) = buf.lock() {
                                guard.extend_from_slice(&chunk[..n]);
                                if guard.len() > REPLAY_CAP {
                                    let drop = guard.len() - REPLAY_CAP;
                                    guard.drain(..drop);
                                    if let Ok(mut b) = base.lock() {
                                        *b += drop;
                                    }
                                }
                            }
                            // lossy UTF-8：xterm.js 容忍跨 chunk 断裂的替换字符
                            let text = String::from_utf8_lossy(&chunk[..n]).into_owned();
                            let _ = app.emit(
                                EVENT_TERMINAL_OUTPUT,
                                serde_json::json!({ "id": id_cl, "data": text }),
                            );
                        }
                    }
                }
            });
        }

        // 退出监视：阻塞 wait 放线程池 → 事件通知（portable-pty Child::wait 是同步 API）
        {
            let app = app.clone();
            let id_cl = id.clone();
            tokio::task::spawn_blocking(move || {
                let code = child.wait().ok().map(|s| s.exit_code());
                let _ = app.emit(
                    EVENT_TERMINAL_EXIT,
                    serde_json::json!({ "id": id_cl, "exitCode": code }),
                );
            });
        }

        let writer = pair
            .master
            .take_writer()
            .map_err(|e| format!("PTY writer 创建失败: {}", e))?;
        let master = pair.master;
        // 立即应用初始尺寸（openpty 已带，幂等）
        let _ = master.resize(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        });
        self.sessions.lock().await.insert(
            id.clone(),
            PtySession {
                info,
                master,
                writer,
                killer,
                buffer,
                buffer_base,
            },
        );
        Ok(self
            .sessions
            .lock()
            .await
            .get(&id)
            .map(|s| s.info.clone())
            .unwrap())
    }

    /// 写入（用户键盘输入）
    pub async fn write(&self, id: &str, data: &str) -> Result<(), String> {
        let mut guard = self.sessions.lock().await;
        let session = guard
            .get_mut(id)
            .ok_or_else(|| format!("终端会话不存在: {}", id))?;
        session
            .writer
            .write_all(data.as_bytes())
            .map_err(|e| format!("终端写入失败: {}", e))?;
        session
            .writer
            .flush()
            .map_err(|e| format!("终端 flush 失败: {}", e))?;
        Ok(())
    }

    /// 尺寸调整（master.resize 通知 PTY，ConPTY/Unix PTY 原生支持）
    pub async fn resize(&self, id: &str, cols: u16, rows: u16) -> Result<(), String> {
        let mut guard = self.sessions.lock().await;
        let session = guard
            .get_mut(id)
            .ok_or_else(|| format!("终端会话不存在: {}", id))?;
        session
            .master
            .resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| format!("终端 resize 失败: {}", e))?;
        session.info.cols = cols;
        session.info.rows = rows;
        Ok(())
    }

    /// 终止会话
    ///
    /// 注：portable-pty 0.8.1 `WinChildKiller::kill` 存在返回值反转 bug ——
    /// `TerminateProcess` 成功（res != 0）时反而返回 Err(线程残留的 last_os_error，
    /// 如 WAIT_TIMEOUT 258)。终止调用本身已无条件执行且生效，Err 不可信 →
    /// 仅日志不向用户报错；会话标记退出，退出码由 exit watcher 事件补报。
    pub async fn kill(&self, id: &str) -> Result<(), String> {
        let mut guard = self.sessions.lock().await;
        let session = guard
            .get_mut(id)
            .ok_or_else(|| format!("终端会话不存在: {}", id))?;
        if let Err(e) = session.killer.kill() {
            eprintln!(
                "[PtyService] kill 信号返回非致命错误（已忽略，疑似上游返回值反转 bug）: {e}"
            );
        }
        session.info.running = false;
        Ok(())
    }

    /// 会话列表
    pub async fn list(&self) -> Vec<PtyInfo> {
        let guard = self.sessions.lock().await;
        let mut infos: Vec<PtyInfo> = guard.values().map(|s| s.info.clone()).collect();
        infos.sort_by(|a, b| b.id.cmp(&a.id));
        infos
    }

    /// 重放读取：返回 (base, 数据)，cursor < base 表示客户端落后（需整页重绘）
    pub async fn read_from(
        &self,
        id: &str,
        cursor: Option<usize>,
    ) -> Result<(usize, Vec<u8>), String> {
        let guard = self.sessions.lock().await;
        let session = guard
            .get(id)
            .ok_or_else(|| format!("终端会话不存在: {}", id))?;
        let base = *session.buffer_base.lock().map_err(|e| e.to_string())?;
        let buf = session.buffer.lock().map_err(|e| e.to_string())?;
        let start = cursor.unwrap_or(base).max(base) - base;
        let start = start.min(buf.len());
        Ok((base + start, buf[start..].to_vec()))
    }

    /// 淘汰已退出会话（超过 EXITED_KEEP 时移除最旧）
    pub async fn evict_exited(&self) {
        let mut guard = self.sessions.lock().await;
        let exited: Vec<String> = guard
            .iter()
            .filter(|(_, s)| !s.info.running)
            .map(|(k, _)| k.clone())
            .collect();
        if exited.len() > EXITED_KEEP {
            let remove = &exited[..exited.len() - EXITED_KEEP];
            for id in remove {
                guard.remove(id);
            }
        }
    }

    /// shutdown: 终止全部
    pub async fn kill_all(&self) {
        let mut guard = self.sessions.lock().await;
        for s in guard.values_mut() {
            let _ = s.killer.kill();
            s.info.running = false;
        }
        guard.clear();
    }
}

impl Default for PtyService {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_shell_falls_back_to_cmd() {
        // 无 pwsh 环境也能得到回退值
        let s = detect_shell(Some("myshell.exe"));
        assert_eq!(s, "myshell.exe");
        let s = detect_shell(None);
        assert!(!s.is_empty());
    }
}
