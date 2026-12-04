// Git 任务历史 — Agent 工作空间「历史」的底层数据源
// 设计：不重复实现 Git 管理系统，只复用系统 git 命令（与 bash 白名单同源）。
// 仅记录本程序实际参与（委托/修改）的 Git 项目：任务启动时快照 HEAD，完成时
// 再次快照，HEAD 变化 → 生成「项目 → 委托任务 → Agent → commit → 时间」节点。
// 不扫描、不纳入本程序未操作的其他 Git 项目。

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tauri::{Emitter, Manager};
use ts_rs::TS;

use crate::events::EVENT_GIT_HISTORY_CHANGED;

/// 历史节点：一个委托任务在一个 Git 项目中产生的提交记录
#[derive(Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct GitHistoryEntry {
    /// 项目根路径（主树分组键）
    pub project_path: String,
    /// 项目名（目录名）
    pub project_name: String,
    /// 委托任务 ID（task_id）
    pub task_id: String,
    /// 委托任务目标（做了什么）
    pub objective: String,
    /// 执行任务的外部 Agent（adapter 名）
    pub agent: String,
    /// 任务完成后的 HEAD commit（完整 hash）
    pub commit: String,
    /// 本次任务新增的 commit 数（head_before..head_after）
    pub commits_count: u32,
    /// 最后一个 commit 的主题行
    pub commit_message: String,
    /// 任务结束时间（ms 时间戳）
    pub finished_at: u64,
}

/// 持久化存储（{appData}/git_history.json，append-only，容量上限防膨胀）
pub struct GitHistoryStore {
    entries: Mutex<Vec<GitHistoryEntry>>,
}

const MAX_ENTRIES: usize = 500;

impl Default for GitHistoryStore {
    fn default() -> Self {
        Self::new()
    }
}

impl GitHistoryStore {
    pub fn new() -> Self {
        Self {
            entries: Mutex::new(Vec::new()),
        }
    }

    /// 启动时从磁盘恢复
    pub fn restore(&self, app_data: &Path) {
        let path = history_file(app_data);
        if let Ok(text) = std::fs::read_to_string(&path) {
            if let Ok(list) = serde_json::from_str::<Vec<GitHistoryEntry>>(&text) {
                let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
                *guard = list;
            }
        }
    }

    /// 追加节点并持久化（失败仅告警，不阻断任务流）
    pub fn append<R: tauri::Runtime>(&self, app: &tauri::AppHandle<R>, entry: GitHistoryEntry) {
        let app_data = app.path().app_data_dir();
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        guard.insert(0, entry);
        if guard.len() > MAX_ENTRIES {
            guard.truncate(MAX_ENTRIES);
        }
        if let Ok(dir) = &app_data {
            let path = history_file(dir);
            let text = serde_json::to_string_pretty(&*guard).unwrap_or_default();
            if let Err(e) = write_atomic_with_retry(&path, &text) {
                // 「不阻断任务流」仍是设计语义，但不能再是 `let _ =` 式的完全静默：
                // 写盘失败意味着前端项目树会丢节点、重启后历史回退，必须留痕可查。
                tracing::warn!(
                    "[git_history] 落盘失败（重试后仍未成功；节点仅存内存，重启即丢失）: {} — {e}",
                    path.display()
                );
            }
        }
        drop(guard);
        let _ = app.emit(EVENT_GIT_HISTORY_CHANGED, ());
    }

