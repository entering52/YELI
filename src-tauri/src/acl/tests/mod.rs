//! acl 测试 · 辅助 / 窗口全集 / 授权矩阵（自原 `acl.rs` 内联 `mod tests` 迁出，主体逐字未改）。
//! 断言用例在同级 `checks.rs`。

mod checks;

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
        read_only: false,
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
        (
            FrontendCmd::ImStart {
                channel: "qq".into(),
            },
            &["settings"],
        ),
        (
            FrontendCmd::ImStop {
                channel: "qq".into(),
            },
            &["settings"],
        ),
        (
            FrontendCmd::ImRestart {
                channel: "qq".into(),
            },
            &["settings"],
        ),
        (
            FrontendCmd::ImRequestStatus {
                channel: "qq".into(),
            },
            &["settings"],
        ),
        (
            FrontendCmd::ImLogin {
                channel: "wechat".into(),
            },
            &["settings"],
        ),
        (
            FrontendCmd::ImLoginPoll {
                channel: "wechat".into(),
            },
            &["settings"],
        ),
        (
            FrontendCmd::ImLoginInput {
                channel: "wechat".into(),
                input: "1".into(),
            },
            &["settings"],
        ),
        (
            FrontendCmd::ImLoginCancel {
                channel: "wechat".into(),
            },
            &["settings"],
        ),
        (
            FrontendCmd::ImPairingConfirm {
                channel: "qq".into(),
                code: "000000".into(),
            },
            &["settings"],
        ),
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
            FrontendCmd::OpenTaskView {
                task_id: "t".into(),
                view: None,
            },
            &["hub"],
        ),
        (FrontendCmd::GetPendingTaskView, &["agent-space"]),
        (FrontendCmd::RunningWorkSummary, &["settings"]),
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
            &["hub", "chat-room", "deskpet"],
        ),
        (
            FrontendCmd::ImageAdmit {
                source_path: "s".into(),
            },
            &["hub", "chat-room", "deskpet"],
        ),
        (
            FrontendCmd::ImageAdmitBytes {
                data_base64: "AA==".into(),
            },
            &["hub", "chat-room", "deskpet"],
        ),
        (
            FrontendCmd::ImageRefPath {
                id: "sha256:x".into(),
            },
            &["hub", "chat-room", "deskpet"],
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
        // 聊天记录（阶段三 Commit 1）
        (
            FrontendCmd::ChatHistoryFetch {
                session_id: "s1".into(),
                limit: 50,
            },
            &["hub", "chat-room", "deskpet"],
        ),
        (
            FrontendCmd::ChatHistoryInsert {
                role: "user".into(),
                content: "hi".into(),
                session_id: "s1".into(),
                source: "local".into(),
                tool_entries: None,
                parts: None,
                turn_id: None,
            },
            &["hub", "chat-room", "deskpet"],
        ),
        (
            FrontendCmd::ChatHistoryClear {
                session_id: "s1".into(),
            },
            &["hub", "chat-room", "deskpet"],
        ),
        (
            FrontendCmd::ChatHistoryCopySession {
                source_session_id: "s1".into(),
                target_session_id: "s2".into(),
                boundary: None,
            },
            &["chat-room"],
        ),
        (FrontendCmd::ChatHistoryStats, &["hub"]),
        (FrontendCmd::ClearFrontendTables, &["settings"]),
        (
            FrontendCmd::PushConsoleLog {
                level: "error".into(),
                source: "Test".into(),
                message: "m".into(),
            },
            &[
                "hub",
                "chat-room",
                "deskpet",
                "settings",
                "agent-space",
                "console-room",
                "anima-starmap",
            ],
        ),
        // 任务树 / 委托校验记录（阶段三 Commit 2）
        (
            FrontendCmd::TaskList {
                session_id: "s1".into(),
            },
            &["hub", "agent-space"],
        ),
        (
            FrontendCmd::TaskCreate {
                session_id: "s1".into(),
                parent_task_id: None,
                summary: "x".into(),
                owner: None,
            },
            &["hub"],
        ),
        (
            FrontendCmd::TaskTransition {
                session_id: "s1".into(),
                task_id: "T1".into(),
                kind: crate::orchestrator::task_store::TaskEventKind::Started,
                summary: None,
            },
            &["hub"],
        ),
        (
            FrontendCmd::TaskDelete {
                session_id: "s1".into(),
                task_id: "T1".into(),
            },
            &["agent-space"],
        ),
        (
            FrontendCmd::DelegationVerificationCreate {
                session_id: "s1".into(),
                task_id: "T1".into(),
                target_agent: "claude".into(),
                risk_tier: 1,
                declared_scope: vec![],
                snapshot_ref: None,
            },
            &["hub"],
        ),
        (
            FrontendCmd::DelegationVerificationUpdate {
                id: 1,
                verification_result: crate::orchestrator::task_store::VerificationResult::Passed,
                details: crate::orchestrator::task_store::VerificationDetails {
                    scope: crate::orchestrator::task_store::CheckOutcome {
                        passed: true,
                        message: String::new(),
                    },
                    lint: None,
                    build: None,
                    test: None,
                },
                final_action: None,
            },
            &["hub"],
        ),
        (
            FrontendCmd::DelegationVerificationList {
                session_id: "s1".into(),
            },
            &["hub"],
        ),
        (
            FrontendCmd::DelegationVerificationIncrementRetry { id: 1 },
            &["hub"],
        ),
        (
            FrontendCmd::DelegationVerificationCountChainRetries {
                session_id: "s1".into(),
                task_id: "T1".into(),
            },
            &["hub"],
        ),
    ]
}
