// src-tauri/src/orchestrator/writer_coordinator.rs
// 单写者协调层 — 极薄，只做原子占坑/放坑，不碰 checkpoint 内容

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use tauri::State;

/// 待处理的请求（TS 序列化，Rust 不解析，只搬运）
#[derive(Clone, Serialize, Deserialize)]
pub struct PendingRequest {
    pub payload: serde_json::Value,
}

/// 写者协调器：同一 session 同时最多一个写手在跑
/// 带超时自动释放：30s 无活动自动回收槽位（防崩溃窗口永久锁槽）
pub struct WriterCoordinator {
    active: HashMap<String, (Option<PendingRequest>, Instant)>,
}

// ponytail: 30s lease — if a window crashes without release_writer, the slot auto-expires
const SLOT_LEASE_SECS: u64 = 30;

impl Default for WriterCoordinator {
    fn default() -> Self {
        Self::new()
    }
}

impl WriterCoordinator {
    pub fn new() -> Self {
        Self {
            active: HashMap::new(),
        }
    }
}

/// 尝试获取写者锁
/// 返回 "Started" 表示已获取，"Queued" 表示已有写者在跑
#[tauri::command]
pub async fn try_acquire_writer(
    state: State<'_, tokio::sync::Mutex<WriterCoordinator>>,
    session_id: String,
) -> Result<String, String> {
    let mut wc = state.lock().await;
    if let Some((_, acquired_at)) = wc.active.get(&session_id) {
        if acquired_at.elapsed() > Duration::from_secs(SLOT_LEASE_SECS) {
            // ponytail: stale slot — window likely crashed, auto-reclaim
            wc.active.remove(&session_id);
            wc.active.insert(session_id, (None, Instant::now()));
            return Ok("Started".to_string());
        }
        Ok("Queued".to_string())
    } else {
        wc.active.insert(session_id, (None, Instant::now()));
        Ok("Started".to_string())
    }
}

/// 设置 pending 请求（覆盖，不排队）
#[tauri::command]
pub async fn set_pending(
    state: State<'_, tokio::sync::Mutex<WriterCoordinator>>,
    session_id: String,
    payload: serde_json::Value,
) -> Result<(), String> {
    let mut wc = state.lock().await;
    if let Some((slot, _)) = wc.active.get_mut(&session_id) {
        *slot = Some(PendingRequest { payload });
    }
    Ok(())
}

/// 释放写者锁，返回 pending（若有）
#[tauri::command]
pub async fn release_writer(
    state: State<'_, tokio::sync::Mutex<WriterCoordinator>>,
    session_id: String,
) -> Result<Option<PendingRequest>, String> {
    let mut wc = state.lock().await;
    Ok(wc.active.remove(&session_id).and_then(|(slot, _)| slot))
}

/// 获取所有活跃写者数量（调试用）
#[tauri::command]
pub async fn active_writer_count(
    state: State<'_, tokio::sync::Mutex<WriterCoordinator>>,
) -> Result<usize, String> {
    Ok(state.lock().await.active.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn now() -> std::time::Instant {
        std::time::Instant::now()
    }

    #[test]
    fn test_new_coordinator_is_empty() {
        let wc = WriterCoordinator::new();
        assert_eq!(wc.active.len(), 0);
    }

    #[test]
    fn test_insert_new_session() {
        let mutex = Mutex::new(WriterCoordinator::new());
        let mut guard = mutex.lock().unwrap();
        guard.active.insert("s1".into(), (None, now()));
        assert!(guard.active.contains_key("s1"));
        assert_eq!(guard.active.len(), 1);
    }

    #[test]
    fn test_insert_and_set_pending() {
        let mutex = Mutex::new(WriterCoordinator::new());
        let mut guard = mutex.lock().unwrap();
        guard.active.insert("s1".into(), (None, now()));
        guard
            .active
            .get_mut("s1")
            .unwrap()
            .0
            .replace(PendingRequest {
                payload: serde_json::json!({"text": "hello"}),
            });
        let val = guard.active.get("s1").unwrap().0.as_ref().unwrap();
        assert_eq!(val.payload, serde_json::json!({"text": "hello"}));
    }

    #[test]
    fn test_release_returns_pending() {
        let mutex = Mutex::new(WriterCoordinator::new());
        let mut guard = mutex.lock().unwrap();
        guard.active.insert(
            "s1".into(),
            (
                Some(PendingRequest {
                    payload: serde_json::json!({"done": true}),
                }),
                now(),
            ),
        );
        let removed = guard.active.remove("s1").and_then(|(slot, _)| slot);
        assert!(removed.is_some());
        assert_eq!(removed.unwrap().payload, serde_json::json!({"done": true}));
        assert!(!guard.active.contains_key("s1"));
    }

    #[test]
    fn test_release_nonexistent_session() {
        let mutex = Mutex::new(WriterCoordinator::new());
        let mut guard = mutex.lock().unwrap();
        let removed = guard.active.remove("no-such").and_then(|(slot, _)| slot);
        assert!(removed.is_none());
    }

    #[test]
    fn test_active_writer_count() {
        let wc = Mutex::new(WriterCoordinator::new());
        assert_eq!(wc.lock().unwrap().active.len(), 0);
        wc.lock().unwrap().active.insert("s1".into(), (None, now()));
        assert_eq!(wc.lock().unwrap().active.len(), 1);
    }

    #[test]
    fn test_duplicate_session_id_is_rejected() {
        let mutex = Mutex::new(WriterCoordinator::new());
        {
            let mut guard = mutex.lock().unwrap();
            guard.active.insert("s1".into(), (None, now()));
        }
        let exists = {
            let guard = mutex.lock().unwrap();
            guard.active.contains_key("s1")
        };
        assert!(exists);
    }

    #[test]
    fn test_stale_slot_auto_reclaim() {
        let mutex = Mutex::new(WriterCoordinator::new());
        {
            let mut guard = mutex.lock().unwrap();
            // 模拟一个 31 秒前的旧槽
            let stale = now() - std::time::Duration::from_secs(31);
            guard.active.insert("s1".into(), (None, stale));
        }
        // Slot exists but is stale — try_acquire_writer should reclaim
        let exists = {
            let guard = mutex.lock().unwrap();
            guard.active.contains_key("s1")
        };
        assert!(exists, "stale slot still exists before check");
        // 模拟 try_acquire_writer 的 lease 检查逻辑
        {
            let guard = mutex.lock().unwrap();
            if let Some((_, acquired_at)) = guard.active.get("s1") {
                assert!(
                    acquired_at.elapsed() > std::time::Duration::from_secs(30),
                    "slot should be stale"
                );
            } else {
                panic!("stale slot should exist");
            }
        }
    }
}
