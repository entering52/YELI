//! L2 目标步骤检查点机制（Phase 11）
//! 职责: GoalState 的步骤边界快照持久化（崩溃/重启后恢复进度）+ 终态清理 + 过期清扫。
//! 存储: <app_data>/goal_checkpoints/<thread_id>.json（原子写: tmp + rename 覆盖）。
//! 恢复语义: completed 步骤不重跑——从最近检查点（最后成功步骤边界）续跑；
//!           进行中步骤回退 pending 重试，而非整个目标重头开始。
//! 保存点: emit_goal_state 状态广播（所有 goal 状态转移的单一咽喉）——
//!         非终态 → 保存快照；终态（Completed/Cancelled）→ 删除检查点。
//! 加载点: Session::spawn——检查点恢复为 Paused（UserPaused 语义，需用户显式
//!         goal_control resume 继续执行，不自动跑 LLM 步骤）。

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::ai_chat::tools::todo::TodoItem;
use crate::session_loop::goal_engine::{GoalState, GoalStatus, PauseReason};

/// 检查点过期时间（7 天——超期视为放弃，启动清扫时删除）。
pub const CHECKPOINT_MAX_AGE_SECS: i64 = 7 * 24 * 3600;

/// M13 修复：检查点结构版本。未来改结构时递增；加载到更高版本的旧二进制
/// 整体忽略（进度丢失优于反序列化失败后静默丢弃——至少有 warn 日志）。
pub const CHECKPOINT_VERSION: u32 = 2;

/// 只保留归属，不恢复目标窗口、动作历史或预算；不能把桌面步骤交给普通 LLM。
pub(crate) const CUA_PLAN_UNAVAILABLE: &str =
    "CUA 专用执行计划及动作预算不可恢复，目标已暂停，禁止 resume 或跳过步骤继续执行。请先取消此目标，再重新下发 desktop_task；不会自动重放桌面动作。";

/// desktop_task 的专用步骤 ID（旧检查点唯一可证的 CUA 归属，不猜标题）。
/// 允许已跳过步骤留下序号空洞，也允许混合计划；任一确定标记即需保护整个目标。
pub(crate) fn legacy_cua_step_ids(goal_id: &str, steps: &[TodoItem]) -> Option<Vec<String>> {
    let uuid = uuid::Uuid::parse_str(goal_id).ok()?;
    if uuid.to_string() != goal_id {
        return None;
    }
    let prefix = format!("cua-{}-", &goal_id[..8]);
    let ids: Vec<String> = steps
        .iter()
        .filter(|s| {
            s.id.strip_prefix(&prefix).is_some_and(|suffix| {
                suffix
                    .parse::<usize>()
                    .is_ok_and(|n| n > 0 && n.to_string() == suffix)
            })
        })
        .map(|s| s.id.clone())
        .collect();
    (!ids.is_empty()).then_some(ids)
}

/// 目标检查点（GoalState 的可序列化快照）。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GoalCheckpoint {
    /// 结构版本（M13：旧检查点无此字段，serde default 0——结构兼容，可读）。
    #[serde(default)]
    pub version: u32,
    pub goal_id: String,
    pub thread_id: String,
    pub session_id: String,
    pub title: String,
    pub description: String,
    /// 快照时刻的步骤镜像（completed/pending 状态保留）。
    pub steps: Vec<TodoItem>,
    /// v2：Some 表示 CUA 目标及其专用步骤归属（不是可重放的执行计划）。
    /// v0/v1 缺省时仅用 desktop_task 的确定步骤 ID 识别。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cua_step_ids: Option<Vec<String>>,
    /// 下一步执行索引（completed 步骤数——恢复起点）。
    pub current_step_index: usize,
    /// 前序步骤结果摘要（目标上下文载体）。
    pub rollup: String,
    pub consecutive_failures: u32,
    pub last_error: Option<String>,
    pub saved_at_ms: i64,
}

