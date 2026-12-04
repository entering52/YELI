// runtime 子代理控制面 — 照搬 codex agent/control.rs（AgentControl）骨架（2026-08-27）
// 对应 codex: core/src/agent/control.rs（AgentControl: send_input / interrupt_agent /
//   get_status / spawn（fork 源历史 + 注册表））+ agent/registry.rs（AgentRegistry:
//   线程级 agent 注册 + name 寻址）。
// 裁剪: codex 的 multi-agent v2 residency / execution limiter / rollout budget /
//   agent path 寻址树 —— yeli 用「同一 root 会话共享 AgentControl + 平坦注册表」。
//
// 数据流（子代理一次任务）:
//   spawn_agent → manager.spawn_subagent（fork 父历史 LastNTurns）→ 注册表登记
//     → send_input（Instruction 回合）→ run_turn
//     → completion watcher（订阅子线程事件）→ TurnComplete 即向父线程投
//       Op::InterAgentCommunication{Result}（父线程合成隐藏汇报回合，见 session.rs）
//     → ThreadClosed → 注册表注销。

use std::collections::HashMap;
use std::sync::{Arc, Weak};

use tokio::sync::RwLock;

use super::history::now_ms;
use super::protocol::{
    InterAgentKind, InterAgentMessage, ThreadId, ThreadStatus, TurnInputPayload, TurnInputRequest,
    TurnInputSubmission,
};
use super::thread::{ForkMode, Thread, ThreadManager, ThreadManagerState};
use crate::ai_chat::types::TurnKind;
use crate::session_loop::types::TurnSource;

/// 注册表条目（对应 codex AgentMetadata 裁剪版）。
#[derive(Debug, Clone)]
pub struct AgentMetadata {
    pub agent_id: ThreadId,
    pub name: String,
    pub parent_thread: ThreadId,
    pub spawned_at_ms: i64,
}

/// 列表项（对应 codex ListedAgent）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct ListedAgent {
    pub agent_id: ThreadId,
    pub name: String,
    pub status: ThreadStatus,
}

/// 线程级注册表（对应 codex AgentRegistry；root 会话作用域）。
#[derive(Default)]
pub struct AgentRegistry {
    agents: RwLock<HashMap<ThreadId, AgentMetadata>>,
}

impl AgentRegistry {
    async fn register(&self, meta: AgentMetadata) {
        self.agents
            .write()
            .await
            .insert(meta.agent_id.clone(), meta);
    }

    async fn forget(&self, agent_id: &ThreadId) -> Option<AgentMetadata> {
        self.agents.write().await.remove(agent_id)
    }

    async fn get(&self, agent_id: &ThreadId) -> Option<AgentMetadata> {
        self.agents.read().await.get(agent_id).cloned()
    }

    async fn list(&self) -> Vec<AgentMetadata> {
        // ⚠️ `HashMap` 的迭代顺序带 per-instance 随机种子 ⇒ 不排序就有两个抖动消费方：
        //    `list_agents()`（模型看到的子代理清单每次调用换一个次序）与
        //    `agent_id_for_name()`（它在这个表上 `find` 第一个同名项 ⇒ 寻址到哪个代理是随机的）。
        //    按创建次序排（同刻再按 id）使两者确定；仓库里同类边界本来就是这么排的
        //    （`plugins/manager.rs::list_tools` 按 name 排、`PluginInfo.tool_names` 亦排序）。
        let mut out: Vec<AgentMetadata> = self.agents.read().await.values().cloned().collect();
        out.sort_by(|a, b| {
            a.spawned_at_ms
                .cmp(&b.spawned_at_ms)
                .then_with(|| a.agent_id.cmp(&b.agent_id))
        });
        out
    }
}

/// 子代理控制面（对应 codex AgentControl）。
/// 每 root 线程树一个实例，随派生共享给全部子代理（注册表按 root 作用域）。
/// Weak 指向 ThreadManagerState 防引用环（codex 同款: manager: Weak<ThreadManagerState>）。
#[derive(Clone)]
pub struct AgentControl {
    manager: Weak<ThreadManagerState>,
    registry: Arc<AgentRegistry>,
}

impl Default for AgentControl {
    fn default() -> Self {
        Self {
            manager: Weak::new(),
            registry: Arc::new(AgentRegistry::default()),
        }
    }
}

impl AgentControl {
    /// 绑定管理器（ThreadManager 启动主线程时注入自身 state 弱引用）。
    pub fn new(manager: &ThreadManager) -> Self {
        Self {
            manager: Arc::downgrade(&manager.state_handle()),
            registry: Arc::new(AgentRegistry::default()),
        }
    }

    /// 升级管理器状态（对应 codex upgrade()；失败 = InternalAgentDied 等价）。
    fn upgrade(&self) -> Result<Arc<ThreadManagerState>, String> {
        self.manager
            .upgrade()
            .ok_or_else(|| "线程管理器已释放（agent-control 失联）".into())
    }

