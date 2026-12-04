// src-tauri/src/orchestrator/acp/client.rs
// 所属层级：L3 Agent 核心层
// 职责：ACP v1 客户端状态机 — launch / send_prompt / shutdown + 消息路由（agent 请求/通知/响应）
// 对应规则：限制.md #73（文件头注释）、#12（禁 unwrap/expect/panic）、#15（tokio 锁不跨 await 持有）、
//          #16（长任务可取消：AtomicBool + SeqCst）
//
// 设计说明（相对设计文档的偏离）：
//   1. AcpClient 不把 transport 装进外层 Mutex；AcpTransport 内部已按流分锁
//      （stdin/stdout/child 三把 tokio::sync::Mutex）。理由见 frame.rs 头注释：避免
//      send_prompt 阻塞读管道时 shutdown 死锁。
//   2. 事件循环统一收敛到 request_raw()：launch 阶段的 initialize / session/new 与
//      send_prompt 共用同一套「读消息 → 路由 agent 请求/通知 → 匹配响应」逻辑，
//      减少重复并保证三种阶段行为一致。
//   3. fs/read_text_file、fs/write_text_file 的路径校验失败以 JSON-RPC error 响应回给 agent，
//      不 panic 也不中断事件循环。

use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::Arc;

use tokio::process::Child;

use super::frame::{AcpTransport, FrameError};
use super::permissions::{resolve_permission, PermissionAsker, PermissionPolicy};
use super::types::{
    self, build_error_response, build_notification, build_request, build_response, CancelParams,
    ClientCapabilities, ContentBlock, FileSystemCapabilities, Implementation, InitializeParams,
    InitializeResponse, NewSessionParams, NewSessionResponse, PromptParams, PromptResponse,
    RawMessage, ReadTextFileRequest, ReadTextFileResponse, RequestId, RequestPermissionOutcome,
    RequestPermissionRequest, RequestPermissionResponse, SessionNotification, SessionUpdate,
    TextContent, WriteTextFileRequest,
};

/// 任务级取消：AtomicBool 保留请求状态，Notify 主动唤醒静默 IO；支持跨 runtime。
#[derive(Default)]
pub struct AcpCancellation {
    requested: AtomicBool,
    wake: tokio::sync::Notify,
    #[cfg(test)]
    pub(crate) test_cancel_sent: AtomicBool,
    #[cfg(test)]
    pub(crate) test_grace_timed_out: AtomicBool,
    #[cfg(test)]
    pub(crate) test_grace_stop_reason: std::sync::Mutex<Option<String>>,
}

impl AcpCancellation {
    pub fn cancel(&self) {
        self.requested.store(true, Ordering::SeqCst);
        self.wake.notify_waiters();
    }

    pub fn is_cancelled(&self) -> bool {
        self.requested.load(Ordering::SeqCst)
    }

    pub async fn cancelled(&self) {
        // 先登记 waiter 再读标志，避免检查与注册之间丢失通知。
        let notified = self.wake.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if !self.is_cancelled() {
            notified.await;
        }
    }
}

const CANCEL_GRACE: std::time::Duration = std::time::Duration::from_secs(1);

/// ACP v1 客户端。
pub struct AcpClient {
    transport: AcpTransport,
    session_id: String,
    /// 请求 id 递增计数器（从 1 开始）。
    request_counter: AtomicI64,
    policy: PermissionPolicy,
    /// AskUser 模式的用户裁决器（2026-09-18）。`None` = 无 UI 上下文（测试/未注入）
    /// → `resolve_permission` fail-closed 取消，**绝不退回 auto-approve**。
    asker: Option<std::sync::Arc<dyn PermissionAsker>>,
}

impl AcpClient {
    /// 1) spawn 子进程（Windows 下 `.cmd` shim fallback）→ 2) initialize（校验 protocolVersion）→
    /// 3) session/new → 返回就绪的 client。
    pub async fn launch(
        agent_cmd: &str,
        agent_args: &[&str],
        cwd: &Path,
        policy: PermissionPolicy,
        asker: Option<std::sync::Arc<dyn PermissionAsker>>,
    ) -> Result<Self, String> {
        Self::launch_cancellable(
            agent_cmd,
            agent_args,
            cwd,
            policy,
            asker,
            &AcpCancellation::default(),
        )
        .await
    }

    pub async fn launch_cancellable(
        agent_cmd: &str,
        agent_args: &[&str],
        cwd: &Path,
        policy: PermissionPolicy,
        asker: Option<std::sync::Arc<dyn PermissionAsker>>,
        cancel: &AcpCancellation,
    ) -> Result<Self, String> {
        if cancel.is_cancelled() {
            return Err("ACP 启动已取消".into());
        }
        let child = spawn_agent(agent_cmd, agent_args, cwd)?;
        let transport = AcpTransport::new(child).map_err(|e| format!("创建 ACP 传输失败: {e}"))?;

        let mut client = AcpClient {
            transport,
            session_id: String::new(),
            request_counter: AtomicI64::new(1),
            policy,
            asker,
        };

        // client 保留在 timeout 外：握手超时/取消后显式杀进程树，不能只
        // drop launch future（kill_on_drop 仅能终止 npx 根进程）。
        let session_id = match tokio::time::timeout(
            std::time::Duration::from_secs(120),
            client.handshake(cwd, cancel),
        )
        .await
        .unwrap_or_else(|_| Err("ACP agent 启动超时 (120s)".into()))
        {
            Ok(sid) => sid,
            Err(e) => {
                let _ = client.shutdown().await;
                return Err(e);
            }
        };
        client.session_id = session_id;
        Ok(client)
    }

