//! 前端 RPC 入口：`FrontendCmd`（IPC wire format 的唯一定义）+ 分发路由。
//!
//! 处理逻辑按领域拆在同级模块里（分支体自原 `rpc.rs` 逐字搬迁，零行为变更）：
//! `chat` / `settings` / `media` / `im` / `orchestrator` / `system`；`provider_probe` 是 `settings`
//! 的探测辅助。本文件只保留 enum 定义、ACL 门禁入口 `rpc_handler`、以及对 `FrontendCmd`
//! **穷尽**的路由 —— 新增变体不在这里挑一个领域，编译直接失败。

use crate::error::{AppError, ErrorPayload};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use tauri::{AppHandle, Manager};

mod chat;
mod click_through;
mod im;
mod media;
mod orchestrator;
mod provider_probe;
mod settings;
mod system;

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
    // IM 渠道控制面（阶段四 Commit 3）：取代设置页经 `im://start|stop|restart|request-status|login|
    // login-poll|login-input|login-cancel|pairing-confirm` 事件向前端 IMLifecycle 发控制命令。
    // 仅 settings 窗口可调（acl.rs）；状态/登录结果仍经 `im://status-changed` / `im://login*` /
    // `im://pairing*` 事件回传（线格式不变）。
    ImStart {
        channel: String,
    },
    ImStop {
        channel: String,
    },
    ImRestart {
        channel: String,
    },
    ImRequestStatus {
        channel: String,
    },
    ImLogin {
        channel: String,
    },
    ImLoginPoll {
        channel: String,
    },
    ImLoginInput {
        channel: String,
        input: String,
    },
    ImLoginCancel {
        channel: String,
    },
    ImPairingConfirm {
        channel: String,
        code: String,
    },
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
    /// 主窗口委托面板点击：拉起 Agent 空间并定位到任务（view 缺省 live）
    OpenTaskView {
        task_id: String,
        view: Option<String>,
    },
    /// Agent 空间挂载握手：取走冷启动期间暂存的查看请求
    GetPendingTaskView,
    /// 设置页「退出夜璃」前的只读查询：运行中的委托数 + 正在执行的目标数
    RunningWorkSummary,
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
    // 粘贴图片字节入场（2026-12-15，输入框 Ctrl+V）：前端把剪贴板图片转 base64 经 IPC
    // 传入，Rust 解码（≤20MB）后走与 ImageAdmit 相同的 image_store::admit 管线，返回结构一致。
    // 序列化 wire：{ type: 'imageAdmitBytes', dataBase64 }。
    ImageAdmitBytes {
        data_base64: String,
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
    // ── 聊天记录（阶段三 Commit 1：自前端 `@tauri-apps/plugin-sql` 收口到 yeli-core 的 rusqlite 层）──
    // 签名与行为契约见 `yeli_core::chat_history`；前端落点是 `src/core/Database.ts` 中保持原签名的 6 个导出函数。
    /// 读会话历史（最近 `limit` 条，升序）：返回 `ChatHistoryRow[]`。
    ChatHistoryFetch {
        session_id: String,
        limit: u32,
    },
    /// 写一条消息：返回新行 rowid（成功但拿不到时为 null）；失败一律报错。
    ChatHistoryInsert {
        role: String,
        content: String,
        session_id: String,
        source: String,
        #[serde(default)]
        tool_entries: Option<String>,
        #[serde(default)]
        parts: Option<String>,
        #[serde(default)]
        turn_id: Option<String>,
    },
    /// 会话分叉的显示历史复制：返回复制行数。`boundary` 省略 / `latest` = 全量。
    ChatHistoryCopySession {
        source_session_id: String,
        target_session_id: String,
        #[serde(default)]
        boundary: Option<crate::runtime::thread_store::ForkBoundarySpec>,
    },
    /// 清空某会话的聊天行（只删 `chat_history`）。
    ChatHistoryClear {
        session_id: String,
    },
    /// 聊天总条数：返回 `{ total }`。
    ChatHistoryStats,
    /// 「一键清除数据」里前端业务表的部分：返回**未能清空**的表名数组（空 = 全清干净）。
    /// 逐表隔离、忽略 `no such table`、库打不开 = 全部表名；**不因清理失败而报错**。
    ClearFrontendTables,
    // ── 任务树 / 委托校验记录（阶段三 Commit 2：自前端 `@tauri-apps/plugin-sql` 收口到 yeli-core 的 rusqlite 层）──
    // 契约见 `yeli_core::orchestrator::task_store`；前端落点是 `src/core/task/tree.ts` 与
    // `src/core/delegation/verification.ts` 里保持原签名的导出函数（wire 层在 `src/api/taskStore.ts`）。
    /// 某 session 的全部任务：返回 `TaskRow[]`（camelCase）。
    TaskList {
        session_id: String,
    },
    /// 创建任务（选号 + 写 task + 写 created 事件，单事务）：返回新 `TaskRow`。
    TaskCreate {
        session_id: String,
        #[serde(default)]
        parent_task_id: Option<String>,
        summary: String,
        #[serde(default)]
        owner: Option<String>,
    },
    /// 转换任务状态（单事务）：返回转换后的 `TaskRow`；终态 / 非法转换是 no-op（返回未改动的行）。
    TaskTransition {
        session_id: String,
        task_id: String,
        kind: crate::orchestrator::task_store::TaskEventKind,
        #[serde(default)]
        summary: Option<String>,
    },
    /// 删除任务及全部后代 + 事件历史（单事务）：返回删除的节点总数。
    TaskDelete {
        session_id: String,
        task_id: String,
    },
    /// 创建委托校验记录（初始 `pending`）：返回新行 id。
    DelegationVerificationCreate {
        session_id: String,
        task_id: String,
        target_agent: String,
        risk_tier: u8,
        declared_scope: Vec<String>,
        #[serde(default)]
        snapshot_ref: Option<String>,
    },
    /// 写回校验结果 + 最终动作（同时写 `completed_at`）。
    DelegationVerificationUpdate {
        id: i64,
        verification_result: crate::orchestrator::task_store::VerificationResult,
        details: crate::orchestrator::task_store::VerificationDetails,
        #[serde(default)]
        final_action: Option<crate::orchestrator::task_store::FinalAction>,
    },
    /// 某 session 的全部校验记录（`started_at` 倒序）：返回 `DelegationVerificationRow[]`（snake_case 列名）。
    DelegationVerificationList {
        session_id: String,
    },
    /// 递增某条校验记录的重试计数。
    DelegationVerificationIncrementRetry {
        id: i64,
    },
    /// 整条任务链（当前任务 + 全部祖先）的重试总数：一次后端查询走完祖先链，返回数字。
    DelegationVerificationCountChainRetries {
        session_id: String,
        task_id: String,
    },
    /// 前端本地日志上报（Step 3）：写入 yeli-core 内存环形缓冲，供 read_console 自省。
    PushConsoleLog {
        level: String,
        source: String,
        message: String,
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

/// 领域模块的兜底分支：`rpc_handler_impl` 把一个变体路由给了不处理它的领域。
/// 编译期的穷尽性由本文件的路由 match 保证；本函数只防"路由表与领域分支漂移"，
/// 该漂移由 `tests::routing` 的静态对账拦截，运行期正常不可达。
fn unrouted(cmd: &FrontendCmd) -> ErrorPayload {
    let name = serde_json::to_value(cmd)
        .ok()
        .and_then(|v| v.get("type").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_else(|| "unknown".to_string());
    ErrorPayload::from(AppError::Internal(format!(
        "rpc 分发错误：命令 {name} 被路由到不处理它的领域模块"
    )))
}

/// 泛型分发实现（R 参数化以便 mock 测试用 MockRuntime 直接覆盖）。
/// 生产路径由非泛型 wrapper `rpc_handler`（Wry）转发；**刻意不加 `pub`** ⇒ 跨文件那条绕过留痕的入口写不出来（评审 101 B3）。
async fn rpc_handler_impl<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    cmd: FrontendCmd,
) -> Result<Value, ErrorPayload> {
    match cmd {
        cmd @ (FrontendCmd::StartChatStream { .. }
        | FrontendCmd::CancelChatStream { .. }
        | FrontendCmd::SubmitDelegationResult { .. }
        | FrontendCmd::BroadcastEmotion { .. }
        | FrontendCmd::SubmitToolConfirmation { .. }
        | FrontendCmd::GrantToolApproval { .. }
        | FrontendCmd::GetAllMcpTools { .. }
        | FrontendCmd::ExecuteMcpTool { .. }
        | FrontendCmd::ListThreads { .. }
        | FrontendCmd::ThreadStatusSnapshot { .. }
        | FrontendCmd::ForkSessionThread { .. }
        | FrontendCmd::ChatHistoryFetch { .. }
        | FrontendCmd::ChatHistoryInsert { .. }
        | FrontendCmd::ChatHistoryCopySession { .. }
        | FrontendCmd::ChatHistoryClear { .. }
        | FrontendCmd::ChatHistoryStats) => chat::dispatch(app, cmd).await,
        cmd @ (FrontendCmd::ConfigGet { .. }
        | FrontendCmd::ConfigGetBatch { .. }
        | FrontendCmd::ConfigSet { .. }
        | FrontendCmd::ConfigGetProviders { .. }
        | FrontendCmd::ConfigSetProviders { .. }
        | FrontendCmd::ConfigSetProviderApiKey { .. }
        | FrontendCmd::ConfigGetTtsList { .. }
        | FrontendCmd::ProviderTestConnection { .. }
        | FrontendCmd::ProviderListModels { .. }
        | FrontendCmd::MotionAliasSet { .. }) => settings::dispatch(app, cmd).await,
        cmd @ (FrontendCmd::MediaGetConfig { .. }
        | FrontendCmd::MediaSetConfig { .. }
        | FrontendCmd::MediaSetApiKey { .. }
        | FrontendCmd::MediaTestImage { .. }
        | FrontendCmd::MediaListTasks { .. }
        | FrontendCmd::MediaCancelTask { .. }
        | FrontendCmd::TranscribeAudio { .. }
        | FrontendCmd::ClearHubBackground { .. }
        | FrontendCmd::DeleteModelFolder { .. }
        | FrontendCmd::AttachmentsCopy { .. }
        | FrontendCmd::ImageAdmit { .. }
        | FrontendCmd::ImageAdmitBytes { .. }
        | FrontendCmd::ImageRefPath { .. }
        | FrontendCmd::TtsSynthesize { .. }
        | FrontendCmd::TtsTestVoice { .. }
        | FrontendCmd::TtsHotSwitchModel { .. }
        | FrontendCmd::VoiceGetStatus { .. }) => media::dispatch(app, cmd).await,
        cmd @ (FrontendCmd::ImGetConfig { .. }
        | FrontendCmd::ImStart { .. }
        | FrontendCmd::ImStop { .. }
        | FrontendCmd::ImRestart { .. }
        | FrontendCmd::ImRequestStatus { .. }
        | FrontendCmd::ImLogin { .. }
        | FrontendCmd::ImLoginPoll { .. }
        | FrontendCmd::ImLoginInput { .. }
        | FrontendCmd::ImLoginCancel { .. }
        | FrontendCmd::ImPairingConfirm { .. }) => im::dispatch(app, cmd).await,
        cmd @ (FrontendCmd::OrchestratorSpawn { .. }
        | FrontendCmd::OrchestratorCancel { .. }
        | FrontendCmd::OrchestratorCollectResult { .. }
        | FrontendCmd::OrchestratorListActive { .. }
        | FrontendCmd::OrchestratorCleanupFinished { .. }
        | FrontendCmd::OrchestratorListAgents { .. }
        | FrontendCmd::OrchestratorGetRecord { .. }
        | FrontendCmd::OrchestratorListRecords { .. }
        | FrontendCmd::OrchestratorReadTranscript { .. }
        | FrontendCmd::OrchestratorOpenNative { .. }
        | FrontendCmd::OpenTaskView { .. }
        | FrontendCmd::GetPendingTaskView
        | FrontendCmd::RunningWorkSummary
        | FrontendCmd::TryAcquireWriter { .. }
        | FrontendCmd::SetPending { .. }
        | FrontendCmd::ReleaseWriter { .. }
        | FrontendCmd::ActiveWriterCount { .. }
        | FrontendCmd::RunProjectCommand { .. }
        | FrontendCmd::RunSimpleCommand { .. }
        | FrontendCmd::TaskList { .. }
        | FrontendCmd::TaskCreate { .. }
        | FrontendCmd::TaskTransition { .. }
        | FrontendCmd::TaskDelete { .. }
        | FrontendCmd::DelegationVerificationCreate { .. }
        | FrontendCmd::DelegationVerificationUpdate { .. }
        | FrontendCmd::DelegationVerificationList { .. }
        | FrontendCmd::DelegationVerificationIncrementRetry { .. }
        | FrontendCmd::DelegationVerificationCountChainRetries { .. }) => {
            orchestrator::dispatch(app, cmd).await
        }
        cmd @ (FrontendCmd::FileExists { .. }
        | FrontendCmd::CopyToAppData { .. }
        | FrontendCmd::ClearAllData { .. }
        | FrontendCmd::ClearFrontendTables { .. }
        | FrontendCmd::SetClickThrough { .. }
        | FrontendCmd::PluginList { .. }
        | FrontendCmd::PluginInstallFromDir { .. }
        | FrontendCmd::PluginApprove { .. }
        | FrontendCmd::PluginSetEnabled { .. }
        | FrontendCmd::PluginUninstall { .. }
        | FrontendCmd::PtySpawn { .. }
        | FrontendCmd::PtyWrite { .. }
        | FrontendCmd::PtyResize { .. }
        | FrontendCmd::PtyKill { .. }
        | FrontendCmd::PtyList { .. }
        | FrontendCmd::PtyReadFrom { .. }
        | FrontendCmd::PushConsoleLog { .. }) => system::dispatch(app, cmd).await,
    }
}

#[cfg(test)]
pub(crate) mod tests;
