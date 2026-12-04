use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use tauri::{AppHandle, Manager};
use tokio::sync::Mutex;

use crate::config::ConfigManager;
use crate::error::{AppError, ErrorPayload};
use crate::media::config::MediaGroup;

/// B9 (R4.2.2): SetPending 的 payload 强类型 —— 不再用 serde_json::Value 跨 IPC。
/// 线格式对齐前端 CheckpointRequest（src/api/orchestrator.ts + src/types/chat.ts）：
/// `{ sessionId, messages: [{role, content, toolUse?, toolResult?, thinking?}], projectId? }`。
/// WriterCoordinator 仍是"只搬运"（PendingRequest.payload 为 Value），本类型仅做 IPC 边界校验；
/// 前端调用方（api/orchestrator.ts:38 / writerCoordinator.ts:29）在文件域外，wire 零变化故不改。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingPayload {
    pub session_id: String,
    pub messages: Vec<PendingMessage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingMessage {
    pub role: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_use: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_result: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<bool>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum FrontendCmd {
    StartChatStream {
        request: crate::ai_chat::types::ChatRequest,
    },
    CancelChatStream {
        task_id: String,
    },
    SubmitDelegationResult {
        task_id: String,
        result: String,
    },
    SubmitToolConfirmation {
        tool_call_id: String,
        approved: bool,
        /// 「始终允许此命令」（2026-09-12 命令白名单）：仅 bash 有意义——Rust 侧据此把
        /// **当前待确认的那条命令**的规范形写入 command_allowlist.txt。
        /// 前端只传这个布尔量、**不传命令文本**（写盘内容由 Rust 决定）。
        /// `#[serde(default)]`：旧前端不传即 false，向后兼容。
        #[serde(default)]
        remember_command: bool,
        /// ask 结构化提问的答案（2026-09-13）：前端 AskAnswers 对象
        /// `{answers:[{question, selected:[label…]}], notes?}`。仅 ask 表单态携带，
        /// Rust 侧格式化为「用户回答」文本回传 LLM；其余工具/旧前端不传即 None。
        #[serde(default)]
        answers: Option<serde_json::Value>,
    },
    GrantToolApproval {
        session_id: String,
        tool_name: String,
    },
    /// 情绪广播（2026-09-20，遗留 #4 realm 隔离修复）：前端感知到的情绪（当前为
    /// SenseVoice 语音情绪 / TTS 起播复核）经此转成**与 LLM 标签同一条**全局事件
    /// `agent://emotion-motion`，使所有窗口的 Live2D 同步响应——此前前端直调本地
    /// manager，只有「正在播 TTS / 录音的那个窗口」的模型会变表情。
    /// 只做转发：不做语义裁决（词表归一化在前端 `src/live2d/emotion.ts`），
    /// 仅做长度与字符集门禁，避免任意串进入事件总线。
    BroadcastEmotion {
        emotion: String,
    },
    ConfigGet {
        key: String,
    },
    ConfigGetBatch {
        keys: Vec<String>,
    },
    ConfigSet {
        key: String,
        value: Value,
    },
    ConfigGetProviders,
    ConfigSetProviders {
        providers: Vec<crate::ai_chat::types::ProviderConfig>,
    },
    // B8 回归修复：独立 API key 保存通道（set_providers 已忽略前端 apiKey）
    ConfigSetProviderApiKey {
        provider_id: String,
        api_key: String,
    },
    ConfigGetTtsList,
    // ── 媒体生成（2026-09-24）：设置页读写 + 真机测试 ──
    // 读写分离的第三个特例：`MediaGetConfig` 返回值里**没有密钥**（只有
    // apiKeyExists 布尔位），密钥走 `MediaSetApiKey` 独立命令进 keyring。
    // 不能靠 SENSITIVE_KEY_PREFIXES 兜底——那张表（config.rs:770-781）没有 `media.`
    // 条目，靠它等于裸奔。
    MediaGetConfig,
    MediaSetConfig {
        group: String,
        config: crate::media::config::MediaGroupPatch,
    },
    MediaSetApiKey {
        group: String,
        api_key: String,
    },
    /// 图像组「测试」按钮：真实发一次最小文生图（会消耗额度），回传实测缩略引用与
    /// 真实宽高。设置页与 agent 工具走同一个 media::service 入口，所以测试结果的
    /// 错误原因就是适配层的错误原因（设计稿 §4.4.3）。
    MediaTestImage {
        group: Option<String>,
    },
    /// 在跑的视频任务台账。进度事件只发一次、不补发，所以窗口重开／app 重启后
    /// 必须能拉一次，否则任务卡永远不出现，用户既看不到进度也点不到取消。
    MediaListTasks,
    /// 用户在任务卡上取消一条在跑的任务。幂等：已终态回 `cancelled:false`。
    MediaCancelTask {
        task_id: String,
    },
    ImGetConfig,
    ImGetChannelSecrets,
    ProviderTestConnection {
        base_url: String,
        api_key: String,
        model_name: String,
        provider: String,
        // 2026-08-25 回归修复：provider（类型名）无法在多同类型引擎间唯一定位
        // key（401 根因）。providerId 精确匹配已保存引擎；省略时回退类型匹配（旧 wire 兼容）。
        #[serde(default)]
        provider_id: Option<String>,
    },
    // 获取提供商支持的模型列表（GET /models），供设置页"获取支持的模型"下拉选择
    ProviderListModels {
        base_url: String,
        api_key: String,
        provider: String,
        #[serde(default)]
        provider_id: Option<String>,
    },
    MotionAliasSet {
        model_id: String,
        aliases: HashMap<String, String>,
    },
    OrchestratorSpawn {
        adapter_name: String,
        briefing: crate::orchestrator::worker::TaskBriefing,
    },
    OrchestratorCancel {
        task_id: String,
    },
    OrchestratorCollectResult {
        task_id: String,
        wait_timeout_secs: Option<u64>,
    },
    OrchestratorListActive,
    OrchestratorCleanupFinished,
    OrchestratorListAgents,
    OrchestratorGetRecord {
        task_id: String,
    },
    OrchestratorListRecords {
        limit: Option<usize>,
    },
    OrchestratorReadTranscript {
        task_id: String,
        max_bytes: Option<usize>,
    },
    OrchestratorOpenNative {
        task_id: String,
    },
    TryAcquireWriter {
        session_id: String,
    },
    SetPending {
        session_id: String,
        // B9 (R4.2.2): payload 强类型，不再用 serde_json::Value 跨 IPC
        payload: PendingPayload,
    },
    ReleaseWriter {
        session_id: String,
    },
    ActiveWriterCount,
    RunProjectCommand {
        cmd: String,
        cwd: String,
        timeout_secs: Option<u64>,
    },
    RunSimpleCommand {
        program: String,
        args: Vec<String>,
        cwd: String,
        timeout_secs: Option<u64>,
    },
    GetAllMcpTools {
        workspace_path: String,
    },
    ExecuteMcpTool {
        tool_name: String,
        tool_args: String,
        workspace_path: String,
    },
    // 音频字节 IPC 通道改 base64（2026-08-24）：number[] JSON 序列化体积膨胀 3-5x
    //（30s 语音 ≈ 960KB→4MB 字符串逐字符解析），base64 仅 1.33x。前端在
    // api/transcribe.ts 内完成 Uint8Array → base64 编码，此处解码后走原 stt 管线。
    TranscribeAudio {
        audio_b64: String,
    },
    FileExists {
        path: String,
    },
    CopyToAppData {
        source: String,
        filename: String,
    },
    // 清除主界面背景：真正删除 app_data_dir()/backgrounds/ 下已保存的背景文件
    // （前端在清除按钮 / 替换旧背景时调用；配置由前端另行置空）。
    // 序列化 wire：{ type: 'clearHubBackground', imagePath }（前端 src/api/fs.ts 封装）。
    ClearHubBackground {
        image_path: String,
    },
    // 删除模型目录：真正删除 app_data_dir()/models/<dirName>/（前端 deleteModel 时调用，
    // 避免磁盘残留与同名 ZIP 复用同一 asset URL 触发 WebView 缓存；配置由前端另行移除）。
    // 序列化 wire：{ type: 'deleteModelFolder', dirName }（前端 src/api/fs.ts 封装）。
    DeleteModelFolder {
        dir_name: String,
    },
    // 附件复制：把 dialog 选中的源文件复制进 app_data_dir()/attachments/（唯一名，保留扩展名）。
    // 序列化 wire：{ type: 'attachmentsCopy', sourcePath }（前端 src/api/fs.ts:47 已定义封装）。
    AttachmentsCopy {
        source_path: String,
    },
    // 图片统一入场（2026-08-22，对齐 harness 规范化附件层）：源图片 → 规范化
    // （长边≤2048px、≤2MiB、按内容重编码）→ content-addressed 持久存储，返回引用
    // { id, path, mediaType, bytes, width, height }。前端把 `[image:sha256:...]` 标记
    // 插入输入框发送——模型请求构建期（stream.rs）自动展开为多模态 image 块，
    // 替代旧 `![图片](asset://)` markdown 文本链路（模型此前根本看不到图片本体）。
    // 序列化 wire：{ type: 'imageAdmit', sourcePath }。
    ImageAdmit {
        source_path: String,
    },
    // 图片引用解析：历史消息中 `[image:sha256:...]` 标记 → 持久化路径 + mediaType
    // （前端渲染用；bucket 目录扫描 `<hex>.*`）。未命中返回 null。
    // 序列化 wire：{ type: 'imageRefPath', id }。
    ImageRefPath {
        id: String,
    },
    TtsSynthesize {
        text: String,
        emotion: String,
    },
    TtsTestVoice {
        config: crate::tts::TtsTestVoiceConfig,
    },
    TtsHotSwitchModel {
        api_url: String,
        #[serde(default)]
        gpt_weight_path: Option<String>,
        #[serde(default)]
        sovits_weight_path: Option<String>,
    },
    ClearAllData,
    VoiceGetStatus,
    SetClickThrough {
        enabled: bool,
    },
    // ── 插件系统（PluginManagerView，settings 窗口；序列化 wire: { type: 'pluginList' } 等）──
    /// 列出已安装插件（manifest + 加载态 + 权限授予/待批）
    PluginList,
    /// 从本地目录安装（复制到 {appData}/plugins/<id>；安装后需 Approve 授权）
    PluginInstallFromDir {
        source_dir: String,
    },
    /// 审批权限（全量替换授权）；已启用则尝试加载
    PluginApprove {
        plugin_id: String,
        permissions: Vec<String>,
    },
    /// 启用/禁用（enabled 且权限齐全 → 加载；disabled → 卸载）
    PluginSetEnabled {
        plugin_id: String,
        enabled: bool,
    },
    /// 卸载（关进程 + 删目录 + 撤销授权与启用状态）
    PluginUninstall {
        plugin_id: String,
    },
    // ── PTY 终端（TerminalPanel；输出流走 terminal://output 事件，此处仅控制面）──
    PtySpawn {
        #[serde(default)]
        prefer_shell: Option<String>,
        #[serde(default)]
        cwd: Option<String>,
        #[serde(default = "default_cols")]
        cols: u16,
        #[serde(default = "default_rows")]
        rows: u16,
    },
    PtyWrite {
        id: String,
        data: String,
    },
    PtyResize {
        id: String,
        cols: u16,
        rows: u16,
    },
    PtyKill {
        id: String,
    },
    PtyList,
    /// 重放读取（迟到 attach / 断线恢复）：返回 { base, cursor, data }
    PtyReadFrom {
        id: String,
        #[serde(default)]
        cursor: Option<usize>,
    },
    // ── 线程管理（codex app-server thread/list + thread/fork + thread_state 的 yeli 桥；
    // 2026-08-28 runtime 层就绪后的前端暴露，UI 消费方待建）──
    // yeli 按会话寻址（sessionId ↔ 线程映射由 RuntimeState 维护）; fork 边界 wire 对齐
    // codex lastTurnId 语义（through_turn 含该回合 / before_turn 不含 / latest 整段）。
    ListThreads {
        #[serde(default)]
        include_archived: bool,
    },
    ThreadStatusSnapshot {
        session_id: String,
    },
    ForkSessionThread {
        source_session_id: String,
        new_session_id: String,
        /// 分叉边界（省略 = Latest 整段复制）。
        #[serde(default)]
        boundary: Option<crate::runtime::thread_store::ForkBoundarySpec>,
    },
}

fn default_cols() -> u16 {
    80
}
fn default_rows() -> u16 {
    24
}

/// B4 (R2.4.1): ConfigManager 未初始化（setup 降级跳过 manage）时的统一降级错误。
/// 配置命令入口层（rpc.rs / stream.rs / anima/commands.rs / lib.rs）据此收敛降级点。
///
/// 码语义（2026-09-11 拆分，勿再合并）：`CONFIG_UNAVAILABLE` **仅**表示"配置存储不可用"
/// （上述降级态），前端据此点亮降级横幅并采用降级默认值。通用 `CONFIG_ERROR`
/// （`AppError::Config` → `to_payload`，如 B1 路径/文件名门禁、参数非法、config.rs 写失败）
/// 语义不同：它是**普通失败**，前端不降级、不当降级错误吞掉，按一般错误呈现。
/// 两者曾共用 CONFIG_ERROR 码 → 删除背景文件被门禁拒绝被误报成"ConfigManager 初始化失败"
/// 并吞掉真实原因（详见 CLAUDE.md 反模式"错误码一词多义"）。
/// 前端传来的媒体配置组名。刻意在 Rust 侧收口成枚举而不是让字符串一路传到底：
/// 它决定读哪个 config key、取哪个 keyring 账号，传错就会写到另一组去。
fn parse_media_group(raw: &str) -> Option<MediaGroup> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "image" => Some(MediaGroup::Image),
        "video" => Some(MediaGroup::Video),
        _ => None,
    }
}

/// 组名写错的后果是「配置静默写到另一组去」，所以这里给显式错误码而不是兜底成 image。
/// 不走 `AppError::Config(..).to_payload()`：那条路径会把消息剥成笼统的「配置错误」
/// （`error.rs` 的 `to_payload` Config 臂），前端就看不出是自己传错了。
fn invalid_media_group() -> ErrorPayload {
    ErrorPayload {
        code: "INVALID_MEDIA_GROUP".into(),
        message: "媒体配置组只能是 image 或 video".into(),
        retryable: false,
        detail: None,
    }
}

/// 直接构造而不走 `AppError::Config(...).to_payload()`：本处要发的是**专用码** `CONFIG_UNAVAILABLE`，
/// 而 `to_payload` 的 Config 臂固定发 `CONFIG_ERROR` —— `scripts/error-codes.test.mjs` 的 E2 钉住这两个
/// 码不许合并（合并了前端就把一切配置失败当成降级态）。"原因别丢"这件事现在由 `detail` 负责，与本处无关。
fn config_unavailable() -> ErrorPayload {
    ErrorPayload {
        code: "CONFIG_UNAVAILABLE".into(),
        message: "配置存储不可用（ConfigManager 初始化失败），请检查 yeli_rust.json 或重启应用"
            .into(),
        retryable: false,
        detail: None,
    }
}

#[tauri::command]
pub async fn rpc_handler(
    window: tauri::Window,
    app: AppHandle,
    cmd: FrontendCmd,
) -> Result<Value, ErrorPayload> {
    // R4.4.1 每窗口最小授权：capability 只能整体放行 rpc_handler，变体级门禁必须在
    // Rust 侧做。window 由 Tauri 自动注入（前端 wire 契约不变，仍只传 { cmd }）。
    // fail-closed —— 未知/无权窗口直接拒绝，错误消息不含内部细节（R2.2.3）。
    if !crate::acl::window_allows_app_cmd(window.label(), &cmd) {
        // 拒绝也要留痕：这一格今天完全静默 ⇒ "门禁到底有没有生效"事后无从查证。
        crate::ipc_error_log::log_denied(&app, window.label(), &cmd);
        return Err(crate::acl::forbidden());
    }
    // 只有这一个错误出口（臂里全是 `return Err(...)`，无统一尾）—— 且仅对 `rpc_handler` 成立：另有一批返回
    // `Result<_, ErrorPayload>` 的 `#[tauri::command]` 不走它（评审 101 m5 当时记 28 条；**条数会漂 ⇒ 这里不写数**）。`cmd.clone()` 每次 IPC 都付（m3）。
    let result = rpc_handler_impl::<tauri::Wry>(app.clone(), cmd.clone()).await;
    if let Err(err) = &result {
        crate::ipc_error_log::log_dispatch_failure(&app, &cmd, err);
    }
    result
}

/// 解析 app 数据目录的唯一出口（跟随 tauri.conf.json `identifier`，与前端 appDataDir() 同源）。
/// 收敛 `rpc_handler_impl` 里 14 处相同样板；错误码/文案与逐处内联版本逐字一致。
fn resolve_app_data_dir<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
) -> Result<std::path::PathBuf, AppError> {
    app.path()
        .app_data_dir()
        .map_err(|e| AppError::Internal(format!("app_data_dir 解析失败: {e}")))
}

