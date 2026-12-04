// src-tauri/src/orchestrator/sdk_client.rs
// 所属层级：L3 Agent 核心层
// 职责：项目本地 SDK 桥接进程发现、启动、NDJSON 事件适配与权限/取消边界
// 对应规则：限制.md #73（文件头注释）、#12（禁 unwrap/expect/panic）、#16（长任务可取消）

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use tokio::process::Child;

use super::acp::client::AcpCancellation;
use super::acp::frame::AcpTransport;
use super::acp::types::{
    ContentBlock, ContentChunk, PromptResponse, SessionUpdate, StopReason, TextContent, ToolCall,
    ToolCallStatus, ToolCallUpdate,
};
use super::acp::{ApprovalMode, PermissionAsker, PermissionPolicy};

// 取消宽限与 shutdown 自然退出等待共用：原生清理（claude stop CLI ≤15s + logs ≤15s）
// 需要 30~45s 量级；测试用 1s 保持原 cancel 回归不变慢（仅 cfg(test) 区分）。
#[cfg(not(test))]
const CANCEL_GRACE: Duration = Duration::from_secs(40);
#[cfg(test)]
const CANCEL_GRACE: Duration = Duration::from_secs(1);

pub use super::agent_registry::{find_cli, validate_agent, AgentEntry, AGENT_WHITELIST};

#[derive(Debug, Clone)]
pub struct SdkRuntime {
    pub root: PathBuf,
    pub bridge: PathBuf,
    pub node: PathBuf,
    /// 本机 CLI 可执行文件绝对路径（可用性唯一真相；所有白名单 agent 均以 CLI 驱动）
    pub cli_path: Option<PathBuf>,
}

impl SdkRuntime {
    pub fn resolve(resource_dir: Option<&Path>, entry: &AgentEntry) -> Result<Self, String> {
        // 协议未验证等硬性不支持原因优先返回，不被运行时缺失掩盖。
        if let Some(reason) = entry.unsupported_reason {
            return Err(reason.to_string());
        }
        let root = runtime_root(resource_dir).ok_or_else(|| {
            "找不到 SDK 委托桥；开发模式需要 scripts/delegation-sdk，打包模式需要 delegation-runtime 资源".to_string()
        })?;
        let bridge = root.join("scripts/delegation-sdk/bridge.mjs");
        let bridge = if bridge.is_file() {
            bridge
        } else {
            root.join("bridge.mjs")
        };
        if !bridge.is_file() {
            return Err(format!("SDK 委托桥不存在: {}", bridge.display()));
        }
        let packaged_node = root.join(if cfg!(windows) { "node.exe" } else { "node" });
        let node = if packaged_node.is_file() {
            packaged_node
        } else if command_exists("node") {
            PathBuf::from("node")
        } else {
            return Err(
                "Node.js 不可用；请安装 Node.js 或随应用打包 delegation-runtime/node 运行时".into(),
            );
        };
        // 可用性只看本机 CLI 的实际 --version（SDK/native vendor 不参与判定）；
        // 路径与 runner 使用同一份解析结果，避免“检测路径 ≠ 执行路径”。
        let cli_path = Some(super::agent_registry::resolved_executable(entry)?);
        Ok(Self {
            root,
            bridge,
            node,
            cli_path,
        })
    }
}

fn runtime_root(resource_dir: Option<&Path>) -> Option<PathBuf> {
    runtime_root_inner(resource_dir).map(|root| dunce::simplified(&root).to_path_buf())
}

fn runtime_root_inner(resource_dir: Option<&Path>) -> Option<PathBuf> {
    if let Some(resources) = resource_dir {
        for relative in ["delegation-runtime", "resources/delegation-runtime"] {
            let packaged = resources.join(relative);
            if packaged.join("bridge.mjs").is_file() {
                return Some(packaged);
            }
        }
        if let Some(development) = development_runtime_root(resources) {
            return Some(development);
        }
    }
    development_runtime_root(Path::new(env!("CARGO_MANIFEST_DIR")))
}

fn development_runtime_root(start: &Path) -> Option<PathBuf> {
    start.ancestors().find_map(|root| {
        root.join("scripts/delegation-sdk/bridge.mjs")
            .is_file()
            .then(|| root.to_path_buf())
    })
}