    /// 注册 root（对应 codex register_session_root: root 线程登记便于树查询）。
    pub async fn register_root(&self, thread_id: ThreadId) {
        // 平坦注册表无需 root 标记；保留钩子对齐 codex 生命周期语义。
        let _ = thread_id;
    }

    /// 派生子代理（对应 codex spawn_agent: fork 父线程历史 + 指令回合 + 完成监视）。
    /// fork_mode 默认 LastNTurns(6)——子代理只需近期上下文（codex subagent 同款瘦身）。
    pub async fn spawn_agent<R: tauri::Runtime>(
        &self,
        app: &tauri::AppHandle<R>,
        parent_thread_id: &ThreadId,
        name: impl Into<String>,
        instruction: String,
        fork_mode: Option<ForkMode>,
    ) -> Result<ThreadId, String> {
        let state = self.upgrade()?;
        let manager = ThreadManager::from_state(state.clone());
        let mode = fork_mode.unwrap_or(ForkMode::LastNTurns(6));
        let name = name.into();
        let new_thread = manager
            .spawn_subagent(app, parent_thread_id, mode, name.clone())
            .await?;
        let agent_id = new_thread.thread_id.clone();
        let thread = new_thread.thread.clone();
        self.registry
            .register(AgentMetadata {
                agent_id: agent_id.clone(),
                name,
                parent_thread: parent_thread_id.clone(),
                spawned_at_ms: now_ms(),
            })
            .await;

        // 完成监视（对应 codex completion watcher → inter_agent Result 投递）。
        let parent = state.get_thread(parent_thread_id).await?;
        let watcher = AgentCompletionWatcher {
            agent: thread.clone(),
            agent_id: agent_id.clone(),
            parent,
            registry: self.registry.clone(),
        };
        tauri::async_runtime::spawn(watcher.run());

        // 指令回合启动。
        self.send_input(&agent_id, instruction).await?;
        Ok(agent_id)
    }

    /// 向子代理发指令（对应 codex send_input: start_or_steer_turn）。
    pub async fn send_input(
        &self,
        agent_id: &ThreadId,
        instruction: String,
    ) -> Result<String, String> {
        let state = self.upgrade()?;
        let thread = state.get_thread(agent_id).await?;
        let request = TurnInputRequest {
            turn_id: uuid::Uuid::new_v4().to_string(),
            session_id: thread.session_id().to_string(),
            thread_id: Some(agent_id.clone()),
            turn_kind: TurnKind::Normal,
            source: TurnSource::UserMessage,
            payload: TurnInputPayload::Instruction {
                user_message: Some(instruction),
                system_prompt_override: None,
            },
            limits: None,
            created_at_ms: now_ms(),
        };
        let result = match thread.start_or_steer_turn(request).await {
            Ok(TurnInputSubmission::Started { turn_id }) => Ok(turn_id),
            Ok(TurnInputSubmission::Steered { turn_id }) => Ok(turn_id),
            Ok(TurnInputSubmission::Queued) => Ok(String::new()),
            Err(e) => Err(e),
        };
        self.handle_thread_request_result(agent_id, &state, result)
            .await
    }

    /// 线程间通信（对应 codex send_inter_agent_communication → Op::InterAgentCommunication）。
    pub async fn send_inter_agent_communication(
        &self,
        agent_id: &ThreadId,
        kind: InterAgentKind,
        content: String,
        trigger_turn: bool,
    ) -> Result<(), String> {
        let state = self.upgrade()?;
        let from = "control".to_string();
        let message = InterAgentMessage {
            from_thread: from,
            to_thread: agent_id.clone(),
            kind,
            content,
            trigger_turn,
        };
        let result = state
            .send_op(
                agent_id,
                super::protocol::Op::InterAgentCommunication { message },
            )
            .await;
        self.handle_thread_request_result(agent_id, &state, result)
            .await
    }

    /// 中断子代理当前回合（对应 codex interrupt_agent）。
    pub async fn interrupt_agent(&self, agent_id: &ThreadId) -> Result<(), String> {
        let state = self.upgrade()?;
        let result = state
            .send_op(agent_id, super::protocol::Op::Interrupt { turn_id: None })
            .await;
        self.handle_thread_request_result(agent_id, &state, result)
            .await
    }

    /// 查询子代理状态（对应 codex get_status；未注册 → NotFound 语义）。
    pub async fn get_status(&self, agent_id: &ThreadId) -> ThreadStatus {
        let Ok(state) = self.upgrade() else {
            return ThreadStatus::Closed;
        };
        match state.get_thread(agent_id).await {
            Ok(thread) => thread.status().await,
            Err(_) => ThreadStatus::Closed,
        }
    }

    /// 列出本 root 会话全部子代理（对应 codex list_agents）。
    pub async fn list_agents(&self) -> Vec<ListedAgent> {
        let mut out = Vec::new();
        for meta in self.registry.list().await {
            let status = self.get_status(&meta.agent_id).await;
            out.push(ListedAgent {
                agent_id: meta.agent_id,
                name: meta.name,
                status,
            });
        }
        out
    }

