//! L1 系统层 — 应用命令最小权限 ACL
//! 职责: FrontendCmd 变体级窗口授权（每窗口最小授权，R4.4.1）
//! 规则: R4.4.1（每窗口最小授权）、R2.2.3（错误消息不含内部细节）
//!
//! 背景：Tauri v2 原生 capability 只能整体放行/拒绝 `rpc_handler`，无法区分
//! FrontendCmd 的 35+ 变体。因此变体级门禁必须在 Rust 侧做 —— 本模块是唯一
//! 权威矩阵。入口 `rpc_handler` 注入 window 参数（前端 wire 契约不变，仍只传
//! `{ cmd }`），调用 `window_allows_app_cmd` 决定放行/拒绝。

use crate::error::ErrorPayload;
use crate::rpc::FrontendCmd;

/// 拒绝 payload（仿 rpc.rs::config_unavailable 直接构造，code="FORBIDDEN"）。
///
/// 注意：不走 AppError::to_payload —— 该路径会剥内部文案，且 FORBIDDEN 无对应
/// AppError 变体；直接构造可精确控制 code/message。message 为通用文案，
/// 不含密钥/路径/堆栈/内部细节（R2.2.3 / R2.4）。
pub fn forbidden() -> ErrorPayload {
    ErrorPayload {
        code: "FORBIDDEN".into(),
        message: "当前窗口无权调用该命令".into(),
        retryable: false,
        // `detail: None`：**这里没有可记的上下文**。被拒的是哪个窗口、调的是哪条命令，只有调用点
        // `rpc_handler`（它手上有 `window.label()` 与 `cmd`）知道 ⇒ 拒绝留痕发生在那一处，不在这儿。
        detail: None,
    }
}

/// 拒绝 payload + 一行留痕，给**直接注册的 `#[tauri::command]`** 用：它们不经过 `rpc_handler`，
/// 那条边界上的 `ipc_error_log::log_denied` 不会被调用 ⇒ 拒绝此前一声不响（"门禁到底有没有生效"
/// 事后无从查证）。窗口 label 与命令名只有调用点知道，所以由调用点传进来；`rpc_handler` 那条路
/// 继续用它自己的 `log_denied`（它手上是 `&FrontendCmd`，能一次拿到命令名）⇒ 两边不重复记。
pub fn forbidden_from(window_label: &str, command: &str) -> ErrorPayload {
    tracing::warn!(target: "AclDenied", "窗口 {window_label} 无权调用 {command}");
    forbidden()
}