    /// 发送 session/prompt → 事件循环（agent 请求/通知/响应路由）→ 返回 PromptResponse。
    /// cancel_flag 置位后发送 session/cancel 通知，继续循环等 agent 回复 cancelled。
    pub async fn send_prompt(
        &self,
        prompt_text: String,
        system_prompt: Option<String>,
        event_sink: impl Fn(SessionUpdate) -> Result<(), String>,
        cancel_flag: Arc<AcpCancellation>,
    ) -> Result<PromptResponse, String> {
        if cancel_flag.is_cancelled() {
            return Ok(PromptResponse {
                stopReason: types::StopReason::Cancelled,
            });
        }
        let prompt: Vec<ContentBlock> = vec![ContentBlock::Text(TextContent { text: prompt_text })];
        let params = serde_json::to_value(PromptParams {
            sessionId: self.session_id.clone(),
            prompt,
            systemPrompt: system_prompt,
        })
        .map_err(|e| format!("session/prompt 参数序列化失败: {e}"))?;

        let mut sink = event_sink;
        let result = self
            .request_raw("session/prompt", params, &mut sink, Some(&cancel_flag))
            .await?;
        let resp: PromptResponse =
            serde_json::from_value(result).map_err(|e| format!("prompt 响应解析失败: {e}"))?;
        Ok(resp)
    }

    /// 优雅关闭：kill 子进程 + 关闭管道，让阻塞在 read_message 的 send_prompt 读到 EOF 退出。
    pub async fn shutdown(&self) -> Result<(), String> {
        self.transport.kill_and_close().await;
        Ok(())
    }

    // ── launch 内部步骤 ──────────────────────────────────────