/// 泛型分发实现（R 参数化以便 mock 测试用 MockRuntime 直接覆盖）。
/// 生产路径由非泛型 wrapper `rpc_handler`（Wry）转发；**刻意不加 `pub`** ⇒ 跨文件那条绕过留痕的入口写不出来（评审 101 B3）。
async fn rpc_handler_impl<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    cmd: FrontendCmd,
) -> Result<Value, ErrorPayload> {
    match cmd {
        FrontendCmd::StartChatStream { mut request } => {
            // Generate request_id for full-chain tracing if not set by frontend
            if request.request_id.is_empty() {
                request.request_id = uuid::Uuid::new_v4().to_string();
            }
            // §9.2/§9.3 用户消息交接（2026-08-27 大爆炸重构: codex 化 runtime）：
            // RuntimeState.submit_user_message → ensure_thread（活跃直连/冷线程 resume/
            // 新建）→ Op 提交线程 submission_loop。立即返回 task_id（turn_id = request_id）。
            // 流事件仍走 agent://stream + request_id=turn_id，前端 useChatStream 照旧过滤渲染。
            // 回合成功收尾（Anima 记忆 + 压缩 + chat_history）由 runtime/turn.rs 统一处理。
            let runtime = app.state::<crate::runtime::app_server::RuntimeState>();
            let turn_id = runtime
                .inner()
                .submit_user_message(&app, request)
                .await
                .map_err(|e| {
                    ErrorPayload::from(AppError::Internal(format!("提交回合失败: {e}")))
                })?;
            Ok(Value::String(turn_id))
        }
        FrontendCmd::CancelChatStream { task_id } => {
            // §9.2 交接（codex turn/interrupt 语义）: task_id = turn_id，
            // RuntimeState.cancel_turn 全线程扫描 interrupt（运行中 CancelToken 中断 +
            // 队列移除 + drainer 待处理移除；不持有该 turn 的线程为无害空操作）。
            if let Some(runtime) = app.try_state::<crate::runtime::app_server::RuntimeState>() {
                runtime.inner().cancel_turn(&app, &task_id).await;
            }
            Ok(Value::Null)
        }
        FrontendCmd::SubmitDelegationResult { task_id, result } => {
            app.state::<crate::ai_chat::types::DelegationWaiters>()
                .notify(&task_id, result)
                .await;
            Ok(Value::Null)
        }
        FrontendCmd::BroadcastEmotion { emotion } => {
            // 门禁：归一化在前端，此处只挡非法串（空白/超长/控制字符）——
            // 事件总线只接受短标签，避免被当作任意数据通道。
            let label = emotion.trim();
            if label.is_empty() || label.len() > 32 || label.chars().any(|c| c.is_control()) {
                return Err(ErrorPayload::from(AppError::Internal(
                    "情绪标签不合法".into(),
                )));
            }
            // 与 LLM 标签同一条事件（stream.rs 亦用 EVENT_EMOTION_TRIGGER）→ 全窗口落地
            let _ = tauri::Emitter::emit(
                &app,
                crate::events::EVENT_EMOTION_TRIGGER,
                label.to_string(),
            );
            Ok(Value::Null)
        }
        FrontendCmd::SubmitToolConfirmation {
            tool_call_id,
            approved,
            remember_command,
            answers,
        } => {
            app.state::<crate::ai_chat::types::ToolConfirmationWaiters>()
                .notify_full(
                    &tool_call_id,
                    approved,
                    remember_command,
                    answers.map(|v| v.to_string()),
                )
                .await;
            // 回播 resolved：confirm-required 是全窗口广播（hub/chat-room 弹窗同时出现），
            // 应答后其它窗口的弹窗需要该事件才能关闭（否则永远挂着，2026-08-15 实测）
            let _ = tauri::Emitter::emit(
                &app,
                crate::events::EVENT_TOOL_CONFIRM_RESOLVED,
                crate::events::ToolConfirmResolvedPayload {
                    tool_call_id,
                    approved,
                    reason: "answered".to_string(),
                },
            );
            Ok(Value::Null)
        }
        // GrantToolApproval：前端「会话始终允许」按钮写入内存 SessionGrants（纯写，读方在
        // tool_loop.rs dispatch Confirm 段 has_grant，已接线）。仅存不校验，session/tool 对齐
        // 由前端负责。
        FrontendCmd::GrantToolApproval {
            session_id,
            tool_name,
        } => {
            // 语义收敛（2026-09-12）：只接受「会话始终允许」对其有意义的工具。
            // ask/im_send（无条件确认门）与 bash（逐条命令白名单）都**不再读取** SessionGrants
            // ——收下这类 grant 也不会被任何读取点消费，静默接受等于让调用方误以为授权生效。
            // 策略单一真相源：yeli-core `tools::confirm_gate_policy`。
            if !crate::ai_chat::tools::is_session_grantable(&tool_name) {
                crate::emit_log(
                    &app,
                    "warn",
                    "AI_Tool",
                    &format!(
                        "拒绝会话级授权：工具 '{tool_name}' 不支持「会话始终允许」（命令类请用逐条白名单「始终允许此命令」）"
                    ),
                );
                return Err(AppError::Config(format!(
                    "GrantToolApproval: 工具 '{tool_name}' 不支持会话级授权（不受 SessionGrants 约束）"
                ))
                .into());
            }
            app.state::<crate::ai_chat::types::SessionGrants>()
                .add_grant(&session_id, &tool_name)
                .await;
            Ok(Value::Null)
        }

        // ── Config ──
        FrontendCmd::ConfigGet { key } => {
            let Some(cfg) = app.try_state::<ConfigManager<R>>() else {
                return Err(config_unavailable());
            };
            if key == "providers" {
                return Ok(
                    serde_json::to_value(cfg.get_provider_info_list()).unwrap_or(Value::Null)
                );
            }
            if key == "mcp.configs" {
                let val = cfg.get::<Value>(&key).unwrap_or(Value::Null);
                return Ok(crate::config::mask_mcp_envs(&val));
            }
            if crate::config::SENSITIVE_KEY_PREFIXES
                .iter()
                .any(|p| key.starts_with(p))
            {
                return Ok(Value::Null);
            }
            Ok(cfg.get::<Value>(&key).unwrap_or(Value::Null))
        }
        FrontendCmd::ConfigGetBatch { keys } => {
            let Some(cfg) = app.try_state::<ConfigManager<R>>() else {
                return Err(config_unavailable());
            };
            let mut results: HashMap<String, Value> = HashMap::new();
            for key in &keys {
                // mcp.configs 掩码分支须先于 SENSITIVE_KEY_PREFIXES 拦截（与单 key
                // ConfigGet 对齐）：C2 只要求 LLM config_get 整体拦截，前端回读需要
                // 掩码结构（env 占位符 __YELI_MASK__<hash> 由回写 merge_mcp_envs 还原）。
                if key == "mcp.configs" {
                    let val = cfg.get_raw(key);
                    results.insert(key.clone(), crate::config::mask_mcp_envs(&val));
                } else if crate::config::SENSITIVE_KEY_PREFIXES
                    .iter()
                    .any(|p| key.starts_with(p))
                {
                    results.insert(key.clone(), Value::Null);
                } else {
                    results.insert(key.clone(), cfg.get_raw(key));
                }
            }
            Ok(serde_json::to_value(results).map_err(AppError::Serde)?)
        }
        FrontendCmd::ConfigSet { key, value } => {
            let Some(cfg) = app.try_state::<ConfigManager<R>>() else {
                return Err(config_unavailable());
            };
            if key == "providers" {
                let p: Vec<crate::ai_chat::types::ProviderConfig> =
                    serde_json::from_value(value)
                        .map_err(|e| AppError::Config(format!("Invalid providers: {e}")))?;
                cfg.set_providers(p)?;
                // 广播由 ConfigManager::set 统一发出（限制 29）
                return Ok(Value::Null);
            }
            // Special: tts.list — merge apiKey from existing config (same pattern as providers)
            if key == "tts.list" {
                let new_list: Vec<Value> = serde_json::from_value(value)
                    .map_err(|e| AppError::Config(format!("Invalid tts.list: {e}")))?;
                cfg.update("tts.list", |old_list: Vec<Value>| {
                    Ok(merge_tts_api_keys(old_list, new_list))
                })?;
                // 广播由 ConfigManager::set_raw 统一发出（限制 29）
                return Ok(Value::Null);
            }
            // Special: mcp.configs — restore real env values masked as "****" by mask_mcp_envs.
            // The frontend echoes the whole array back on save; masked placeholders must be
            // replaced with the previously stored values, otherwise McpPanel edits would
            // overwrite real env (often MCP server tokens) with "****".
            if key == "mcp.configs" {
                let new_list: Vec<Value> = serde_json::from_value(value)
                    .map_err(|e| AppError::Config(format!("Invalid mcp.configs: {e}")))?;
                // R4.4.4: 命令白名单校验 — 拒绝 shell 解释器，防 XSS 注入任意命令
                for v in &new_list {
                    let cmd = v["command"].as_str().unwrap_or_default();
                    crate::config::validate_mcp_command(cmd).map_err(|e| {
                        AppError::Config(format!("MCP 命令校验失败（{}）: {}", v["name"], e))
                    })?;
                }
                cfg.update("mcp.configs", |old_list: Vec<Value>| {
                    Ok(merge_mcp_envs(old_list, new_list))
                })?;
                // 广播由 ConfigManager::set_raw 统一发出（限制 29）
                return Ok(Value::Null);
            }
            // B3 (R2.4.2): 敏感 key 写拦截 —— 与读侧 SENSITIVE_KEY_PREFIXES 对称。
            // providers/tts.list/mcp.configs 已在上面特判路径处理；im.qq/im.wechat 属既有
            // 前端 adapter 架构例外（im.rs 头注 DEVIATION R2.4.2，凭证必须经此路径写入），
            // 其余敏感前缀（providers.list / tts.api_key）一律拒绝。
            if crate::config::SENSITIVE_KEY_PREFIXES
                .iter()
                .any(|p| key.starts_with(p))
                && !key.starts_with("im.qq")
                && !key.starts_with("im.wechat")
            {
                return Err(AppError::Config(format!(
                    "拒绝写入敏感配置 key '{}'（密钥值不得经 ConfigSet 写入）",
                    key
                ))
                .into());
            }
            cfg.set_raw(&key, value)?;
            Ok(Value::Null)
        }
        FrontendCmd::ConfigGetProviders => {
            let Some(cfg) = app.try_state::<ConfigManager<R>>() else {
                return Err(config_unavailable());
            };
            Ok(serde_json::to_value(cfg.get_provider_info_list()).map_err(AppError::Serde)?)
        }
        FrontendCmd::ConfigSetProviders { providers } => {
            let Some(cfg) = app.try_state::<ConfigManager<R>>() else {
                return Err(config_unavailable());
            };
            cfg.set_providers(providers)?;
            // 广播由 ConfigManager::set 统一发出（限制 29）
            Ok(Value::Null)
        }
        FrontendCmd::ConfigSetProviderApiKey {
            provider_id,
            api_key,
        } => {
            // B8 回归修复：key 只写 keychain（读回校验，失败不落明文 config），
            // 由 ConfigManager::set_provider_api_key 统一处理（内部含 DPAPI 兜底）。
            let Some(cfg) = app.try_state::<ConfigManager<R>>() else {
                return Err(config_unavailable());
            };
            cfg.set_provider_api_key(&provider_id, &api_key)
                .map_err(|e| e.to_payload())?;
            Ok(Value::Null)
        }
        FrontendCmd::ConfigGetTtsList => {
            let Some(cfg) = app.try_state::<ConfigManager<R>>() else {
                return Err(config_unavailable());
            };
            Ok(serde_json::to_value(cfg.get_tts_info_list()).map_err(AppError::Serde)?)
        }
        FrontendCmd::MediaGetConfig => {
            let Some(cfg) = app.try_state::<ConfigManager<R>>() else {
                return Err(config_unavailable());
            };
            let image = MediaGroup::Image;
            let video = MediaGroup::Video;
            Ok(serde_json::json!({
                "image": cfg.media_group_view(image),
                "video": cfg.media_group_view(video),
                "presets": ConfigManager::<R>::media_presets(),
            }))
        }
        FrontendCmd::MediaSetConfig { group, config } => {
            let Some(cfg) = app.try_state::<ConfigManager<R>>() else {
                return Err(config_unavailable());
            };
            let Some(g) = parse_media_group(&group) else {
                return Err(invalid_media_group());
            };
            cfg.set_media_group(g, config).map_err(|e| e.to_payload())?;
            Ok(Value::Null)
        }
        FrontendCmd::MediaSetApiKey { group, api_key } => {
            let Some(cfg) = app.try_state::<ConfigManager<R>>() else {
                return Err(config_unavailable());
            };
            let Some(g) = parse_media_group(&group) else {
                return Err(invalid_media_group());
            };
            // 空串 = 删除（与 ConfigSetProviderApiKey 同语义）；错误文案不回显密钥。
            // Some(文案) = 有一层问不到 ⇒ **光记日志不够**（评审批次 87 的 B1：那时弹窗正显示
            // "已从系统密钥链删除密钥"）⇒ 文案一并回给前端，由界面显示成 warning。
            let note = cfg
                .set_media_api_key(g, &api_key)
                .map_err(|e| e.to_payload())?;
            if let Some(n) = &note {
                crate::emit_log(&app, "warn", "MediaGen", n);
            }
            Ok(note.map(Value::String).unwrap_or(Value::Null))
        }
        FrontendCmd::MediaTestImage { group } => {
            let Some(cfg) = app.try_state::<ConfigManager<R>>() else {
                return Err(config_unavailable());
            };
            let g =
                parse_media_group(group.as_deref().unwrap_or("image")).unwrap_or(MediaGroup::Image);
            let cfg_for_test = cfg.media_group(g);
            let preset = cfg_for_test
                .preset_id
                .as_deref()
                .and_then(crate::media::config::preset_by_id);
            let endpoint = match cfg_for_test.resolve(preset, g, cfg.media_api_key(g).as_deref()) {
                Ok(e) => e,
                Err(e) => {
                    return Ok(serde_json::json!({
                        "ok": false, "message": e.to_string(), "errorKind": e.kind.retry_hint(),
                    }))
                }
            };
            // 最小真生成：1 张、1:1、1K 档（供应商最便宜形态）。prompt 刻意无信息量，
            // 不携带任何用户内容出网。
            let mut req = crate::media::types::MediaRequest::new(
                crate::media::types::MediaCapability::TextToImage,
                "a small red circle on a white background",
            );
            req.model = endpoint.model.clone();
            req.count = Some(1);
            req.aspect = Some(crate::media::types::AspectRatio::R1x1);
            req.tier = Some(crate::media::types::ResolutionTier::OneK);
            match crate::media::service::generate_images(&endpoint, &req).await {
                Ok(out) => {
                    let first = out.stored.first();
                    Ok(serde_json::json!({
                        "ok": true,
                        "message": format!(
                            "生成成功：{}（模型 {}，{} 字节）",
                            first.map(|s| format!("{}×{}", s.width.unwrap_or(0), s.height.unwrap_or(0))).unwrap_or_default(),
                            endpoint.model,
                            first.map(|s| s.bytes).unwrap_or(0),
                        ),
                        "model": endpoint.model,
                        "assets": out.stored.iter().map(|s| serde_json::json!({
                            "id": s.id, "mediaType": s.media_type, "bytes": s.bytes,
                            "width": s.width, "height": s.height,
                        })).collect::<Vec<_>>(),
                    }))
                }
                Err(e) => Ok(serde_json::json!({
                    "ok": false, "message": e.to_string(), "errorKind": e.kind.retry_hint(),
                    "retryable": e.retryable,
                })),
            }
        }
        FrontendCmd::MediaListTasks => Ok(serde_json::json!({
            "tasks": crate::media::video::list_live_tasks(),
        })),
        FrontendCmd::MediaCancelTask { task_id } => {
            // 幂等：已终态/不存在的任务返回 false，前端据此收起卡片而不是报错。
            // reason 只进台账与日志，不回显密钥（MediaTask 本身也不含任何凭据字段）。
            let cancelled = crate::media::video::cancel(&task_id, Some("用户从任务卡取消"));
            Ok(serde_json::json!({ "cancelled": cancelled }))
        }
        FrontendCmd::ImGetConfig => {
            let Some(cfg) = app.try_state::<ConfigManager<R>>() else {
                return Err(config_unavailable());
            };
            Ok(serde_json::to_value(crate::im::ImConfig::load(&cfg)).map_err(AppError::Serde)?)
        }
        FrontendCmd::ImGetChannelSecrets => {
            let Some(cfg) = app.try_state::<ConfigManager<R>>() else {
                return Err(config_unavailable());
            };
            Ok(
                serde_json::to_value(crate::im::ImChannelSecrets::load(&cfg))
                    .map_err(AppError::Serde)?,
            )
        }
        FrontendCmd::ProviderTestConnection {
            base_url,
            api_key,
            model_name,
            provider,
            provider_id,
        } => {
            // 共用探测管道（校验 → key 解析 → client），每步盯点日志见 prepare_llm_probe
            let (client, key, is_anthropic) = match prepare_llm_probe(
                &app,
                &base_url,
                &api_key,
                provider_id.as_deref(),
                &provider,
                Some(&model_name),
            )? {
                ProbePrep::Invalid { kind, message } => {
                    return Ok(
                        serde_json::json!({ "ok": false, "message": message, "errorKind": kind }),
                    )
                }
                ProbePrep::Ready {
                    client,
                    key,
                    is_anthropic,
                } => (client, key, is_anthropic),
            };
            let url = if is_anthropic {
                crate::ai_chat::provider::anthropic_messages_url(&base_url)
            } else {
                crate::ai_chat::provider::chat_completions_url(&base_url)
            };
            probe_log(&app, "info", &format!("端点 URL: POST {url}"));
            let body = serde_json::json!({
                "model": model_name,
                "max_tokens": 3,
                "messages": [{"role": "user", "content": "hi"}]
            });
            let req = apply_llm_auth(client.post(&url).json(&body), is_anthropic, &key);
            match req.send().await {
                Ok(resp) => {
                    let status = resp.status();
                    probe_log(&app, "info", &format!("测试连通性响应: HTTP {status}"));
                    if status.is_success() {
                        Ok(
                            serde_json::json!({"ok": true, "message": "连接成功", "errorKind": "none"}),
                        )
                    } else {
                        // 失败必须说清哪里错（2026-08-26）：分类 + 修复指引 + 原始响应摘要
                        let text = resp.text().await.unwrap_or_default();
                        let (kind, msg) =
                            classify_probe_failure(None, Some(status.as_u16()), &text);
                        probe_log(
                            &app,
                            "warn",
                            &format!("测试失败分类: kind={kind}, HTTP {status}"),
                        );
                        Ok(serde_json::json!({
                            "ok": false,
                            "message": format!("{msg}{}", probe_detail(&text)),
                            "errorKind": kind,
                        }))
                    }
                }
                Err(e) => {
                    let (kind, msg) = classify_probe_failure(Some(&e), None, "");
                    probe_log(&app, "warn", &format!("测试失败分类: kind={kind}, {e}"));
                    Ok(serde_json::json!({ "ok": false, "message": msg, "errorKind": kind }))
                }
            }
        }
        FrontendCmd::ProviderListModels {
            base_url,
            api_key,
            provider,
            provider_id,
        } => {
            let (client, key, is_anthropic) = match prepare_llm_probe(
                &app,
                &base_url,
                &api_key,
                provider_id.as_deref(),
                &provider,
                None,
            )? {
                ProbePrep::Invalid { kind, message } => {
                    return Ok(
                        serde_json::json!({ "ok": false, "message": message, "errorKind": kind }),
                    )
                }
                ProbePrep::Ready {
                    client,
                    key,
                    is_anthropic,
                } => (client, key, is_anthropic),
            };
            // OpenAI 兼容（openai/deepseek/custom/ollama）: {base}/models；
            // Anthropic: {base}/v1/models（limit=100 拉满分页上限）
            let url = if is_anthropic {
                crate::ai_chat::provider::anthropic_models_url(&base_url)
            } else {
                format!("{}/models", base_url.trim_end_matches('/'))
            };
            probe_log(&app, "info", &format!("端点 URL: GET {url}"));
            let req = apply_llm_auth(client.get(&url), is_anthropic, &key);
            match req.send().await {
                Ok(resp) => {
                    let status = resp.status();
                    let text = resp.text().await.unwrap_or_default();
                    probe_log(&app, "info", &format!("模型列表响应: HTTP {status}"));
                    if !status.is_success() {
                        // 失败必须说清哪里错（2026-08-26）：分类 + 修复指引 + 原始响应摘要
                        let (kind, msg) =
                            classify_probe_failure(None, Some(status.as_u16()), &text);
                        probe_log(
                            &app,
                            "warn",
                            &format!("获取模型失败分类: kind={kind}, HTTP {status}"),
                        );
                        return Ok(serde_json::json!({
                            "ok": false,
                            "message": format!("{msg}{}", probe_detail(&text)),
                            "errorKind": kind,
                        }));
                    }
                    let models = parse_model_ids(&text);
                    probe_log(&app, "info", &format!("解析出 {} 个模型", models.len()));
                    if models.is_empty() {
                        return Ok(serde_json::json!({
                            "ok": false,
                            "message": "该服务未提供可解析的模型列表（可能不支持 /models 接口）。请直接手动填写模型代码。",
                            "errorKind": "unknown",
                        }));
                    }
                    Ok(serde_json::json!({"ok": true, "models": models}))
                }
                Err(e) => {
                    let (kind, msg) = classify_probe_failure(Some(&e), None, "");
                    probe_log(&app, "warn", &format!("获取模型失败分类: kind={kind}, {e}"));
                    Ok(serde_json::json!({ "ok": false, "message": msg, "errorKind": kind }))
                }
            }
        }
        FrontendCmd::MotionAliasSet { model_id, aliases } => {
            let Some(cfg) = app.try_state::<ConfigManager<R>>() else {
                return Err(config_unavailable());
            };
            cfg.update(
                "motion_aliases",
                |mut all: HashMap<String, HashMap<String, String>>| {
                    all.insert(model_id, aliases);
                    Ok(all)
                },
            )?;
            Ok(Value::Null)
        }

        // ── Orchestrator ──
        FrontendCmd::OrchestratorSpawn {
            adapter_name,
            briefing,
        } => {
            use crate::orchestrator::commands::orchestrator_spawn;
            let app_for_pm = app.clone();
            let pm = app_for_pm.state::<crate::orchestrator::process_manager::ProcessManager>();
            let r = orchestrator_spawn(app, pm, adapter_name, briefing)
                .await
                .map_err(AppError::Internal)?;
            Ok(serde_json::to_value(r).map_err(AppError::Serde)?)
        }
        FrontendCmd::OrchestratorCancel { task_id } => {
            use crate::orchestrator::commands::orchestrator_cancel;
            orchestrator_cancel(
                app.state::<crate::orchestrator::process_manager::ProcessManager>(),
                task_id,
            )
            .await
            .map_err(AppError::Internal)?;
            Ok(Value::Null)
        }
        FrontendCmd::OrchestratorCollectResult {
            task_id,
            wait_timeout_secs,
        } => {
            use crate::orchestrator::commands::orchestrator_collect_result;
            let r = orchestrator_collect_result(
                app.state::<crate::orchestrator::process_manager::ProcessManager>(),
                task_id,
                wait_timeout_secs,
            )
            .await
            .map_err(AppError::Internal)?;
            Ok(serde_json::to_value(r).map_err(AppError::Serde)?)
        }
        FrontendCmd::OrchestratorListActive => {
            use crate::orchestrator::commands::orchestrator_list_active;
            let r = orchestrator_list_active(
                app.state::<crate::orchestrator::process_manager::ProcessManager>(),
            )
            .await
            .map_err(AppError::Internal)?;
            Ok(serde_json::to_value(r).map_err(AppError::Serde)?)
        }
        FrontendCmd::OrchestratorCleanupFinished => {
            use crate::orchestrator::commands::orchestrator_cleanup_finished;
            let n = orchestrator_cleanup_finished(
                app.state::<crate::orchestrator::process_manager::ProcessManager>(),
            )
            .await
            .map_err(AppError::Internal)?;
            Ok(Value::Number(n.into()))
        }
        FrontendCmd::OrchestratorListAgents => {
            let r = crate::orchestrator::commands::orchestrator_list_agents(
                app.clone(),
                app.state::<crate::orchestrator::process_manager::ProcessManager>(),
            )
            .await
            .map_err(AppError::Internal)?;
            Ok(serde_json::to_value(r).map_err(AppError::Serde)?)
        }
        FrontendCmd::OrchestratorGetRecord { task_id } => {
            let r = crate::orchestrator::commands::orchestrator_get_record(
                app.clone(),
                app.state::<crate::orchestrator::process_manager::ProcessManager>(),
                task_id,
            )
            .await
            .map_err(AppError::Internal)?;
            Ok(serde_json::to_value(r).map_err(AppError::Serde)?)
        }
        FrontendCmd::OrchestratorListRecords { limit } => {
            let r = crate::orchestrator::commands::orchestrator_list_records(app.clone(), limit)
                .await
                .map_err(AppError::Internal)?;
            Ok(serde_json::to_value(r).map_err(AppError::Serde)?)
        }
        FrontendCmd::OrchestratorReadTranscript { task_id, max_bytes } => {
            let r = crate::orchestrator::commands::orchestrator_read_transcript(
                app.clone(),
                task_id,
                max_bytes,
            )
            .await
            .map_err(AppError::Internal)?;
            Ok(Value::String(r))
        }
        FrontendCmd::OrchestratorOpenNative { task_id } => {
            let r = crate::orchestrator::commands::orchestrator_open_native(
                app.clone(),
                app.state::<crate::orchestrator::process_manager::ProcessManager>(),
                task_id,
            )
            .await
            .map_err(AppError::Internal)?;
            Ok(serde_json::to_value(r).map_err(AppError::Serde)?)
        }
        FrontendCmd::TryAcquireWriter { session_id } => {
            use crate::orchestrator::writer_coordinator::try_acquire_writer;
            let r = try_acquire_writer(
                app.state::<Mutex<crate::orchestrator::writer_coordinator::WriterCoordinator>>(),
                session_id,
            )
            .await
            .map_err(AppError::Internal)?;
            Ok(Value::String(r))
        }
        FrontendCmd::SetPending {
            session_id,
            payload,
        } => {
            use crate::orchestrator::writer_coordinator::set_pending;
            // B9: IPC 边界强类型校验后转回 Value 交 writer_coordinator（其内部只搬运，
            // release_writer 原样回传前端，故序列化保持 wire 零变化）
            let payload_value = serde_json::to_value(&payload).map_err(AppError::Serde)?;
            set_pending(
                app.state::<Mutex<crate::orchestrator::writer_coordinator::WriterCoordinator>>(),
                session_id,
                payload_value,
            )
            .await
            .map_err(AppError::Internal)?;
            Ok(Value::Null)
        }
        FrontendCmd::ReleaseWriter { session_id } => {
            use crate::orchestrator::writer_coordinator::release_writer;
            let r = release_writer(
                app.state::<Mutex<crate::orchestrator::writer_coordinator::WriterCoordinator>>(),
                session_id,
            )
            .await
            .map_err(AppError::Internal)?;
            Ok(serde_json::to_value(r).map_err(AppError::Serde)?)
        }
        FrontendCmd::ActiveWriterCount => {
            use crate::orchestrator::writer_coordinator::active_writer_count;
            let n = active_writer_count(
                app.state::<Mutex<crate::orchestrator::writer_coordinator::WriterCoordinator>>(),
            )
            .await
            .map_err(AppError::Internal)?;
            Ok(Value::Number(n.into()))
        }
        FrontendCmd::RunProjectCommand {
            cmd,
            cwd,
            timeout_secs,
        } => {
            use crate::orchestrator::commands::run_project_command;
            let r = run_project_command(cmd, cwd, timeout_secs)
                .await
                .map_err(AppError::Internal)?;
            Ok(r)
        }
        FrontendCmd::RunSimpleCommand {
            program,
            args,
            cwd,
            timeout_secs,
        } => {
            use crate::orchestrator::commands::run_simple_command;
            let r = run_simple_command(program, args, cwd, timeout_secs)
                .await
                .map_err(AppError::Internal)?;
            Ok(r)
        }

        // ── MCP ──
        FrontendCmd::GetAllMcpTools { workspace_path } => {
            // B4: ConfigManager 不可用 → MCP 配置为空，跳过枚举（返回空工具列表）
            let cfg = match app.try_state::<ConfigManager<R>>() {
                Some(mgr) => mgr.get_mcp_configs(),
                None => {
                    crate::emit_log(
                        &app,
                        "warn",
                        "MCP",
                        "ConfigManager 不可用，跳过 MCP 工具枚举",
                    );
                    Vec::new()
                }
            };
            let cache = app.state::<crate::config::McpToolCache>();
            // 枚举逻辑抽公共函数 agent_loop::enumerate_mcp_tools（stream.rs 注入段共用的
            // 自驱动发现），逐 server 容错：坏 server 记日志跳过，不再使整命令失败。
            let all =
                crate::runtime::agent_loop::enumerate_mcp_tools(&app, &cfg, &workspace_path).await;
            let key = crate::runtime::agent_loop::mcp_cache_key(&workspace_path, &cfg);
            let result_str = serde_json::to_string(&all).unwrap_or_else(|_| "[]".into());
            cache.set(key, result_str.clone());
            Ok(Value::String(result_str))
        }
        FrontendCmd::ExecuteMcpTool {
            tool_name,
            tool_args,
            workspace_path,
        } => {
            // B4: ConfigManager 不可用 → 配置为空，run_mcp_tool 返回"找不到工具"（降级）
            let cfg = match app.try_state::<ConfigManager<R>>() {
                Some(cm) => cm.get_mcp_configs(),
                None => {
                    crate::emit_log(
                        &app,
                        "warn",
                        "MCP",
                        "ConfigManager 不可用，无法读取 MCP 配置",
                    );
                    Vec::new()
                }
            };
            let r = crate::runtime::agent_loop::run_mcp_tool(
                &app,
                &cfg,
                &tool_name,
                &tool_args,
                &workspace_path,
                None, // 前端手动调用（MCP 面板）：走完整握手 + tools/list 兜底
            )
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?;
            Ok(Value::String(r))
        }

        // ── System ──
        FrontendCmd::TranscribeAudio { audio_b64 } => {
            use base64::Engine as _;
            let audio_bytes = base64::engine::general_purpose::STANDARD
                .decode(audio_b64.as_bytes())
                .map_err(|e| AppError::Internal(format!("音频 base64 解码失败: {e}")))?;
            let state = app.state::<crate::sherpa::SherpaState>();
            let result = crate::sherpa::stt_transcribe(state, audio_bytes).await?;
            // B3：SenseVoice 情绪标签随转写结果下发（前端映射 Live2D 表情预设）
            Ok(serde_json::json!({
                "text": result.text,
                "emotion": result.emotion,
            }))
        }
        FrontendCmd::FileExists { path } => {
            // B6 (S1 P1-1): 限 app_data_dir 前缀，防任意路径存在性 oracle。
            // 当前无真实调用方（仅 TauriIpcBridge.ts:73-74 接口定义），收紧无回归。
            let app_data = resolve_app_data_dir(&app)?;
            let path_buf = std::path::PathBuf::from(&path);
            if !crate::ai_chat::turn_persist::is_path_under(&app_data, &path_buf) {
                return Err(
                    AppError::Config("FileExists 路径必须在 app_data_dir 内".into()).into(),
                );
            }
            let exists = tokio::task::spawn_blocking(move || {
                std::fs::metadata(&path_buf)
                    .map(|m| m.is_file())
                    .unwrap_or(false)
            })
            .await
            .map_err(|e| AppError::Internal(format!("FileExists task failed: {e}")))?;
            Ok(Value::Bool(exists))
        }
        FrontendCmd::CopyToAppData { source, filename } => {
            // B1 (S1 P0-3): 防路径穿越 — filename 归一化为 file_name()，拒绝含
            // 分隔符 / `..` / 盘符冒号等任何非纯文件名的输入。
            let safe_name = std::path::Path::new(&filename)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if safe_name.is_empty() || safe_name != filename {
                return Err(AppError::Config("CopyToAppData: 非法的 filename".into()).into());
            }
            if safe_name.contains(['\\', '/', ':']) {
                return Err(AppError::Config("CopyToAppData: filename 含非法字符".into()).into());
            }
            // 数据根目录跟随 tauri.conf.json `identifier` 解析（与前端 appDataDir()
            // 同源），避免手拼 %APPDATA% + APP_DATA_DIR_NAME 在 identifier 改动时
            // 与前端静默漂移（audit A5，drift_guard 守护）。
            let app_data = resolve_app_data_dir(&app)?;
            let dest = app_data.join("backgrounds").join(&safe_name);
            let parent = dest
                .parent()
                .ok_or_else(|| AppError::Internal("Invalid destination path".into()))?
                .to_path_buf();
            let dest_copy = dest.clone();
            let src = source.clone();
            let copy_result = tokio::task::spawn_blocking(move || {
                // B1: source 必须存在且为普通文件（dialog 返回路径；拒绝目录/非文件）
                let src_meta = std::fs::metadata(&src)
                    .map_err(|e| AppError::Config(format!("CopyToAppData: 源文件不可读: {e}")))?;
                if !src_meta.is_file() {
                    return Err(AppError::Config(
                        "CopyToAppData: source 不是普通文件".into(),
                    ));
                }
                std::fs::create_dir_all(&parent)?;
                std::fs::copy(&src, &dest_copy)?;
                Ok::<(), AppError>(())
            })
            .await
            .map_err(|e| AppError::Internal(format!("CopyToAppData task failed: {e}")))?;
            copy_result?;
            Ok(Value::String(dest.to_string_lossy().to_string()))
        }
        FrontendCmd::ClearHubBackground { image_path } => {
            // 真正删除已保存的背景文件（与 CopyToAppData 同款 B1 门禁，S1 P0-3）。
            // 目录门禁：父目录必须恰为 <app_data>/backgrounds/，防路径穿越。
            let app_data = resolve_app_data_dir(&app)?;
            let backgrounds_dir = app_data.join("backgrounds");
            let target = std::path::Path::new(&image_path);
            if target
                .parent()
                .map(|p| p != backgrounds_dir.as_path())
                .unwrap_or(true)
            {
                return Err(AppError::Config(
                    "ClearHubBackground: 路径不在 backgrounds 目录内".into(),
                )
                .into());
            }
            // 文件名门禁：仅允许本应用生成的 hub_bg.* 命名。
            // 两种前缀都放行：`hub_bg.<时间戳>.<ext>`（当前前端 ThemeSettings 生成）
            // 与 `hub_bg_<时间戳>.<ext>`（旧前缀，门禁曾只认 `hub_bg.` 导致存量文件删不掉）。
            let fname = target
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if fname.is_empty() || !(fname.starts_with("hub_bg.") || fname.starts_with("hub_bg_")) {
                return Err(AppError::Config("ClearHubBackground: 非法文件名".into()).into());
            }
            // IO 不进 IPC 线程（限制 26），NotFound 视为幂等成功（返回 false）。
            let target_copy = target.to_path_buf();
            let removed =
                tokio::task::spawn_blocking(move || match std::fs::remove_file(&target_copy) {
                    Ok(()) => Ok(true),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
                    Err(e) => Err(AppError::Internal(format!("删除背景文件失败: {e}"))),
                })
                .await
                .map_err(|e| AppError::Internal(format!("ClearHubBackground task failed: {e}")))?;
            Ok(Value::Bool(removed?))
        }
        FrontendCmd::DeleteModelFolder { dir_name } => {
            // 真正删除 models 下的模型目录（与 ClearHubBackground 同款 B1 门禁）。
            // 目录名门禁：必须是单一目录名（无分隔符/..），防路径穿越。
            let name_path = std::path::Path::new(&dir_name);
            let is_flat_dir_name = !dir_name.is_empty()
                && name_path
                    .file_name()
                    .map(|n| n.to_string_lossy() == dir_name.as_str())
                    .unwrap_or(false);
            if !is_flat_dir_name {
                return Err(AppError::Config("DeleteModelFolder: 非法目录名".into()).into());
            }
            let app_data = resolve_app_data_dir(&app)?;
            let models_dir = app_data.join("models");
            let target = models_dir.join(&dir_name);
            // 父目录门禁：目标父目录必须恰为 <app_data>/models/。
            if target
                .parent()
                .map(|p| p != models_dir.as_path())
                .unwrap_or(true)
            {
                return Err(
                    AppError::Config("DeleteModelFolder: 路径不在 models 目录内".into()).into(),
                );
            }
            // IO 不进 IPC 线程（限制 26），NotFound 视为幂等成功（返回 false）。
            let target_copy = target.clone();
            let removed =
                tokio::task::spawn_blocking(move || match std::fs::remove_dir_all(&target_copy) {
                    Ok(()) => Ok(true),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
                    Err(e) => Err(AppError::Internal(format!("删除模型目录失败: {e}"))),
                })
                .await
                .map_err(|e| AppError::Internal(format!("DeleteModelFolder task failed: {e}")))?;
            Ok(Value::Bool(removed?))
        }
        FrontendCmd::AttachmentsCopy { source_path } => {
            // 附件复制（B12 / 前端 src/api/fs.ts attachmentsCopy）。
            // 目标：app_data_dir()/attachments/<uuid>.<原扩展名>。唯一名由 uuid 生成
            // （Cargo.toml 已含 uuid v4 依赖，不新增），来源是 dialog 选中的任意路径，
            // 目标名不含用户输入 → 无路径穿越面。复用 CopyToAppData 骨架
            // （spawn_blocking + 源文件校验，限制#26 DB/IO 不进 IPC 线程）。
            let app_data = resolve_app_data_dir(&app)?;
            let dest_dir = app_data.join("attachments");
            let src = std::path::PathBuf::from(&source_path);
            // 保留原扩展名（供前端按类型展示/预览）；无扩展名则仅 uuid。
            let ext = src
                .extension()
                .map(|e| e.to_string_lossy().into_owned())
                .filter(|e| !e.is_empty());
            let unique = uuid::Uuid::new_v4().to_string();
            let file_name = match &ext {
                Some(e) => format!("{unique}.{e}"),
                None => unique,
            };
            let dest = dest_dir.join(&file_name);
            let dest_dir_copy = dest_dir.clone();
            let dest_copy = dest.clone();
            let src_copy = src.clone();
            let copy_result = tokio::task::spawn_blocking(move || {
                let src_meta = std::fs::metadata(&src_copy)
                    .map_err(|e| AppError::Config(format!("AttachmentsCopy: 源文件不可读: {e}")))?;
                if !src_meta.is_file() {
                    return Err(AppError::Config(
                        "AttachmentsCopy: source 不是普通文件".into(),
                    ));
                }
                std::fs::create_dir_all(&dest_dir_copy)?;
                std::fs::copy(&src_copy, &dest_copy)?;
                Ok::<(), AppError>(())
            })
            .await
            .map_err(|e| AppError::Internal(format!("AttachmentsCopy task failed: {e}")))?;
            copy_result?;
            Ok(Value::String(dest.to_string_lossy().to_string()))
        }
        FrontendCmd::ImageAdmit { source_path } => {
            // 图片统一入场（对齐 harness 规范化附件层）：读源 → image_store::admit
            // （规范化 + content-addressed 持久化）。与 AttachmentsCopy 同骨架：
            // 任意路径来源（dialog 选中），spawn_blocking 承载解码/IO（限制#26）。
            let app_data = resolve_app_data_dir(&app)?;
            let src = std::path::PathBuf::from(&source_path);
            let src_copy = src.clone();
            let admit_result = tokio::task::spawn_blocking(move || {
                let src_meta = std::fs::metadata(&src_copy)
                    .map_err(|e| AppError::Config(format!("ImageAdmit: 源文件不可读: {e}")))?;
                if !src_meta.is_file() {
                    return Err(AppError::Config("ImageAdmit: source 不是普通文件".into()));
                }
                if src_meta.len() > 20 * 1024 * 1024 {
                    return Err(AppError::Config("ImageAdmit: 源图片超过 20MB 上限".into()));
                }
                let bytes = std::fs::read(&src_copy)
                    .map_err(|e| AppError::Config(format!("ImageAdmit: 读取失败: {e}")))?;
                // 存储根幂等初始化（正常路径由 app setup 先行完成）
                crate::ai_chat::tools::image_store::init_root(&app_data);
                let r = crate::ai_chat::tools::image_store::admit(&bytes)
                    .map_err(|e| AppError::Config(format!("ImageAdmit: {e}")))?;
                Ok::<serde_json::Value, AppError>(serde_json::json!({
                    "id": r.id,
                    "path": r.path.to_string_lossy(),
                    "mediaType": r.media_type,
                    "bytes": r.bytes,
                    "width": r.width,
                    "height": r.height,
                }))
            })
            .await
            .map_err(|e| AppError::Internal(format!("ImageAdmit task failed: {e}")))?;
            Ok(admit_result?)
        }
        FrontendCmd::ImageRefPath { id } => {
            // 图片引用解析（前端渲染历史消息标记）：bucket 目录扫描，只读。
            let app_data = resolve_app_data_dir(&app)?;
            let id_copy = id.clone();
            let resolved = tokio::task::spawn_blocking(move || {
                crate::ai_chat::tools::image_store::init_root(&app_data);
                Ok::<serde_json::Value, AppError>(
                    match crate::ai_chat::tools::image_store::ref_path(&id_copy) {
                        Some((path, media_type)) => serde_json::json!({
                            "path": path.to_string_lossy(),
                            "mediaType": media_type,
                        }),
                        None => Value::Null,
                    },
                )
            })
            .await
            .map_err(|e| AppError::Internal(format!("ImageRefPath task failed: {e}")))?;
            Ok(resolved?)
        }
        FrontendCmd::TtsSynthesize { text, emotion } => {
            let Some(cfg) = app.try_state::<ConfigManager<R>>() else {
                return Err(config_unavailable());
            };
            let out = crate::tts::tts_synthesize(
                text,
                emotion,
                cfg,
                app.state::<crate::sherpa::SherpaState>(),
            )
            .await
            .map_err(AppError::Internal)?;
            // 音频字节 IPC 改 base64 返回（2026-08-24）：与 TranscribeAudio 入向同因
            //（Vec<u8> → JSON number[] 膨胀 3-5x）；与 ttsTestVoice 的返回形态统一。
            // 2026-09-20 起扩展为 { audioBase64, volumes, sliceMs }：口型音量数组
            // 由 Rust 计算（D1：前端不再有 AnalyserNode 特征提取路径）。
            use base64::Engine as _;
            Ok(serde_json::json!({
                "audioBase64": base64::engine::general_purpose::STANDARD.encode(&out.audio),
                "volumes": out.volumes,
                "sliceMs": out.slice_ms,
            }))
        }
        FrontendCmd::TtsTestVoice { config } => {
            // S1 P1-2：settings 窗口 http scope 只放行 openai.com，前端 fetch 直连
            // GPT-SoVITS/MiMo 必被拦截；测试请求整体迁到 Rust 共享 client 发出。
            let b64 = crate::tts::tts_test_voice(config)
                .await
                .map_err(|e| e.to_payload())?;
            Ok(Value::String(b64))
        }
        FrontendCmd::TtsHotSwitchModel {
            api_url,
            gpt_weight_path,
            sovits_weight_path,
        } => {
            crate::tts::tts_hot_switch_model(api_url, gpt_weight_path, sovits_weight_path)
                .await
                .map_err(|e| e.to_payload())?;
            Ok(Value::Null)
        }
        FrontendCmd::ClearAllData => {
            // 2026-12-03：Anima 清除放在**最前**且错误上抛（原实现在最后用 `let _ =` 吞掉结果 → 前端收到「成功」
            // 照样删聊天表，记忆库却没清；假成功）。clear_all 单事务，失败 = 一条都没删且配置/密钥还没动，可直接重试。
            // AnimaState 可能未 manage（初始化失败）——用 try_state 优雅降级。
            if let Some(anima_state) = app.try_state::<crate::anima::commands::AnimaState>() {
                let conn = anima_state.conn.clone();
                let mood = anima_state.mood.clone();
                // v1.7 向量索引同步：clear_all 清空 anima 表 → 索引一并清空（置 dirty 惰性重建）
                let ann = anima_state.ann.clone();
                tokio::task::spawn_blocking(move || -> Result<(), AppError> {
                    let guard = conn.lock();
                    crate::anima::repository::clear_all(&guard).map_err(AppError::Db)?;
                    ann.write().clear();
                    drop(guard);
                    // 与 anima_clear_all 对齐：清库后内存心境一并回到基线
                    mood.reset();
                    Ok(())
                })
                .await
                .map_err(|e| {
                    AppError::Internal(format!("ClearAllData anima clear task failed: {e}"))
                })??;
                crate::anima::graph::emit_graph_changed(&app);
            }
            // B4: ConfigManager 可能未初始化（from_app 失败降级）——跳过配置/密钥清理，
            // 其余清理（遗留旧库 / memory/ 目录）照常执行，不因配置缺失阻断。
            if let Some(cfg) = app.try_state::<ConfigManager<R>>() {
                // 限制 66: 一键清除须同时清理 OS 钥匙串中的 provider API key
                let provider_ids: Vec<String> = cfg
                    .get_providers()
                    .into_iter()
                    .map(|p| p.id.clone())
                    .collect();
                cfg.clear_all()?;
                for pid in provider_ids {
                    let _ = crate::keyring::log_revocation(
                        &app,
                        &pid,
                        "ClearAllData",
                        crate::keyring::KeychainManager::delete_api_key(&pid),
                    );
                }
            } else {
                crate::emit_log(
                    &app,
                    "warn",
                    "ClearAllData",
                    "配置存储不可用（ConfigManager 初始化失败），跳过配置与密钥清理",
                );
            }
            // 用户决策(2026-08-06): 一键清除须彻底删除遗留旧库 yeli_memory.db 及全部
            // .bak 备份（含旧版对话历史）。命名与 Database.ts ensureMerged 的备份名
            // (yeli_memory.db.bak-<ts>) 必须保持同步。best-effort: 失败仅日志，不阻断清除。
            // 数据根目录跟随 tauri.conf.json `identifier` 解析（与前端 appDataDir()
            // 同源）；在 spawn_blocking 之前解析出路径再 move 进闭包。
            let legacy_root = resolve_app_data_dir(&app)?;
            let legacy_clean = tokio::task::spawn_blocking(move || {
                if legacy_root.is_dir() {
                    for entry in std::fs::read_dir(&legacy_root)?.flatten() {
                        let name = entry.file_name().to_string_lossy().into_owned();
                        if (name == crate::LEGACY_MEMORY_DB_FILE
                            || name.starts_with(crate::LEGACY_BACKUP_PREFIX))
                            && entry.path().is_file()
                        {
                            crate::fs_discard::remove_file_logged(&entry.path(), "遗留旧库");
                        }
                    }
                }
                Ok::<(), std::io::Error>(())
            })
            .await
            .map_err(|e| {
                AppError::Internal(format!("ClearAllData legacy cleanup task failed: {e}"))
            })?;
            if let Err(e) = legacy_clean {
                crate::emit_log(
                    &app,
                    "warn",
                    "ClearAllData",
                    &format!("遗留旧库清理失败: {}", e),
                );
            }
            // A1 (R8.4.2): 一键清除须递归删除 memory/ 目录（含子目录与 persona 文件），
            // 否则首次 searchMemory 的 syncStaleFiles 会重新索引残留 .md → 记忆复活。
            // 默认按"一键清除=全删"处理（AUDIT 待决策项 4 默认全删，保留人设需另加白名单）。
            let memory_root = resolve_app_data_dir(&app)?.join("memory");
            let memory_clean = tokio::task::spawn_blocking(move || {
                if memory_root.is_dir() {
                    std::fs::remove_dir_all(&memory_root)?;
                }
                Ok::<(), std::io::Error>(())
            })
            .await
            .map_err(|e| {
                AppError::Internal(format!("ClearAllData memory cleanup task failed: {e}"))
            })?;
            if let Err(e) = memory_clean {
                crate::emit_log(
                    &app,
                    "warn",
                    "ClearAllData",
                    &format!("memory/ 目录清理失败: {}", e),
                );
            }
            Ok(Value::Null)
        }
        FrontendCmd::VoiceGetStatus => {
            // B4: ConfigManager 未初始化时回退默认引擎（sherpa-onnx），不阻断状态查询
            let engine: String = app
                .try_state::<ConfigManager<R>>()
                .and_then(|cfg| cfg.get("voice.engine"))
                .unwrap_or_else(|| "sherpa-onnx".into());
            let s = app.state::<crate::sherpa::SherpaState>();
            let status = serde_json::json!({
                "engine": engine,
                "initStatus": s.init_status.load(Ordering::Relaxed),
                "error": s.init_error.lock().await.clone(),
            });
            Ok(status)
        }
        FrontendCmd::SetClickThrough { enabled } => {
            // L3-1: 只作用于 deskpet 自身 —— 此前同时设 hub+deskpet，光标落在桌宠空白处
            // 会把 hub 置为点击穿透（hub UI 全死），且穿透窗口收不到 mousemove 无法翻转回
            // isHit（自锁到重启）。点击穿透是桌宠专属语义，hub 不应被桌面宠物控制。
            if let Some(w) = app.get_webview_window("deskpet") {
                let _ = w.set_ignore_cursor_events(enabled);
            }
            Ok(Value::Null)
        }

        // ── 插件系统（2026-08-18）──
        FrontendCmd::PluginList => {
            let pm = app
                .try_state::<std::sync::Arc<crate::plugins::PluginManager>>()
                .ok_or_else(|| AppError::Internal("插件系统不可用".into()))?;
            let app_data = resolve_app_data_dir(&app)?;
            let list = pm.list(&app, &app_data);
            // 权限字典随列表下发（单一真相源：前端审批面板不再维护镜像）
            let known_perms: serde_json::Map<String, Value> =
                crate::plugins::permission::KNOWN_PERMISSIONS
                    .iter()
                    .map(|(k, v)| (k.to_string(), Value::String(v.to_string())))
                    .collect();
            Ok(serde_json::json!({
                "plugins": list,
                "knownPermissions": known_perms,
            }))
        }
        FrontendCmd::PluginInstallFromDir { source_dir } => {
            // install_from_dir 是无状态关联函数（复制目录 + manifest 校验），无需 manager 实例
            let app_data = resolve_app_data_dir(&app)?;
            let manifest = crate::plugins::PluginManager::install_from_dir(
                &app_data,
                std::path::Path::new(&source_dir),
            )
            .map_err(AppError::Internal)?;
            Ok(serde_json::to_value(manifest).unwrap_or(Value::Null))
        }
        FrontendCmd::PluginApprove {
            plugin_id,
            permissions,
        } => {
            let pm = app
                .try_state::<std::sync::Arc<crate::plugins::PluginManager>>()
                .ok_or_else(|| AppError::Internal("插件系统不可用".into()))?;
            let app_data = resolve_app_data_dir(&app)?;
            pm.approve(&app, &app_data, &plugin_id, &permissions)
                .await
                .map_err(AppError::Internal)?;
            Ok(Value::Null)
        }
        FrontendCmd::PluginSetEnabled { plugin_id, enabled } => {
            let pm = app
                .try_state::<std::sync::Arc<crate::plugins::PluginManager>>()
                .ok_or_else(|| AppError::Internal("插件系统不可用".into()))?;
            let app_data = resolve_app_data_dir(&app)?;
            pm.set_enabled(&app, &app_data, &plugin_id, enabled)
                .await
                .map_err(AppError::Internal)?;
            Ok(Value::Null)
        }
        FrontendCmd::PluginUninstall { plugin_id } => {
            let pm = app
                .try_state::<std::sync::Arc<crate::plugins::PluginManager>>()
                .ok_or_else(|| AppError::Internal("插件系统不可用".into()))?;
            let app_data = resolve_app_data_dir(&app)?;
            pm.uninstall(&app, &app_data, &plugin_id)
                .await
                .map_err(AppError::Internal)?;
            Ok(Value::Null)
        }

        // ── PTY 终端（2026-08-18）：控制面 RPC；数据面走 terminal://output 事件 ──
        FrontendCmd::PtySpawn {
            prefer_shell,
            cwd,
            cols,
            rows,
        } => {
            let pty = app
                .try_state::<crate::shell_env::PtyService>()
                .ok_or_else(|| AppError::Internal("终端服务不可用".into()))?;
            let info = pty
                .spawn(
                    &app,
                    prefer_shell.as_deref(),
                    cwd.as_deref(),
                    cols.max(2),
                    rows.max(1),
                )
                .await
                .map_err(AppError::Internal)?;
            Ok(serde_json::to_value(info).unwrap_or(Value::Null))
        }
        FrontendCmd::PtyWrite { id, data } => {
            let pty = app
                .try_state::<crate::shell_env::PtyService>()
                .ok_or_else(|| AppError::Internal("终端服务不可用".into()))?;
            pty.write(&id, &data).await.map_err(AppError::Internal)?;
            Ok(Value::Null)
        }
        FrontendCmd::PtyResize { id, cols, rows } => {
            let pty = app
                .try_state::<crate::shell_env::PtyService>()
                .ok_or_else(|| AppError::Internal("终端服务不可用".into()))?;
            pty.resize(&id, cols.max(2), rows.max(1))
                .await
                .map_err(AppError::Internal)?;
            Ok(Value::Null)
        }
        FrontendCmd::PtyKill { id } => {
            let pty = app
                .try_state::<crate::shell_env::PtyService>()
                .ok_or_else(|| AppError::Internal("终端服务不可用".into()))?;
            pty.kill(&id).await.map_err(AppError::Internal)?;
            pty.evict_exited().await;
            Ok(Value::Null)
        }
        FrontendCmd::PtyList => {
            let pty = app
                .try_state::<crate::shell_env::PtyService>()
                .ok_or_else(|| AppError::Internal("终端服务不可用".into()))?;
            let list = pty.list().await;
            Ok(serde_json::to_value(list).unwrap_or(Value::Null))
        }
        FrontendCmd::PtyReadFrom { id, cursor } => {
            let pty = app
                .try_state::<crate::shell_env::PtyService>()
                .ok_or_else(|| AppError::Internal("终端服务不可用".into()))?;
            let (base, data) = pty
                .read_from(&id, cursor)
                .await
                .map_err(AppError::Internal)?;
            Ok(serde_json::json!({
                "base": base,
                "cursor": base + data.len(),
                // lossy：xterm.js 容忍断 UTF-8 的替换字符（与 reader 线程同策略）
                "data": String::from_utf8_lossy(&data).into_owned(),
            }))
        }

        // ── 线程管理（runtime/app_server.rs 透传层直调; UI 消费方待建）──
        // ListThreads: 返回 StoredThread[]（camelCase wire; codex thread/list 的 yeli 简化
        // ——无分页/过滤，仅 include_archived 开关）。
        FrontendCmd::ListThreads { include_archived } => {
            let runtime = app
                .try_state::<crate::runtime::app_server::RuntimeState>()
                .ok_or_else(|| AppError::Internal("运行时未初始化".into()))?;
            let threads = runtime
                .inner()
                .list_threads(include_archived)
                .await
                .map_err(AppError::Internal)?;
            Ok(serde_json::to_value(threads).unwrap_or(Value::Array(vec![])))
        }
        // ThreadStatusSnapshot: 活跃线程状态观测（无活跃线程 → null，非错误）。
        FrontendCmd::ThreadStatusSnapshot { session_id } => {
            let runtime = app
                .try_state::<crate::runtime::app_server::RuntimeState>()
                .ok_or_else(|| AppError::Internal("运行时未初始化".into()))?;
            let snapshot = runtime.inner().thread_status_snapshot(&session_id).await;
            Ok(serde_json::to_value(snapshot).unwrap_or(Value::Null))
        }
        // ForkSessionThread: reference-backed 分叉（返回新 thread_id; codex thread/fork）。
        FrontendCmd::ForkSessionThread {
            source_session_id,
            new_session_id,
            boundary,
        } => {
            let runtime = app
                .try_state::<crate::runtime::app_server::RuntimeState>()
                .ok_or_else(|| AppError::Internal("运行时未初始化".into()))?;
            let thread_id = runtime
                .inner()
                .fork_session_thread(&app, &source_session_id, &new_session_id, boundary)
                .await
                .map_err(AppError::Internal)?;
            Ok(Value::String(thread_id))
        }
    }
}

