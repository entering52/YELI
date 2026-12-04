// 线程归属的只读任务快照，不携带执行产物，也不等待执行侧持有的锁。

use std::sync::Arc;

use super::{ManagedTask, ProcessManager};
use crate::orchestrator::worker::DelegationStatus;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TaskFactState {
    Running,
    Cancelling,
    Completed,
    Failed,
    Timeout,
    Cancelled,
}

impl TaskFactState {
    pub(crate) fn is_terminal(self) -> bool {
        !matches!(self, Self::Running | Self::Cancelling)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ThreadTaskFact {
    pub task_id: String,
    pub adapter_name: String,
    pub objective: String,
    pub state: TaskFactState,
    pub started_at: u64,
}

impl ProcessManager {
    pub(crate) async fn thread_task_facts(
        &self,
        session_id: &str,
        thread_id: &str,
    ) -> Vec<ThreadTaskFact> {
        let owned: Vec<(String, Arc<ManagedTask>)> = {
            let Ok(tasks) = self.tasks.try_lock() else {
                return Vec::new();
            };
            tasks
                .iter()
                .filter(|(_, t)| {
                    t.session_id == session_id && t.origin_thread_id.as_deref() == Some(thread_id)
                })
                .map(|(id, t)| (id.clone(), t.clone()))
                .collect()
        };
        let mut facts = Vec::with_capacity(owned.len());
        for (task_id, task) in owned {
            let Ok(status) = task.status.try_lock() else {
                continue;
            };
            let state = match status.as_str() {
                "running" => TaskFactState::Running,
                "cancelling" => TaskFactState::Cancelling,
                "finished" | "cancelled" => {
                    let Ok(result) = task.result.try_lock() else {
                        continue;
                    };
                    match result.as_ref().map(|r| &r.status) {
                        Some(DelegationStatus::Success) => TaskFactState::Completed,
                        Some(DelegationStatus::Failure) => TaskFactState::Failed,
                        Some(DelegationStatus::Timeout) => TaskFactState::Timeout,
                        Some(DelegationStatus::Cancelled) => TaskFactState::Cancelled,
                        None => continue,
                    }
                }
                _ => continue,
            };
            facts.push(ThreadTaskFact {
                task_id,
                adapter_name: task.adapter_name.clone(),
                objective: task.objective.clone(),
                state,
                started_at: task.started_at,
            });
        }
        facts.sort_by(|a, b| {
            b.started_at
                .cmp(&a.started_at)
                .then_with(|| a.task_id.cmp(&b.task_id))
        });
        facts
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::orchestrator::worker::DelegationResult;

    fn result(status: DelegationStatus) -> DelegationResult {
        DelegationResult {
            status,
            summary: "终端日志 STDERR: panic at line 3".into(),
            file_changes: vec![],
            errors: vec![],
            raw_log_path: None,
            boundary_violations: vec![],
            stop_reason: None,
            diagnostic: None,
        }
    }

    #[tokio::test]
    async fn facts_do_not_wait_for_execution_locks() {
        use futures_util::FutureExt;
        let pm = ProcessManager::new();
        pm.seed_for_test("busy", "s", Some("t"), "finished").await;
        pm.seed_for_test("ready", "s", Some("t"), "running").await;
        let table = pm.tasks.lock().await;
        assert_eq!(pm.thread_task_facts("s", "t").now_or_never(), Some(vec![]));
        let busy = table["busy"].clone();
        drop(table);
        let status = busy.status.lock().await;
        let facts = pm.thread_task_facts("s", "t").now_or_never().unwrap();
        assert_eq!(facts.len(), 1);
        assert_eq!(facts[0].task_id, "ready");
        drop(status);
        let _result = busy.result.lock().await;
        assert_eq!(pm.thread_task_facts("s", "t").now_or_never(), Some(facts));
    }

    #[tokio::test]
    async fn facts_order_by_start_time_and_disappear_after_cleanup() {
        let pm = ProcessManager::new();
        pm.seed_for_test("a-old", "s", Some("t"), "running").await;
        pm.seed_for_test("z-new", "s", Some("t"), "running").await;
        {
            let mut table = pm.tasks.lock().await;
            Arc::get_mut(table.get_mut("z-new").unwrap())
                .unwrap()
                .started_at = 42;
        }
        let facts = pm.thread_task_facts("s", "t").await;
        assert_eq!(facts[0].task_id, "z-new");
        assert_eq!(facts[1].task_id, "a-old");
        let newest = pm.tasks.lock().await["z-new"].clone();
        *newest.client.lock().await = None;
        ProcessManager::commit_terminal(
            &newest.result,
            &newest.status,
            result(DelegationStatus::Success),
        )
        .await;
        assert_eq!(pm.cleanup_finished().await, 1);
        let facts = pm.thread_task_facts("s", "t").await;
        assert_eq!(facts.len(), 1);
        assert_eq!(facts[0].task_id, "a-old");
    }

    #[tokio::test]
    async fn facts_are_isolated_by_session_and_origin_thread() {
        let pm = ProcessManager::new();
        pm.seed_for_test("mine", "s1", Some("t1"), "running").await;
        pm.seed_for_test("other-thread", "s1", Some("t2"), "running")
            .await;
        pm.seed_for_test("other-session", "s2", Some("t1"), "running")
            .await;
        pm.seed_for_test("unbound", "s1", None, "running").await;

        let facts = pm.thread_task_facts("s1", "t1").await;
        assert_eq!(
            facts.iter().map(|f| f.task_id.as_str()).collect::<Vec<_>>(),
            vec!["mine"]
        );
        assert_eq!(facts[0].state, TaskFactState::Running);
        assert!(pm.thread_task_facts("s1", "t3").await.is_empty());
        // 同 session 唯一活跃线程也不接管未绑定任务。
        let solo = ProcessManager::new();
        solo.seed_for_test("unbound", "s1", None, "running").await;
        assert!(solo.thread_task_facts("s1", "t1").await.is_empty());
    }

    #[tokio::test]
    async fn terminal_state_follows_stored_result_and_skips_unsettled() {
        let pm = ProcessManager::new();
        for (id, status) in [
            ("ok", DelegationStatus::Success),
            ("bad", DelegationStatus::Failure),
            ("late", DelegationStatus::Timeout),
            ("stopped", DelegationStatus::Cancelled),
        ] {
            pm.seed_for_test(id, "s", Some("t"), "finished").await;
            let task = pm.tasks.lock().await[id].clone();
            *task.result.lock().await = Some(result(status));
        }
        pm.seed_for_test("unsettled", "s", Some("t"), "finished")
            .await;
        pm.seed_for_test("unsettled-cancel", "s", Some("t"), "cancelled")
            .await;
        *pm.tasks.lock().await["stopped"].status.lock().await = "cancelled".into();
        pm.seed_for_test("stopping", "s", Some("t"), "cancelling")
            .await;

        let facts = pm.thread_task_facts("s", "t").await;
        let states: Vec<(&str, TaskFactState)> = facts
            .iter()
            .map(|f| (f.task_id.as_str(), f.state))
            .collect();
        assert_eq!(
            states,
            vec![
                ("bad", TaskFactState::Failed),
                ("late", TaskFactState::Timeout),
                ("ok", TaskFactState::Completed),
                ("stopped", TaskFactState::Cancelled),
                ("stopping", TaskFactState::Cancelling),
            ],
            "未落 result 的 finished 任务不投射；同一启动时刻按 task_id 稳定排序"
        );
        assert!(facts.iter().all(|f| !f.objective.contains("STDERR")));
        assert!(TaskFactState::Failed.is_terminal());
        assert!(!TaskFactState::Cancelling.is_terminal());
    }
}