pub fn command_exists(command: &str) -> bool {
    let path = std::env::var("PATH").unwrap_or_default();
    std::env::split_paths(&path).any(|directory| {
        if cfg!(windows) {
            ["", ".exe", ".cmd", ".bat"]
                .iter()
                .any(|extension| directory.join(format!("{command}{extension}")).is_file())
        } else {
            directory.join(command).is_file()
        }
    })
}

pub struct SdkClient {
    transport: AcpTransport,
    policy: PermissionPolicy,
    asker: Option<Arc<dyn PermissionAsker>>,
}

pub use super::transcript::{parse_native_session, SdkEvent};

/// 桥协议 init 消息组装（纯函数，形状由单测钉住）。
///
/// `mcpServers`：**刻意空集，不下降到子 agent**（2026-11-02 零下放裁定，
/// 账本 §7.292）：本机 MCP 服务器只服务夜璃宿主自己；委派出去的子 agent
/// 一律拿不到 MCP 工具。字段保留是为协议形状稳定（桥侧 runner 与 ACP
/// `session/new` 同款纪律），空集序列化为 `[]` 而非 null/缺省。
fn build_init_message(
    agent: &str,
    cwd: &Path,
    approval_mode: &str,
    forbidden_paths: &[String],
    cli_path: Option<&Path>,
) -> serde_json::Value {
    serde_json::json!({
        "type": "init",
        "agent": agent,
        "cwd": cwd,
        "approvalMode": approval_mode,
        "forbiddenPaths": forbidden_paths,
        // CLI 驱动 agent 的解析结果（Rust find_cli 唯一来源），runner 不再各自猜 PATH
        "cliPath": cli_path.map(|path| path.to_string_lossy().into_owned()),
        "mcpServers": serde_json::json!([]),
    })
}

impl SdkClient {
    pub async fn launch(
        runtime: &SdkRuntime,
        agent: &str,
        cwd: &Path,
        policy: PermissionPolicy,
        asker: Option<Arc<dyn PermissionAsker>>,
        cancel: &AcpCancellation,
    ) -> Result<Self, String> {
        if cancel.is_cancelled() {
            return Err("SDK 委托启动已取消".into());
        }
        if agent == "deepseek" && policy.mode == ApprovalMode::AskUser {
            return Err("DeepSeek Harness SDK 没有权限确认回调；确认写入模式下拒绝委托".into());
        }
        let child = spawn_bridge(runtime, cwd)?;
        let transport =
            AcpTransport::new(child).map_err(|error| format!("创建 SDK 桥接传输失败: {error}"))?;
        let client = Self {
            transport,
            policy,
            asker,
        };
        let approval_mode = match client.policy.mode {
            ApprovalMode::AskUser => "ask",
            _ => "auto",
        };
        let forbidden_paths: Vec<String> = client
            .policy
            .forbidden_paths
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect();
        let init = build_init_message(
            agent,
            cwd,
            approval_mode,
            &forbidden_paths,
            runtime.cli_path.as_deref(),
        );
        client
            .transport
            .write_message(&init)
            .await
            .map_err(|error| format!("发送 SDK 初始化失败: {error}"))?;
        let result = {
            let ready = tokio::time::timeout(Duration::from_secs(120), client.wait_ready());
            tokio::pin!(ready);
            tokio::select! {
                biased;
                _ = cancel.cancelled() => Err("SDK 委托启动已取消".to_string()),
                result = &mut ready => result.unwrap_or_else(|_| Err("SDK agent 启动超时 (120s)".into())),
            }
        };
        if let Err(error) = result {
            client.shutdown().await?;
            return Err(error);
        }
        Ok(client)
    }

    async fn wait_ready(&self) -> Result<(), String> {
        loop {
            let message = self
                .transport
                .read_value()
                .await
                .map_err(|error| format!("等待 SDK ready 失败: {error}"))?;
            match message.get("type").and_then(|value| value.as_str()) {
                Some("ready") => return Ok(()),
                Some("fatal") => {
                    return Err(message
                        .get("error")
                        .and_then(|value| value.as_str())
                        .unwrap_or("SDK 初始化失败")
                        .to_string())
                }
                _ => continue,
            }
        }
    }