impl GoalCheckpoint {
    /// 从 active GoalState 生成检查点。
    /// 跳过: 终态目标（无恢复价值）与无步骤目标（拆解未完成，恢复会空转）。
    pub fn from_goal_state(gs: &GoalState, thread_id: &str) -> Option<Self> {
        if matches!(gs.status, GoalStatus::Completed | GoalStatus::Cancelled) {
            return None;
        }
        if gs.steps.is_empty() {
            return None;
        }
        Some(Self {
            version: CHECKPOINT_VERSION,
            goal_id: gs.goal_id.clone(),
            thread_id: thread_id.to_string(),
            session_id: gs.session_id.clone(),
            title: gs.title.clone(),
            description: gs.description.clone(),
            steps: gs.steps.clone(),
            // 归属同时覆盖旧检查点和不经过内存注册表的快照入口。
            cua_step_ids: legacy_cua_step_ids(&gs.goal_id, &gs.steps),
            current_step_index: gs.current_step_index,
            rollup: gs.rollup.clone(),
            consecutive_failures: gs.consecutive_failures,
            last_error: gs.last_error.clone(),
            saved_at_ms: crate::runtime::history::now_ms(),
        })
    }

    /// 显式归属优先；旧检查点用确定的专用步骤标记补齐。
    pub(crate) fn cua_ownership(&self) -> Option<Vec<String>> {
        self.cua_step_ids
            .clone()
            .or_else(|| legacy_cua_step_ids(&self.goal_id, &self.steps))
    }

    /// 检查点恢复为 GoalState。
    /// 普通目标 Paused + UserPaused；CUA 为 FailureBlocked，actor 拒绝继续执行；
    /// in-flight / pending 全部清零（崩溃时在飞的回合结果不可信，从该步骤重试）；
    /// stationarity 指纹重置（新会话重新观测）。
    pub fn to_goal_state(&self) -> GoalState {
        let mut steps = self.steps.clone();
        // 进行中/失败态步骤回退 pending（检查点边界后未完成的步骤）。
        // M13 修复：failed 一并回退——原实现只回退 in_progress，恢复后步骤
        // 镜像长期显示 failed 且无法重试。
        for s in steps.iter_mut() {
            if s.status == "in_progress" || s.status == "failed" {
                s.status = "pending".to_string();
            }
        }
        // M13 修复：步骤全 completed 的非终态检查点（崩溃发生在最后一步完成与
        // 终态转移之间）恢复为 Completed——原实现恢复为 Paused，resume 后
        // next_turn_spec 返回 None，目标卡 Running 永不完成。
        let all_done = !steps.is_empty() && steps.iter().all(|s| s.status == "completed");
        let is_cua = self.cua_ownership().is_some();
        GoalState {
            goal_id: self.goal_id.clone(),
            title: self.title.clone(),
            description: self.description.clone(),
            session_id: self.session_id.clone(),
            status: if all_done {
                GoalStatus::Completed
            } else {
                GoalStatus::Paused
            },
            pause_reason: if all_done {
                None
            } else if is_cua {
                Some(PauseReason::FailureBlocked)
            } else {
                Some(PauseReason::UserPaused)
            },
            consecutive_failures: if is_cua { self.consecutive_failures } else { 0 },
            last_error_fingerprint: None,
            last_error: self.last_error.clone(),
            rollup: self.rollup.clone(),
            seq_hashes: std::collections::VecDeque::new(),
            steps,
            current_step_index: self.current_step_index.min(self.steps.len()),
            step_in_flight: false,
            in_flight_kind: None,
            pending_repair: None,
            pending_retry: None,
            pending_steps: None,
            pause_message: Some(if all_done {
                "应用重启，目标全部步骤已完成（检查点收尾恢复）。".to_string()
            } else if is_cua {
                CUA_PLAN_UNAVAILABLE.to_string()
            } else {
                format!(
                    "应用重启，目标已从检查点恢复（已完成 {}/{} 步）。用 goal_control resume 继续执行。",
                    self.completed_count(),
                    self.steps.len()
                )
            }),
        }
    }

    /// 已完成步骤数（恢复日志/汇报用）。
    pub fn completed_count(&self) -> usize {
        self.steps
            .iter()
            .filter(|s| s.status == "completed")
            .count()
    }
}

fn checkpoint_dir<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> Option<PathBuf> {
    let dir = crate::db_open::app_data_dir_logged(app, "目标断点")?;
    Some(dir.join("goal_checkpoints"))
}