    pub fn list(&self) -> Vec<GitHistoryEntry> {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

fn history_file(app_data: &Path) -> PathBuf {
    app_data.join("git_history.json")
}

/// 原子落盘（先写 `<file>.json.tmp` 再 rename 覆盖）+ 有限重试。
///
/// Windows 上杀软/文件索引器会短暂持有目标文件句柄，使 `rename`/`write` 以
/// `PermissionDenied`(os error 5) 失败——这是真实机器上的常态而非异常，且**非确定性**
/// （同一命令复跑时有时成功）。原实现的 `let _ = std::fs::rename(...)` 会静默吞掉，
/// 后果是前端项目树丢节点、重启后历史回退，且在并行测试里表现为偶发的
/// `.exists()` 断言失败（`feature_verify::git_history_tree_records_real_commits`）。
///
/// 故此处退避重试若干次（15/30/60/120ms，累计 ~225ms，发生在任务结束后的非关键
/// 路径上），仍失败才返回 `Err` 交由调用方告警——保持「不阻断任务流」语义，但失败可见。
fn write_atomic_with_retry(path: &Path, text: &str) -> std::io::Result<()> {
    let tmp = path.with_extension("json.tmp");
    // 防御：数据目录未建时 `fs::write` 会以 ENOENT 失败（生产由启动装配创建，
    // mock 测试手动创建——这里兜底，避免目录缺失被误判为瞬时占用）。
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    const BACKOFF_MS: [u64; 4] = [15, 30, 60, 120];
    let mut last_err = None;
    for (i, delay) in std::iter::once(0u64).chain(BACKOFF_MS).enumerate() {
        if i > 0 {
            std::thread::sleep(std::time::Duration::from_millis(delay));
        }
        match std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, path)) {
            Ok(()) => return Ok(()),
            Err(e) => last_err = Some(e),
        }
    }
    // 失败后清掉可能残留的半成品，避免下次写入被自己的临时文件挡住
    let _ = std::fs::remove_file(&tmp);
    Err(last_err.unwrap_or_else(|| std::io::Error::other("git_history 原子写重试耗尽")))
}

// ── git 命令辅助（复用系统 git，不引入 libgit2）─────────────────

/// 读取仓库当前 HEAD（非 Git 仓库 / git 不可用返回 None）
pub fn git_head(repo: &Path) -> Option<String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

/// HEAD 变更时统计新增 commit 数（head_before..head_after）
fn commits_between(repo: &Path, before: &str, after: &str) -> u32 {
    let range = format!("{}..{}", before, after);
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-list", "--count", &range])
        .output();
    match out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout)
            .trim()
            .parse()
            .unwrap_or(1),
        _ => 1,
    }
}

/// 最后一个 commit 的主题行（失败返回空串）
fn commit_subject(repo: &Path, hash: &str) -> String {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["log", "-1", "--format=%s", hash])
        .output();
    match out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_string(),
        _ => String::new(),
    }
}

/// 任务完成后判定并记录 Git 历史：
/// head_before 与当前 HEAD 不同 → 外部 Agent 提交了本地 Git → 生成节点。
pub fn record_if_committed<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    workspace_root: &Path,
    head_before: Option<&str>,
    task_id: &str,
    objective: &str,
    agent: &str,
) {
    // 无起始快照（启动时就不是 Git 仓库）或任务目标为空 → 不记录
    let Some(before) = head_before else { return };
    let Some(after) = git_head(workspace_root) else {
        return;
    };
    if before == after {
        return; // 未提交，不生成节点
    }
    let entry = GitHistoryEntry {
        project_path: workspace_root.to_string_lossy().to_string(),
        project_name: workspace_root
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| workspace_root.to_string_lossy().to_string()),
        task_id: task_id.to_string(),
        objective: objective.to_string(),
        agent: agent.to_string(),
        commits_count: commits_between(workspace_root, before, &after),
        commit_message: commit_subject(workspace_root, &after),
        commit: after,
        finished_at: crate::runtime::history::now_ms() as u64,
    };
    if let Some(store) = app.try_state::<GitHistoryStore>() {
        store.append(app, entry);
    }
}

// ── Tauri 命令 ─────────────────────────────────────────────────