    /// 子进程是否「非主动杀」地死亡（2026-11-02 看护三件套，崩溃判定）。
    /// 必须在 shutdown 之前查询——shutdown（kill_and_close）之后的一切死亡
    /// 都算主动杀，不可再区分。见 frame.rs `child_died_unexpectedly`。
    pub async fn died_unexpectedly(&self) -> bool {
        self.transport.child_died_unexpectedly().await
    }

    pub async fn send_prompt(
        &self,
        prompt_text: String,
        event_sink: impl FnMut(SdkEvent) -> Result<(), String>,
        cancel: Arc<AcpCancellation>,
    ) -> Result<PromptResponse, String> {
        if cancel.is_cancelled() {
            return Ok(PromptResponse {
                stopReason: StopReason::Cancelled,
            });
        }
        let mut sink = event_sink;
        let run = self.send_prompt_inner(prompt_text, &mut sink);
        tokio::pin!(run);
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {},
            result = &mut run => return result,
        }
        let grace = async {
            let cancel_message = serde_json::json!({"type": "cancel"});
            let send = self.transport.write_message(&cancel_message);
            tokio::pin!(send);
            tokio::select! {
                result = &mut run => result,
                sent = &mut send => {
                    #[cfg(test)]
                    if sent.is_ok() {
                        cancel.test_cancel_sent.store(true, std::sync::atomic::Ordering::SeqCst);
                    }
                    if let Err(error) = sent {
                        eprintln!("{}", crate::sanitize_log_message(&format!("发送 SDK cancel 失败: {error}")));
                    }
                    run.await
                }
            }
        };
        let _grace_result = tokio::time::timeout(CANCEL_GRACE, grace).await;
        #[cfg(test)]
        {
            cancel
                .test_grace_timed_out
                .store(_grace_result.is_err(), std::sync::atomic::Ordering::SeqCst);
            if let Ok(Ok(ref response)) = _grace_result {
                *cancel
                    .test_grace_stop_reason
                    .lock()
                    .expect("test observation lock") = Some(format!("{:?}", response.stopReason));
            }
        }
        // 宽限内拿到真实终态就如实上报：清理失败（result error / unknown）不得声称已取消停止。
        match _grace_result {
            Ok(result) => result,
            Err(_) => {
                Err("已发送取消请求，但未收到执行器清理确认；不能确认原生后台会话已停止".into())
            }
        }
    }

    async fn send_prompt_inner(
        &self,
        prompt: String,
        event_sink: &mut dyn FnMut(SdkEvent) -> Result<(), String>,
    ) -> Result<PromptResponse, String> {
        self.transport
            .write_message(&serde_json::json!({"type": "prompt", "text": prompt}))
            .await
            .map_err(|error| format!("发送 SDK prompt 失败: {error}"))?;
        let mut seen_tools = HashSet::new();
        let mut emitted_text = false;
        loop {
            let message = self
                .transport
                .read_value()
                .await
                .map_err(|error| format!("读取 SDK 事件失败: {error}"))?;
            match message.get("type").and_then(|value| value.as_str()) {
                Some("session") => {
                    event_sink(SdkEvent::Session(parse_native_session(&message)))?;
                }
                Some("text") => {
                    let text = message
                        .get("text")
                        .and_then(|value| value.as_str())
                        .unwrap_or_default();
                    if !text.is_empty() {
                        emitted_text = true;
                        event_sink(SdkEvent::Update(SessionUpdate::AgentMessageChunk(
                            ContentChunk {
                                content: ContentBlock::Text(TextContent {
                                    text: text.to_string(),
                                }),
                                messageId: None,
                            },
                        )))?;
                    }
                }
                Some("tool") => {
                    let id = message
                        .get("id")
                        .and_then(|value| value.as_str())
                        .unwrap_or("sdk-tool")
                        .to_string();
                    let title = message
                        .get("title")
                        .and_then(|value| value.as_str())
                        .unwrap_or("SDK tool")
                        .to_string();
                    let status = match message.get("status").and_then(|value| value.as_str()) {
                        Some("completed") => ToolCallStatus::Completed,
                        Some("error" | "failed") => ToolCallStatus::Failed,
                        Some("pending") => ToolCallStatus::Pending,
                        _ => ToolCallStatus::InProgress,
                    };
                    let raw_input = message.get("input").cloned();
                    let raw_output = message.get("output").cloned();
                    if seen_tools.insert(id.clone()) {
                        event_sink(SdkEvent::Update(SessionUpdate::ToolCall(ToolCall {
                            toolCallId: id,
                            title,
                            kind: None,
                            status: Some(status),
                            content: vec![],
                            locations: vec![],
                            rawInput: raw_input,
                            rawOutput: raw_output,
                        })))?;
                    } else {
                        event_sink(SdkEvent::Update(SessionUpdate::ToolCallUpdate(
                            ToolCallUpdate {
                                toolCallId: id,
                                kind: None,
                                status: Some(status),
                                title: Some(title),
                                content: None,
                                locations: None,
                                rawInput: raw_input,
                                rawOutput: raw_output,
                            },
                        )))?;
                    }
                }
                Some("permission") => self.handle_permission(&message).await?,
                Some("result") => {
                    if !emitted_text {
                        if let Some(text) = message.get("text").and_then(|value| value.as_str()) {
                            if !text.is_empty() {
                                event_sink(SdkEvent::Update(SessionUpdate::AgentMessageChunk(
                                    ContentChunk {
                                        content: ContentBlock::Text(TextContent {
                                            text: text.to_string(),
                                        }),
                                        messageId: None,
                                    },
                                )))?;
                            }
                        }
                    }
                    if let Some(error) = message.get("error").and_then(|value| value.as_str()) {
                        if !error.is_empty() {
                            return Err(error.to_string());
                        }
                    }
                    let reason = message
                        .get("stopReason")
                        .cloned()
                        .unwrap_or_else(|| serde_json::Value::String("unknown".into()));
                    return Ok(PromptResponse {
                        stopReason: serde_json::from_value(reason).unwrap_or(StopReason::Unknown),
                    });
                }
                Some("fatal") => {
                    return Err(message
                        .get("error")
                        .and_then(|value| value.as_str())
                        .unwrap_or("SDK 桥接进程失败")
                        .to_string())
                }
                _ => continue,
            }
        }
    }

    async fn handle_permission(&self, message: &serde_json::Value) -> Result<(), String> {
        let id = message
            .get("id")
            .and_then(|value| value.as_str())
            .ok_or_else(|| "SDK 权限请求缺少 id".to_string())?;
        let title = message
            .get("title")
            .and_then(|value| value.as_str())
            .unwrap_or("SDK agent 请求工具权限");
        let write = message
            .get("write")
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        let paths: Vec<&str> = message
            .get("paths")
            .and_then(|value| value.as_array())
            .map(|items| items.iter().filter_map(|value| value.as_str()).collect())
            .unwrap_or_default();
        let mut approved = true;
        for path in paths {
            let checked = if write {
                self.policy.check_write_path(path)
            } else {
                self.policy.check_read_path(path)
            };
            if let Err(error) = checked {
                eprintln!(
                    "{}",
                    crate::sanitize_log_message(&format!("[yeli][sdk] 权限路径拒绝: {error}"))
                );
                approved = false;
                break;
            }
        }
        if approved {
            approved = match self.policy.mode {
                ApprovalMode::AutoApprove => true,
                ApprovalMode::AskUser => match self.asker.as_ref() {
                    Some(asker) => asker.ask(id, title).await,
                    None => false,
                },
                #[cfg(test)]
                ApprovalMode::RejectAll => false,
            };
        }
        self.transport
            .write_message(&serde_json::json!({
                "type": "permission_result",
                "id": id,
                "approved": approved,
            }))
            .await
            .map_err(|error| format!("回复 SDK 权限请求失败: {error}"))
    }

    pub async fn shutdown(&self) -> Result<(), String> {
        // 先有界发 cancel 让桥做原生清理（claude stop / opencode serve 拆除），再等自然退出，
        // 超时才强杀——提前杀桥会遗留后台会话。重复 shutdown：closed 后写立即失败、
        // wait_for_exit 对已 reap 的子进程立即返回，整体有界不挂死。
        let cancel = serde_json::json!({"type": "cancel"});
        let sent = tokio::time::timeout(
            Duration::from_secs(5),
            self.transport.write_message(&cancel),
        )
        .await;
        if !matches!(sent, Ok(Ok(()))) {
            eprintln!("[yeli][sdk] shutdown cancel 未送达: {sent:?}");
        }
        if self.transport.wait_for_exit(CANCEL_GRACE).await.is_none() {
            eprintln!("[yeli][sdk] 桥未在限时内自然退出，兜底强杀");
        }
        self.transport.kill_and_close().await;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) async fn test_child_state(&self) -> (Option<u32>, Option<std::process::ExitStatus>) {
        self.transport.test_child_state().await
    }

    #[cfg(test)]
    pub(crate) fn test_dummy() -> Self {
        let (writer, _) = tokio::io::duplex(1024);
        let (reader, _) = tokio::io::duplex(1024);
        Self {
            transport: AcpTransport::from_duplex(writer, reader),
            policy: PermissionPolicy {
                forbidden_paths: vec![],
                workspace_root: PathBuf::from("."),
                mode: ApprovalMode::AutoApprove,
            },
            asker: None,
        }
    }
}

