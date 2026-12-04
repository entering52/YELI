//! Shell 环境 — 会话级状态存储
//! 职责: 按 session_id 持久 cwd + 显式环境变量（注入式，非 dump-重放）
//!
//! 设计决策（对比 grok 的 dump-重放）:
//! dump-重放（每条命令后 `set` 全量导出）在 Windows 上需过滤上百个系统变量且
//! cmd 无 fd3/fd4 传输机制。yeli 的 shell 是 LLM 工具而非用户交互终端，
//! 显式 set/get 更可审计：env 变化只发生在 LLM 显式调用时。
//! cwd 例外——cd 是高频内建，自动回收（见 session.rs marker 机制）。

use std::collections::HashMap;
use std::sync::RwLock;

/// 单个会话的 shell 状态快照（clone-on-read，调用方不持锁）
#[derive(Debug, Clone, PartialEq)]
pub struct SessionEnv {
    /// 当前工作目录（绝对路径，session.rs 每条命令后自动回收）
    pub cwd: String,
    /// 显式设置的会话环境变量（注入式：每条命令前 `set "K=V"`）
    pub envs: HashMap<String, String>,
}

impl SessionEnv {
    pub fn new(cwd: impl Into<String>) -> Self {
        Self {
            cwd: cwd.into(),
            envs: HashMap::new(),
        }
    }
}

/// env key 校验：`[A-Za-z_][A-Za-z0-9_]*`，长度 ≤ 64。
/// 防 cmd 注入：key 含 `"`/`&`/`|`/`%` 等会破坏 `set "K=V" &&` 包装结构。
pub fn validate_env_key(key: &str) -> Result<(), String> {
    if key.is_empty() || key.len() > 64 {
        return Err("env key 长度须为 1-64".into());
    }
    let mut chars = key.chars();
    let first_ok = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
    if !first_ok || !chars.all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err("env key 只允许字母/数字/下划线，且以字母或下划线开头".into());
    }
    Ok(())
}

/// env value 校验：不含引号/换行/控制字符，长度 ≤ 1024。
/// `"` 会终止 `set "K=V"` 的引号上下文；换行会拆断命令行。
pub fn validate_env_value(value: &str) -> Result<(), String> {
    if value.len() > 1024 {
        return Err("env value 长度须 ≤ 1024".into());
    }
    if value.contains('"') || value.contains('\n') || value.contains('\r') {
        return Err("env value 不允许包含引号或换行".into());
    }
    if value.chars().any(|c| c.is_control()) {
        return Err("env value 不允许包含控制字符".into());
    }
    Ok(())
}

/// 会话状态存储。key = session_id（与聊天会话对齐）。
/// 惰性创建：首次 get_or_init 以 workspace 为初始 cwd。
pub struct ShellEnvStore {
    sessions: RwLock<HashMap<String, SessionEnv>>,
}

impl ShellEnvStore {
    pub fn new() -> Self {
        Self {
            sessions: RwLock::new(HashMap::new()),
        }
    }

    /// 取会话状态；不存在则以 default_cwd 初始化
    pub fn get_or_init(&self, session_id: &str, default_cwd: &str) -> SessionEnv {
        if let Ok(guard) = self.sessions.read() {
            if let Some(env) = guard.get(session_id) {
                return env.clone();
            }
        }
        let initialized = SessionEnv::new(default_cwd);
        if let Ok(mut guard) = self.sessions.write() {
            // 双检：并发初始化时保留先写入者
            guard
                .entry(session_id.to_string())
                .or_insert_with(|| initialized.clone())
                .clone()
        } else {
            initialized
        }
    }

    /// 更新会话 cwd（session.rs marker 回收后调用）
    pub fn set_cwd(&self, session_id: &str, cwd: &str) {
        if let Ok(mut guard) = self.sessions.write() {
            guard
                .entry(session_id.to_string())
                .or_insert_with(|| SessionEnv::new(cwd.to_string()))
                .cwd = cwd.to_string();
        }
    }

    /// 设置会话 env（校验 key/value）
    pub fn set_env(&self, session_id: &str, key: &str, value: &str) -> Result<(), String> {
        validate_env_key(key)?;
        validate_env_value(value)?;
        if let Ok(mut guard) = self.sessions.write() {
            guard
                .entry(session_id.to_string())
                .or_insert_with(|| SessionEnv::new("."))
                .envs
                .insert(key.to_string(), value.to_string());
        }
        Ok(())
    }

    /// 删除会话 env
    pub fn unset_env(&self, session_id: &str, key: &str) -> Result<(), String> {
        validate_env_key(key)?;
        if let Ok(mut guard) = self.sessions.write() {
            if let Some(env) = guard.get_mut(session_id) {
                env.envs.remove(key);
            }
        }
        Ok(())
    }

    /// 删除会话（会话结束时清理，防泄漏）
    pub fn remove(&self, session_id: &str) {
        if let Ok(mut guard) = self.sessions.write() {
            guard.remove(session_id);
        }
    }

    /// 会话数（诊断/测试用）
    pub fn len(&self) -> usize {
        self.sessions.read().map(|g| g.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl Default for ShellEnvStore {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_key_validation() {
        assert!(validate_env_key("FOO").is_ok());
        assert!(validate_env_key("_BAR1").is_ok());
        assert!(validate_env_key("").is_err());
        assert!(validate_env_key("1ABC").is_err());
        assert!(validate_env_key("A-B").is_err());
        assert!(validate_env_key("A&B").is_err());
        assert!(validate_env_key("A%B").is_err());
    }

    #[test]
    fn env_value_validation() {
        assert!(validate_env_value("hello world").is_ok());
        assert!(validate_env_value("say \"hi\"").is_err());
        assert!(validate_env_value("line\nbreak").is_err());
        assert!(validate_env_value(&"x".repeat(1025)).is_err());
    }

    #[test]
    fn get_or_init_is_idempotent() {
        let store = ShellEnvStore::new();
        let a = store.get_or_init("s1", "C:/work");
        assert_eq!(a.cwd, "C:/work");
        store.set_cwd("s1", "C:/other");
        let b = store.get_or_init("s1", "C:/work");
        assert_eq!(b.cwd, "C:/other");
        assert_eq!(store.len(), 1);
    }

    #[test]
    fn set_env_persists() {
        let store = ShellEnvStore::new();
        store.set_env("s1", "NODE_ENV", "development").unwrap();
        let env = store.get_or_init("s1", ".");
        assert_eq!(
            env.envs.get("NODE_ENV").map(String::as_str),
            Some("development")
        );
        store.unset_env("s1", "NODE_ENV").unwrap();
        let env = store.get_or_init("s1", ".");
        assert!(!env.envs.contains_key("NODE_ENV"));
    }
}