/// 某 FrontendCmd 被允许的窗口 label 列表；死代码命令返回 `&[]`（fail-closed）。
///
/// 注意 SetClickThrough：Rust 处理器效果覆盖 hub+deskpet 两窗口（rpc.rs:1340-1341），
/// 但调用源只有 deskpet，ACL 只放行 deskpet（防止非 deskpet 窗口注入点击穿透）。
fn allowed_windows(cmd: &FrontendCmd) -> &'static [&'static str] {
    match cmd {
        // hub + chat-room + deskpet —— 对话/委托/编排主路径（写类）
        FrontendCmd::StartChatStream { .. }
        | FrontendCmd::CancelChatStream { .. }
        | FrontendCmd::SubmitDelegationResult { .. }
        | FrontendCmd::OrchestratorSpawn { .. }
        | FrontendCmd::TryAcquireWriter { .. }
        | FrontendCmd::SetPending { .. }
        | FrontendCmd::ReleaseWriter { .. }
        | FrontendCmd::ExecuteMcpTool { .. }
        | FrontendCmd::GetAllMcpTools { .. }
        // BroadcastEmotion（2026-09-20）：情绪广播源 = 播 TTS 的窗口或录音的窗口
        //（hub / chat-room / deskpet 三者都可能），落地对象仍是全局事件
        | FrontendCmd::BroadcastEmotion { .. }
        | FrontendCmd::TtsSynthesize { .. } => &["hub", "chat-room", "deskpet"],

        // OrchestratorListActive：agent-space 委托执行卡只读拉取活跃子代理
        //（2026-08-14 打通 todo ↔ 委托栏：LLM task_create 与前端 delegateTask 同源 ProcessManager）
        FrontendCmd::OrchestratorListActive => &["hub", "chat-room", "deskpet", "agent-space"],

        // SubmitToolConfirmation：确认弹窗 UI（2026-08-11 复活）——hub/chat-room/deskpet 均可批准
        FrontendCmd::SubmitToolConfirmation { .. } => &["hub", "chat-room", "deskpet"],
        // GrantToolApproval：前端「会话始终允许」写入 SessionGrants——确认弹窗挂 hub/chat-room
        FrontendCmd::GrantToolApproval { .. } => &["hub", "chat-room", "deskpet"],
        // 剩余死代码命令：无真实调用方（仅 TS 接口定义残留），全拒（fail-closed）
        FrontendCmd::OrchestratorCleanupFinished
        | FrontendCmd::ActiveWriterCount
        | FrontendCmd::RunSimpleCommand { .. }
        | FrontendCmd::FileExists { .. } => &[],

        // ConfigGet：下面列出的每个业务窗口（main.ts 每窗口 bootstrap 读 theme）；未列出的 label 一律拒绝
        FrontendCmd::ConfigGet { .. } => &[
            "hub",
            "settings",
            "chat-room",
            "console-room",
            "deskpet",
            "agent-space",
            "anima-starmap",
        ],

        // 只读配置批量查询
        FrontendCmd::ConfigGetBatch { .. }
        | FrontendCmd::ConfigGetProviders
        | FrontendCmd::ConfigGetTtsList => &["hub", "chat-room", "deskpet", "settings"],

        // 写配置（agent-space 面板需写 provider 等配置）
        FrontendCmd::ConfigSet { .. } => &["hub", "chat-room", "deskpet", "settings", "agent-space"],

        // 仅 settings —— 敏感写入/连接测试/模型列表拉取/TTS 管理/数据清除/语音状态
        // 媒体生成的**配置面**只开 settings：`MediaTestImage` 会**真实扣费**，
        // 多开一个窗口就多一个可被别处触发的付费面。
        FrontendCmd::MediaGetConfig
        | FrontendCmd::MediaSetConfig { .. }
        | FrontendCmd::MediaSetApiKey { .. }
        | FrontendCmd::MediaTestImage { .. }
        | FrontendCmd::ConfigSetProviders { .. }
        | FrontendCmd::ConfigSetProviderApiKey { .. }
        | FrontendCmd::ProviderTestConnection { .. }
        | FrontendCmd::ProviderListModels { .. }
        | FrontendCmd::CopyToAppData { .. }
        | FrontendCmd::ClearHubBackground { .. }
        | FrontendCmd::DeleteModelFolder { .. }
        | FrontendCmd::TtsTestVoice { .. }
        | FrontendCmd::TtsHotSwitchModel { .. }
        | FrontendCmd::ClearAllData
        | FrontendCmd::VoiceGetStatus => &["settings"],

        // 媒体任务台账（2026-09-25）：只开 chat-room——任务卡只住在那个窗口
        // （App.vue 里 ChatView 绑 chatRoom）。刻意不开 settings/hub/deskpet：
        // 一条 `MediaCancelTask` 就是一次"替用户停掉一个已付费的任务"，
        // 多开一个窗口就多一个可被别处触发的取消面，而没有卡片可看的地方本来就不该有这能力。
        FrontendCmd::MediaListTasks | FrontendCmd::MediaCancelTask { .. } => &["chat-room"],

        // settings + hub —— IM 配置读取
        FrontendCmd::ImGetConfig => &["settings", "hub"],

        // 仅 hub —— IM 密钥/motion 别名等 hub 专属配置与结果回收
        FrontendCmd::ImGetChannelSecrets
        | FrontendCmd::MotionAliasSet { .. }
        | FrontendCmd::OrchestratorCollectResult { .. } => &["hub"],

        // hub + agent-space —— 委托取消（2026-08-22：Agent 空间委托卡「停止」按钮；
        // 与 hub 同一 ProcessManager.cancel 入口）
        FrontendCmd::OrchestratorCancel { .. } => &["hub", "agent-space"],

        // settings + agent-space + 三个对话窗口 —— 子代理列表（只读元数据）。
        // 对话窗口的 getDelegationTools 靠它过滤未安装 agent；拒绝会静默退化为全量注入。
        FrontendCmd::OrchestratorListAgents => {
            &["settings", "agent-space", "hub", "chat-room", "deskpet"]
        }

        FrontendCmd::OrchestratorGetRecord { .. } | FrontendCmd::OrchestratorListRecords { .. } => &["hub", "agent-space"],
        FrontendCmd::OrchestratorReadTranscript { .. } | FrontendCmd::OrchestratorOpenNative { .. } => &["hub", "agent-space"],

        // hub + settings —— 项目命令执行
        FrontendCmd::RunProjectCommand { .. } => &["hub", "settings"],

        // hub + deskpet —— 语音输入（STT）
        FrontendCmd::TranscribeAudio { .. } => &["hub", "deskpet"],

        // 仅 chat-room —— 附件复制（chat 会话文件）+ 图片统一入场/引用解析
        //（2026-08-22 附件链路：ChatView 发图 + MessageBubble 渲染历史标记）
        FrontendCmd::AttachmentsCopy { .. }
        | FrontendCmd::ImageAdmit { .. }
        | FrontendCmd::ImageRefPath { .. } => &["chat-room"],

        // 仅 deskpet —— 见 allowed_windows 顶部 SetClickThrough 注释
        FrontendCmd::SetClickThrough { .. } => &["deskpet"],

        // ── 插件系统（2026-08-18）──
        // 只读列表：settings（PluginManagerView 管理）+ agent-space（插件工具展示）
        FrontendCmd::PluginList => &["settings", "agent-space"],
        // 写操作（安装/审批/启停/卸载）：仅 settings（敏感写入，与 ClearAllData 同级）
        FrontendCmd::PluginInstallFromDir { .. }
        | FrontendCmd::PluginApprove { .. }
        | FrontendCmd::PluginSetEnabled { .. }
        | FrontendCmd::PluginUninstall { .. } => &["settings"],

        // ── PTY 终端（2026-08-18）──
        // agent-space（TerminalPanel 主入口）+ console-room（日志中心附带终端）
        FrontendCmd::PtySpawn { .. }
        | FrontendCmd::PtyWrite { .. }
        | FrontendCmd::PtyResize { .. }
        | FrontendCmd::PtyKill { .. }
        | FrontendCmd::PtyList
        | FrontendCmd::PtyReadFrom { .. } => &["agent-space", "console-room"],

        // ── 线程管理（2026-08-28 前端桥; UI 消费方待建——放行对象为规划宿主）──
        // 只读观测: chat-room（状态卡/分叉入口规划）+ console-room（线程列表观测规划）。
        // 其余窗口不放行（无调用方即无授权面，fail-closed）。
        FrontendCmd::ListThreads { .. } | FrontendCmd::ThreadStatusSnapshot { .. } => {
            &["chat-room", "console-room"]
        }
        // fork 写类（新建线程 + 会话映射登记）: 仅 chat-room（消息/会话分叉入口规划）。
        FrontendCmd::ForkSessionThread { .. } => &["chat-room"],
    }
}