#[tauri::command]
pub fn git_history_list(app: tauri::AppHandle) -> Vec<GitHistoryEntry> {
    app.state::<GitHistoryStore>().list()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_git_head_non_repo_returns_none() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(git_head(tmp.path()).is_none());
    }

    #[test]
    fn test_store_restore_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let store = GitHistoryStore::new();
        // 手写一条再恢复
        let mut guard = store.entries.lock().unwrap();
        guard.push(GitHistoryEntry {
            project_path: "/x/a".into(),
            project_name: "a".into(),
            task_id: "T1".into(),
            objective: "修 bug".into(),
            agent: "opencode".into(),
            commit: "abc123".into(),
            commits_count: 1,
            commit_message: "fix: x".into(),
            finished_at: 1,
        });
        let text = serde_json::to_string(&*guard).unwrap();
        drop(guard);
        std::fs::write(history_file(tmp.path()), text).unwrap();

        let store2 = GitHistoryStore::new();
        store2.restore(tmp.path());
        assert_eq!(store2.list().len(), 1);
        assert_eq!(store2.list()[0].task_id, "T1");
    }

    #[test]
    fn test_entry_serde_camel_case() {
        let e = GitHistoryEntry {
            project_path: "p".into(),
            project_name: "n".into(),
            task_id: "t".into(),
            objective: "o".into(),
            agent: "a".into(),
            commit: "c".into(),
            commits_count: 2,
            commit_message: "m".into(),
            finished_at: 42,
        };
        let v = serde_json::to_value(&e).unwrap();
        assert_eq!(v["taskId"], "t");
        assert_eq!(v["commitsCount"], 2);
        assert_eq!(v["finishedAt"], 42);
    }

    /// 原子写：首次创建、二次覆盖（走 rename-replace 分支）、不留 `.tmp` 残留。
    /// 覆盖分支是 Windows 上被杀软持锁而偶发失败的正是那一步。
    #[test]
    fn test_write_atomic_creates_and_overwrites() {
        let tmp = tempfile::tempdir().unwrap();
        let path = history_file(tmp.path());

        write_atomic_with_retry(&path, "first").expect("首次写入应成功");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "first");
        assert!(
            !path.with_extension("json.tmp").exists(),
            "成功后不应残留 .tmp"
        );

        write_atomic_with_retry(&path, "second").expect("覆盖写入应成功");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "second",
            "目标已存在时应被 rename 覆盖为新内容"
        );
        assert!(!path.with_extension("json.tmp").exists());
    }

    /// 落盘不可行（此处用目录占位 `git_history.json.tmp` 制造确定性的写入失败）时，
    /// 必须在重试耗尽后**返回 Err**，而不是像原实现那样静默成功。
    #[test]
    fn test_write_atomic_surfaces_failure_after_retries() {
        let tmp = tempfile::tempdir().unwrap();
        let path = history_file(tmp.path());
        // 用同名目录占位临时文件路径 → fs::write 必失败且重试也无法自愈
        std::fs::create_dir_all(path.with_extension("json.tmp")).unwrap();

        let err = write_atomic_with_retry(&path, "x").expect_err("应返回错误而非静默成功");
        assert!(
            !path.exists(),
            "写入失败时不应留下（半成品）目标文件: {err}"
        );
    }

    /// **确定性复现**「杀软/索引器持锁」这一偶发条件，证明重试确实能自愈。
    ///
    /// 用 `share_mode(0)`（独占、不允许任何其他打开/删除/重命名）占住目标文件
    /// ——这正是 Windows 上 `rename` 报 `PermissionDenied`/共享冲突的真实成因。
    /// 持锁 60ms 后释放，早于退避累计时长（~105ms 时才有第 4 次尝试），
    /// 故重试必须最终成功。若把重试去掉，本测试会稳定失败。
    #[cfg(windows)]
    #[test]
    fn test_write_atomic_retries_past_transient_lock() {
        use std::os::windows::fs::OpenOptionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let path = history_file(tmp.path());
        std::fs::write(&path, "old").unwrap(); // 目标需已存在，才谈得上「被持锁」

        let locked = std::fs::OpenOptions::new()
            .write(true)
            .share_mode(0)
            .open(&path)
            .expect("应能独占打开目标文件");
        let holder = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(60));
            drop(locked);
        });

        write_atomic_with_retry(&path, "new").expect("持锁释放后重试应最终成功");
        holder.join().unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "new",
            "重试成功后目标文件应为新内容"
        );
        assert!(!path.with_extension("json.tmp").exists(), "不应残留 .tmp");
    }
}