/// Merge apiKey from old TTS config entries when frontend sends empty apiKey.
/// Frontend can't read apiKey (SENSITIVE_KEY blocks it), so unedited entries arrive with empty apiKey.
/// Preserve the old key for entries with matching id.
fn merge_tts_api_keys(old_list: Vec<Value>, new_list: Vec<Value>) -> Vec<Value> {
    new_list
        .into_iter()
        .map(|mut entry| {
            if let Some(obj) = entry.as_object_mut() {
                let new_key = obj.get("apiKey").and_then(|v| v.as_str()).unwrap_or("");
                if new_key.is_empty() {
                    let id = obj.get("id").and_then(|v| v.as_str()).unwrap_or("");
                    if let Some(old) = old_list
                        .iter()
                        .find(|e| e.get("id").and_then(|v| v.as_str()) == Some(id))
                    {
                        if let Some(old_key) = old.get("apiKey").and_then(|v| v.as_str()) {
                            if !old_key.is_empty() {
                                obj.insert(
                                    "apiKey".to_string(),
                                    Value::String(old_key.to_string()),
                                );
                            }
                        }
                    }
                }
            }
            entry
        })
        .collect()
}

/// Restore real env values that were masked by `mask_mcp_envs` (S1 P2-2):
/// the non-collidable `__YELI_MASK__<hash>` placeholder echoed back by the
/// frontend is replaced with the previously stored value (matched by config
/// `name`); real env values are kept untouched. Unknown masked keys (mask
/// present but no prior value) are cleared to empty to avoid persisting a
/// literal placeholder.
///
/// B11 修复 (2026-08-06)：McpPanel.vue 重命名卡片只改 `name`，env 仍是掩码占位符。
/// 若仍按 `name` 匹配 → 新 name 无旧 base → 占位符原样落库 → env/token 永久丢失。
/// 兜底：name 失配时用**掩码 key 集签名**反查旧配置（掩码占位符由 env key 哈希生成，
/// 重命名不改变 env → key 集可唯一识别被重命名的旧 item），在新 name 下恢复真实值。
/// 仍找不到来源的占位符一律清空（不落库占位符），与 S1 P2-2 既有策略保持一致。
fn merge_mcp_envs(old_list: Vec<Value>, new_list: Vec<Value>) -> Vec<Value> {
    let mask_prefix = crate::config::MASK_PREFIX;
    new_list
        .into_iter()
        .enumerate()
        .map(|(new_idx, mut item)| {
            let name = item
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if let Some(Value::Object(map)) = item.get_mut("env") {
                // 主匹配：按 config name 找旧 env（原逻辑）。
                let mut old_env = old_list
                    .iter()
                    .find(|e| e.get("name").and_then(|v| v.as_str()) == Some(name.as_str()))
                    .and_then(|e| e.get("env"))
                    .and_then(|e| e.as_object());
                // B11 兜底：name 失配 = 卡片被重命名（env 掩码占位符未变）。
                if old_env.is_none() {
                    old_env = find_old_env_by_mask_signature(&old_list, map, new_idx);
                }
                if let Some(old_env) = old_env {
                    for (k, v) in map.iter_mut() {
                        let is_mask = v
                            .as_str()
                            .map(|s| s.starts_with(mask_prefix))
                            .unwrap_or(false);
                        if is_mask {
                            if let Some(real) = old_env.get(k) {
                                *v = real.clone();
                            } else {
                                *v = Value::String(String::new());
                            }
                        }
                    }
                } else {
                    // 无任何旧 env 来源：禁止占位符原样落库（真实值不受影响）。
                    for v in map.values_mut() {
                        if v.as_str()
                            .map(|s| s.starts_with(mask_prefix))
                            .unwrap_or(false)
                        {
                            *v = Value::String(String::new());
                        }
                    }
                }
            }
            item
        })
        .collect()
}