/// 变体级 ACL：某窗口 label 是否被允许调用某 FrontendCmd。
/// 未知/未出现在任何列表的 label 一律拒绝（fail-closed，R4.4.1 每窗口最小授权）。
pub fn window_allows_app_cmd(window_label: &str, cmd: &FrontendCmd) -> bool {
    allowed_windows(cmd).contains(&window_label)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::HashMap;

    // ── 构造辅助：复杂 payload 用合理默认值（allowed_windows 只匹配变体判别式，payload 内容无关）──

    fn chat_request() -> crate::ai_chat::types::ChatRequest {
        crate::ai_chat::types::ChatRequest {
            session_id: "s1".into(),
            messages: vec![],
            system_prompt: String::new(),
            provider: crate::ai_chat::types::ProviderConfig {
                id: "p1".into(),
                name: "test".into(),
                provider: String::new(),
                base_url: "http://localhost".into(),
                model_name: "m".into(),
                api_key: String::new(),
                temperature: None,
                thinking_level: None,
                max_tokens: None,
            },
            tools: vec![],
            workspace_path: String::new(),
            temperature: None,
            round: 0,
            request_id: String::new(),
            turn_kind: crate::ai_chat::types::TurnKind::Normal,
            tools_curated: false,
            agent_mode: Default::default(),
            subject: String::new(),
        }
    }

    fn task_briefing() -> crate::orchestrator::worker::TaskBriefing {
        crate::orchestrator::worker::TaskBriefing {
            task_id: "T1".into(),
            session_id: "s1".into(),
            objective: "o".into(),
            context_excerpt: "c".into(),
            workspace_root: std::path::PathBuf::from("C:/x"),
            forbidden_paths: vec![],
            timeout_secs: 30,
            adapter_cmd: None,
        }
    }

    fn pending_payload() -> crate::rpc::PendingPayload {
        crate::rpc::PendingPayload {
            session_id: "s1".into(),
            messages: vec![],
            project_id: None,
        }
    }

    fn tts_test_config() -> crate::tts::TtsTestVoiceConfig {
        crate::tts::TtsTestVoiceConfig {
            api_url: "http://localhost".into(),
            engine_type: "gpt-sovits".into(),
            model: "m".into(),
            voice_id: "v".into(),
            text_lang: "zh".into(),
            prompt_text: String::new(),
            prompt_lang: "zh".into(),
            ref_audio_path: String::new(),
            text: "hi".into(),
        }
    }

    /// 全应用真实存在的窗口 label（对齐 capabilities/*.json 的 windows、
    /// `src/core/windowLabels.ts` 的 WINDOW_LABELS、`tauri.conf.json` 的 hub/splash，
    /// 以及 Rust 侧 `float_window.rs:25` 的 `FLOAT_WINDOW_LABEL = "float-overlay"`）。
    /// 少列一个 = 那个窗口的"拒绝方向"从未被穷举证明过（运行时仍 fail-closed，
    /// 因为 window_allows_app_cmd 用的是 contains）；多列一个 = label 合法性检查
    /// 会把**真实**窗口当拼写错误。三向一致性由锚 scripts/window-labels.test.mjs 判。
    const ALL_WINDOWS: [&str; 9] = [
        "hub",
        "settings",
        "chat-room",
        "console-room",
        "deskpet",
        "agent-space",
        "anima-starmap",
        // Agent 浮窗：由 show_float 工具（= LLM 可控）创建，最需要被证明"调不动别的窗口能调的东西"
        "float-overlay",
        // 启动窗：lib.rs from_config 建，splash.json 只给极小权限
        "splash",
    ];

    /// 权威矩阵表：FrontendCmd → 允许窗口（与上方 allowed_windows 逐项一致）。
    /// 测试据此断言矩阵内每对 (label, cmd) 均为 true。
    fn matrix() -> Vec<(FrontendCmd, &'static [&'static str])> {
        vec![
            (
                FrontendCmd::StartChatStream {
                    request: chat_request(),
                },
                &["hub", "chat-room", "deskpet"],
            ),
            (
                FrontendCmd::CancelChatStream {
                    task_id: "t".into(),
                },
                &["hub", "chat-room", "deskpet"],
            ),
            (
                FrontendCmd::SubmitDelegationResult {
                    task_id: "t".into(),
                    result: "r".into(),
                },
                &["hub", "chat-room", "deskpet"],
            ),
            // 情绪广播（2026-09-20）：与 TTS/录音同域，三窗口均可发起
            (
                FrontendCmd::BroadcastEmotion {
                    emotion: "happy".into(),
                },
                &["hub", "chat-room", "deskpet"],
            ),
            (
                FrontendCmd::SubmitToolConfirmation {
                    tool_call_id: "t".into(),
                    approved: true,
                    remember_command: false,
                    answers: None,
                },
                &["hub", "chat-room", "deskpet"],
            ),
            (
                FrontendCmd::GrantToolApproval {
                    session_id: "s".into(),
                    tool_name: "t".into(),
                },
                &["hub", "chat-room", "deskpet"],
            ),
            (
                FrontendCmd::ConfigGet {
                    key: "theme".into(),
                },
                &[
                    "hub",
                    "settings",
                    "chat-room",
                    "console-room",
                    "deskpet",
                    "agent-space",
                    "anima-starmap",
                ],
            ),
            (
                FrontendCmd::ConfigGetBatch {
                    keys: vec!["theme".into()],
                },
                &["hub", "chat-room", "deskpet", "settings"],
            ),
            (
                FrontendCmd::ConfigSet {
                    key: "theme.mode".into(),
                    value: json!("dark"),
                },
                &["hub", "chat-room", "deskpet", "settings", "agent-space"],
            ),
            (
                FrontendCmd::ConfigGetProviders,
                &["hub", "chat-room", "deskpet", "settings"],
            ),
            (
                FrontendCmd::ConfigSetProviders { providers: vec![] },
                &["settings"],
            ),
            (
                FrontendCmd::ConfigSetProviderApiKey {
                    provider_id: "p".into(),
                    api_key: "k".into(),
                },
                &["settings"],
            ),
            (
                FrontendCmd::ConfigGetTtsList,
                &["hub", "chat-room", "deskpet", "settings"],
            ),
            (FrontendCmd::MediaGetConfig, &["settings"]),
            (
                FrontendCmd::MediaSetConfig {
                    group: "image".into(),
                    config: Default::default(),
                },
                &["settings"],
            ),
            (
                FrontendCmd::MediaSetApiKey {
                    group: "image".into(),
                    api_key: "k".into(),
                },
                &["settings"],
            ),
            (FrontendCmd::MediaTestImage { group: None }, &["settings"]),
            (FrontendCmd::MediaListTasks, &["chat-room"]),
            (
                FrontendCmd::MediaCancelTask {
                    task_id: "t-1".into(),
                },
                &["chat-room"],
            ),
            (FrontendCmd::ImGetConfig, &["settings", "hub"]),
            (FrontendCmd::ImGetChannelSecrets, &["hub"]),
            (
                FrontendCmd::ProviderTestConnection {
                    base_url: "http://localhost".into(),
                    api_key: String::new(),
                    model_name: "m".into(),
                    provider: "p".into(),
                    provider_id: None,
                },
                &["settings"],
            ),
            (
                FrontendCmd::ProviderListModels {
                    base_url: "http://localhost".into(),
                    api_key: String::new(),
                    provider: "p".into(),
                    provider_id: None,
                },
                &["settings"],
            ),
            (
                FrontendCmd::MotionAliasSet {
                    model_id: "m".into(),
                    aliases: HashMap::new(),
                },
                &["hub"],
            ),
            (
                FrontendCmd::OrchestratorSpawn {
                    adapter_name: "opencode".into(),
                    briefing: task_briefing(),
                },
                &["hub", "chat-room", "deskpet"],
            ),
            (
                FrontendCmd::OrchestratorCancel {
                    task_id: "t".into(),
                },
                &["hub", "agent-space"],
            ),
            (
                FrontendCmd::OrchestratorCollectResult {
                    task_id: "t".into(),
                    wait_timeout_secs: None,
                },
                &["hub"],
            ),
            (
                FrontendCmd::OrchestratorListActive,
                &["hub", "chat-room", "deskpet", "agent-space"],
            ),
            (FrontendCmd::OrchestratorCleanupFinished, &[]),
            (
                FrontendCmd::OrchestratorListAgents,
                &["settings", "agent-space", "hub", "chat-room", "deskpet"],
            ),
            (
                FrontendCmd::OrchestratorGetRecord {
                    task_id: "t".into(),
                },
                &["hub", "agent-space"],
            ),
            (
                FrontendCmd::OrchestratorListRecords { limit: None },
                &["hub", "agent-space"],
            ),
            (
                FrontendCmd::OrchestratorReadTranscript {
                    task_id: "t".into(),
                    max_bytes: None,
                },
                &["hub", "agent-space"],
            ),
            (
                FrontendCmd::OrchestratorOpenNative {
                    task_id: "t".into(),
                },
                &["hub", "agent-space"],
            ),
            (
                FrontendCmd::TryAcquireWriter {
                    session_id: "s".into(),
                },
                &["hub", "chat-room", "deskpet"],
            ),
            (
                FrontendCmd::SetPending {
                    session_id: "s".into(),
                    payload: pending_payload(),
                },
                &["hub", "chat-room", "deskpet"],
            ),
            (
                FrontendCmd::ReleaseWriter {
                    session_id: "s".into(),
                },
                &["hub", "chat-room", "deskpet"],
            ),
            (FrontendCmd::ActiveWriterCount, &[]),
            (
                FrontendCmd::RunProjectCommand {
                    cmd: "npm".into(),
                    cwd: ".".into(),
                    timeout_secs: None,
                },
                &["hub", "settings"],
            ),
            (
                FrontendCmd::RunSimpleCommand {
                    program: "echo".into(),
                    args: vec![],
                    cwd: ".".into(),
                    timeout_secs: None,
                },
                &[],
            ),
            (
                FrontendCmd::GetAllMcpTools {
                    workspace_path: ".".into(),
                },
                &["hub", "chat-room", "deskpet"],
            ),
            (
                FrontendCmd::ExecuteMcpTool {
                    tool_name: "t".into(),
                    tool_args: "{}".into(),
                    workspace_path: ".".into(),
                },
                &["hub", "chat-room", "deskpet"],
            ),
            (
                FrontendCmd::TranscribeAudio {
                    audio_b64: String::new(),
                },
                &["hub", "deskpet"],
            ),
            (FrontendCmd::FileExists { path: "x".into() }, &[]),
            (
                FrontendCmd::CopyToAppData {
                    source: "s".into(),
                    filename: "f".into(),
                },
                &["settings"],
            ),
            (
                FrontendCmd::ClearHubBackground {
                    image_path: "x".into(),
                },
                &["settings"],
            ),
            (
                FrontendCmd::DeleteModelFolder {
                    dir_name: "x".into(),
                },
                &["settings"],
            ),
            (
                FrontendCmd::AttachmentsCopy {
                    source_path: "s".into(),
                },
                &["chat-room"],
            ),
            (
                FrontendCmd::ImageAdmit {
                    source_path: "s".into(),
                },
                &["chat-room"],
            ),
            (
                FrontendCmd::ImageRefPath {
                    id: "sha256:x".into(),
                },
                &["chat-room"],
            ),
            (
                FrontendCmd::TtsSynthesize {
                    text: "hi".into(),
                    emotion: "neutral".into(),
                },
                &["hub", "chat-room", "deskpet"],
            ),
            (
                FrontendCmd::TtsTestVoice {
                    config: tts_test_config(),
                },
                &["settings"],
            ),
            (
                FrontendCmd::TtsHotSwitchModel {
                    api_url: "http://x".into(),
                    gpt_weight_path: None,
                    sovits_weight_path: None,
                },
                &["settings"],
            ),
            (FrontendCmd::ClearAllData, &["settings"]),
            (FrontendCmd::VoiceGetStatus, &["settings"]),
            (FrontendCmd::SetClickThrough { enabled: true }, &["deskpet"]),
            // ── 插件系统（2026-08-18）──
            (FrontendCmd::PluginList, &["settings", "agent-space"]),
            (
                FrontendCmd::PluginInstallFromDir {
                    source_dir: "C:/x".into(),
                },
                &["settings"],
            ),
            (
                FrontendCmd::PluginApprove {
                    plugin_id: "p".into(),
                    permissions: vec!["tool:register".into()],
                },
                &["settings"],
            ),
            (
                FrontendCmd::PluginSetEnabled {
                    plugin_id: "p".into(),
                    enabled: true,
                },
                &["settings"],
            ),
            (
                FrontendCmd::PluginUninstall {
                    plugin_id: "p".into(),
                },
                &["settings"],
            ),
            // ── PTY 终端（2026-08-18）──
            (
                FrontendCmd::PtySpawn {
                    prefer_shell: None,
                    cwd: None,
                    cols: 80,
                    rows: 24,
                },
                &["agent-space", "console-room"],
            ),
            (
                FrontendCmd::PtyWrite {
                    id: "t1".into(),
                    data: "ls".into(),
                },
                &["agent-space", "console-room"],
            ),
            (
                FrontendCmd::PtyResize {
                    id: "t1".into(),
                    cols: 100,
                    rows: 30,
                },
                &["agent-space", "console-room"],
            ),
            (
                FrontendCmd::PtyKill { id: "t1".into() },
                &["agent-space", "console-room"],
            ),
            (FrontendCmd::PtyList, &["agent-space", "console-room"]),
            (
                FrontendCmd::PtyReadFrom {
                    id: "t1".into(),
                    cursor: None,
                },
                &["agent-space", "console-room"],
            ),
            // 线程管理（2026-08-28 前端桥; UI 消费方待建——放行对象为规划宿主）
            (
                FrontendCmd::ListThreads {
                    include_archived: false,
                },
                &["chat-room", "console-room"],
            ),
            (
                FrontendCmd::ThreadStatusSnapshot {
                    session_id: "s1".into(),
                },
                &["chat-room", "console-room"],
            ),
            (
                FrontendCmd::ForkSessionThread {
                    source_session_id: "s1".into(),
                    new_session_id: "s2".into(),
                    boundary: None,
                },
                &["chat-room"],
            ),
        ]
    }

    /// 矩阵内每个「窗口→命令」对都必须放行。
    #[test]
    fn test_matrix_all_allowed_pairs_are_granted() {
        for (cmd, allowed) in matrix() {
            for &label in allowed {
                assert!(
                    window_allows_app_cmd(label, &cmd),
                    "窗口 {label} 应被允许调用该命令（allowed_windows={:?}）",
                    allowed_windows(&cmd)
                );
            }
        }
    }

    /// 矩阵外代表命令：每个窗口抽查一个不放行的命令（R4.4.1 最小授权）。
    #[test]
    fn test_representative_disallowed_per_window() {
        let settings_no = FrontendCmd::ExecuteMcpTool {
            tool_name: "t".into(),
            tool_args: "{}".into(),
            workspace_path: ".".into(),
        };
        assert!(
            !window_allows_app_cmd("settings", &settings_no),
            "settings 不得调 ExecuteMcpTool"
        );

        let chat_no = FrontendCmd::ClearAllData;
        assert!(
            !window_allows_app_cmd("chat-room", &chat_no),
            "chat-room 不得调 ClearAllData"
        );

        let console_no = FrontendCmd::ConfigSet {
            key: "x".into(),
            value: json!("v"),
        };
        assert!(
            !window_allows_app_cmd("console-room", &console_no),
            "console-room 不得调 ConfigSet"
        );

        let starmap_no = FrontendCmd::StartChatStream {
            request: chat_request(),
        };
        assert!(
            !window_allows_app_cmd("anima-starmap", &starmap_no),
            "anima-starmap 不得调 StartChatStream"
        );

        assert!(
            !window_allows_app_cmd("hub", &chat_no),
            "hub 不得调 settings 独占命令 ClearAllData"
        );

        let deskpet_no = FrontendCmd::CopyToAppData {
            source: "s".into(),
            filename: "f".into(),
        };
        assert!(
            !window_allows_app_cmd("deskpet", &deskpet_no),
            "deskpet 不得调 CopyToAppData"
        );

        let hub_no = FrontendCmd::ClearHubBackground {
            image_path: "x".into(),
        };
        assert!(
            !window_allows_app_cmd("hub", &hub_no),
            "hub 不得调 settings 独占命令 ClearHubBackground"
        );

        let hub_no2 = FrontendCmd::DeleteModelFolder {
            dir_name: "x".into(),
        };
        assert!(
            !window_allows_app_cmd("hub", &hub_no2),
            "hub 不得调 settings 独占命令 DeleteModelFolder"
        );

        let agent_no = FrontendCmd::ConfigSetProviders { providers: vec![] };
        assert!(
            !window_allows_app_cmd("agent-space", &agent_no),
            "agent-space 不得调 ConfigSetProviders"
        );

        let settings_confirm_no = FrontendCmd::SubmitToolConfirmation {
            tool_call_id: "t".into(),
            approved: true,
            remember_command: false,
            answers: None,
        };
        assert!(
            !window_allows_app_cmd("settings", &settings_confirm_no),
            "settings 不得调 SubmitToolConfirmation"
        );

        // 线程管理（2026-08-28）: fork 写类仅 chat-room; 只读观测不含 hub
        let fork_no = FrontendCmd::ForkSessionThread {
            source_session_id: "s1".into(),
            new_session_id: "s2".into(),
            boundary: None,
        };
        assert!(
            !window_allows_app_cmd("console-room", &fork_no),
            "console-room 不得调 ForkSessionThread"
        );
        assert!(
            !window_allows_app_cmd("hub", &fork_no),
            "hub 不得调 ForkSessionThread"
        );

        let list_no = FrontendCmd::ListThreads {
            include_archived: false,
        };
        assert!(
            !window_allows_app_cmd("hub", &list_no),
            "hub 不得调 ListThreads"
        );
    }

    /// 死代码命令（上面那条 `=> &[]` 的 arm 里的全部变体）对 `ALL_WINDOWS` 里每个窗口一律拒绝（fail-closed）。
    /// （GetAllMcpTools 已复活为 hub/chat-room/deskpet 放行；
    /// SubmitToolConfirmation 已复活为 hub/chat-room/deskpet 放行，见 matrix。）
    #[test]
    fn test_dead_commands_rejected_for_all_windows() {
        let dead: Vec<FrontendCmd> = vec![
            FrontendCmd::OrchestratorCleanupFinished,
            FrontendCmd::ActiveWriterCount,
            FrontendCmd::RunSimpleCommand {
                program: "p".into(),
                args: vec![],
                cwd: ".".into(),
                timeout_secs: None,
            },
            FrontendCmd::FileExists { path: "x".into() },
        ];
        for cmd in dead {
            for &label in &ALL_WINDOWS {
                assert!(
                    !window_allows_app_cmd(label, &cmd),
                    "死代码命令不得对窗口 {label} 放行"
                );
            }
        }
    }

    /// 未知窗口 label 与空 label 对任意命令一律拒绝（fail-closed）。
    #[test]
    fn test_unknown_and_empty_label_rejected() {
        let cmd = FrontendCmd::ConfigGet {
            key: "theme".into(),
        };
        assert!(!window_allows_app_cmd("evil", &cmd), "未知窗口必须拒绝");
        assert!(!window_allows_app_cmd("", &cmd), "空 label 必须拒绝");
    }

    /// forbidden() payload 形状 + R2.2.3：错误消息不含路径/密钥/URL 等内部细节。
    #[test]
    fn test_forbidden_payload_shape_and_sanitized_message() {
        let p = forbidden();
        assert_eq!(p.code, "FORBIDDEN");
        assert!(!p.retryable);
        assert!(!p.message.is_empty());
        assert!(!p.message.contains('\\'), "错误消息不得含路径分隔符");
        assert!(!p.message.contains("sk-"), "错误消息不得含密钥形态");
        assert!(!p.message.contains("://"), "错误消息不得含 URL");
    }

    /// serde 判别式名（`{"type":"<camelCase变体名>",...}`），用于变体集合比对
    fn variant_name(cmd: &FrontendCmd) -> String {
        serde_json::to_value(cmd)
            .ok()
            .and_then(|v| v.get("type").and_then(|t| t.as_str()).map(String::from))
            .unwrap_or_else(|| "<unknown>".into())
    }

    /// allowed_windows 与权威矩阵逐项强一致：改 allowed_windows 忘改矩阵（或反之）必红。
    /// 同时校验窗口 label 合法性（拼写错误）与无重复。
    #[test]
    fn test_allowed_windows_matches_matrix_exactly() {
        let mut seen = std::collections::HashSet::new();
        for (cmd, allowed) in matrix() {
            let name = variant_name(&cmd);
            assert!(seen.insert(name.clone()), "矩阵包含重复变体: {name}");
            assert_eq!(
                allowed_windows(&cmd),
                allowed,
                "allowed_windows({name}) 与矩阵清单不一致"
            );
            let mut labels = std::collections::HashSet::new();
            for &label in allowed {
                assert!(
                    ALL_WINDOWS.contains(&label),
                    "变体 {name} 的窗口 label '{label}' 不在已知窗口集中（拼写错误?）"
                );
                assert!(
                    labels.insert(label),
                    "变体 {name} 的窗口 label '{label}' 重复"
                );
            }
        }
    }

    /// 拒绝方向穷举（fail-closed）：每个变体 × `ALL_WINDOWS` 全集，
    /// 凡不在 allowed 列表的窗口一律必须拒绝 —— 覆盖原 3 个抽查测试的所有盲区。
    #[test]
    fn test_exhaustive_reject_for_every_non_allowed_window() {
        for (cmd, allowed) in matrix() {
            let name = variant_name(&cmd);
            for &label in &ALL_WINDOWS {
                let expect = allowed.contains(&label);
                assert_eq!(
                    window_allows_app_cmd(label, &cmd),
                    expect,
                    "变体 {name} × 窗口 {label}：期望 {expect}（拒绝方向穷举）"
                );
            }
        }
    }

    /// 从 serde 的 "unknown variant" 报错文案里取出它列出的全部已知 tag。
    /// 纯函数，便于用造好的字符串做夹具测试（不依赖本仓枚举）。
    fn serde_expected_tags(err_msg: &str) -> Vec<String> {
        let tail = err_msg
            .split_once("expected one of")
            .expect("serde 的 unknown variant 文案变了，本采集器需同步（否则变体清单拿不到）")
            .1;
        let mut out = Vec::new();
        let mut chars = tail.char_indices().peekable();
        while let Some((_, c)) = chars.next() {
            if c != '`' {
                continue;
            }
            let start = chars.peek().map(|(i, _)| *i).unwrap_or(tail.len());
            let Some((end, _)) = chars.find(|(_, c)| *c == '`') else {
                break;
            };
            out.push(tail[start..end].to_string());
        }
        out
    }

    /// 夹具：采集器本身必须能解析任意输入形状，且拿不到清单时必须炸，
    /// 不能返回空集合让上层断言"全绿"。
    #[test]
    fn test_serde_expected_tags_fixture() {
        let ok =
            "unknown variant `nope`, expected one of `startChatStream`, `cancelChatStream`, `x`";
        assert_eq!(
            serde_expected_tags(ok),
            vec!["startChatStream", "cancelChatStream", "x"]
        );
        // 文案漂移 ⇒ panic，而不是静默返回空表
        let r = std::panic::catch_unwind(|| serde_expected_tags("expected variant `a` or `b`"));
        assert!(r.is_err(), "缺 'expected one of' 的文案必须 panic");
    }

    /// matrix() 的完整性：serde 派生的反序列化器才是变体清单的权威来源。
    /// 本模块 7 条测试里有 3 条（`test_matrix_all_allowed_pairs_are_granted` /
    /// `test_allowed_windows_matches_matrix_exactly` /
    /// `test_exhaustive_reject_for_every_non_allowed_window`）**整个由
    /// matrix() 驱动**，其余各条要么手抄变体清单、要么手挑样本 —— 共同点是
    /// "没被点名的变体不受任何断言约束"。实测（评审 §7.29，当时全模块共 7 条测试）：给 allowed_windows
    /// 新增一个"对 `ALL_WINDOWS` 全窗口放行"的变体、matrix() 不写，那 7 条 ACL 测试**全绿**。
    /// 本测试把 matrix() 与 serde 清单做双向比对，堵住这条提权静默通道。
    #[test]
    fn test_matrix_covers_every_frontend_cmd_variant() {
        // FrontendCmd 不派生 Debug，所以不用 expect_err（其签名要求 T: Debug）
        let err = match serde_json::from_str::<FrontendCmd>(r#"{"type":"__probe_not_a_variant__"}"#)
        {
            Err(e) => e.to_string(),
            Ok(_) => panic!("探测用的 tag 竟然反序列化成功了，本测试失去意义"),
        };
        let tags: std::collections::HashSet<String> =
            serde_expected_tags(&err).into_iter().collect();
        // 采集器活性证明：矩阵里的每个 tag 都必须出现在 serde 清单中
        let matrix_tags: std::collections::HashSet<String> =
            matrix().iter().map(|(c, _)| variant_name(c)).collect();
        for name in &matrix_tags {
            assert!(
                tags.contains(name),
                "serde 清单里没有矩阵 tag {name} —— 采集器或 serde 文案坏了"
            );
        }
        let missing: Vec<&String> = tags.difference(&matrix_tags).collect();
        assert!(
            missing.is_empty(),
            "matrix() 漏掉变体 {missing:?}：不在矩阵里的变体不受任何 ACL 断言约束，\
             allowed_windows 给它放行任何窗口都测不出来（R4.4.1 每窗口最小授权）"
        );
    }
}