fn checkpoint_path<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    thread_id: &str,
) -> Option<PathBuf> {
    // 文件名清洗: thread_id 是内部生成的 UUID，防御性剥离路径分隔符。
    let safe: String = thread_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    Some(checkpoint_dir(app)?.join(format!("{safe}.json")))
}

/// 保存检查点（原子写: tmp + rename 覆盖旧文件）。
pub fn save_checkpoint<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    cp: &GoalCheckpoint,
) -> Result<(), String> {
    let Some(path) = checkpoint_path(app, &cp.thread_id) else {
        return Err("无法解析 app_data 目录".into());
    };
    let Some(dir) = path.parent().map(|p| p.to_path_buf()) else {
        return Err("检查点目录路径异常".into());
    };
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建检查点目录失败: {e}"))?;
    let json = serde_json::to_string(cp).map_err(|e| format!("检查点序列化失败: {e}"))?;
    let tmp = dir.join(format!(
        ".{}.tmp",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("checkpoint")
    ));
    // M13 修复：显式 sync_all 后再 rename——原 fs::write 无 flush 保证，
    // 崩溃/断电时 tmp 可能是半截内容且 rename 可能尚未落盘。
    {
        use std::io::Write as _;
        let mut f = std::fs::File::create(&tmp).map_err(|e| format!("检查点写入失败: {e}"))?;
        f.write_all(json.as_bytes())
            .map_err(|e| format!("检查点写入失败: {e}"))?;
        if let Err(e) = f.sync_all() {
            // 不因为 sync 失败就判整次保存失败（写已经落在这个 fd 上，rename 仍会生效），
            // 但上面那句"崩溃/断电也不半截"的保证在这一刻是降级了的 ⇒ 必须留痕，不许静默。
            tracing::warn!(target: "goal_checkpoint", "检查点 sync_all 失败，落盘保证降级: {e}");
        }
    }
    // M13 修复：Windows rename 可能因 AV/索引器占用目标文件报 sharing violation，
    // 短退避重试 2 次（仍有兜底：失败时删除 tmp 报错，下个步骤边界重写）。
    let mut last_err = None;
    for attempt in 0..3 {
        match std::fs::rename(&tmp, &path) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_err = Some(e);
                if attempt < 2 {
                    std::thread::sleep(std::time::Duration::from_millis(50 * (attempt as u64 + 1)));
                }
            }
        }
    }
    let _ = std::fs::remove_file(&tmp);
    Err(format!(
        "检查点落盘失败: {}",
        last_err.unwrap_or_else(|| std::io::Error::other("unknown"))
    ))
}

/// 加载检查点（无检查点 / 反序列化失败 → None，失败仅记日志不阻断启动）。
pub fn load_checkpoint<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    thread_id: &str,
) -> Option<GoalCheckpoint> {
    let path = checkpoint_path(app, thread_id)?;
    let content = std::fs::read_to_string(&path).ok()?;
    match serde_json::from_str::<GoalCheckpoint>(&content) {
        Ok(cp) => {
            // M13 修复：未来版本检查点（结构不兼容）显式忽略并 warn，
            // 不再走反序列化失败的静默路径。
            if cp.version > CHECKPOINT_VERSION {
                crate::emit_log(
                    app,
                    "warn",
                    "Runtime",
                    &format!(
                        "目标检查点版本过新（v{} > v{}，已忽略，thread={}）",
                        cp.version, CHECKPOINT_VERSION, thread_id
                    ),
                );
                return None;
            }
            Some(cp)
        }
        Err(e) => {
            crate::emit_log(
                app,
                "warn",
                "Runtime",
                &format!("目标检查点损坏（已忽略，thread={}）: {e}", thread_id),
            );
            None
        }
    }
}

/// 删除检查点（终态清理）。返回是否实际删除。
pub fn remove_checkpoint<R: tauri::Runtime>(app: &tauri::AppHandle<R>, thread_id: &str) -> bool {
    match checkpoint_path(app, thread_id) {
        Some(path) => std::fs::remove_file(&path).is_ok(),
        None => false,
    }
}

