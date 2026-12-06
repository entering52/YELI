//! 命令执行运行时 — 会话状态（ExecSessionState）
//! 职责: 按 session_id 持久工作目录。cd 是高频内建，每条命令执行后由 cwd marker 自动回收
//! （见 marker.rs），下一条命令以它作为起始目录；首次使用以 workspace 为初始 cwd。
//!
//! 刻意只持久 cwd：每条命令是一个独立的 shell 进程，`export` / `$env:` 设置的环境变量
//! **不会**跨命令保留（要用就在同一条命令里设置并使用）。密钥类环境变量的清洗在
//! executor.rs（`is_secret_env_name`）——它们根本不会进入子进程。

use std::collections::HashMap;
use std::sync::RwLock;

/// 会话状态存储。key = session_id（与聊天会话对齐）。
/// 惰性创建：首次 get_or_init 以 workspace 为初始 cwd。
pub struct ExecSessionState {
    cwds: RwLock<HashMap<String, String>>,
}

impl ExecSessionState {
    pub fn new() -> Self {
        Self {
            cwds: RwLock::new(HashMap::new()),
        }
    }

    /// 取会话 cwd；不存在则以 default_cwd 初始化
    pub fn get_or_init(&self, session_id: &str, default_cwd: &str) -> String {
        if let Ok(guard) = self.cwds.read() {
            if let Some(cwd) = guard.get(session_id) {
                return cwd.clone();
            }
        }
        if let Ok(mut guard) = self.cwds.write() {
            // 双检：并发初始化时保留先写入者
            return guard
                .entry(session_id.to_string())
                .or_insert_with(|| default_cwd.to_string())
                .clone();
        }
        default_cwd.to_string()
    }

    /// 更新会话 cwd（marker 回收后调用）
    pub fn set_cwd(&self, session_id: &str, cwd: &str) {
        if let Ok(mut guard) = self.cwds.write() {
            guard.insert(session_id.to_string(), cwd.to_string());
        }
    }

    /// 删除会话（会话结束时清理，防泄漏）
    pub fn remove(&self, session_id: &str) {
        if let Ok(mut guard) = self.cwds.write() {
            guard.remove(session_id);
        }
    }

    /// 会话数（诊断/测试用）
    pub fn len(&self) -> usize {
        self.cwds.read().map(|g| g.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl Default for ExecSessionState {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn get_or_init_keeps_first_writer() {
        let st = ExecSessionState::new();
        assert_eq!(st.get_or_init("s1", "C:/ws"), "C:/ws");
        // 已初始化后再给别的默认值：保留既有
        assert_eq!(st.get_or_init("s1", "D:/other"), "C:/ws");
        assert_eq!(st.len(), 1);
    }

    #[test]
    fn set_cwd_persists_and_sessions_are_isolated() {
        let st = ExecSessionState::new();
        st.get_or_init("a", "C:/ws");
        st.set_cwd("a", "C:/ws/sub");
        assert_eq!(st.get_or_init("a", "C:/ws"), "C:/ws/sub");
        assert_eq!(st.get_or_init("b", "C:/ws"), "C:/ws", "别的会话不受影响");
    }

    #[test]
    fn remove_drops_session() {
        let st = ExecSessionState::new();
        st.set_cwd("a", "C:/x");
        assert!(!st.is_empty());
        st.remove("a");
        assert!(st.is_empty());
        assert_eq!(st.get_or_init("a", "C:/fresh"), "C:/fresh");
    }
}