fn spawn_bridge(runtime: &SdkRuntime, cwd: &Path) -> Result<Child, String> {
    let mut command = tokio::process::Command::new(&runtime.node);
    command
        .arg(&runtime.bridge)
        .current_dir(cwd)
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    command.spawn().map_err(|error| {
        format!(
            "启动 SDK 桥接失败（node={}，bridge={}）: {error}",
            runtime.node.display(),
            runtime.bridge.display()
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    /// 零下放锚（2026-11-02 裁定，账本 §7.292）：桥 init 的 `mcpServers`
    /// 恒为空集 `[]`（不是 null/缺省）——本机 MCP 服务器不下降到子 agent。
    /// 若有人重新引入透传（改回参数化的 mcp_servers），本测试是第一道红。
    #[test]
    fn init_message_mcp_servers_always_empty_zero_delegation() {
        let init = build_init_message(
            "claude",
            Path::new("C:/w"),
            "auto",
            &["C:/forbid".to_string()],
            None,
        );
        assert_eq!(init["type"], "init");
        assert_eq!(init["agent"], "claude");
        assert_eq!(init["approvalMode"], "auto");
        assert_eq!(init["forbiddenPaths"][0], "C:/forbid");
        assert!(
            init["mcpServers"].is_array(),
            "空集必须是数组: {}",
            init["mcpServers"]
        );
        assert_eq!(init["mcpServers"], serde_json::json!([]));
    }

    #[test]
    fn registry_covers_mainstream_agents_and_init_carries_cli_path() {
        for expected in [
            "opencode",
            "claude",
            "codex",
            "deepseek",
            "qoder",
            "trae",
            "workbuddy",
            "pi",
        ] {
            assert!(
                validate_agent(expected, None).is_ok(),
                "缺少 agent: {expected}"
            );
        }
        assert!(validate_agent("not-an-agent", None).is_err());
        assert!(validate_agent("opencode", Some("../evil")).is_err());
        let init = build_init_message(
            "qoder",
            Path::new("C:/w"),
            "auto",
            &[],
            Some(Path::new("C:/npm/qoder.cmd")),
        );
        assert_eq!(init["cliPath"], "C:/npm/qoder.cmd");
        let sdk_init = build_init_message("claude", Path::new("C:/w"), "auto", &[], None);
        assert!(sdk_init["cliPath"].is_null());
        assert_eq!(sdk_init["mcpServers"], serde_json::json!([]));
    }

    #[test]
    fn runtime_root_prefers_packaged_layouts_then_resource_ancestors() {
        let fixture = tempfile::tempdir().unwrap();
        let direct = fixture.path().join("delegation-runtime");
        let nested = fixture.path().join("resources/delegation-runtime");
        let development = fixture.path().join("scripts/delegation-sdk");
        for directory in [&direct, &nested, &development] {
            std::fs::create_dir_all(directory).unwrap();
            std::fs::write(directory.join("bridge.mjs"), "").unwrap();
        }

        assert_eq!(runtime_root(Some(fixture.path())), Some(direct.clone()));
        std::fs::remove_file(direct.join("bridge.mjs")).unwrap();
        assert_eq!(runtime_root(Some(fixture.path())), Some(nested.clone()));
        std::fs::remove_file(nested.join("bridge.mjs")).unwrap();
        assert_eq!(
            runtime_root(Some(fixture.path())),
            Some(fixture.path().into())
        );

        let crate_dir = fixture.path().join("src-tauri/crates/yeli-core");
        std::fs::create_dir_all(&crate_dir).unwrap();
        assert_eq!(
            development_runtime_root(&crate_dir),
            Some(fixture.path().into())
        );
        std::fs::remove_file(development.join("bridge.mjs")).unwrap();
        assert_eq!(development_runtime_root(fixture.path()), None);
    }

    #[cfg(windows)]
    #[test]
    fn runtime_root_strips_verbatim_prefix_for_node_entrypoint() {
        let fixture = tempfile::tempdir().unwrap();
        let packaged = fixture.path().join("delegation-runtime");
        std::fs::create_dir_all(&packaged).unwrap();
        std::fs::write(packaged.join("bridge.mjs"), "").unwrap();
        let verbatim = PathBuf::from(format!(r"\\?\{}", fixture.path().display()));

        assert_eq!(runtime_root(Some(&verbatim)), Some(packaged));
    }

    #[test]
    fn runtime_root_finds_repository_from_manifest_ancestors() {
        let root = runtime_root(None).expect("仓库内必须解析到开发委托桥");
        assert!(root.join("scripts/delegation-sdk/bridge.mjs").is_file());
    }

    fn test_client(stdin: tokio::io::DuplexStream, stdout: tokio::io::DuplexStream) -> SdkClient {
        let workspace = std::env::temp_dir();
        SdkClient {
            transport: AcpTransport::from_duplex(stdin, stdout),
            policy: PermissionPolicy {
                forbidden_paths: vec![],
                workspace_root: workspace,
                mode: ApprovalMode::AutoApprove,
            },
            asker: None,
        }
    }

    async fn read_json(reader: &mut BufReader<tokio::io::DuplexStream>) -> serde_json::Value {
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        serde_json::from_str(&line).unwrap()
    }

    #[tokio::test]
    async fn prompt_maps_events_and_denies_out_of_workspace_permission() {
        let (client_stdin, server_stdout) = tokio::io::duplex(8192);
        let (mut server_stdin, client_stdout) = tokio::io::duplex(8192);
        let client = test_client(client_stdin, client_stdout);
        let server = tokio::spawn(async move {
            let mut reader = BufReader::new(server_stdout);
            let prompt = read_json(&mut reader).await;
            assert_eq!(prompt["type"], "prompt");
            for message in [
                serde_json::json!({"type": "text", "text": "hello"}),
                serde_json::json!({"type": "tool", "id": "t1", "title": "Read", "status": "running"}),
                serde_json::json!({
                    "type": "permission",
                    "id": "p1",
                    "title": "读取工作区外文件",
                    "paths": ["../outside.txt"],
                    "write": false
                }),
            ] {
                server_stdin
                    .write_all(format!("{message}\n").as_bytes())
                    .await
                    .unwrap();
            }
            let permission = read_json(&mut reader).await;
            assert_eq!(permission["type"], "permission_result");
            assert_eq!(permission["approved"], false);
            server_stdin
                .write_all(b"{\"type\":\"result\",\"stopReason\":\"end_turn\",\"text\":\"done\"}\n")
                .await
                .unwrap();
        });

        let mut updates = Vec::new();
        let response = client
            .send_prompt(
                "do work".into(),
                |update| {
                    updates.push(update);
                    Ok(())
                },
                Arc::new(AcpCancellation::default()),
            )
            .await
            .unwrap();
        server.await.unwrap();

        assert_eq!(response.stopReason, StopReason::EndTurn);
        assert!(matches!(
            updates.first(),
            Some(SdkEvent::Update(SessionUpdate::AgentMessageChunk(chunk)))
                if matches!(&chunk.content, ContentBlock::Text(text) if text.text == "hello")
        ));
        assert!(matches!(
            updates.get(1),
            Some(SdkEvent::Update(SessionUpdate::ToolCall(call))) if call.toolCallId == "t1"
        ));
    }

    #[tokio::test]
    async fn session_message_and_tool_output_are_forwarded() {
        let (client_stdin, server_stdout) = tokio::io::duplex(8192);
        let (mut server_stdin, client_stdout) = tokio::io::duplex(8192);
        let client = test_client(client_stdin, client_stdout);
        let server = tokio::spawn(async move {
            let mut reader = BufReader::new(server_stdout);
            let prompt = read_json(&mut reader).await;
            assert_eq!(prompt["type"], "prompt");
            for message in [
                serde_json::json!({
                    "type": "session",
                    "sessionId": "ses_01",
                    "logPath": "D:/native/session.jsonl",
                    "liveUrl": "http://127.0.0.1:4096/"
                }),
                serde_json::json!({
                    "type": "tool", "id": "t9", "title": "Bash",
                    "status": "completed", "input": {"command": "ls"}, "output": "ok"
                }),
                serde_json::json!({"type": "result", "stopReason": "end_turn", "text": "done"}),
            ] {
                server_stdin
                    .write_all(format!("{message}\n").as_bytes())
                    .await
                    .unwrap();
            }
        });
        let mut events = Vec::new();
        client
            .send_prompt(
                "work".into(),
                |event| {
                    events.push(event);
                    Ok(())
                },
                Arc::new(AcpCancellation::default()),
            )
            .await
            .unwrap();
        server.await.unwrap();
        let native = events.iter().find_map(|event| match event {
            SdkEvent::Session(native) => Some(native),
            _ => None,
        });
        let native = native.expect("session 事件必须上报");
        assert_eq!(native.native_session_id.as_deref(), Some("ses_01"));
        assert_eq!(native.live_url.as_deref(), Some("http://127.0.0.1:4096/"));
        let tool_output = events.iter().find_map(|event| match event {
            SdkEvent::Update(SessionUpdate::ToolCall(call)) => call.rawOutput.clone(),
            _ => None,
        });
        assert_eq!(tool_output, Some(serde_json::json!("ok")));
    }

    #[test]
    fn native_session_parser_ignores_non_string_fields() {
        let parsed = parse_native_session(&serde_json::json!({
            "sessionId": 42,
            "logPath": null,
            "liveUrl": "  "
        }));
        assert_eq!(parsed.native_session_id, None);
        assert_eq!(parsed.log_path, None);
        assert_eq!(parsed.live_url, None);
    }

    #[tokio::test]
    async fn cancellation_sends_cancel_and_returns_within_grace() {
        let (client_stdin, server_stdout) = tokio::io::duplex(8192);
        let (_server_stdin, client_stdout) = tokio::io::duplex(8192);
        let client = test_client(client_stdin, client_stdout);
        let server = tokio::spawn(async move {
            let mut reader = BufReader::new(server_stdout);
            let prompt = read_json(&mut reader).await;
            assert_eq!(prompt["type"], "prompt");
            let cancel = read_json(&mut reader).await;
            assert_eq!(cancel["type"], "cancel");
            tokio::time::sleep(Duration::from_secs(2)).await;
        });
        let cancel = Arc::new(AcpCancellation::default());
        let trigger = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(30)).await;
            trigger.cancel();
        });

        let started = std::time::Instant::now();
        let error = client
            .send_prompt("work".into(), |_| Ok(()), cancel.clone())
            .await
            .unwrap_err();
        assert!(error.contains("未收到执行器清理确认"));
        assert!(started.elapsed() < Duration::from_secs(3));
        assert!(cancel
            .test_cancel_sent
            .load(std::sync::atomic::Ordering::SeqCst));
        server.abort();
    }

    #[tokio::test]
    async fn grace_surfaces_cleanup_failure_and_shutdown_sends_cancel() {
        let (client_stdin, server_stdout) = tokio::io::duplex(8192);
        let (mut server_stdin, client_stdout) = tokio::io::duplex(8192);
        let client = test_client(client_stdin, client_stdout);
        let server = tokio::spawn(async move {
            let mut reader = BufReader::new(server_stdout);
            assert_eq!(read_json(&mut reader).await["type"], "prompt");
            assert_eq!(read_json(&mut reader).await["type"], "cancel");
            server_stdin
                .write_all(
                    b"{\"type\":\"result\",\"stopReason\":\"unknown\",\"error\":\"stop failed\"}\n",
                )
                .await
                .unwrap();
            assert_eq!(read_json(&mut reader).await["type"], "cancel");
        });
        let cancel = Arc::new(AcpCancellation::default());
        let trigger = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            trigger.cancel();
        });
        assert!(client
            .send_prompt("w".into(), |_| Ok(()), cancel)
            .await
            .unwrap_err()
            .contains("stop failed"));
        client.shutdown().await.unwrap();
        client.shutdown().await.unwrap();
        server.await.unwrap();
    }
}