/// 过期清扫: 删除超过 CHECKPOINT_MAX_AGE_SECS 的检查点（启动时调用一次）。
pub fn cleanup_stale_checkpoints<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    let Some(dir) = checkpoint_dir(app) else {
        return;
    };
    let now_ms = crate::runtime::history::now_ms();
    let max_age_ms = CHECKPOINT_MAX_AGE_SECS * 1000;
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        // M13 修复：mtime 读取失败时跳过该文件——原 unwrap_or(0) 等同 epoch 1970，
        // 新鲜检查点会被当过期误删。
        let modified_ms = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64);
        let Some(modified_ms) = modified_ms else {
            continue;
        };
        if now_ms.saturating_sub(modified_ms) > max_age_ms {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai_chat::tools::todo::TodoItem;

    fn goal_state(steps: Vec<TodoItem>, idx: usize, status: GoalStatus) -> GoalState {
        GoalState {
            goal_id: "g1".into(),
            title: "目标".into(),
            description: "描述".into(),
            session_id: "s1".into(),
            status,
            pause_reason: None,
            consecutive_failures: 1,
            last_error_fingerprint: Some(42),
            last_error: Some("err".into()),
            rollup: "- 步骤1: ok\n".into(),
            seq_hashes: std::collections::VecDeque::new(),
            steps,
            current_step_index: idx,
            step_in_flight: true,
            in_flight_kind: None,
            pending_repair: Some("修复".into()),
            pending_retry: Some("重试".into()),
            pending_steps: None,
            pause_message: None,
        }
    }

    fn step(id: &str, status: &str) -> TodoItem {
        TodoItem {
            id: id.into(),
            title: format!("步骤{id}"),
            status: status.into(),
            order: 0,
            exec_task_id: None,
            output: None,
            remind_at: None,
            reminded_at: None,
        }
    }

    #[test]
    fn snapshot_skips_terminal_and_empty() {
        // 终态目标不快照
        let gs = goal_state(vec![step("1", "completed")], 1, GoalStatus::Completed);
        assert!(GoalCheckpoint::from_goal_state(&gs, "t1").is_none());
        // 无步骤（拆解未完成）不快照——恢复会空转
        let gs = goal_state(vec![], 0, GoalStatus::Active);
        assert!(GoalCheckpoint::from_goal_state(&gs, "t1").is_none());
        // 正常执行中目标可快照
        let gs = goal_state(
            vec![step("1", "completed"), step("2", "pending")],
            1,
            GoalStatus::Running,
        );
        assert!(GoalCheckpoint::from_goal_state(&gs, "t1").is_some());
    }

    #[test]
    fn roundtrip_restores_progress() {
        let gs = goal_state(
            vec![
                step("1", "completed"),
                step("2", "in_progress"),
                step("3", "pending"),
            ],
            1,
            GoalStatus::Running,
        );
        let cp = GoalCheckpoint::from_goal_state(&gs, "t1").unwrap();
        let restored = cp.to_goal_state();
        // completed 步骤保留；in_progress 回退 pending
        assert_eq!(restored.steps[0].status, "completed");
        assert_eq!(restored.steps[1].status, "pending");
        // 进度不回退: 从步骤 2 继续
        assert_eq!(restored.current_step_index, 1);
        // 恢复为 Paused（需用户 resume），in-flight / pending 清零
        assert_eq!(restored.status, GoalStatus::Paused);
        assert_eq!(restored.pause_reason, Some(PauseReason::UserPaused));
        assert!(!restored.step_in_flight);
        assert!(restored.pending_repair.is_none());
        assert!(restored.pending_retry.is_none());
        assert!(restored
            .pause_message
            .as_deref()
            .unwrap_or("")
            .contains("检查点"));
        // rollup / 失败上下文保留
        assert!(restored.rollup.contains("步骤1"));
        assert_eq!(
            restored.consecutive_failures, 0,
            "恢复重置连败计数（新会话）"
        );
        // JSON 往返
        let json = serde_json::to_string(&cp).unwrap();
        let cp2: GoalCheckpoint = serde_json::from_str(&json).unwrap();
        assert_eq!(cp2.goal_id, "g1");
        assert_eq!(cp2.current_step_index, 1);
    }

    #[test]
    fn cua_first_checkpoint_is_marked_before_plan_registration() {
        let mut gs = goal_state(
            vec![
                step("cua-12345678-1", "completed"),
                step("cua-12345678-3", "pending"),
            ],
            1,
            GoalStatus::Running,
        );
        gs.goal_id = "12345678-1234-4234-8234-123456789abc".into();
        let cp = GoalCheckpoint::from_goal_state(&gs, "t1").unwrap();
        assert_eq!(cp.version, 2);
        assert_eq!(cp.cua_step_ids.as_ref().unwrap().len(), 2);
        let restored = cp.to_goal_state();
        assert_eq!(restored.status, GoalStatus::Paused);
        assert_eq!(restored.pause_reason, Some(PauseReason::FailureBlocked));
        assert_eq!(restored.consecutive_failures, gs.consecutive_failures);
        assert_eq!(restored.current_step_index, 1);
        assert_eq!(
            restored.pause_message.as_deref(),
            Some(CUA_PLAN_UNAVAILABLE)
        );
    }

    #[test]
    fn cua_legacy_checkpoint_requires_exact_step_evidence_not_title() {
        let mut gs = goal_state(
            vec![step("cua-12345678-2", "failed")],
            0,
            GoalStatus::Running,
        );
        gs.goal_id = "12345678-1234-4234-8234-123456789abc".into();
        let mut json = serde_json::to_value(GoalCheckpoint::from_goal_state(&gs, "t1")).unwrap();
        json.as_object_mut().unwrap().remove("cua_step_ids");
        for version in [0, 1] {
            json["version"] = version.into();
            let cp: GoalCheckpoint = serde_json::from_value(json.clone()).unwrap();
            assert!(cp.cua_ownership().is_some());
            assert_eq!(
                cp.to_goal_state().pause_reason,
                Some(PauseReason::FailureBlocked)
            );
        }
        json.as_object_mut().unwrap().remove("version");
        let cp: GoalCheckpoint = serde_json::from_value(json).unwrap();
        assert_eq!(cp.version, 0);
        assert!(cp.cua_ownership().is_some());

        for id in [
            "ordinary",
            "cua-deadbeef-1",
            "cua-12345678-0",
            "cua-12345678-01",
            "cua-12345678-x",
        ] {
            gs.steps[0].id = id.into();
            gs.title = "桌面任务 CUA desktop_task".into();
            let cp = GoalCheckpoint::from_goal_state(&gs, "t1").unwrap();
            assert!(cp.cua_ownership().is_none(), "id={id}");
            assert_eq!(
                cp.to_goal_state().pause_reason,
                Some(PauseReason::UserPaused)
            );
        }
    }

    #[test]
    fn cua_explicit_ownership_and_terminal_restore() {
        let mut cp = GoalCheckpoint::from_goal_state(
            &goal_state(vec![step("custom-step", "pending")], 0, GoalStatus::Running),
            "t1",
        )
        .unwrap();
        cp.cua_step_ids = Some(vec!["custom-step".into()]);
        let cp: GoalCheckpoint =
            serde_json::from_str(&serde_json::to_string(&cp).unwrap()).unwrap();
        assert_eq!(
            cp.to_goal_state().pause_reason,
            Some(PauseReason::FailureBlocked)
        );
        let mut cp = cp;
        cp.steps[0].status = "completed".into();
        let restored = cp.to_goal_state();
        assert_eq!(restored.status, GoalStatus::Completed);
        assert_eq!(restored.pause_reason, None);
        assert!(GoalCheckpoint::from_goal_state(&restored, "t1").is_none());
        let cancelled = goal_state(cp.steps, 0, GoalStatus::Cancelled);
        assert!(GoalCheckpoint::from_goal_state(&cancelled, "t1").is_none());
    }

    #[test]
    fn current_step_index_clamped_to_steps_len() {
        // 防御: 检查点 current_step_index 越界（步骤被编辑）时钳制
        let mut cp = GoalCheckpoint::from_goal_state(
            &goal_state(vec![step("1", "completed")], 1, GoalStatus::Running),
            "t1",
        )
        .unwrap();
        cp.current_step_index = 5;
        let restored = cp.to_goal_state();
        assert_eq!(restored.current_step_index, 1);
    }
}