    async fn handshake(&self, cwd: &Path, cancel: &AcpCancellation) -> Result<String, String> {
        self.initialize_cancellable(cancel).await?;
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err("ACP 启动已取消".into()),
            result = self.new_session(cwd) => result,
        }
    }

    async fn initialize_cancellable(&self, cancel: &AcpCancellation) -> Result<(), String> {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err("ACP 启动已取消".into()),
            result = self.initialize() => result,
        }
    }

    async fn initialize(&self) -> Result<(), String> {
        let params = serde_json::to_value(InitializeParams {
            protocolVersion: 1,
            clientCapabilities: ClientCapabilities {
                fs: FileSystemCapabilities {
                    readTextFile: self.policy.allows_file_access(),
                    writeTextFile: self.policy.allows_file_access(),
                },
                terminal: false,
            },
            clientInfo: Implementation {
                name: "yeli".to_string(),
                title: Some("夜璃".to_string()),
                version: env!("CARGO_PKG_VERSION").to_string(),
            },
        })
        .map_err(|e| format!("initialize 参数序列化失败: {e}"))?;

        let result = self
            .request_raw("initialize", params, &mut |_| Ok(()), None)
            .await?;
        let init: InitializeResponse =
            serde_json::from_value(result).map_err(|e| format!("initialize 响应解析失败: {e}"))?;
        if init.protocolVersion != 1 {
            return Err(format!(
                "ACP agent 协议版本不兼容: 期望 1，实际 {}",
                init.protocolVersion
            ));
        }
        // A2 / R2.4.4: AcpClient 无 AppHandle，先经同一正则脱敏再写 stderr。
        eprintln!(
            "{}",
            crate::sanitize_log_message(&format!(
                "[yeli][acp] initialize 成功: agentInfo={:?}",
                init.agentInfo
                    .as_ref()
                    .map(|i| (i.name.clone(), i.version.clone()))
            ))
        );
        Ok(())
    }

    async fn new_session(&self, cwd: &Path) -> Result<String, String> {
        let params = serde_json::to_value(NewSessionParams {
            cwd: cwd.to_string_lossy().to_string(),
            // 刻意空集，不下降到子 agent（2026-11-02 零下放裁定，账本 §7.292）：
            // 本机 MCP 服务器只服务夜璃宿主自己。协议必填数组（opencode 拒绝
            // 缺省/null），故显式传 `[]` 而非删字段。
            mcpServers: Vec::new(),
        })
        .map_err(|e| format!("session/new 参数序列化失败: {e}"))?;

        let result = self
            .request_raw("session/new", params, &mut |_| Ok(()), None)
            .await?;
        let resp: NewSessionResponse =
            serde_json::from_value(result).map_err(|e| format!("session/new 响应解析失败: {e}"))?;
        Ok(resp.sessionId)
    }

    /// 发送 session/cancel 通知（无 id）。
    async fn send_cancel(&self) -> Result<(), String> {
        let params = serde_json::to_value(CancelParams {
            sessionId: self.session_id.clone(),
        })
        .map_err(|e| format!("session/cancel 参数序列化失败: {e}"))?;
        let notif = build_notification("session/cancel", params);
        self.transport
            .write_message(&notif)
            .await
            .map_err(|e| format!("发送 session/cancel 失败: {e}"))
    }

    fn next_id(&self) -> i64 {
        self.request_counter.fetch_add(1, Ordering::SeqCst)
    }

    // ── 核心事件循环 ─────────────────────────────────────────

    /// 发一条请求，然后循环读消息：路由 agent 请求/通知，直到收到与本次 id 匹配的响应。
    /// cancel_flag 置位时发送 session/cancel 并继续等待（协议要求 agent 回 cancelled）。
    async fn request_raw(
        &self,
        method: &str,
        params: serde_json::Value,
        event_sink: &mut dyn FnMut(SessionUpdate) -> Result<(), String>,
        cancel_flag: Option<&AcpCancellation>,
    ) -> Result<serde_json::Value, String> {
        let run = self.request_raw_inner(method, params, event_sink, cancel_flag);
        tokio::pin!(run);
        let Some(cancel) = cancel_flag else {
            return run.await;
        };
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {},
            result = &mut run => return result,
        }
        // 不丢弃 run：半写帧/正在处理的请求仍用同一 future。取消通知和
        // 剩余读取并行推进，整段共享 1s 宽限；超时后调用方统一 shutdown。
        let grace = async {
            let send = self.send_cancel();
            tokio::pin!(send);
            tokio::select! {
                result = &mut run => result,
                sent = &mut send => {
                    #[cfg(test)]
                    if sent.is_ok() {
                        cancel.test_cancel_sent.store(true, Ordering::SeqCst);
                    }
                    if let Err(e) = sent {
                        eprintln!("{}", crate::sanitize_log_message(&e));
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
                .store(_grace_result.is_err(), Ordering::SeqCst);
            if let Ok(Ok(ref result)) = _grace_result {
                *cancel
                    .test_grace_stop_reason
                    .lock()
                    .expect("test observation lock") = result
                    .get("stopReason")
                    .and_then(|v| v.as_str())
                    .map(str::to_owned);
            }
        }
        Ok(serde_json::json!({"stopReason": "cancelled"}))
    }

    async fn request_raw_inner(
        &self,
        method: &str,
        params: serde_json::Value,
        event_sink: &mut dyn FnMut(SessionUpdate) -> Result<(), String>,
        cancel_flag: Option<&AcpCancellation>,
    ) -> Result<serde_json::Value, String> {
        let id = self.next_id();
        let req = build_request(id, method, params);
        self.transport
            .write_message(&req)
            .await
            .map_err(|e| format!("发送 {method} 请求失败: {e}"))?;

        let expected = RequestId::Number(id);
        loop {
            let msg = self
                .transport
                .read_message()
                .await
                .map_err(map_frame_error)?;

            let RawMessage {
                id: msg_id,
                method: msg_method,
                params: msg_params,
                result,
                error,
                jsonrpc: _,
            } = msg;

            match (msg_id, msg_method.as_deref(), result, error) {
                // Agent→Client 请求：id + method
                (Some(idv), Some(method_name), _, _) => {
                    let p = msg_params.unwrap_or(serde_json::Value::Null);
                    let cancelled = cancel_flag.map(|f| f.is_cancelled()).unwrap_or(false);
                    self.handle_agent_request(&idv, method_name, &p, cancelled)
                        .await?;
                }
                // Agent→Client 通知：method 无 id
                (None, Some(method_name), _, _) => {
                    let p = msg_params.unwrap_or(serde_json::Value::Null);
                    self.handle_agent_notification(method_name, &p, event_sink)
                        .await?;
                }
                // 响应：id + result
                (Some(idv), None, Some(res), _) => {
                    if idv == expected {
                        return Ok(res);
                    }
                    eprintln!("[yeli][acp] 忽略滞后响应 id={idv:?}（等待 {expected:?}）");
                }
                // 响应：id + error
                (Some(idv), None, None, Some(err)) => {
                    if idv == expected {
                        if err.code == types::ERR_CANCELLED {
                            // 取消 → 视作 cancelled stop reason
                            return Ok(serde_json::json!({ "stopReason": "cancelled" }));
                        }
                        return Err(format!("{method} 请求失败: [{}] {}", err.code, err.message));
                    }
                    eprintln!("[yeli][acp] 忽略滞后错误响应 id={idv:?}");
                }
                _ => {
                    eprintln!("[yeli][acp] 收到无法路由的消息");
                }
            }
        }
    }

    /// 处理 agent 发来的请求并回写响应。解析/路径校验错误一律以 JSON-RPC error 回给 agent，不中断循环。
    async fn handle_agent_request(
        &self,
        id: &RequestId,
        method: &str,
        params: &serde_json::Value,
        cancelled: bool,
    ) -> Result<(), String> {
        if cancelled && matches!(method, "fs/read_text_file" | "fs/write_text_file") {
            return self
                .write_reply(&build_error_response(
                    id,
                    types::ERR_CANCELLED,
                    "任务已取消",
                ))
                .await;
        }
        match method {
            "session/request_permission" => {
                match serde_json::from_value::<RequestPermissionRequest>(params.clone()) {
                    Ok(req) => {
                        let resp = if cancelled {
                            // 协议要求：session/cancel 后未决的权限请求必须回 Cancelled
                            RequestPermissionResponse {
                                outcome: RequestPermissionOutcome::Cancelled,
                            }
                        } else {
                            // 2026-09-18：AskUser 模式（跟随 tools.confirmWrites=true）走 async 问用户；
                            // 其余模式仍走同步策略。无 asker → fail-closed 取消。
                            resolve_permission(&self.policy, self.asker.as_ref(), &req).await
                        };
                        let reply = build_response(
                            id,
                            serde_json::to_value(resp)
                                .map_err(|e| format!("permission 响应序列化失败: {e}"))?,
                        );
                        self.write_reply(&reply).await?;
                    }
                    Err(e) => {
                        eprintln!("[yeli][acp] request_permission 解析失败: {e}");
                        self.write_reply(&build_error_response(
                            id,
                            types::ERR_INVALID_PARAMS,
                            "request_permission 参数无效",
                        ))
                        .await?;
                    }
                }
            }
            "fs/read_text_file" => {
                match serde_json::from_value::<ReadTextFileRequest>(params.clone()) {
                    Ok(req) => {
                        let outcome: Result<String, String> = async {
                            // 相对路径解析到工作区根下，与 check_write_path 的语义保持一致
                            let resolved = resolve_workspace_path(&self.policy, &req.path);
                            let resolved_str = resolved.to_string_lossy().to_string();
                            self.policy.check_read_path(&resolved_str)?;
                            read_text_file_impl(&resolved_str, req.line, req.limit).await
                        }
                        .await;
                        match outcome {
                            Ok(content) => {
                                let reply = build_response(
                                    id,
                                    serde_json::to_value(ReadTextFileResponse { content })
                                        .map_err(|e| format!("read 响应序列化失败: {e}"))?,
                                );
                                self.write_reply(&reply).await?;
                            }
                            Err(e) => {
                                eprintln!("[yeli][acp] fs/read_text_file 拒绝: {e}");
                                self.write_reply(&build_error_response(
                                    id,
                                    types::ERR_INTERNAL,
                                    &e,
                                ))
                                .await?;
                            }
                        }
                    }
                    Err(e) => {
                        eprintln!("[yeli][acp] fs/read_text_file 解析失败: {e}");
                        self.write_reply(&build_error_response(
                            id,
                            types::ERR_INVALID_PARAMS,
                            "fs/read_text_file 参数无效",
                        ))
                        .await?;
                    }
                }
            }
            "fs/write_text_file" => {
                match serde_json::from_value::<WriteTextFileRequest>(params.clone()) {
                    Ok(req) => {
                        let outcome: Result<(), String> = async {
                            // 相对路径解析到工作区根下，实际写盘路径与校验路径一致
                            let resolved = resolve_workspace_path(&self.policy, &req.path);
                            let resolved_str = resolved.to_string_lossy().to_string();
                            self.policy.check_write_path(&resolved_str)?;
                            let p = Path::new(&resolved_str);
                            if let Some(parent) = p.parent() {
                                tokio::fs::create_dir_all(parent).await.map_err(|e| {
                                    format!("创建父目录失败 {}: {e}", parent.display())
                                })?;
                            }
                            tokio::fs::write(p, req.content.as_bytes())
                                .await
                                .map_err(|e| format!("写入文件失败 {}: {e}", resolved_str))?;
                            Ok(())
                        }
                        .await;
                        match outcome {
                            Ok(()) => {
                                // 成功响应是 null
                                self.write_reply(&build_response(id, serde_json::Value::Null))
                                    .await?;
                            }
                            Err(e) => {
                                eprintln!("[yeli][acp] fs/write_text_file 拒绝: {e}");
                                self.write_reply(&build_error_response(
                                    id,
                                    types::ERR_INTERNAL,
                                    &e,
                                ))
                                .await?;
                            }
                        }
                    }
                    Err(e) => {
                        eprintln!("[yeli][acp] fs/write_text_file 解析失败: {e}");
                        self.write_reply(&build_error_response(
                            id,
                            types::ERR_INVALID_PARAMS,
                            "fs/write_text_file 参数无效",
                        ))
                        .await?;
                    }
                }
            }
            _ => {
                // 未知方法 → method not found
                self.write_reply(&build_error_response(
                    id,
                    types::ERR_METHOD_NOT_FOUND,
                    &format!("method not found: {method}"),
                ))
                .await?;
            }
        }
        Ok(())
    }

    /// 处理 agent 通知。session/update 解析失败仅记日志；event_sink 回调失败不中断事件循环。
    async fn handle_agent_notification(
        &self,
        method: &str,
        params: &serde_json::Value,
        event_sink: &mut dyn FnMut(SessionUpdate) -> Result<(), String>,
    ) -> Result<(), String> {
        match method {
            "session/update" => {
                match serde_json::from_value::<SessionNotification>(params.clone()) {
                    Ok(notif) => {
                        if let Err(e) = event_sink(notif.update) {
                            eprintln!("[yeli][acp] event_sink 回调失败（忽略，继续事件循环）: {e}");
                        }
                    }
                    Err(e) => {
                        eprintln!("[yeli][acp] session/update 解析失败（忽略该通知）: {e}");
                    }
                }
            }
            "$/cancel_request" => {
                // A2 / R2.4.4: AcpClient 无 AppHandle，params 是 agent 发来的 wire JSON，先脱敏再写 stderr。
                eprintln!(
                    "{}",
                    crate::sanitize_log_message(&format!(
                        "[yeli][acp] 收到 $/cancel_request（协议级取消）: {params}"
                    ))
                );
            }
            _ => {
                eprintln!("[yeli][acp] 忽略未知通知方法: {method}");
            }
        }
        Ok(())
    }

    async fn write_reply(&self, msg: &serde_json::Value) -> Result<(), String> {
        self.transport
            .write_message(msg)
            .await
            .map_err(|e| format!("发送回复失败: {e}"))
    }
}

/// spawn ACP agent 进程：直接启动；Windows 下失败则尝试 `{agent_cmd}.cmd` shim。
/// Windows：加 CREATE_NO_WINDOW —— release 构建（windows_subsystem="windows"）下 spawn
/// 控制台程序（npx/.cmd shim → cmd.exe）不闪黑框。
fn spawn_agent(agent_cmd: &str, agent_args: &[&str], cwd: &Path) -> Result<Child, String> {
    let build = |cmd: &str| {
        let mut c = tokio::process::Command::new(cmd);
        c.args(agent_args);
        c.current_dir(cwd);
        #[cfg(windows)]
        {
            // 0x08000000 = CREATE_NO_WINDOW；stdio 全管道化，控制台对本就无意义
            //（tokio::process::Command 在 Windows 上有固有 creation_flags 方法）
            c.creation_flags(0x0800_0000);
        }
        // L4-2: kill_on_drop —— 即使 AcpClient/AcpTransport 未走显式 shutdown 就被整体
        // drop（如异常退出未过 ordered_shutdown），Child drop 也会终止子进程，杜绝孤儿进程
        //（最后防线，正常清理仍以 monitor/cleanup/shutdown 的显式 shutdown 为主）。
        c.kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        c
    };

    match build(agent_cmd).spawn() {
        Ok(child) => Ok(child),
        Err(e1) => {
            if cfg!(windows) {
                let cmd_shim = format!("{agent_cmd}.cmd");
                match build(&cmd_shim).spawn() {
                    Ok(child) => Ok(child),
                    Err(e2) => Err(format!(
                        "未找到 ACP agent `{agent_cmd}`，请确认已安装并加入 PATH \
                         （直接启动失败: {e1}；尝试 `{cmd_shim}` 也失败: {e2}）"
                    )),
                }
            } else {
                Err(format!(
                    "未找到 ACP agent `{agent_cmd}`，请确认已安装并加入 PATH（{e1}）"
                ))
            }
        }
    }
}

/// 相对路径解析：绝对路径原样返回，相对路径拼到工作区根下。
fn resolve_workspace_path(policy: &PermissionPolicy, path: &str) -> std::path::PathBuf {
    let p = Path::new(path);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        policy.workspace_root.join(p)
    }
}