/// B11 重命名兜底匹配：旧列表中哪个 item 的 env key 与当前 item 的掩码 key 集重合最多。
/// 掩码占位符 `__YELI_MASK__<hash(key)>` 由 env key 决定，重命名不改变 env →
/// 用 key 集签名识别被重命名的旧配置。取最高分；同分时优先同下标（重命名保持数组顺序），
/// 其次保持旧列表先后顺序（确定性）。无候选（掩码 key 集为空 / 无重合）返回 None。
fn find_old_env_by_mask_signature<'a>(
    old_list: &'a [Value],
    new_map: &serde_json::Map<String, Value>,
    new_idx: usize,
) -> Option<&'a serde_json::Map<String, Value>> {
    let mask_prefix = crate::config::MASK_PREFIX;
    let masked_keys: Vec<&str> = new_map
        .iter()
        .filter(|(_, v)| {
            v.as_str()
                .map(|s| s.starts_with(mask_prefix))
                .unwrap_or(false)
        })
        .map(|(k, _)| k.as_str())
        .collect();
    if masked_keys.is_empty() {
        return None;
    }
    let mut best: Option<(usize, usize)> = None; // (score, old_idx)
    for (i, e) in old_list.iter().enumerate() {
        let Some(old_env) = e.get("env").and_then(|e| e.as_object()) else {
            continue;
        };
        let score = masked_keys
            .iter()
            .filter(|k| old_env.contains_key(**k))
            .count();
        if score == 0 {
            continue;
        }
        let better = match best {
            None => true,
            Some((bs, bi)) => score > bs || (score == bs && i == new_idx && bi != new_idx),
        };
        if better {
            best = Some((score, i));
        }
    }
    best.and_then(|(_, i)| {
        old_list
            .get(i)
            .and_then(|e| e.get("env"))
            .and_then(|e| e.as_object())
    })
}