    /// 注册表元数据查询（对应 codex get_agent_metadata）。
    pub async fn agent_metadata(&self, agent_id: &ThreadId) -> Option<AgentMetadata> {
        self.registry.get(agent_id).await
    }

    /// 按名字寻址（对应 codex agent_id_for_path 的平坦版）。
    pub async fn agent_id_for_name(&self, name: &str) -> Option<ThreadId> {
        self.registry
            .list()
            .await
            .into_iter()
            .find(|m| m.name == name)
            .map(|m| m.agent_id)
    }

    /// 线程死亡收尾（对应 codex handle_thread_request_result: 失败即注销）。
    async fn handle_thread_request_result<T>(
        &self,
        agent_id: &ThreadId,
        state: &Arc<ThreadManagerState>,
        result: Result<T, String>,
    ) -> Result<T, String> {
        if result.is_err() {
            let _ = state.remove_thread(agent_id).await;
            self.registry.forget(agent_id).await;
        }
        result
    }
}

/// 子代理完成监视器（对应 codex control.rs 内嵌 completion watcher）。
/// 事件流驱动: TurnComplete → 向父线程投 Result（一次性）；ThreadClosed → 注销。
struct AgentCompletionWatcher {
    agent: Arc<Thread>,
    agent_id: ThreadId,
    parent: Arc<Thread>,
    registry: Arc<AgentRegistry>,
}

impl AgentCompletionWatcher {
    async fn run(self) {
        let mut ev_rx = self.agent.subscribe();
        let mut delivered = false;
        loop {
            let event = match ev_rx.recv().await {
                Ok(e) => e,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    tracing::warn!(
                        agent_id = %self.agent_id,
                        lagged_count = n,
                        "AgentCompletionWatcher 落后 {n} 事件，继续监听"
                    );
                    continue;
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            };
            match event {
                super::protocol::ThreadEvent::TurnComplete { reply_text, .. } => {
                    if !delivered && !reply_text.is_empty() {
                        delivered = true;
                        let message = InterAgentMessage {
                            from_thread: self.agent_id.clone(),
                            to_thread: self.parent.thread_id().clone(),
                            kind: InterAgentKind::Result,
                            content: reply_text,
                            trigger_turn: true,
                        };
                        let _ = self.parent.send_inter_agent_message(message).await;
                    }
                }
                super::protocol::ThreadEvent::ThreadClosed { .. } => {
                    self.registry.forget(&self.agent_id).await;
                    break;
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn registry_register_forget_list() {
        let reg = AgentRegistry::default();
        reg.register(AgentMetadata {
            agent_id: "a1".into(),
            name: "researcher".into(),
            parent_thread: "root".into(),
            spawned_at_ms: 0,
        })
        .await;
        assert_eq!(reg.list().await.len(), 1);
        assert!(reg.get(&"a1".into()).await.is_some());
        reg.forget(&"a1".into()).await;
        assert!(reg.list().await.is_empty());
    }

    /// `list()` 必须按**创建次序**稳定输出（评审 §7.25）。
    /// 上一条只注册了 1 个代理 —— 与 §7.24「bucket 里只有一项」、§7.25「累加器里只有一个工具」
    /// 是同一个盲区：单元素时 HashMap 顺序恒等于正确顺序，老套件对这个缺陷完全失明。
    /// 六个代理 ⇒ 不排序却恰好撞上正确次序的概率是 1/6!，突变近乎确定性变红。
    #[tokio::test]
    async fn registry_list_is_in_spawn_order() {
        let reg = AgentRegistry::default();
        // 创建时刻刻意与注册次序无关（并发 spawn 就是这个样子）
        for (i, at) in [30, 10, 50, 20, 60, 40].iter().enumerate() {
            reg.register(AgentMetadata {
                agent_id: format!("a{i}"),
                name: "researcher".into(),
                parent_thread: "root".into(),
                spawned_at_ms: *at as i64,
            })
            .await;
        }
        let ids: Vec<String> = reg.list().await.into_iter().map(|m| m.agent_id).collect();
        assert_eq!(
            ids,
            vec!["a1", "a3", "a0", "a5", "a2", "a4"],
            "list() 必须按 spawned_at_ms 升序（同刻按 agent_id）"
        );
        // `agent_id_for_name` 在这个次序上 `find` 第一个同名项 ⇒ 它取的就是队首：排序把
        // 「同名代理寻址到哪一个」从随机变成确定（最早创建的那个）。
        // ⚠️ 「同名该取最早、取最新，还是本就该拒绝同名」是产品决策，本条只钉"必须是确定那一个"。
        assert_eq!(ids.first().map(String::as_str), Some("a1"));
    }

    #[tokio::test]
    async fn agent_id_for_name_resolves() {
        let control = AgentControl::default();
        control
            .registry
            .register(AgentMetadata {
                agent_id: "a1".into(),
                name: "researcher".into(),
                parent_thread: "root".into(),
                spawned_at_ms: 0,
            })
            .await;
        assert_eq!(
            control.agent_id_for_name("researcher").await,
            Some("a1".into())
        );
        assert_eq!(control.agent_id_for_name("missing").await, None);
    }
}