/// 读文本文件实现：支持可选的 line（1-based）/ limit。
async fn read_text_file_impl(
    path: &str,
    line: Option<u32>,
    limit: Option<u32>,
) -> Result<String, String> {
    let content = tokio::fs::read_to_string(path)
        .await
        .map_err(|e| format!("读取文件失败 {path}: {e}"))?;
    if line.is_none() && limit.is_none() {
        return Ok(content);
    }
    let lines: Vec<&str> = content.lines().collect();
    let start = (line.unwrap_or(1).saturating_sub(1) as usize).min(lines.len());
    let end = match limit {
        Some(limit) => (start + limit as usize).min(lines.len()),
        None => lines.len(),
    };
    Ok(lines[start..end].join("\n"))
}

fn map_frame_error(e: FrameError) -> String {
    match e {
        FrameError::Eof => "agent 进程提前退出（stdout EOF）".to_string(),
        other => format!("读取 ACP 消息失败: {other}"),
    }
}

// ─── 单元测试：事件循环路由（用 AcpTransport::from_duplex 假管道，不依赖真实 opencode）────────
//
// 两条独立 duplex 的方向（与 frame.rs 的 new 一致）：
//   (c2a_w, c2a_r) —— client→agent：client 写 c2a_w（transport.stdin），测试从 c2a_r 读 client 的请求/回复
//   (a2c_w, a2c_r) —— agent→client：测试写 a2c_w，client 从 a2c_r 读（transport.stdout）
// 测试持有 agent_reader = c2a_r、agent_writer = a2c_w。
// 驱动方式：client 的 request_raw/send_prompt future 与测试脚本用 tokio::join! 并发跑，
// 不要求 future Send（AcpClient 含子进程句柄等），current-thread runtime 下即可工作。

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;

    use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};

    use crate::orchestrator::acp::permissions::ApprovalMode;
    use crate::orchestrator::acp::types::StopReason;

    use super::*;

    /// 构造可回环假管道：测试持有 agent 侧读（client→agent 的回复）与写（agent→client 的消息）。
    fn client_with(policy: PermissionPolicy) -> (AcpClient, DuplexStream, DuplexStream) {
        let (c2a_w, c2a_r) = tokio::io::duplex(8192); // client→agent
        let (a2c_w, a2c_r) = tokio::io::duplex(8192); // agent→client
        let transport = AcpTransport::from_duplex(c2a_w, a2c_r);
        let client = AcpClient {
            transport,
            session_id: "s1".to_string(),
            request_counter: AtomicI64::new(1),
            policy,
            asker: None, // 测试默认无 asker：AskUser 模式下即 fail-closed
        };
        (client, c2a_r, a2c_w)
    }

    fn auto_approve_policy() -> PermissionPolicy {
        PermissionPolicy {
            forbidden_paths: vec![],
            workspace_root: PathBuf::from("."),
            mode: ApprovalMode::AutoApprove,
        }
    }

    /// 从 duplex 读一行（到 \n 为止，不含换行符）。
    async fn read_line(reader: &mut DuplexStream) -> String {
        let mut line = Vec::new();
        let mut byte = [0u8; 1];
        loop {
            let n = reader.read(&mut byte).await.expect("读 duplex 失败");
            if n == 0 {
                break;
            }
            if byte[0] == b'\n' {
                break;
            }
            line.push(byte[0]);
        }
        String::from_utf8(line).expect("读到的行不是合法 UTF-8")
    }

    /// 向 duplex 写一行（JSON 序列化 + \n）。
    async fn write_line(writer: &mut DuplexStream, msg: &serde_json::Value) {
        let mut line = serde_json::to_string(msg)
            .expect("消息序列化失败")
            .into_bytes();
        line.push(b'\n');
        writer.write_all(&line).await.expect("写 duplex 失败");
    }

    /// 并行驱动 client future 与测试脚本，5s 超时防挂死。返回 client 侧结果。
    async fn drive<F, G, T>(client_fut: F, script: G) -> Result<T, String>
    where
        F: std::future::Future<Output = Result<T, String>>,
        G: std::future::Future<Output = ()>,
    {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(client_fut, script)
        })
        .await
        .expect("ACP 事件循环路由测试超时（脚本/客户端未按预期推进）")
        .0
    }

    #[tokio::test]
    async fn reject_all_initialize_disables_file_and_terminal_capabilities() {
        let mut policy = auto_approve_policy();
        policy.mode = ApprovalMode::RejectAll;
        let (client, mut reader, mut writer) = client_with(policy);
        drive(client.initialize(), async {
            let req: serde_json::Value =
                serde_json::from_str(&read_line(&mut reader).await).unwrap();
            let caps = &req["params"]["clientCapabilities"];
            assert_eq!(caps["fs"]["readTextFile"], false);
            assert_eq!(caps["fs"]["writeTextFile"], false);
            assert!(
                caps.get("terminal").is_none(),
                "false terminal capability is omitted on wire"
            );
            write_line(
                &mut writer,
                &serde_json::json!({
                    "jsonrpc":"2.0", "id":req["id"],
                    "result":{"protocolVersion":1,"agentCapabilities":{}}
                }),
            )
            .await;
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn reject_all_agent_requests_cannot_open_tools_or_files() {
        let tmp = tempfile::tempdir().unwrap();
        let policy = PermissionPolicy {
            forbidden_paths: vec![],
            workspace_root: tmp.path().into(),
            mode: ApprovalMode::RejectAll,
        };
        let (client, mut reader, _writer) = client_with(policy);
        for options in [
            serde_json::json!([
                {"optionId":"yes","name":"Allow","kind":"allow_always"},
                {"optionId":"no","name":"Reject","kind":"reject_once"}
            ]),
            serde_json::json!([{ "optionId":"yes","name":"Allow","kind":"allow_once" }]),
        ] {
            let has_reject = options.as_array().unwrap().len() == 2;
            client.handle_agent_request(&RequestId::Number(7), "session/request_permission",
                &serde_json::json!({"sessionId":"s1","toolCall":{"toolCallId":"tool"},"options":options}), false).await.unwrap();
            let reply: serde_json::Value =
                serde_json::from_str(&read_line(&mut reader).await).unwrap();
            if has_reject {
                assert_eq!(reply["result"]["outcome"]["optionId"], "no");
            } else {
                assert_eq!(reply["result"]["outcome"]["outcome"], "cancelled");
            }
        }
        for method in [
            "fs/write_text_file",
            "fs/read_text_file",
            "terminal/create",
            "terminal/output",
            "terminal/wait_for_exit",
            "terminal/kill",
            "terminal/release",
        ] {
            client.handle_agent_request(&RequestId::Number(8), method,
                &serde_json::json!({"sessionId":"s1","path":"must-not-exist.txt","content":"blocked"}), false).await.unwrap();
            let reply: serde_json::Value =
                serde_json::from_str(&read_line(&mut reader).await).unwrap();
            assert!(
                reply.get("error").is_some(),
                "method {method} must be denied"
            );
            assert!(reply.get("result").is_none());
        }
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn silent_initialize_is_cancelled() {
        let (client, mut reader, _writer) = client_with(auto_approve_policy());
        let cancel = AcpCancellation::default();
        let (result, _) = tokio::time::timeout(std::time::Duration::from_millis(300), async {
            tokio::join!(client.initialize_cancellable(&cancel), async {
                let request = read_line(&mut reader).await;
                assert!(request.contains("initialize"));
                cancel.cancel();
            })
        })
        .await
        .expect("silent initialize should wake immediately");
        assert!(result.unwrap_err().contains("取消"));
    }

    #[tokio::test]
    async fn silent_session_new_is_cancelled() {
        let (client, mut reader, mut writer) = client_with(auto_approve_policy());
        let cancel = AcpCancellation::default();
        let (result, _) = tokio::time::timeout(std::time::Duration::from_millis(300), async {
            tokio::join!(client.handshake(Path::new("."), &cancel), async {
                read_line(&mut reader).await;
                write_line(&mut writer, &serde_json::json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{}}})).await;
                assert!(read_line(&mut reader).await.contains("session/new"));
                cancel.cancel();
            })
        }).await.expect("silent session/new should wake immediately");
        assert!(result.unwrap_err().contains("取消"));
    }

    #[tokio::test]
    async fn cancelled_before_launch_never_spawns() {
        let cancel = AcpCancellation::default();
        cancel.cancel();
        let result = AcpClient::launch_cancellable(
            "does-not-exist",
            &[],
            Path::new("."),
            auto_approve_policy(),
            None,
            &cancel,
        )
        .await;
        assert!(result.err().unwrap().contains("取消"));
    }

    #[tokio::test]
    async fn silent_prompt_cancellation_has_bounded_grace() {
        let (client, mut reader, _writer) = client_with(auto_approve_policy());
        let cancel = Arc::new(AcpCancellation::default());
        let (result, _) = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            tokio::join!(
                client.send_prompt("hi".into(), None, |_| Ok(()), cancel.clone()),
                async {
                    read_line(&mut reader).await;
                    cancel.cancel();
                    assert!(read_line(&mut reader).await.contains("session/cancel"));
                }
            )
        })
        .await
        .expect("silent agent must not wait for execution timeout");
        assert_eq!(result.unwrap().stopReason, StopReason::Cancelled);
    }

    #[tokio::test]
    async fn cancellation_preserves_half_frame_and_wins_ready_completion() {
        let (client, mut reader, mut writer) = client_with(auto_approve_policy());
        let cancel = Arc::new(AcpCancellation::default());
        let result = drive(
            client.send_prompt("hi".into(), None, |_| Ok(()), cancel.clone()),
            async {
                read_line(&mut reader).await;
                writer
                    .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,")
                    .await
                    .unwrap();
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                cancel.cancel();
                assert!(read_line(&mut reader).await.contains("session/cancel"));
                writer
                    .write_all(b"\"result\":{\"stopReason\":\"end_turn\"}}\n")
                    .await
                    .unwrap();
            },
        )
        .await
        .unwrap();
        assert_eq!(result.stopReason, StopReason::Cancelled);
    }

    /// 1) request_permission 自动批准：agent 发权限请求 → client 回 selected(once)，prompt 正常结束。
    #[tokio::test]
    async fn request_permission_auto_approve() {
        let (client, mut agent_reader, mut agent_writer) = client_with(auto_approve_policy());

        let mut sink = |_update: SessionUpdate| -> Result<(), String> { Ok(()) };
        let params = serde_json::json!({
            "sessionId": "s1",
            "prompt": [{"type": "text", "text": "你好"}],
        });

        let client_fut = client.request_raw("session/prompt", params, &mut sink, None);

        let result = drive(
            client_fut,
            async {
                // 读 client 发出的 session/prompt 请求，拿请求 id
                let line = read_line(&mut agent_reader).await;
                let req: serde_json::Value =
                    serde_json::from_str(&line).expect("解析 client 请求失败");
                assert_eq!(req["method"], "session/prompt");
                let prompt_id = req["id"].as_i64().expect("prompt 请求缺少数字 id");

                // agent 发 session/request_permission（id=7）
                write_line(
                    &mut agent_writer,
                    &serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": 7,
                        "method": "session/request_permission",
                        "params": {
                            "sessionId": "s1",
                            "toolCall": {"toolCallId": "tc1", "title": "写文件", "status": "pending"},
                            "options": [{"optionId": "once", "name": "Allow once", "kind": "allow_once"}]
                        }
                    }),
                )
                .await;

                // 读 client 的自动批准回复
                let reply_line = read_line(&mut agent_reader).await;
                let reply: serde_json::Value =
                    serde_json::from_str(&reply_line).expect("解析 client 回复失败");
                assert_eq!(reply["id"], 7);
                assert_eq!(reply["result"]["outcome"]["outcome"], "selected");
                assert_eq!(reply["result"]["outcome"]["optionId"], "once");

                // 回 prompt 响应，让 request_raw 返回
                write_line(
                    &mut agent_writer,
                    &serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": prompt_id,
                        "result": {"stopReason": "end_turn"}
                    }),
                )
                .await;
            },
        )
        .await;

        let result = result.expect("request_raw 应成功返回");
        assert_eq!(result["stopReason"], "end_turn");
    }

    /// 2) 未知 agent 方法 → client 回 -32601 method not found，事件循环不中断。
    #[tokio::test]
    async fn unknown_agent_method_returns_method_not_found() {
        let (client, mut agent_reader, mut agent_writer) = client_with(auto_approve_policy());

        let mut sink = |_update: SessionUpdate| -> Result<(), String> { Ok(()) };
        let params =
            serde_json::json!({"sessionId": "s1", "prompt": [{"type": "text", "text": "hi"}]});

        let client_fut = client.request_raw("session/prompt", params, &mut sink, None);

        let result = drive(
            client_fut,
            async {
                let line = read_line(&mut agent_reader).await;
                let req: serde_json::Value =
                    serde_json::from_str(&line).expect("解析 client 请求失败");
                let prompt_id = req["id"].as_i64().expect("prompt 请求缺少数字 id");

                // agent 发未知方法请求
                write_line(
                    &mut agent_writer,
                    &serde_json::json!({"jsonrpc": "2.0", "id": 8, "method": "foo/bar", "params": {}}),
                )
                .await;

                // client 回 -32601
                let reply_line = read_line(&mut agent_reader).await;
                let reply: serde_json::Value =
                    serde_json::from_str(&reply_line).expect("解析 client 回复失败");
                assert_eq!(reply["id"], 8);
                assert_eq!(reply["error"]["code"], -32601);
                let msg = reply["error"]["message"]
                    .as_str()
                    .expect("error.message 应为字符串");
                assert!(
                    msg.contains("method not found"),
                    "错误消息应包含 method not found，实际: {msg}"
                );

                // 回正确响应结束
                write_line(
                    &mut agent_writer,
                    &serde_json::json!({"jsonrpc": "2.0", "id": prompt_id, "result": {"stopReason": "end_turn"}}),
                )
                .await;
            },
        )
        .await;

        result.expect("request_raw 应成功返回");
    }

    /// 3) session/update 通知 → event_sink 收到 AgentMessageChunk（text=="hi"），事件循环不中断。
    #[tokio::test]
    async fn session_update_notification_routes_to_event_sink() {
        let (client, mut agent_reader, mut agent_writer) = client_with(auto_approve_policy());

        let update_count = Arc::new(AtomicUsize::new(0));
        let text = Arc::new(std::sync::Mutex::new(String::new()));
        let count_sink = update_count.clone();
        let text_sink = text.clone();
        let mut sink = move |update: SessionUpdate| {
            count_sink.fetch_add(1, Ordering::Relaxed);
            if let SessionUpdate::AgentMessageChunk(chunk) = &update {
                if let ContentBlock::Text(t) = &chunk.content {
                    text_sink.lock().expect("test lock").push_str(&t.text);
                }
            }
            Ok(())
        };

        let params =
            serde_json::json!({"sessionId": "s1", "prompt": [{"type": "text", "text": "hi"}]});
        let client_fut = client.request_raw("session/prompt", params, &mut sink, None);

        let result = drive(
            client_fut,
            async {
                let line = read_line(&mut agent_reader).await;
                let req: serde_json::Value =
                    serde_json::from_str(&line).expect("解析 client 请求失败");
                let prompt_id = req["id"].as_i64().expect("prompt 请求缺少数字 id");

                // agent 发 session/update 通知（agent_message_chunk）
                write_line(
                    &mut agent_writer,
                    &serde_json::json!({
                        "jsonrpc": "2.0",
                        "method": "session/update",
                        "params": {
                            "sessionId": "s1",
                            "update": {
                                "sessionUpdate": "agent_message_chunk",
                                "content": {"type": "text", "text": "hi"}
                            }
                        }
                    }),
                )
                .await;

                // 回 prompt 响应结束
                write_line(
                    &mut agent_writer,
                    &serde_json::json!({"jsonrpc": "2.0", "id": prompt_id, "result": {"stopReason": "end_turn"}}),
                )
                .await;
            },
        )
        .await;

        result.expect("request_raw 应成功返回");
        assert_eq!(
            update_count.load(Ordering::Relaxed),
            1,
            "event_sink 应被调用 1 次"
        );
        assert_eq!(*text.lock().expect("test lock"), "hi");
    }

    /// 静默执行中取消直接唤醒 request_raw，发送 session/cancel 并接收 cancelled。
    #[tokio::test]
    async fn cancel_flag_sends_session_cancel() {
        let (client, mut agent_reader, mut agent_writer) = client_with(auto_approve_policy());

        let cancel = Arc::new(AcpCancellation::default());
        let cancel_in_script = cancel.clone();

        let sink = |_update: SessionUpdate| -> Result<(), String> { Ok(()) };
        let client_fut = client.send_prompt("hi".to_string(), None, sink, cancel);

        let result = drive(
            client_fut,
            async {
                // 第一条：client 的 session/prompt 请求
                let line = read_line(&mut agent_reader).await;
                let req: serde_json::Value =
                    serde_json::from_str(&line).expect("解析 client 请求失败");
                assert_eq!(req["method"], "session/prompt");
                let prompt_id = req["id"].as_i64().expect("prompt 请求缺少数字 id");

                // 静默执行中取消，不额外写消息唤醒客户端。
                cancel_in_script.cancel();
                // 第二条：client 因 cancel_flag 置位而发出的 session/cancel 通知
                let cancel_line = read_line(&mut agent_reader).await;
                let cancel_msg: serde_json::Value =
                    serde_json::from_str(&cancel_line).expect("解析 session/cancel 失败");
                assert_eq!(cancel_msg["method"], "session/cancel");
                assert!(cancel_msg.get("id").is_none(), "通知不应带 id");
                assert_eq!(cancel_msg["params"]["sessionId"], "s1");

                // 回 cancelled 响应
                write_line(
                    &mut agent_writer,
                    &serde_json::json!({"jsonrpc": "2.0", "id": prompt_id, "result": {"stopReason": "cancelled"}}),
                )
                .await;
            },
        )
        .await;

        let resp = result.expect("send_prompt 应成功返回");
        assert_eq!(resp.stopReason, StopReason::Cancelled);
    }

    /// 5) 滞后响应（id 不匹配）被忽略：先回错 id，再回正确 id，request_raw 返回正确 id 的结果。
    #[tokio::test]
    async fn stale_response_ignored() {
        let (client, mut agent_reader, mut agent_writer) = client_with(auto_approve_policy());

        let mut sink = |_update: SessionUpdate| -> Result<(), String> { Ok(()) };
        let params =
            serde_json::json!({"sessionId": "s1", "prompt": [{"type": "text", "text": "hi"}]});

        let client_fut = client.request_raw("session/prompt", params, &mut sink, None);

        let result = drive(
            client_fut,
            async {
                let line = read_line(&mut agent_reader).await;
                let req: serde_json::Value =
                    serde_json::from_str(&line).expect("解析 client 请求失败");
                let prompt_id = req["id"].as_i64().expect("prompt 请求缺少数字 id");

                // 先回一个 id 不匹配的响应（client 应忽略并继续等）
                write_line(
                    &mut agent_writer,
                    &serde_json::json!({"jsonrpc": "2.0", "id": 999, "result": {"stopReason": "max_tokens"}}),
                )
                .await;

                // 再回正确 id 的响应
                write_line(
                    &mut agent_writer,
                    &serde_json::json!({"jsonrpc": "2.0", "id": prompt_id, "result": {"stopReason": "end_turn"}}),
                )
                .await;
            },
        )
        .await;

        let result = result.expect("request_raw 应成功返回");
        // 若滞后响应被误当作匹配，此处会是 max_tokens
        assert_eq!(result["stopReason"], "end_turn");
    }

    /// 6a) read_text_file_impl 纯函数：line/limit 切片与全文读取。
    #[tokio::test]
    async fn read_text_file_impl_line_limit_slicing() {
        let tmp = tempfile::tempdir().expect("创建临时目录失败");
        let path = tmp.path().join("sample.txt");
        std::fs::write(&path, "line1\nline2\nline3\nline4\n").expect("写入临时文件失败");
        let path_str = path.to_string_lossy().to_string();

        // 无 line/limit → 返回原始全文（含尾部换行）
        let full = read_text_file_impl(&path_str, None, None)
            .await
            .expect("读取失败");
        assert_eq!(full, "line1\nline2\nline3\nline4\n");

        // line=2, limit=2 → 第 2、3 行
        let sliced = read_text_file_impl(&path_str, Some(2), Some(2))
            .await
            .expect("读取失败");
        assert_eq!(sliced, "line2\nline3");

        // line=3, limit=1 → 第 3 行
        let one = read_text_file_impl(&path_str, Some(3), Some(1))
            .await
            .expect("读取失败");
        assert_eq!(one, "line3");

        // line=1, limit=2 → 前两行
        let head = read_text_file_impl(&path_str, Some(1), Some(2))
            .await
            .expect("读取失败");
        assert_eq!(head, "line1\nline2");
    }

    /// 6c) $/cancel_request 通知被记录日志但事件循环不中断（覆盖 handle_agent_notification
    ///     的 $/cancel_request 分支——该分支在脱敏后写 stderr），随后正常收到 prompt 响应。
    #[tokio::test]
    async fn cancel_request_notification_handled_and_loop_continues() {
        let (client, mut agent_reader, mut agent_writer) = client_with(auto_approve_policy());

        let mut sink = |_update: SessionUpdate| -> Result<(), String> { Ok(()) };
        let params =
            serde_json::json!({"sessionId": "s1", "prompt": [{"type": "text", "text": "hi"}]});

        let client_fut = client.request_raw("session/prompt", params, &mut sink, None);

        let result = drive(
            client_fut,
            async {
                let line = read_line(&mut agent_reader).await;
                let req: serde_json::Value =
                    serde_json::from_str(&line).expect("解析 client 请求失败");
                let prompt_id = req["id"].as_i64().expect("prompt 请求缺少数字 id");

                // agent 发 $/cancel_request 通知（无 id）
                write_line(
                    &mut agent_writer,
                    &serde_json::json!({
                        "jsonrpc": "2.0",
                        "method": "$/cancel_request",
                        "params": {"requestId": prompt_id}
                    }),
                )
                .await;

                // 再回 prompt 响应：通知不应中断事件循环
                write_line(
                    &mut agent_writer,
                    &serde_json::json!({"jsonrpc": "2.0", "id": prompt_id, "result": {"stopReason": "end_turn"}}),
                )
                .await;
            },
        )
        .await;

        let result = result.expect("request_raw 应成功返回");
        assert_eq!(result["stopReason"], "end_turn");
    }

    /// 6b) resolve_workspace_path：绝对路径原样返回，相对路径拼到工作区根下。
    #[test]
    fn resolve_workspace_path_relative_and_absolute() {
        let tmp = tempfile::tempdir().expect("创建临时目录失败");
        let ws = tmp.path().to_path_buf();
        let policy = PermissionPolicy {
            forbidden_paths: vec![],
            workspace_root: ws.clone(),
            mode: ApprovalMode::AutoApprove,
        };

        // 绝对路径原样返回
        let abs = std::env::temp_dir().join("abs.txt");
        let resolved = resolve_workspace_path(&policy, abs.to_str().expect("路径应为 UTF-8"));
        assert_eq!(resolved, abs);

        // 相对路径拼到工作区根下
        let rel = resolve_workspace_path(&policy, "src/main.rs");
        assert_eq!(rel, ws.join("src/main.rs"));
    }
}