/// B5（回归修复 2026-08-06）：ProviderTestConnection 的 base_url 格式校验。
/// 上一轮 B5 把回环/私网一刀切拒绝，误伤了内置 Ollama 预设
/// （AiProviderSettings.vue:15 `http://localhost:11434/v1`）——「测试连通性」必然失败。
///
/// 修复：**放行用户自配置端点指向 loopback 与 RFC1918 私网**（Ollama/本地推理，
/// 这是自配置端点，SSRF 面收敛可接受），保留 scheme 与格式校验，继续拒绝：
/// - 非 http/https scheme
/// - 空主机 / 畸形 URL（parse 失败）
/// - 无法路由的保留地址（链路本地 169.254/fe80::、未指定 0.0.0.0/::、广播 255.255.255.255，
///   IPv6 unique-local fc00::/7）——这些不是合法 LLM 端点
fn validate_llm_base_url(base_url: &str) -> Result<(), String> {
    let url = reqwest::Url::parse(base_url).map_err(|e| format!("base_url 不是合法 URL: {e}"))?;
    match url.scheme() {
        "http" | "https" => {}
        s => return Err(format!("base_url scheme 必须是 http/https，当前: {s}")),
    }
    let host = url.host_str().unwrap_or("");
    if host.is_empty() {
        return Err("base_url 缺少主机".into());
    }
    // host_str() 对 IPv6 字面量带方括号（[::1]），去括号后再解析
    let ip_host = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = ip_host.parse::<std::net::IpAddr>() {
        let blocked = match ip {
            std::net::IpAddr::V4(v4) => {
                // 放行 loopback（127.0.0.0/8）与 RFC1918 私网（10/8, 172.16/12, 192.168/16）
                v4.is_link_local() // 169.254/16
                    || v4.is_unspecified() // 0.0.0.0
                    || v4.is_broadcast() // 255.255.255.255
            }
            std::net::IpAddr::V6(v6) => {
                // 放行 ::1；仍拒绝无法路由的 IPv6 保留地址
                v6.is_unspecified() // ::
                    || v6.is_unique_local() // fc00::/7
                    || v6.is_unicast_link_local() // fe80::/10
            }
        };
        if blocked {
            return Err(format!("base_url 不允许指向保留/链路本地地址: {host}"));
        }
    }
    Ok(())
}

/// 探测链路盯点日志：数据每经过一步即输出到 Console（yeli-broadcast-log），
/// emit_log 内部 sanitize_log_message 二次脱敏，且此处绝不打印 api_key 明文。
fn probe_log<R: tauri::Runtime>(app: &tauri::AppHandle<R>, level: &str, msg: &str) {
    crate::emit_log(app, level, "ProviderProbe", msg);
}

/// LLM 出站请求鉴权头：Anthropic → x-api-key + version；OpenAI 兼容 → Bearer。
/// 空 key（本地端点免鉴权）不加头。
fn apply_llm_auth(
    req: reqwest::RequestBuilder,
    is_anthropic: bool,
    key: &str,
) -> reqwest::RequestBuilder {
    if is_anthropic {
        req.header("x-api-key", key)
            .header("anthropic-version", "2023-06-01")
    } else if !key.is_empty() {
        req.header("Authorization", format!("Bearer {key}"))
    } else {
        req
    }
}

/// ProviderTestConnection / ProviderListModels 共用前置管道（合并两 handler 的重复数据流）：
/// wire 入参 → base_url 校验 → key 解析 → client 构建，每步盯点日志。
enum ProbePrep {
    Ready {
        client: reqwest::Client,
        key: String,
        is_anthropic: bool,
    },
    /// 用户可修复错误（畸形 URL / 缺 key）→ handler 转 ok:false 直达呈现。
    /// kind 与 classify_probe_failure 同域（2026-08-26 上架体验：错误必须说清楚哪里错）。
    Invalid { kind: &'static str, message: String },
}

fn prepare_llm_probe<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    base_url: &str,
    api_key: &str,
    provider_id: Option<&str>,
    provider: &str,
    model_name: Option<&str>,
) -> Result<ProbePrep, ErrorPayload> {
    // 步骤 1：wire 入参落地（key 只输出来源，不输出值）
    probe_log(
        app,
        "info",
        &format!(
            "收到请求: base_url={base_url}, provider={provider}, provider_id={provider_id:?}, model={model_name:?}, key={}",
            if api_key.is_empty() { "后端解析" } else { "输入框直传" }
        ),
    );
    // 步骤 2：base_url 格式校验（防 SSRF）
    if let Err(msg) = validate_llm_base_url(base_url) {
        probe_log(app, "warn", &format!("base_url 校验失败: {msg}"));
        return Ok(ProbePrep::Invalid {
            kind: "base_url",
            message: format!(
                "Base URL 问题：{msg}。请检查地址格式（如 https://api.deepseek.com/v1）。"
            ),
        });
    }
    probe_log(app, "info", "base_url 校验通过");
    // 步骤 3：key 解析（provider_id 精确命中已保存引擎；命中详情见 resolve_llm_api_key 内日志）
    let key = match resolve_llm_api_key(app, api_key, provider_id, provider, base_url) {
        Ok(k) => k,
        // AUTH_ERROR（缺 key/key 链读取失败）→ ok:false 呈现；
        // CONFIG_UNAVAILABLE（配置存储不可用）→ 保持 Err 走前端降级通道
        Err(e) if e.code == "AUTH_ERROR" => {
            probe_log(app, "warn", &format!("key 解析失败: {}", e.message));
            return Ok(ProbePrep::Invalid {
                kind: "api_key",
                message: format!("API Key 问题：{}", e.message),
            });
        }
        Err(e) => return Err(e),
    };
    probe_log(
        app,
        "info",
        &format!(
            "key 解析: {}",
            if key.is_empty() {
                "空（本地端点免鉴权）"
            } else {
                "已取得"
            }
        ),
    );
    // 步骤 4：构建出站 client（30s 超时）
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| AppError::Internal(e.to_string()))?;
    Ok(ProbePrep::Ready {
        client,
        key,
        is_anthropic: crate::ai_chat::provider::is_anthropic(provider),
    })
}

/// key 解析的 provider 定位（纯函数，可单测）：
/// 1. provider_id 精确匹配（新 wire，编辑已保存引擎的主路径——多同类型引擎间唯一）；
///    匹配不到**不回退**类型匹配（新建引擎不得误用同类型旧引擎的 key）。
/// 2. 仅当未传 provider_id（旧 wire）才按 provider（类型名或历史 id）回退取第一个匹配。
fn find_provider_for_key<'a>(
    providers: &'a [crate::ai_chat::types::ProviderConfig],
    provider_id: Option<&str>,
    provider: &str,
) -> Option<&'a crate::ai_chat::types::ProviderConfig> {
    match provider_id {
        Some(id) => providers.iter().find(|p| p.id == id),
        None => providers
            .iter()
            .find(|p| p.id == provider || p.provider == provider),
    }
}

/// 解析 LLM API key：前端显式传入（新增/编辑未保存时输入框的值）仅本次请求内存使用；
/// 为空时按 provider_id 精确匹配已保存配置（key 不经前端回传，编辑已保存引擎的主路径），
/// 仅当未传 provider_id（旧 wire）才回退按 provider 类型名匹配。
/// ProviderTestConnection / ProviderListModels 共用。
///
/// 回归修复（2026-08-25 用户报 401 AuthenticationRequired）：
/// 旧逻辑按类型名取第一个匹配，多个同类型引擎（如多个自定义中转）时拿错 key；
/// 匹配不到时静默返回空 key 出站 → 远端 401 且无从排查。现在：
/// - 传了 provider_id 但匹配不到 → 不回退类型匹配（新建引擎不得误用同类型旧引擎的 key），
///   本地端点（Ollama 等）放行空 key，公网端点返回明确的中文指引错误；
/// - 仅类型名匹配不到（旧 wire）→ 同样按端点性质分流，不再静默空 key。
fn resolve_llm_api_key<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    api_key: &str,
    provider_id: Option<&str>,
    provider: &str,
    base_url: &str,
) -> Result<String, ErrorPayload> {
    if !api_key.is_empty() {
        return Ok(api_key.to_string());
    }
    let Some(cfg) = app.try_state::<ConfigManager<R>>() else {
        return Err(config_unavailable());
    };
    // 鉴权类错误统一 AUTH_ERROR + 完整中文指引：
    // - 不走 AppError::Config(...).to_payload()（会把消息剥成笼统的"配置错误"）；
    // - 不用 CONFIG_UNAVAILABLE 码（那是"配置存储不可用"降级态专用码，前端据此降级、
    //   触发全局降级横幅并吞掉真实原因）。通用 CONFIG_ERROR 同样不合适：语义是"配置/参数
    //   错误"，与"缺 API key"这种需要用户按指引补 key 的场景不符。
    let auth_err = |msg: String| ErrorPayload {
        code: "AUTH_ERROR".into(),
        message: msg.clone(),
        retryable: false,
        detail: Some(msg),
    };
    match find_provider_for_key(&cfg.get_providers(), provider_id, provider) {
        Some(p) => {
            let matched_id = p.id.clone();
            crate::ai_chat::provider::resolve_api_key(p)
                .inspect(|_| {
                    probe_log(app, "info", &format!("命中已保存引擎: id={matched_id}"));
                })
                .map_err(|e| auth_err(format!("API Key 解析失败: {}", e.message)))
        }
        None => {
            if crate::ai_chat::provider::is_local_endpoint(base_url) {
                Ok(String::new())
            } else {
                probe_log(app, "warn", "未命中任何已保存引擎，且端点非本地");
                Err(auth_err(
                    "未找到该引擎的 API Key：请在「鉴权密钥」输入框填写后重试，或先保存配置再测试"
                        .into(),
                ))
            }
        }
    }
}

/// 解析 /models 响应中的模型 ID 列表。
/// 兼容 OpenAI/DeepSeek/中转/Ollama(OpenAI 兼容层) 的 `{"data":[{"id":"..."}]}`
/// 与 Ollama 原生 `{"models":[{"name":"..."}]}` 两种格式；排序去重后返回。
fn parse_model_ids(body: &str) -> Vec<String> {
    let Ok(v) = serde_json::from_str::<Value>(body) else {
        return Vec::new();
    };
    let mut ids: Vec<String> = Vec::new();
    if let Some(arr) = v.get("data").and_then(Value::as_array) {
        for item in arr {
            if let Some(id) = item.get("id").and_then(Value::as_str) {
                ids.push(id.to_string());
            }
        }
    }
    if ids.is_empty() {
        if let Some(arr) = v.get("models").and_then(Value::as_array) {
            for item in arr {
                if let Some(name) = item.get("name").and_then(Value::as_str) {
                    ids.push(name.to_string());
                }
            }
        }
    }
    ids.sort();
    ids.dedup();
    ids
}

/// 连通性探测失败分类（2026-08-26 上架体验）：错误必须说清楚是哪里出了问题，
/// 而不是甩一串 HTTP 原文。前端按 errorKind 弹窗呈现，message 自带分类前缀与修复指引。
/// kind 域：`network`（网络/DNS/超时/拒连）、`api_key`（鉴权/额度）、`base_url`（URL 格式
/// 或接口路径 404）、`model`（服务端不认识该模型）、`server`（5xx）、`unknown`（其余）。
fn classify_probe_failure(
    send_err: Option<&reqwest::Error>,
    status: Option<u16>,
    body: &str,
) -> (&'static str, String) {
    // 阶段一：请求未发出（send 失败）——网络层
    if let Some(e) = send_err {
        if e.is_timeout() {
            return (
                "network",
                "网络问题：请求超时（30 秒无响应）。请检查网络连接、代理设置，或稍后重试。".into(),
            );
        }
        if e.is_connect() {
            return (
                "network",
                format!("网络问题：无法建立连接（{e}）。请检查网络是否可达、Base URL 主机名是否正确、本地服务（如 Ollama）是否已启动。"),
            );
        }
        return (
            "network",
            format!("网络问题：请求发送失败（{e}）。请检查网络连接与代理设置。"),
        );
    }
    let Some(code) = status else {
        return (
            "unknown",
            "请求失败：未收到 HTTP 状态码（连接被中断或响应异常）。".into(),
        );
    };
    // 响应体是否明确指向「模型不存在/非法」（跨服务商措辞启发式：deepseek "Model Not Exist"、
    // openai "model_not_found"、anthropic "model: not_found"、中转 "does not exist" 等）
    let lower = body.to_ascii_lowercase();
    let body_hints_model = !lower.is_empty()
        && lower.contains("model")
        && ["not", "invalid", "unknown", "exist", "found"]
            .iter()
            .any(|k| lower.contains(k));
    let (kind, msg): (&'static str, String) = match code {
        401 | 403 => (
            "api_key",
            format!("API Key 问题：服务器拒绝鉴权（HTTP {code}）。请检查 API Key 是否正确、是否属于该服务商、账户是否有访问权限。"),
        ),
        402 => (
            "api_key",
            "API Key 问题：账户欠费（HTTP 402）。请到服务商控制台查看余额并充值。".into(),
        ),
        429 => (
            "api_key",
            "API Key 问题：请求被限流（HTTP 429）。可能是额度用尽或请求过于频繁，请稍后重试或检查账户额度。".into(),
        ),
        404 if body_hints_model => (
            "model",
            format!("模型名称问题：服务端不认识该模型（HTTP {code}）。请检查 Model 代码拼写，或点「获取模型」查看可用列表。"),
        ),
        404 => (
            "base_url",
            "Base URL 问题：接口路径返回 404。请检查 Base URL 是否正确——OpenAI 兼容服务通常以 /v1 结尾，注意路径段勿重复或缺失。".into(),
        ),
        400 | 422 if body_hints_model => (
            "model",
            format!("模型名称问题：服务端拒绝该模型参数（HTTP {code}）。请检查 Model 代码拼写，或点「获取模型」查看可用列表。"),
        ),
        400 | 422 => (
            "unknown",
            format!("请求被服务端拒绝（HTTP {code}）。请检查各字段取值是否被该服务商支持。"),
        ),
        500..=599 => (
            "server",
            format!("服务端问题：对方服务器错误（HTTP {code}）。请稍后重试，或暂时切换其他引擎。"),
        ),
        _ => ("unknown", format!("请求失败（HTTP {code}）。")),
    };
    (kind, msg)
}

