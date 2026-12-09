// src-tauri/crates/yeli-core/src/orchestrator/delegation_client.rs
// 所属层级：L3 Agent 核心层
// 职责：委托进程客户端的统一抽象——按注册表 `AgentEntry::transport` 路由到
//       Rust 原生 ACP（opencode / dsh / cmd）或 Rust 原生 Claude Code CLI 驱动（claude）。
//       ProcessManager 只认本类型：任务簿记、Transcript 落盘、取消标志、前端事件推送全部共用。
// 对应规则：限制.md #73（文件头注释）、#12（禁 unwrap/expect/panic）、#16（长任务可取消）

use std::path::Path;
use std::sync::Arc;

use yeli_protocol::NativeSessionRef;

use super::acp::client::AcpCancellation;
use super::acp::types::{PromptResponse, SessionUpdate};
use super::acp::{AcpClient, PermissionAsker, PermissionPolicy};
use super::agent_registry::{AgentEntry, AgentTransport};
use super::claude_cli::ClaudeCliClient;

/// 委托事件：ACP 会话更新，或外部 agent 原生会话引用上报。
/// 原生引用只携带 id/路径/回环地址，绝不含可执行命令（见 open_native.rs）。
pub enum DelegationEvent {
    Update(SessionUpdate),
    Session(NativeSessionRef),
}

pub enum DelegationClient {
    Acp(Box<AcpClient>),
    Claude(ClaudeCliClient),
    /// 测试簿记用的空客户端（无子进程；shutdown 立即返回）。
    #[cfg(test)]
    Dummy,
}

impl DelegationClient {
    /// 启动：`executable` 是注册表探测得到的本机 CLI 绝对路径（可用性唯一真相）。
    pub async fn launch(
        entry: &AgentEntry,
        executable: &Path,
        cwd: &Path,
        policy: PermissionPolicy,
        asker: Option<Arc<dyn PermissionAsker>>,
        cancel: &AcpCancellation,
    ) -> Result<Self, String> {
        match entry.transport {
            AgentTransport::Acp { args } => AcpClient::launch_cancellable(
                &executable.to_string_lossy(),
                args,
                cwd,
                policy,
                asker,
                cancel,
            )
            .await
            .map(|client| Self::Acp(Box::new(client))),
            AgentTransport::ClaudeCli => {
                ClaudeCliClient::launch(executable, cwd, policy, asker, cancel)
                    .await
                    .map(Self::Claude)
            }
        }
    }

    pub async fn send_prompt(
        &self,
        prompt: String,
        mut sink: impl FnMut(DelegationEvent) -> Result<(), String>,
        cancel: Arc<AcpCancellation>,
    ) -> Result<PromptResponse, String> {
        match self {
            Self::Acp(client) => {
                // ACP 握手即得会话 id：先上报原生会话绑定，再进入 prompt 事件循环。
                let session_id = client.session_id().trim();
                if !session_id.is_empty() {
                    sink(DelegationEvent::Session(NativeSessionRef {
                        native_session_id: Some(session_id.to_string()),
                        background_id: None,
                        log_path: None,
                        live_url: None,
                    }))?;
                }
                client
                    .send_prompt(
                        prompt,
                        None,
                        |update| sink(DelegationEvent::Update(update)),
                        cancel,
                    )
                    .await
            }
            Self::Claude(client) => client.send_prompt(prompt, &mut sink, cancel).await,
            #[cfg(test)]
            Self::Dummy => Err("测试空客户端不执行任务".into()),
        }
    }

    /// 关闭：ACP / 交互式 Claude 杀进程树；后台 Claude 精确 stop 未清理的本任务会话。幂等。
    pub async fn shutdown(&self) -> Result<(), String> {
        match self {
            Self::Acp(client) => client.shutdown().await,
            Self::Claude(client) => client.shutdown().await,
            #[cfg(test)]
            Self::Dummy => Ok(()),
        }
    }

    /// 子进程是否「非主动杀」地死亡（崩溃判定）。必须在 shutdown 之前查询。
    pub async fn died_unexpectedly(&self) -> bool {
        match self {
            Self::Acp(client) => client.died_unexpectedly().await,
            Self::Claude(client) => client.died_unexpectedly().await,
            #[cfg(test)]
            Self::Dummy => false,
        }
    }

    #[cfg(test)]
    pub(crate) fn test_dummy() -> Self {
        Self::Dummy
    }

    #[cfg(test)]
    pub(crate) async fn test_child_state(&self) -> (Option<u32>, Option<std::process::ExitStatus>) {
        match self {
            Self::Acp(client) => client.test_child_state().await,
            Self::Claude(client) => client.test_child_state().await,
            Self::Dummy => (None, None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// shutdown / died_unexpectedly 在 Tauri 命令（多线程 runtime）里被 await：其 future 必须 Send。
    /// 编译期钉死，避免 Claude 后台模式的 CLI 调用面退回 `?Send` 后只在 app crate 才爆。
    #[test]
    fn lifecycle_futures_are_send() {
        fn assert_send<T: Send>(_: &T) {}
        let client = DelegationClient::test_dummy();
        assert_send(&client.shutdown());
        assert_send(&client.died_unexpectedly());
        fn assert_sync<T: Sync + Send>() {}
        assert_sync::<DelegationClient>();
    }
}