/// 服务端原始响应摘要（截断 200 字符），拼在分类消息后供深入排查。
fn probe_detail(body: &str) -> String {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut s: String = trimmed.chars().take(200).collect();
    if trimmed.chars().count() > 200 {
        s.push('…');
    }
    format!("\n\n服务端原始返回：{s}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 本 crate 测试专用 store 串行锁（镜像 yeli-core config::TEST_STORE_LOCK 语义：
    /// mock runtime 的 app_data_dir 在并行测试间共享，Windows 下并发写同一
    /// yeli_rust.json 会 os error 32。两 crate 测试进程独立，各自持锁即可）。
    static TEST_STORE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// TEST_STORE_LOCK guard 包装：guard 需持有至测试结束（跨 await 正是串行化的
    /// 目的），裸 MutexGuard 会触发 clippy::await_holding_lock 误报——newtype 隔离。
    struct StoreGuard(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

    fn store_guard() -> StoreGuard {
        StoreGuard(TEST_STORE_LOCK.lock().expect("store lock poisoned"))
    }

    // ---------- FrontendCmd wire 契约（tag + rename_all + rename_all_fields，镜像 src/api/*.ts）----------
    // 回归：2026-08-13 用户真机报「missing field base_url」——enum 级 rename_all 只改变体名，
    // 字段重命名必须靠 rename_all_fields（serde >= 1.0.172）。前端 39 处 invokeRpc 全发 camelCase。

    #[test]
    fn test_frontend_cmd_wire_camelcase_fields() {
        // 与 src/api/provider.ts providerTestConnection 完全一致的 wire（providerId 为新字段）
        let json = r#"{"type":"providerTestConnection","baseUrl":"https://api.openai.com/v1","apiKey":"sk-xxx","modelName":"gpt-4o","provider":"openai","providerId":"p1"}"#;
        let cmd: FrontendCmd = serde_json::from_str(json).expect("camelCase 字段应反序列化成功");
        match &cmd {
            FrontendCmd::ProviderTestConnection {
                base_url,
                api_key,
                model_name,
                provider,
                provider_id,
            } => {
                assert_eq!(base_url, "https://api.openai.com/v1");
                assert_eq!(api_key, "sk-xxx");
                assert_eq!(model_name, "gpt-4o");
                assert_eq!(provider, "openai");
                assert_eq!(provider_id.as_deref(), Some("p1"));
            }
            _ => panic!("unexpected variant"),
        }
        // 序列化方向对称（前端 invoke 的 args 即序列化产物）
        let ser = serde_json::to_value(cmd).unwrap();
        assert_eq!(ser["type"], "providerTestConnection");
        assert!(ser.get("baseUrl").is_some());
        assert!(ser.get("apiKey").is_some());
        assert_eq!(ser["providerId"], "p1");
    }

    #[test]
    fn test_frontend_cmd_wire_provider_list_models() {
        // 与 src/api/provider.ts providerListModels 完全一致的 wire
        let json = r#"{"type":"providerListModels","baseUrl":"https://api.deepseek.com/v1","apiKey":"sk-xxx","provider":"deepseek","providerId":"p1"}"#;
        let cmd: FrontendCmd = serde_json::from_str(json).expect("camelCase 字段应反序列化成功");
        match &cmd {
            FrontendCmd::ProviderListModels {
                base_url,
                api_key,
                provider,
                provider_id,
            } => {
                assert_eq!(base_url, "https://api.deepseek.com/v1");
                assert_eq!(api_key, "sk-xxx");
                assert_eq!(provider, "deepseek");
                assert_eq!(provider_id.as_deref(), Some("p1"));
            }
            _ => panic!("unexpected variant"),
        }
        let ser = serde_json::to_value(cmd).unwrap();
        assert_eq!(ser["type"], "providerListModels");
        assert!(ser.get("baseUrl").is_some());
        assert!(ser.get("apiKey").is_some());
        assert!(ser.get("provider").is_some());
        assert_eq!(ser["providerId"], "p1");
    }

    /// providerId 省略（旧 wire / 新建引擎未传）必须可反序列化为 None（serde(default)）
    #[test]
    fn test_frontend_cmd_wire_provider_id_optional() {
        let json = r#"{"type":"providerTestConnection","baseUrl":"https://api.openai.com/v1","apiKey":"","modelName":"gpt-4o","provider":"openai"}"#;
        let cmd: FrontendCmd = serde_json::from_str(json).expect("省略 providerId 应成功");
        match cmd {
            FrontendCmd::ProviderTestConnection { provider_id, .. } => {
                assert!(provider_id.is_none(), "省略 providerId 应为 None");
            }
            _ => panic!("unexpected variant"),
        }
        let json = r#"{"type":"providerListModels","baseUrl":"https://x.com","apiKey":"","provider":"custom"}"#;
        let cmd: FrontendCmd = serde_json::from_str(json).expect("省略 providerId 应成功");
        match cmd {
            FrontendCmd::ProviderListModels { provider_id, .. } => {
                assert!(provider_id.is_none(), "省略 providerId 应为 None");
            }
            _ => panic!("unexpected variant"),
        }
    }

    // ---------- 线程管理 wire 契约（镜像 src/api/threads.ts; codex thread/fork 语义）----------

    /// 2026-08-28 前端桥: listThreads / threadStatusSnapshot / forkSessionThread。
    /// fork boundary wire: 变体名 snake_case（tag=kind）、字段 camelCase（对齐 codex
    /// thread/fork lastTurnId 的 camelCase 字段风格）。
    #[test]
    fn test_frontend_cmd_wire_thread_mgmt() {
        // listThreads: includeArchived 省略（serde default → false）与显式 true
        let cmd: FrontendCmd =
            serde_json::from_str(r#"{"type":"listThreads"}"#).expect("省略 includeArchived 应成功");
        match cmd {
            FrontendCmd::ListThreads { include_archived } => {
                assert!(!include_archived, "省略 includeArchived 应为 false");
            }
            _ => panic!("unexpected variant"),
        }
        let cmd: FrontendCmd =
            serde_json::from_str(r#"{"type":"listThreads","includeArchived":true}"#).unwrap();
        match cmd {
            FrontendCmd::ListThreads { include_archived } => assert!(include_archived),
            _ => panic!("unexpected variant"),
        }

        // threadStatusSnapshot
        let cmd: FrontendCmd =
            serde_json::from_str(r#"{"type":"threadStatusSnapshot","sessionId":"s1"}"#).unwrap();
        match cmd {
            FrontendCmd::ThreadStatusSnapshot { session_id } => assert_eq!(session_id, "s1"),
            _ => panic!("unexpected variant"),
        }

        // forkSessionThread: 省略 boundary（→ Latest 整段）
        let cmd: FrontendCmd = serde_json::from_str(
            r#"{"type":"forkSessionThread","sourceSessionId":"s1","newSessionId":"s2"}"#,
        )
        .expect("省略 boundary 应成功");
        match cmd {
            FrontendCmd::ForkSessionThread { boundary, .. } => {
                assert!(boundary.is_none(), "省略 boundary 应为 None（Latest 整段）");
            }
            _ => panic!("unexpected variant"),
        }

        // 显式 through_turn（含 turnId camelCase）
        let cmd: FrontendCmd = serde_json::from_str(
            r#"{"type":"forkSessionThread","sourceSessionId":"s1","newSessionId":"s2","boundary":{"kind":"through_turn","turnId":"t-42"}}"#,
        )
        .expect("boundary through_turn 应成功");
        match cmd {
            FrontendCmd::ForkSessionThread { boundary, .. } => {
                assert_eq!(
                    boundary,
                    Some(
                        crate::runtime::thread_store::ForkBoundarySpec::ThroughTurn {
                            turn_id: "t-42".into()
                        }
                    )
                );
            }
            _ => panic!("unexpected variant"),
        }

        // 序列化方向对称（boundary 变体名 snake_case、字段 camelCase）
        let cmd: FrontendCmd = serde_json::from_str(
            r#"{"type":"forkSessionThread","sourceSessionId":"s1","newSessionId":"s2","boundary":{"kind":"before_turn","turnId":"t-1"}}"#,
        )
        .unwrap();
        let ser = serde_json::to_value(cmd).unwrap();
        assert_eq!(ser["type"], "forkSessionThread");
        assert_eq!(ser["sourceSessionId"], "s1");
        assert_eq!(ser["newSessionId"], "s2");
        assert_eq!(ser["boundary"]["kind"], "before_turn");
        assert_eq!(ser["boundary"]["turnId"], "t-1");
    }

    // ---------- find_provider_for_key / resolve_llm_api_key：key 定位（401 回归）----------

    fn test_provider(id: &str, provider_type: &str) -> crate::ai_chat::types::ProviderConfig {
        crate::ai_chat::types::ProviderConfig {
            id: id.into(),
            name: id.into(),
            provider: provider_type.into(),
            base_url: "http://127.0.0.1:1".into(),
            model_name: "m".into(),
            api_key: String::new(),
            temperature: None,
            thinking_level: None,
            max_tokens: None,
        }
    }

    /// 两个同类型（custom）引擎：provider_id 必须精确命中，绝不能拿第一个同类型的 key
    ///（旧逻辑 401 根因：编辑第二个中转却用了第一个的 key）。
    #[test]
    fn test_find_provider_for_key_id_overrides_type_fallback() {
        let providers = vec![test_provider("p1", "custom"), test_provider("p2", "custom")];
        // provider_id 精确匹配 p2（即使 p1 同类型且在前）
        assert_eq!(
            find_provider_for_key(&providers, Some("p2"), "custom").map(|p| p.id.as_str()),
            Some("p2")
        );
        // 旧 wire（无 provider_id）：类型回退取第一个 —— 兼容行为保留
        assert_eq!(
            find_provider_for_key(&providers, None, "custom").map(|p| p.id.as_str()),
            Some("p1")
        );
        // provider 字段为历史 id：仍可命中
        assert_eq!(
            find_provider_for_key(&providers, None, "p2").map(|p| p.id.as_str()),
            Some("p2")
        );
    }

    /// provider_id 匹配不到（新建未保存引擎 ai_xxx）时不得回退类型匹配：
    /// 新引擎不得误用同类型旧引擎的 key。
    #[test]
    fn test_find_provider_for_key_no_type_fallback_when_id_misses() {
        let providers = vec![test_provider("p1", "custom")];
        assert!(
            find_provider_for_key(&providers, Some("ai_1724"), "custom").is_none(),
            "id 匹配不到时不得回退到同类型 p1"
        );
        // 无 provider_id 且类型匹配不到 → None（由 resolve_llm_api_key 按端点性质分流）
        assert!(find_provider_for_key(&providers, None, "deepseek").is_none());
    }

    /// resolve_llm_api_key：公网端点 + 定位不到 provider → 明确报错而非静默空 key 出站
    ///（旧行为空 Authorization 头 → 远端 401 AuthenticationRequired，无从排查）。
    /// 错误码必须是 AUTH_ERROR —— 复用 CONFIG_UNAVAILABLE（降级专用码）会被前端误判为
    /// 配置存储降级：点亮降级横幅并吞掉"缺 key"的真实原因。
    #[tokio::test]
    async fn test_resolve_llm_api_key_missing_reports_error_not_silent_empty() {
        let (_app, handle, _store_lock) = mock_app();
        let err = resolve_llm_api_key(
            &handle,
            "",
            Some("ai_1724"),
            "custom",
            "https://api.example.com/v1",
        )
        .expect_err("公网端点 key 缺失必须报错");
        assert_eq!(err.code, "AUTH_ERROR");
        assert!(
            err.message.contains("API Key"),
            "错误须指明缺 key: {}",
            err.message
        );
        assert!(
            !err.message.contains("配置存储不可用"),
            "不得误用配置降级文案: {}",
            err.message
        );
    }

    /// resolve_llm_api_key：本地端点（Ollama）+ 定位不到 provider → 放行空 key（本地免鉴权）。
    #[tokio::test]
    async fn test_resolve_llm_api_key_local_endpoint_allows_empty() {
        let (_app, handle, _store_lock) = mock_app();
        let key = resolve_llm_api_key(&handle, "", None, "ollama", "http://localhost:11434/v1")
            .expect("本地端点应放行空 key");
        assert_eq!(key, "");
    }

    /// resolve_llm_api_key：前端显式传入的 key 直接使用（新增引擎未保存时的主路径）。
    #[tokio::test]
    async fn test_resolve_llm_api_key_explicit_key_wins() {
        let (_app, handle, _store_lock) = mock_app();
        let key = resolve_llm_api_key(
            &handle,
            "sk-typed-in-input",
            Some("ai_1724"),
            "custom",
            "https://api.example.com/v1",
        )
        .expect("显式 key 应直接使用");
        assert_eq!(key, "sk-typed-in-input");
    }

    // ---------- parse_model_ids：/models 响应解析（OpenAI 兼容 / Ollama 原生）----------

    #[test]
    fn test_parse_model_ids_openai_compatible() {
        let body =
            r#"{"object":"list","data":[{"id":"gpt-4o"},{"id":"gpt-4o-mini"},{"id":"gpt-4o"}]}"#;
        let ids = parse_model_ids(body);
        assert_eq!(ids, vec!["gpt-4o".to_string(), "gpt-4o-mini".to_string()]);
    }

    #[test]
    fn test_parse_model_ids_ollama_native() {
        let body = r#"{"models":[{"name":"qwen2:7b"},{"name":"llama3:8b"}]}"#;
        let ids = parse_model_ids(body);
        assert_eq!(ids, vec!["llama3:8b".to_string(), "qwen2:7b".to_string()]);
    }

    #[test]
    fn test_parse_model_ids_anthropic_shape() {
        // Anthropic /v1/models：{"data":[{"id":"claude-3-5-haiku-..."}], "has_more":false}
        let body = r#"{"data":[{"id":"claude-sonnet-4-20250514"},{"id":"claude-3-5-haiku-20241022"}],"has_more":false,"first_id":"x","last_id":"y"}"#;
        let ids = parse_model_ids(body);
        assert_eq!(ids.len(), 2);
        assert!(ids.contains(&"claude-sonnet-4-20250514".to_string()));
    }

    #[test]
    fn test_parse_model_ids_empty_or_invalid() {
        assert!(parse_model_ids(r#"{"data":[]}"#).is_empty());
        assert!(parse_model_ids(r#"{"error":"not found"}"#).is_empty());
        assert!(parse_model_ids("not json").is_empty());
    }

    // ---------- 连通性失败分类（classify_probe_failure，2026-08-26） ----------

    #[test]
    fn test_classify_probe_http_status_kinds() {
        // 401/403 → api_key
        assert_eq!(
            classify_probe_failure(None, Some(401), "invalid api key").0,
            "api_key"
        );
        assert_eq!(
            classify_probe_failure(None, Some(403), "forbidden").0,
            "api_key"
        );
        // 402/429 → api_key（欠费/限流）
        assert_eq!(classify_probe_failure(None, Some(402), "").0, "api_key");
        assert_eq!(
            classify_probe_failure(None, Some(429), "rate limited").0,
            "api_key"
        );
        // 404 + 模型措辞 → model；404 裸 → base_url
        assert_eq!(
            classify_probe_failure(None, Some(404), "model not found").0,
            "model"
        );
        assert_eq!(
            classify_probe_failure(None, Some(404), "Model Not Exist").0,
            "model"
        );
        assert_eq!(
            classify_probe_failure(None, Some(404), "404 page not found").0,
            "base_url"
        );
        // 400 + 模型措辞 → model；400 裸 → unknown
        assert_eq!(
            classify_probe_failure(None, Some(400), "invalid model: xx").0,
            "model"
        );
        assert_eq!(
            classify_probe_failure(None, Some(400), "max_tokens too large").0,
            "unknown"
        );
        // 5xx → server
        assert_eq!(classify_probe_failure(None, Some(500), "oops").0, "server");
        assert_eq!(classify_probe_failure(None, Some(503), "").0, "server");
        // 其余 → unknown
        assert_eq!(
            classify_probe_failure(None, Some(418), "teapot").0,
            "unknown"
        );
        assert_eq!(classify_probe_failure(None, None, "").0, "unknown");
    }

    #[test]
    fn test_classify_probe_message_has_guidance() {
        let (kind, msg) = classify_probe_failure(None, Some(401), "Incorrect API key provided");
        assert_eq!(kind, "api_key");
        assert!(msg.contains("API Key"), "分类消息应指明问题类别");
        // 分类函数不拼接原始响应（由 handler 追加 probe_detail），消息应只有指引
        assert!(!msg.contains("Incorrect"), "分类消息不含原始响应体");
        // 无状态码（连接中断）→ unknown 且有指引文案
        let (kind, msg) = classify_probe_failure(None, None, "");
        assert_eq!(kind, "unknown");
        assert!(msg.contains("未收到 HTTP 状态码"));
    }

    #[test]
    fn test_probe_detail_truncation() {
        assert_eq!(probe_detail(""), "");
        assert!(probe_detail("  ").is_empty());
        assert!(probe_detail("short").ends_with("short"));
        let long = "y".repeat(300);
        let d = probe_detail(&long);
        assert!(d.contains('…'), "超长响应以省略号截断");
        assert!(d.chars().count() < 250);
    }

    #[test]
    fn test_frontend_cmd_wire_multiple_variants() {
        // 覆盖多个多词字段变体（曾全部 wire 不匹配）
        let cases = [
            (
                r#"{"type":"runProjectCommand","cmd":"cargo test","cwd":"D:/x","timeoutSecs":30}"#,
                "runProjectCommand",
            ),
            (
                r#"{"type":"clearHubBackground","imagePath":"C:/a/b.jpg"}"#,
                "clearHubBackground",
            ),
            (
                r#"{"type":"orchestratorSpawn","adapterName":"opencode","briefing":{"task_id":"T1.2","session_id":"s1","objective":"t","context_excerpt":"c","workspace_root":"D:/x","forbidden_paths":[],"timeout_secs":300}}"#,
                "orchestratorSpawn",
            ),
            (
                r#"{"type":"grantToolApproval","sessionId":"s1","toolName":"bash"}"#,
                "grantToolApproval",
            ),
            (
                r#"{"type":"motionAliasSet","modelId":"m1","aliases":{"a":"b"}}"#,
                "motionAliasSet",
            ),
        ];
        for (json, expect_type) in cases {
            let cmd: FrontendCmd =
                serde_json::from_str(json).unwrap_or_else(|e| panic!("{json} -> {e}"));
            let ser = serde_json::to_value(cmd).unwrap();
            assert_eq!(ser["type"].as_str().unwrap(), expect_type);
        }
    }

    /// 「始终允许此命令」字段的向后兼容锚（2026-09-12 命令白名单）：
    /// 旧前端不传 rememberCommand → 必须能反序列化且默认 false（不是拒绝整个命令）。
    #[test]
    fn test_submit_tool_confirmation_remember_command_backward_compatible() {
        let legacy = r#"{"type":"submitToolConfirmation","toolCallId":"t1","approved":true}"#;
        match serde_json::from_str::<FrontendCmd>(legacy).expect("旧前端载荷应仍可反序列化")
        {
            FrontendCmd::SubmitToolConfirmation {
                tool_call_id,
                approved,
                remember_command,
                answers,
            } => {
                assert_eq!(tool_call_id, "t1");
                assert!(approved);
                assert!(!remember_command, "缺省必须是 false（不落盘）");
                assert!(
                    answers.is_none(),
                    "旧前端不带 answers（2026-09-13 新增字段）"
                );
            }
            _ => panic!("unexpected variant"),
        }

        let current = r#"{"type":"submitToolConfirmation","toolCallId":"t1","approved":true,"rememberCommand":true}"#;
        match serde_json::from_str::<FrontendCmd>(current).expect("新前端载荷应可反序列化")
        {
            FrontendCmd::SubmitToolConfirmation {
                remember_command, ..
            } => assert!(remember_command, "camelCase rememberCommand 必须生效"),
            _ => panic!("unexpected variant"),
        }
    }

    /// ask 表单态答案字段（2026-09-13）：answers 对象必须能反序列化并原样保留结构
    /// （Rust 只序列化为字符串交给 ask_tools::format_result，不逐字段消费）。
    #[test]
    fn test_submit_tool_confirmation_answers_roundtrip() {
        let json = r#"{"type":"submitToolConfirmation","toolCallId":"t2","approved":true,"answers":{"answers":[{"question":"布局？","selected":["左右分栏"]}],"notes":"先做布局"}}"#;
        match serde_json::from_str::<FrontendCmd>(json).expect("ask 答案载荷应可反序列化")
        {
            FrontendCmd::SubmitToolConfirmation { answers, .. } => {
                let a = answers.expect("answers 必须保留");
                assert_eq!(a["answers"][0]["selected"][0], "左右分栏");
                assert_eq!(a["notes"], "先做布局");
            }
            _ => panic!("unexpected variant"),
        }
    }

    #[test]
    fn test_frontend_cmd_wire_optional_fields_omitted() {
        // ttsHotSwitchModel 省略可选路径（src/api/tts.ts:24-26）→ Option 字段须 serde(default)
        let json = r#"{"type":"ttsHotSwitchModel","apiUrl":"http://127.0.0.1:9880"}"#;
        let cmd: FrontendCmd = serde_json::from_str(json).expect("省略可选字段应成功");
        match cmd {
            FrontendCmd::TtsHotSwitchModel {
                api_url,
                gpt_weight_path,
                sovits_weight_path,
            } => {
                assert_eq!(api_url, "http://127.0.0.1:9880");
                assert!(gpt_weight_path.is_none());
                assert!(sovits_weight_path.is_none());
            }
            _ => panic!("unexpected variant"),
        }
    }

    // ---------- rpc_handler_impl 分发（R4.2.3 / R2.4.2 敏感拦截 / MCP 写入校验）----------
    fn mock_app() -> (
        tauri::App<tauri::test::MockRuntime>,
        tauri::AppHandle<tauri::test::MockRuntime>,
        StoreGuard,
    ) {
        let _store_lock = store_guard();
        // 隔离 app_data 目录：裸 mock_context 的 identifier 为空串 → app_data_dir()
        // 解析为 Roaming 根目录本身，`yeli_rust.json` / `attachments/` / `backgrounds/`
        // 会写进用户 profile（2026-09-23 修复，原为裸 mock_context）。
        let app = tauri::test::mock_builder()
            .plugin(tauri_plugin_store::Builder::new().build())
            .build(crate::test_support::isolated_mock_context())
            .expect("mock app build failed");
        let handle = app.handle().clone();
        handle.manage(
            crate::config::ConfigManager::from_app(&handle)
                .expect("ConfigManager::from_app under mock runtime"),
        );
        // 每个 mock app 独占 app_data 目录 → store 天然为空；此处清空仅作幂等兜底
        use tauri_plugin_store::StoreExt;
        let store = handle.store("yeli_rust.json").expect("open store");
        store.clear();
        store.save().expect("save cleared store");
        handle.manage(crate::config::McpToolCache::new());
        handle.manage(crate::ai_chat::types::DelegationWaiters::new());
        handle.manage(crate::ai_chat::types::ToolConfirmationWaiters::new());
        handle.manage(crate::ai_chat::types::SessionGrants::new());
        (app, handle, _store_lock)
    }

    #[tokio::test]
    async fn test_rpc_config_save_failure_is_error_without_changed_event() {
        use tauri::Listener;
        let _store_lock = store_guard();
        let _app = tauri::test::mock_builder()
            .plugin(tauri_plugin_store::Builder::new().build())
            .build(crate::test_support::isolated_mock_context())
            .unwrap();
        let handle = _app.handle().clone();
        handle.manage(ConfigManager::from_app(&handle).unwrap());
        let path = handle.path().app_data_dir().unwrap().join("yeli_rust.json");
        let backup = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let captured = events.clone();
        let listener = handle.listen(crate::events::EVENT_CONFIG_CHANGED, move |e| {
            captured.lock().unwrap().push(e.payload().to_string());
        });
        let result = rpc_handler_impl(
            handle.clone(),
            FrontendCmd::ConfigSet {
                key: "theme".into(),
                value: serde_json::json!("unsaved"),
            },
        )
        .await;
        let providers_result = rpc_handler_impl(
            handle.clone(),
            FrontendCmd::ConfigSetProviders { providers: vec![] },
        )
        .await;
        // 先恢复测试现场，断言失败也不会污染后续测试。
        handle.unlisten(listener);
        std::fs::remove_dir(&path).unwrap();
        std::fs::write(&path, backup).unwrap();
        assert!(result.is_err(), "ConfigSet 持久化失败必须返回 error");
        assert!(
            providers_result.is_err(),
            "ConfigSetProviders 持久化失败必须返回 error"
        );
        assert!(events.lock().unwrap().is_empty(), "失败不得广播成功事件");
        assert_eq!(
            handle
                .state::<ConfigManager<tauri::test::MockRuntime>>()
                .get_raw("theme"),
            Value::Null
        );
        let error = result.unwrap_err();
        assert_eq!(error.code, "CONFIG_ERROR");
        assert!(!error.message.contains(&path.to_string_lossy().to_string()));
    }

    /// GrantToolApproval 只接受「会话始终允许」对其有意义的工具（2026-09-12 语义收敛）。
    /// ask/im_send 无条件确认门、bash 走逐条命令白名单——它们都不再读取 SessionGrants，
    /// 静默收下 grant 等于让调用方误以为授权生效 → 必须直接拒绝（失败方向 = 不放行）。
    #[tokio::test]
    async fn test_grant_tool_approval_rejects_non_grantable_tools() {
        let (_app, handle, _store_lock) = mock_app();
        let grants = handle.state::<crate::ai_chat::types::SessionGrants>();

        for tool in ["bash", "ask", "im_send"] {
            let err = rpc_handler_impl::<tauri::test::MockRuntime>(
                handle.clone(),
                FrontendCmd::GrantToolApproval {
                    session_id: "s-1".into(),
                    tool_name: tool.into(),
                },
            )
            .await
            .expect_err(&format!("'{tool}' 不支持会话级授权，必须拒绝"));
            assert_eq!(err.code, "CONFIG_ERROR", "普通失败码（非降级码）: {err:?}");
            assert!(
                !grants.has_grant("s-1", tool).await,
                "'{tool}' 的 grant 不得落入 SessionGrants"
            );
        }

        // 普通 Confirm 级工具（write/shell/…）仍接受会话级授权
        rpc_handler_impl::<tauri::test::MockRuntime>(
            handle.clone(),
            FrontendCmd::GrantToolApproval {
                session_id: "s-1".into(),
                tool_name: "write".into(),
            },
        )
        .await
        .expect("write 应接受会话级授权");
        assert!(grants.has_grant("s-1", "write").await);
    }

    /// 敏感 key 经 ConfigGet 必须返回 Null（R2.4.2 密钥不进前端）
    #[tokio::test]
    async fn test_rpc_config_get_sensitive_key_null() {
        let (_app, handle, _store_lock) = mock_app();
        let r = rpc_handler_impl::<tauri::test::MockRuntime>(
            handle,
            FrontendCmd::ConfigGet {
                key: "providers.list".into(),
            },
        )
        .await
        .expect("ConfigGet 不应失败");
        assert_eq!(r, Value::Null, "敏感 key 必须返回 Null");
    }

    /// 敏感 key 经 ConfigGetBatch 必须返回 Null（批量路径同样拦截）
    #[tokio::test]
    async fn test_rpc_config_get_batch_sensitive_key_null() {
        let (_app, handle, _store_lock) = mock_app();
        let r = rpc_handler_impl::<tauri::test::MockRuntime>(
            handle,
            FrontendCmd::ConfigGetBatch {
                keys: vec!["im.qq.appSecret".into(), "normal.key".into()],
            },
        )
        .await
        .expect("ConfigGetBatch 不应失败");
        let map: HashMap<String, Value> = serde_json::from_value(r).expect("应返回 map");
        assert_eq!(map["im.qq.appSecret"], Value::Null, "敏感 key 必须为 Null");
        assert!(
            map["normal.key"].is_null(),
            "普通 key 缺失时也应为 Null（不存在）"
        );
    }

    /// D3 (2026-09-11)：微信运行时状态（baseUrl / contextTokens）的**读/写不对称**回归。
    /// im.wechat.* 属 SENSITIVE_KEY_PREFIXES：ConfigSet 侧对 im.qq/im.wechat 有豁免（写得进），
    /// ConfigGet 侧无豁免（一律 Null）。故这两个键只能经 ImChannelSecrets 回传面回读——走
    /// configGet 恒 null，重启后 baseUrl 静默落硬编码、contextTokens 丢恢复且不报错。
    /// 按真实前端路径（ConfigSet → ImChannelSecrets::load）往返，同时锁住 key 字面量。
    #[tokio::test]
    async fn test_im_channel_secrets_roundtrip_wechat_runtime_state() {
        let (_app, handle, _store_lock) = mock_app();

        // 写入：与 WeChatChannelAdapter 的 ctx.persist 同一命令路径
        for (key, value) in [
            (
                "im.wechat.baseUrl",
                serde_json::json!("https://ilinkai-idc.weixin.qq.com"),
            ),
            (
                "im.wechat.contextTokens",
                serde_json::json!({ "u@im.wechat": "ctx_tok_1" }),
            ),
        ] {
            rpc_handler_impl::<tauri::test::MockRuntime>(
                handle.clone(),
                FrontendCmd::ConfigSet {
                    key: key.into(),
                    value,
                },
            )
            .await
            .expect("im.wechat 前缀的写入有豁免，不应被拒");
        }

        // 不对称的另一半：读侧必须保持 Null（密钥不进前端），不得为了修 D3 而放开读豁免
        let r = rpc_handler_impl::<tauri::test::MockRuntime>(
            handle.clone(),
            FrontendCmd::ConfigGet {
                key: "im.wechat.baseUrl".into(),
            },
        )
        .await
        .expect("ConfigGet 不应失败");
        assert_eq!(r, Value::Null, "im.wechat.* 读侧必须仍为 Null（R2.4.2）");

        // secrets 回传面才是运行时状态的读取通道
        let cm = handle.state::<ConfigManager<tauri::test::MockRuntime>>();
        let sec = crate::im::ImChannelSecrets::load(&cm);
        assert_eq!(sec.wechat_base_url, "https://ilinkai-idc.weixin.qq.com");
        assert_eq!(
            sec.wechat_context_tokens
                .get("u@im.wechat")
                .map(String::as_str),
            Some("ctx_tok_1"),
            "contextTokens 必须能经 secrets 回传面完整回读"
        );
    }

    /// B4: ConfigManager 未初始化（from_app 失败降级）时，config 命令返回明确的
    /// "配置存储不可用" 错误而不是 panic（R2.2.1 禁止 state 未 manage 时崩溃）。
    #[tokio::test]
    async fn test_rpc_config_get_unavailable_degrades() {
        let _store_lock = store_guard();
        let app = tauri::test::mock_builder()
            .plugin(tauri_plugin_store::Builder::new().build())
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .expect("mock app build failed");
        let handle = app.handle().clone();
        // 故意不 manage ConfigManager —— 模拟 from_app 失败后的降级启动状态
        handle.manage(crate::config::McpToolCache::new());

        let err = rpc_handler_impl::<tauri::test::MockRuntime>(
            handle,
            FrontendCmd::ConfigGet {
                key: "theme".into(),
            },
        )
        .await
        .expect_err("ConfigManager 未管理时必须返回错误而非 panic");
        assert_eq!(
            err.code, "CONFIG_UNAVAILABLE",
            "降级错误码应为 CONFIG_UNAVAILABLE（专用码，勿与通用 CONFIG_ERROR 合并）"
        );
        assert!(
            err.message.contains("配置存储不可用"),
            "错误消息应包含降级文案，实际: {}",
            err.message
        );
    }

    /// MCP 配置写入时命令黑名单校验（R3.3.1：shell 解释器不得作为 MCP 服务器命令）
    #[tokio::test]
    async fn test_rpc_config_set_mcp_rejects_shell_command() {
        let (_app, handle, _store_lock) = mock_app();
        let bad_cfg = serde_json::json!([{
            "name": "bad",
            "command": "cmd.exe",
            "args": ["/c", "calc"],
            "env": {},
            "enabled": true
        }]);
        let r = rpc_handler_impl::<tauri::test::MockRuntime>(
            handle,
            FrontendCmd::ConfigSet {
                key: "mcp.configs".into(),
                value: bad_cfg,
            },
        )
        .await;
        let err = r.expect_err("黑名单命令必须被拒绝");
        assert_eq!(
            err.code, "CONFIG_ERROR",
            "错误码应为 CONFIG_ERROR: {}",
            err.message
        );
    }

    /// 普通 key ConfigSet → ConfigGet roundtrip（配置主链路）
    #[tokio::test]
    async fn test_rpc_config_set_get_roundtrip() {
        let (_app, handle, _store_lock) = mock_app();
        let h1 = handle.clone();
        rpc_handler_impl::<tauri::test::MockRuntime>(
            h1,
            FrontendCmd::ConfigSet {
                key: "theme.mode".into(),
                value: serde_json::json!("dark"),
            },
        )
        .await
        .expect("ConfigSet 失败");

        let r = rpc_handler_impl::<tauri::test::MockRuntime>(
            handle,
            FrontendCmd::ConfigGet {
                key: "theme.mode".into(),
            },
        )
        .await
        .expect("ConfigGet 失败");
        assert_eq!(r, serde_json::json!("dark"));
    }

    /// 合法 MCP 配置写入后，ConfigGetBatch 回读 env 必须全部掩码（mask_mcp_envs）
    #[tokio::test]
    async fn test_rpc_mcp_env_masked_on_read() {
        let (_app, handle, _store_lock) = mock_app();
        let h1 = handle.clone();
        let good_cfg = serde_json::json!([{
            "name": "server",
            "command": "npx",
            "args": ["-y", "@modelcontextprotocol/server-everything"],
            "env": { "SECRET_TOKEN": "real-token-123" },
            "enabled": true
        }]);
        rpc_handler_impl::<tauri::test::MockRuntime>(
            h1,
            FrontendCmd::ConfigSet {
                key: "mcp.configs".into(),
                value: good_cfg,
            },
        )
        .await
        .expect("合法 MCP 配置写入失败");

        let r = rpc_handler_impl::<tauri::test::MockRuntime>(
            handle,
            FrontendCmd::ConfigGetBatch {
                keys: vec!["mcp.configs".into()],
            },
        )
        .await
        .expect("ConfigGetBatch 失败");
        let map: HashMap<String, Value> = serde_json::from_value(r).expect("应返回 map");
        let env = &map["mcp.configs"][0]["env"]["SECRET_TOKEN"];
        let s = env.as_str().unwrap_or_default();
        assert!(
            s.starts_with("__YELI_MASK__"),
            "env 回读必须掩码（不可碰撞前缀），防止 token 泄漏到前端: {}",
            s
        );
        assert_ne!(s, "real-token-123", "掩码不得等于真实值");
    }

    /// B9: SetPending payload 强类型后必须无损 round-trip（前端 CheckpointRequest 形状）
    #[test]
    fn test_pending_payload_wire_roundtrip() {
        let wire = serde_json::json!({
            "sessionId": "s-1",
            "messages": [
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": "hello", "toolUse": true}
            ],
            "projectId": "p-1"
        });
        let payload: PendingPayload = serde_json::from_value(wire.clone()).unwrap();
        let back = serde_json::to_value(&payload).unwrap();
        assert_eq!(back, wire, "B9: SetPending payload 必须无损 round-trip");

        // 无 projectId / 无可选字段时序列化保持省略
        let wire2 = serde_json::json!({
            "sessionId": "s-2",
            "messages": [{"role": "user", "content": "hi"}]
        });
        let payload2: PendingPayload = serde_json::from_value(wire2.clone()).unwrap();
        let back2 = serde_json::to_value(&payload2).unwrap();
        assert_eq!(back2, wire2);
    }

    /// B3: ConfigSet 敏感 key 写入必须拒绝（providers.list），im.qq 例外放行
    #[tokio::test]
    async fn test_rpc_config_set_blocks_sensitive_write() {
        let (_app, handle, _store_lock) = mock_app();
        let h1 = handle.clone();
        let r = rpc_handler_impl::<tauri::test::MockRuntime>(
            h1,
            FrontendCmd::ConfigSet {
                key: "providers.list".into(),
                value: serde_json::json!([{"id": "x", "apiKey": "sk-hack"}]),
            },
        )
        .await;
        let err = r.expect_err("敏感 key 写入必须被拒绝");
        assert_eq!(
            err.code, "CONFIG_ERROR",
            "错误码应为 CONFIG_ERROR: {}",
            err.message
        );

        let r2 = rpc_handler_impl::<tauri::test::MockRuntime>(
            handle,
            FrontendCmd::ConfigSet {
                key: "im.qq.appSecret".into(),
                value: serde_json::json!("s3cr3t"),
            },
        )
        .await;
        assert!(r2.is_ok(), "im.qq 例外写入（DEVIATION R2.4.2）不应被拦截");
    }

    /// B6: FileExists 越界路径必须拒绝（限 app_data_dir 前缀）
    #[tokio::test]
    async fn test_rpc_file_exists_rejects_outside_appdata() {
        let (_app, handle, _store_lock) = mock_app();
        let outside = std::env::temp_dir().join("yeli-b6-outside.txt");
        let r = rpc_handler_impl::<tauri::test::MockRuntime>(
            handle,
            FrontendCmd::FileExists {
                path: outside.to_string_lossy().into_owned(),
            },
        )
        .await;
        let err = r.expect_err("app_data_dir 之外的路径必须被拒绝");
        assert_eq!(
            err.code, "CONFIG_ERROR",
            "错误码应为 CONFIG_ERROR: {}",
            err.message
        );
    }

    /// B1: CopyToAppData 路径穿越 filename 必须拒绝
    #[tokio::test]
    async fn test_rpc_copy_to_appdata_rejects_traversal() {
        let (_app, handle, _store_lock) = mock_app();
        for bad in ["../evil.png", "sub/evil.png", "C:\\evil.png"] {
            let h = handle.clone();
            let r = rpc_handler_impl::<tauri::test::MockRuntime>(
                h,
                FrontendCmd::CopyToAppData {
                    source: "C:\\src.png".into(),
                    filename: bad.into(),
                },
            )
            .await;
            let err = r.expect_err(&format!("filename {bad:?} 必须被拒绝"));
            assert_eq!(
                err.code, "CONFIG_ERROR",
                "错误码应为 CONFIG_ERROR: {}",
                err.message
            );
        }
    }

    /// B1: ClearHubBackground 路径门禁 —— 目录与文件名双重校验
    #[tokio::test]
    async fn test_rpc_clear_hub_background_rejects_bad_paths() {
        let (_app, handle, _store_lock) = mock_app();
        // 目录门禁：backgrounds 目录之外的路径必须拒绝
        let outside = std::env::temp_dir().join("hub_bg.evil.png");
        let r = rpc_handler_impl::<tauri::test::MockRuntime>(
            handle.clone(),
            FrontendCmd::ClearHubBackground {
                image_path: outside.to_string_lossy().into_owned(),
            },
        )
        .await;
        let err = r.expect_err("backgrounds 目录之外必须被拒绝");
        assert_eq!(
            err.code, "CONFIG_ERROR",
            "错误码应为 CONFIG_ERROR: {}",
            err.message
        );
        // 文件名门禁：backgrounds 目录内但不符合 hub_bg. / hub_bg_ 命名必须拒绝
        let app_data = handle.path().app_data_dir().expect("mock app_data_dir");
        let evil = app_data.join("backgrounds").join("other.png");
        let r = rpc_handler_impl::<tauri::test::MockRuntime>(
            handle,
            FrontendCmd::ClearHubBackground {
                image_path: evil.to_string_lossy().into_owned(),
            },
        )
        .await;
        let err = r.expect_err("非 hub_bg.* 文件名必须被拒绝");
        assert_eq!(
            err.code, "CONFIG_ERROR",
            "错误码应为 CONFIG_ERROR: {}",
            err.message
        );
    }

    /// ClearHubBackground 真实删除文件 + 幂等（重复删除返回 false）。
    /// 两种合法前缀都必须可删：`hub_bg.` 与 `hub_bg_`（前端 ThemeSettings 实际生成的名字，
    /// 门禁曾只认前者 → 清除/替换永远失败、磁盘堆孤儿文件）。
    #[tokio::test]
    async fn test_rpc_clear_hub_background_deletes_real_file() {
        let (_app, handle, _store_lock) = mock_app();
        let app_data = handle.path().app_data_dir().expect("mock app_data_dir");
        let bg_dir = app_data.join("backgrounds");
        std::fs::create_dir_all(&bg_dir).expect("create backgrounds dir");
        for name in ["hub_bg.123.png", "hub_bg_1789130702812.png"] {
            let file = bg_dir.join(name);
            std::fs::write(&file, b"fake-bg").expect("write bg file");
            let r = rpc_handler_impl::<tauri::test::MockRuntime>(
                handle.clone(),
                FrontendCmd::ClearHubBackground {
                    image_path: file.to_string_lossy().into_owned(),
                },
            )
            .await
            .unwrap_or_else(|e| panic!("{name} 首次删除应成功，实际: {}", e.message));
            assert_eq!(r, Value::Bool(true), "{name} 存在时应返回 true");
            assert!(!file.exists(), "{name} 必须被真正删除");
            // 幂等：再次删除应成功且返回 false（文件已不存在）
            let r = rpc_handler_impl::<tauri::test::MockRuntime>(
                handle.clone(),
                FrontendCmd::ClearHubBackground {
                    image_path: file.to_string_lossy().into_owned(),
                },
            )
            .await
            .expect("重复删除应成功且幂等");
            assert_eq!(r, Value::Bool(false), "{name} 不存在时应返回 false");
        }
    }

    /// DeleteModelFolder 目录名门禁 —— 空/路径穿越/含分隔符一律拒绝
    #[tokio::test]
    async fn test_rpc_delete_model_folder_rejects_bad_names() {
        let (_app, handle, _store_lock) = mock_app();
        for bad in ["", "..", ".", "a/b", "a\\b", "..\\evil", "m/../evil"] {
            let r = rpc_handler_impl::<tauri::test::MockRuntime>(
                handle.clone(),
                FrontendCmd::DeleteModelFolder {
                    dir_name: bad.into(),
                },
            )
            .await;
            let err = r.expect_err(&format!("dir_name {bad:?} 必须被拒绝"));
            assert_eq!(
                err.code, "CONFIG_ERROR",
                "错误码应为 CONFIG_ERROR: {}",
                err.message
            );
        }
    }

    /// DeleteModelFolder 真实删除目录 + 幂等（重复删除返回 false）
    #[tokio::test]
    async fn test_rpc_delete_model_folder_deletes_real_dir() {
        let (_app, handle, _store_lock) = mock_app();
        let app_data = handle.path().app_data_dir().expect("mock app_data_dir");
        let dir = app_data.join("models").join("testm_123");
        std::fs::create_dir_all(&dir).expect("create model dir");
        std::fs::write(dir.join("model.model3.json"), b"{}").expect("write model json");
        let r = rpc_handler_impl::<tauri::test::MockRuntime>(
            handle.clone(),
            FrontendCmd::DeleteModelFolder {
                dir_name: "testm_123".into(),
            },
        )
        .await
        .expect("首次删除应成功");
        assert_eq!(r, Value::Bool(true), "目录存在时应返回 true");
        assert!(!dir.exists(), "目录必须被真正删除");
        // 幂等：再次删除应成功且返回 false（目录已不存在）
        let r = rpc_handler_impl::<tauri::test::MockRuntime>(
            handle,
            FrontendCmd::DeleteModelFolder {
                dir_name: "testm_123".into(),
            },
        )
        .await
        .expect("重复删除应成功且幂等");
        assert_eq!(r, Value::Bool(false), "目录不存在时应返回 false");
    }

    /// B5（回归修复）：ProviderTestConnection base_url 格式校验 —— 放行用户自配
    /// loopback/RFC1918 私网（Ollama 预设），仍拒绝畸形/保留地址。
    #[test]
    fn test_validate_llm_base_url_allows_local_and_blocks_malformed() {
        // 公网正常放行
        assert!(validate_llm_base_url("https://api.deepseek.com").is_ok());
        assert!(validate_llm_base_url("https://api.sgroup.qq.com/v1").is_ok());
        // B5 回归：用户自配端点放行 loopback / RFC1918 私网（Ollama 预设不再误伤）
        assert!(validate_llm_base_url("http://localhost:8080").is_ok());
        assert!(validate_llm_base_url("http://localhost:11434/v1").is_ok());
        assert!(validate_llm_base_url("http://127.0.0.1:8080").is_ok());
        assert!(validate_llm_base_url("http://10.0.0.5").is_ok());
        assert!(validate_llm_base_url("http://172.16.3.4").is_ok());
        assert!(validate_llm_base_url("http://192.168.1.1").is_ok());
        assert!(validate_llm_base_url("http://[::1]:8080").is_ok());
        // 仍拒绝：非 http/https scheme、畸形 URL、空主机
        assert!(validate_llm_base_url("ftp://example.com").is_err());
        assert!(validate_llm_base_url("not-a-url").is_err());
        assert!(validate_llm_base_url("http://").is_err());
        // 仍拒绝：无法路由的保留/链路本地地址
        assert!(validate_llm_base_url("http://169.254.1.1").is_err());
        assert!(validate_llm_base_url("http://0.0.0.0").is_err());
        assert!(validate_llm_base_url("http://255.255.255.255").is_err());
        assert!(validate_llm_base_url("http://[fe80::1]").is_err());
        assert!(validate_llm_base_url("http://[fc00::1]").is_err());
    }

    /// B11 回归：MCP 卡片重命名（只改 name，env 仍为掩码占位符）后，
    /// merge_mcp_envs 必须在新 name 下恢复旧 env；占位符不得原样落库。
    #[test]
    fn test_merge_mcp_envs_rename_preserves_env() {
        let old = serde_json::json!([{
            "name": "旧卡片",
            "command": "npx",
            "args": ["-y", "@modelcontextprotocol/server-everything"],
            "env": { "SECRET_TOKEN": "real-token-123", "PLAIN": "plain-value" },
            "enabled": true
        }]);
        let masked_token = crate::config::mask_env_value("SECRET_TOKEN");
        let new = serde_json::json!([{
            "name": "新卡片（重命名后）",
            "command": "npx",
            "args": ["-y", "@modelcontextprotocol/server-everything"],
            "env": { "SECRET_TOKEN": masked_token, "PLAIN": "plain-value" },
            "enabled": true
        }]);
        let old_list: Vec<Value> = serde_json::from_value(old).unwrap();
        let new_list: Vec<Value> = serde_json::from_value(new).unwrap();
        let merged = merge_mcp_envs(old_list, new_list);

        assert_eq!(merged.len(), 1);
        let merged_str = serde_json::to_string(&merged).unwrap();
        assert!(
            !merged_str.contains("__YELI_MASK__"),
            "重命名后占位符不得原样落库: {merged_str}"
        );
        assert_eq!(
            merged[0]["name"], "新卡片（重命名后）",
            "name 应保留重命名后的新值"
        );
        assert_eq!(
            merged[0]["env"]["SECRET_TOKEN"], "real-token-123",
            "重命名后 env 必须在新 name 下恢复真实值"
        );
        assert_eq!(
            merged[0]["env"]["PLAIN"], "plain-value",
            "真实（非掩码）值不受影响"
        );
    }

    /// B11 边界：无任何旧 env 来源的掩码占位符（孤儿）→ 清空为空串，绝不原样落库。
    #[test]
    fn test_merge_mcp_envs_orphan_mask_cleared_not_persisted() {
        let old_list: Vec<Value> = serde_json::from_value(serde_json::json!([])).unwrap();
        let masked = crate::config::mask_env_value("GHOST_KEY");
        let new_list: Vec<Value> = serde_json::from_value(serde_json::json!([{
            "name": "新卡片",
            "command": "npx",
            "args": ["-y", "pkg"],
            "env": { "GHOST_KEY": masked },
            "enabled": true
        }]))
        .unwrap();
        let merged = merge_mcp_envs(old_list, new_list);
        let merged_str = serde_json::to_string(&merged).unwrap();
        assert!(
            !merged_str.contains("__YELI_MASK__"),
            "孤儿占位符必须清空: {merged_str}"
        );
        assert_eq!(
            merged[0]["env"]["GHOST_KEY"], "",
            "孤儿占位符应被清空为空串"
        );
    }

    /// B11 既有行为不回归：name 匹配路径仍按旧 name 恢复真实值。
    #[test]
    fn test_merge_mcp_envs_name_match_preserves_existing_behavior() {
        let old = serde_json::json!([{
            "name": "server",
            "command": "npx",
            "args": ["-y", "pkg"],
            "env": { "TOKEN": "real-1" },
            "enabled": true
        }]);
        let masked = crate::config::mask_env_value("TOKEN");
        let new = serde_json::json!([{
            "name": "server",
            "command": "npx",
            "args": ["-y", "pkg"],
            "env": { "TOKEN": masked },
            "enabled": true
        }]);
        let old_list: Vec<Value> = serde_json::from_value(old).unwrap();
        let new_list: Vec<Value> = serde_json::from_value(new).unwrap();
        let merged = merge_mcp_envs(old_list, new_list);
        assert_eq!(
            merged[0]["env"]["TOKEN"], "real-1",
            "name 匹配路径应照旧恢复真实值"
        );
        assert!(
            !serde_json::to_string(&merged)
                .unwrap()
                .contains("__YELI_MASK__"),
            "mask 回写后占位符不得残留"
        );
    }

    /// B12：AttachmentsCopy 把源文件复制进 app_data/attachments/<uuid>.<ext>，返回绝对路径。
    #[tokio::test]
    async fn test_rpc_attachments_copy_copies_file() {
        let (_app, handle, _store_lock) = mock_app();
        let src = std::env::temp_dir().join(format!("yeli-att-{}.png", uuid::Uuid::new_v4()));
        std::fs::write(&src, b"fake-png-bytes").expect("write source");
        let r = rpc_handler_impl::<tauri::test::MockRuntime>(
            handle,
            FrontendCmd::AttachmentsCopy {
                source_path: src.to_string_lossy().into_owned(),
            },
        )
        .await
        .expect("AttachmentsCopy 不应失败");
        let dest = r.as_str().expect("应返回目标绝对路径字符串").to_string();
        let dest_path = std::path::Path::new(&dest);
        assert!(dest_path.is_absolute(), "目标必须是绝对路径: {dest}");
        assert!(dest_path.exists(), "目标文件必须存在: {dest}");
        assert_eq!(
            dest_path
                .parent()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned()),
            Some("attachments".into()),
            "目标必须在 app_data/attachments/ 下: {dest}"
        );
        assert_eq!(
            std::fs::read(dest_path).expect("read target"),
            b"fake-png-bytes",
            "内容必须完整复制"
        );
        let fname = dest_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        assert!(fname.ends_with(".png"), "应保留原扩展名: {fname}");
        let _ = std::fs::remove_file(&src);
        let _ = std::fs::remove_file(dest_path);
    }

    /// B12 边界：AttachmentsCopy 源不是普通文件（目录）必须拒绝。
    #[tokio::test]
    async fn test_rpc_attachments_copy_rejects_directory_source() {
        let (_app, handle, _store_lock) = mock_app();
        let dir = std::env::temp_dir().join(format!("yeli-att-dir-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create dir");
        let r = rpc_handler_impl::<tauri::test::MockRuntime>(
            handle,
            FrontendCmd::AttachmentsCopy {
                source_path: dir.to_string_lossy().into_owned(),
            },
        )
        .await;
        let err = r.expect_err("目录源必须被拒绝");
        assert_eq!(
            err.code, "CONFIG_ERROR",
            "错误码应为 CONFIG_ERROR: {}",
            err.message
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 图片统一入场：真实 PNG 源 → 规范化持久存储 + 引用事实；ImageRefPath 可回解路径。
    /// 双锁：TEST_LOCK（全局 image_store 根串行化）先于 mock_app 的 TEST_STORE_LOCK，
    /// 全仓只有本测试同时持有两把且顺序固定 → 无死锁。
    #[tokio::test]
    async fn test_rpc_image_admit_and_ref_path_roundtrip() {
        let _img_lock = crate::ai_chat::tools::image_store::test_lock();
        let (_app, handle, _store_lock) = mock_app();
        crate::ai_chat::tools::image_store::mem_clear();
        let src = std::env::temp_dir().join(format!("yeli-img-{}.png", uuid::Uuid::new_v4()));
        std::fs::write(
            &src,
            crate::ai_chat::tools::image_store::test_png_bytes(3, 3, [7, 77, 177]),
        )
        .expect("write source");
        let r = rpc_handler_impl::<tauri::test::MockRuntime>(
            handle.clone(),
            FrontendCmd::ImageAdmit {
                source_path: src.to_string_lossy().into_owned(),
            },
        )
        .await
        .expect("ImageAdmit 不应失败");
        let obj = r.as_object().expect("应返回引用对象");
        let id = obj["id"].as_str().expect("id 字段").to_string();
        assert!(id.starts_with("sha256:"), "id 形状: {id}");
        let path = obj["path"].as_str().expect("path 字段").to_string();
        assert!(
            path.contains("attachments"),
            "落盘须在 attachments 下: {path}"
        );
        assert!(
            std::path::Path::new(&path).exists(),
            "持久化文件必须存在: {path}"
        );
        assert_eq!(obj["mediaType"], "image/png");
        assert_eq!(obj["width"], 3);
        assert_eq!(obj["height"], 3);
        assert!(obj["bytes"].as_u64().unwrap() > 0);
        // 引用回解（前端渲染路径）
        let r2 = rpc_handler_impl::<tauri::test::MockRuntime>(
            handle.clone(),
            FrontendCmd::ImageRefPath { id },
        )
        .await
        .expect("ImageRefPath 不应失败");
        let obj2 = r2.as_object().expect("应返回路径对象");
        assert_eq!(obj2["path"].as_str().unwrap(), path, "路径必须一致");
        assert_eq!(obj2["mediaType"], "image/png");
        // 非法 id → null
        let r3 = rpc_handler_impl::<tauri::test::MockRuntime>(
            handle.clone(),
            FrontendCmd::ImageRefPath {
                id: "sha256:bad".into(),
            },
        )
        .await
        .expect("ImageRefPath 不应失败");
        assert!(r3.is_null(), "非法 id 应返回 null");
        // 清理（mock app_data 并行共享；content-addressed 名跨测试稳定）
        let _ = std::fs::remove_file(&src);
        let _ = std::fs::remove_file(&path);
    }

    /// ImageAdmit 边界：非图片字节必须拒绝（解码失败路径）。
    #[tokio::test]
    async fn test_rpc_image_admit_rejects_garbage() {
        let _img_lock = crate::ai_chat::tools::image_store::test_lock();
        let (_app, handle, _store_lock) = mock_app();
        crate::ai_chat::tools::image_store::mem_clear();
        let src = std::env::temp_dir().join(format!("yeli-img-{}.png", uuid::Uuid::new_v4()));
        std::fs::write(&src, b"definitely-not-an-image").expect("write source");
        let r = rpc_handler_impl::<tauri::test::MockRuntime>(
            handle,
            FrontendCmd::ImageAdmit {
                source_path: src.to_string_lossy().into_owned(),
            },
        )
        .await;
        let err = r.expect_err("非图片字节必须被拒绝");
        assert_eq!(
            err.code, "CONFIG_ERROR",
            "错误码应为 CONFIG_ERROR: {}",
            err.message
        );
        let _ = std::fs::remove_file(&src);
    }

    // ---------- VoiceGetStatus arm（mock SherpaState + ConfigManager） ----------

    /// 默认（voice.engine 未设）：返回 sherpa-onnx + 当前 init 状态 + error 原文。
    #[tokio::test]
    async fn test_rpc_voice_get_status_default() {
        let (_app, handle, _store_lock) = mock_app();
        handle.manage(crate::sherpa::SherpaState::new());
        let r = rpc_handler_impl::<tauri::test::MockRuntime>(handle, FrontendCmd::VoiceGetStatus)
            .await
            .expect("VoiceGetStatus 不应失败");
        let obj = r.as_object().expect("应返回 JSON 对象");
        assert_eq!(obj["engine"], serde_json::json!("sherpa-onnx"));
        assert_eq!(obj["initStatus"], serde_json::json!(0));
        assert_eq!(obj["error"], serde_json::json!(""));
    }

    /// 已配置 external + init_status=1 → JSON 反映配置与就绪状态。
    #[tokio::test]
    async fn test_rpc_voice_get_status_configured_ready() {
        let (_app, handle, _store_lock) = mock_app();
        handle.manage(crate::sherpa::SherpaState::new());
        let h = handle.clone();
        rpc_handler_impl::<tauri::test::MockRuntime>(
            h,
            FrontendCmd::ConfigSet {
                key: "voice.engine".into(),
                value: serde_json::json!("external"),
            },
        )
        .await
        .expect("ConfigSet voice.engine 失败");
        let st = handle.state::<crate::sherpa::SherpaState>();
        st.init_status.store(1, Ordering::Relaxed);
        *st.init_error.lock().await = "".into();
        let r = rpc_handler_impl::<tauri::test::MockRuntime>(handle, FrontendCmd::VoiceGetStatus)
            .await
            .expect("VoiceGetStatus 不应失败");
        let obj = r.as_object().expect("应返回 JSON 对象");
        assert_eq!(obj["engine"], serde_json::json!("external"));
        assert_eq!(obj["initStatus"], serde_json::json!(1));
        assert_eq!(obj["error"], serde_json::json!(""));
    }

    /// error 状态透传：init_status=2 + init_error 原文 → JSON.error 携带原因。
    #[tokio::test]
    async fn test_rpc_voice_get_status_error_propagated() {
        let (_app, handle, _store_lock) = mock_app();
        handle.manage(crate::sherpa::SherpaState::new());
        let st = handle.state::<crate::sherpa::SherpaState>();
        st.init_status.store(2, Ordering::Relaxed);
        *st.init_error.lock().await = "SenseVoice 模型缺失: C:/xx".into();
        let r = rpc_handler_impl::<tauri::test::MockRuntime>(handle, FrontendCmd::VoiceGetStatus)
            .await
            .expect("VoiceGetStatus 不应失败");
        let obj = r.as_object().expect("应返回 JSON 对象");
        assert_eq!(obj["initStatus"], serde_json::json!(2));
        assert_eq!(
            obj["error"],
            serde_json::json!("SenseVoice 模型缺失: C:/xx")
        );
    }

    /// B4: ConfigManager 未 manage（降级启动）时 VoiceGetStatus 回退默认引擎，不 panic。
    #[tokio::test]
    async fn test_rpc_voice_get_status_no_configmanager_degrades() {
        let _store_lock = store_guard();
        let app = tauri::test::mock_builder()
            .plugin(tauri_plugin_store::Builder::new().build())
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .expect("mock app build failed");
        let handle = app.handle().clone();
        handle.manage(crate::sherpa::SherpaState::new());
        // 故意不 manage ConfigManager —— 模拟 from_app 失败后的降级启动状态
        let r = rpc_handler_impl::<tauri::test::MockRuntime>(handle, FrontendCmd::VoiceGetStatus)
            .await
            .expect("VoiceGetStatus 在 ConfigManager 缺失时必须降级而非 panic");
        let obj = r.as_object().expect("应返回 JSON 对象");
        assert_eq!(obj["engine"], serde_json::json!("sherpa-onnx"));
        assert_eq!(obj["initStatus"], serde_json::json!(0));
    }

    // ---------- SessionLoop 交接（自 yeli-core session_loop/mod.rs 测试迁入，2026-08-24
    // 骨架对齐：rpc_handler_impl/FrontendCmd 属 app 壳，交接测试随 IPC 分发层落位）----------

    use crate::ai_chat::tools::todo::TodoStore;
    use crate::ai_chat::types::ChatMessage;
    use crate::runtime::app_server::RuntimeState;

    fn mock_request(request_id: &str) -> crate::ai_chat::types::ChatRequest {
        crate::ai_chat::types::ChatRequest {
            session_id: "s1".into(),
            messages: vec![ChatMessage {
                role: "user".into(),
                content: "hello".into(),
            }],
            system_prompt: String::new(),
            provider: crate::ai_chat::types::ProviderConfig {
                id: "p1".into(),
                name: "p1".into(),
                provider: "openai".into(),
                base_url: "http://127.0.0.1:1".into(),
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
            request_id: request_id.into(),
            turn_kind: crate::ai_chat::types::TurnKind::Normal,
            tools_curated: false,
            agent_mode: Default::default(),
            subject: String::new(),
        }
    }

    /// mock app：ConfigManager + TodoStore + RuntimeState（tempdir store root）。
    /// 返回 (app, handle, store_lock)。线程由 StartChatStream 惰性建立。
    async fn mock_app_with_runtime() -> (
        tauri::App<tauri::test::MockRuntime>,
        tauri::AppHandle<tauri::test::MockRuntime>,
        StoreGuard,
    ) {
        let _store_lock = store_guard();
        // 隔离 app_data 目录（同 `mock_app`：裸 mock_context 的 identifier 为空串 →
        // app_data_dir() = Roaming 根 → yeli_rust.json 等写进用户 profile）
        let app = tauri::test::mock_builder()
            .plugin(tauri_plugin_store::Builder::new().build())
            .build(crate::test_support::isolated_mock_context())
            .expect("mock app build failed");
        let handle = app.handle().clone();
        let cm = crate::config::ConfigManager::from_app(&handle)
            .expect("ConfigManager::from_app under mock runtime");
        // 每个 mock app 独占 app_data 目录 → store 天然为空；此处清空仅作幂等兜底
        use tauri_plugin_store::StoreExt;
        let store = handle.store("yeli_rust.json").expect("open store");
        store.clear();
        store.save().expect("save cleared store");
        handle.manage(cm);
        handle.manage(TodoStore::new());
        handle.manage(crate::session_loop::types::TurnTimerRegistry::default());
        handle.manage(crate::session_loop::types::TurnCancelRegistry::default());
        let dir = std::env::temp_dir().join(format!("yeli-rpc-{}", uuid::Uuid::new_v4()));
        let rt = RuntimeState::init_with_root(&handle, dir)
            .await
            .expect("RuntimeState::init_with_root");
        handle.manage(rt);
        (app, handle, _store_lock)
    }

    /// 大爆炸重构契约：StartChatStream → RuntimeState.submit_user_message：
    /// 返回 task_id（= request_id）+ 会话线程惰性建立（manager 1 线程）。
    #[tokio::test]
    async fn test_start_chat_stream_submits_turn_to_runtime() {
        let (_app, handle, _store_lock) = mock_app_with_runtime().await;

        let request = mock_request("req-1");
        let r = rpc_handler_impl::<tauri::test::MockRuntime>(
            handle.clone(),
            FrontendCmd::StartChatStream { request },
        )
        .await
        .expect("提交路径不应失败");

        assert_eq!(
            r,
            Value::String("req-1".into()),
            "返回 task_id = request_id"
        );

        let rt = handle.state::<RuntimeState>();
        let threads = rt.inner().manager().list_thread_ids().await;
        assert_eq!(threads.len(), 1, "会话线程惰性建立: {threads:?}");
    }

    /// 同会话第二条消息复用同一线程（ensure 幂等——不重复建线程）。
    #[tokio::test]
    async fn test_start_chat_stream_reuses_session_thread() {
        let (_app, handle, _store_lock) = mock_app_with_runtime().await;

        let r1 = rpc_handler_impl::<tauri::test::MockRuntime>(
            handle.clone(),
            FrontendCmd::StartChatStream {
                request: mock_request("req-1"),
            },
        )
        .await
        .expect("第一条提交");
        assert_eq!(r1, Value::String("req-1".into()));

        let r2 = rpc_handler_impl::<tauri::test::MockRuntime>(
            handle.clone(),
            FrontendCmd::StartChatStream {
                request: mock_request("req-2"),
            },
        )
        .await
        .expect("第二条提交");
        assert_eq!(r2, Value::String("req-2".into()));

        let rt = handle.state::<RuntimeState>();
        let threads = rt.inner().manager().list_thread_ids().await;
        assert_eq!(threads.len(), 1, "同会话复用线程: {threads:?}");
    }

    /// CancelChatStream 无 RuntimeState 线程时幂等空操作（不 panic、返回 Null）。
    #[tokio::test]
    async fn test_cancel_chat_stream_noop_without_threads() {
        let (_app, handle, _store_lock) = mock_app_with_runtime().await;

        let r = rpc_handler_impl::<tauri::test::MockRuntime>(
            handle,
            FrontendCmd::CancelChatStream {
                task_id: "no-such".into(),
            },
        )
        .await
        .expect("cancel 不应失败");
        assert_eq!(r, Value::Null);
    }

    /// CancelChatStream 在回合提交后调用——interrupt 无害（未找到 = 空操作）。
    #[tokio::test]
    async fn test_cancel_chat_stream_after_submit_is_safe() {
        let (_app, handle, _store_lock) = mock_app_with_runtime().await;

        let r1 = rpc_handler_impl::<tauri::test::MockRuntime>(
            handle.clone(),
            FrontendCmd::StartChatStream {
                request: mock_request("req-1"),
            },
        )
        .await
        .expect("提交");
        assert_eq!(r1, Value::String("req-1".into()));

        let r2 = rpc_handler_impl::<tauri::test::MockRuntime>(
            handle,
            FrontendCmd::CancelChatStream {
                task_id: "req-1".into(),
            },
        )
        .await
        .expect("取消已提交回合不应失败");
        assert_eq!(r2, Value::Null);
    }
}
