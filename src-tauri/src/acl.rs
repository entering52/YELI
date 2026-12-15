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
        //（2026-08-14 打通 todo ↔ 委托栏：LLM task action=create 与前端 delegateTask 同源 ProcessManager）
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

        // 仅 settings —— IM 渠道控制面（启停/登录/配对确认）。配对码只在本机设置页输入才算“显式放行”，
        // 所以其它窗口一律不开。
        FrontendCmd::ImStart { .. }
        | FrontendCmd::ImStop { .. }
        | FrontendCmd::ImRestart { .. }
        | FrontendCmd::ImRequestStatus { .. }
        | FrontendCmd::ImLogin { .. }
        | FrontendCmd::ImLoginPoll { .. }
        | FrontendCmd::ImLoginInput { .. }
        | FrontendCmd::ImLoginCancel { .. }
        | FrontendCmd::ImPairingConfirm { .. } => &["settings"],

        // 仅 hub —— motion 别名等 hub 专属配置与结果回收。
        // （IM 密钥回传面 `ImGetChannelSecrets` 已在阶段四审计中整体移除：渠道适配器在 Rust
        // 内直读 `ImChannelSecrets::load`，不再向任何前端窗口暴露 IM 密钥。）
        FrontendCmd::MotionAliasSet { .. } | FrontendCmd::OrchestratorCollectResult { .. } => {
            &["hub"]
        }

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

        // 主窗委托面板 → Agent 空间定位任务；只有 Agent 空间自己取暂存的查看请求
        FrontendCmd::OpenTaskView { .. } => &["hub"],
        FrontendCmd::GetPendingTaskView => &["agent-space"],

        // 仅 settings ——「退出夜璃」前的只读计数（运行中委托 / 正在执行的目标），无写入面
        FrontendCmd::RunningWorkSummary => &["settings"],

        // hub + settings —— 项目命令执行
        FrontendCmd::RunProjectCommand { .. } => &["hub", "settings"],

        // hub + deskpet —— 语音输入（STT）
        FrontendCmd::TranscribeAudio { .. } => &["hub", "deskpet"],

        // hub + chat-room + deskpet —— 附件复制（chat 会话文件）+ 图片统一入场/引用解析
        //（2026-08-22 附件链路；2026-12-15 输入框粘贴/快捷输入接入，与聊天命令同域）
        FrontendCmd::AttachmentsCopy { .. }
        | FrontendCmd::ImageAdmit { .. }
        | FrontendCmd::ImageAdmitBytes { .. }
        | FrontendCmd::ImageRefPath { .. } => &["hub", "chat-room", "deskpet"],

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

        // ── 任务树 / 委托校验记录（阶段三 Commit 2：原前端 plugin-sql 直连的 9 个入口）──
        // 按**实际运行调用方的窗口**最小放行（查自调用链，不是按模块猜）：
        // · 读任务树：hub（`collectAndReconcile` 重试时取原任务摘要）+ agent-space（任务树面板 `useAgentSpace`）。
        FrontendCmd::TaskList { .. } => &["hub", "agent-space"],
        // · 删任务：只有 agent-space 任务树节点的 ✕ 按钮（`TaskTreeNode.vue`）。
        FrontendCmd::TaskDelete { .. } => &["agent-space"],
        // · 建/转任务 + 校验记录全部读写：只有 hub —— `delegateTask` / `collectAndReconcile` 经
        //   `HubView` 的 `handleDelegationEvent` 驱动（与 hub-only 的 `OrchestratorCollectResult` 同窗）。
        //   `DelegationVerificationList` 目前没有调用方，跟随其所属模块的唯一运行窗口。
        FrontendCmd::TaskCreate { .. }
        | FrontendCmd::TaskTransition { .. }
        | FrontendCmd::DelegationVerificationCreate { .. }
        | FrontendCmd::DelegationVerificationUpdate { .. }
        | FrontendCmd::DelegationVerificationList { .. }
        | FrontendCmd::DelegationVerificationIncrementRetry { .. }
        | FrontendCmd::DelegationVerificationCountChainRetries { .. } => &["hub"],

        // ── 聊天记录（阶段三 Commit 1：原前端 plugin-sql 直连的 6 个入口）──
        // 经 `useChat`/`useChatMessage` 读写会话历史的窗口 = hub / chat-room / deskpet（与 StartChatStream 同域）。
        FrontendCmd::ChatHistoryFetch { .. }
        | FrontendCmd::ChatHistoryInsert { .. }
        | FrontendCmd::ChatHistoryClear { .. } => &["hub", "chat-room", "deskpet"],
        // 分叉复制：只有 chat-room 的 `useForkSession`（与 ForkSessionThread 同窗）。
        FrontendCmd::ChatHistoryCopySession { .. } => &["chat-room"],
        // 总条数：仅 hub 的 `useAppInit`（Anima 未就绪时的记忆计数回退）。
        FrontendCmd::ChatHistoryStats => &["hub"],
        // 前端业务表清除：与 ClearAllData 同级的隐私面，只开 settings。
        FrontendCmd::ClearFrontendTables => &["settings"],

        // 前端本地日志上报（Step 3）：各业务窗口可写入内存日志环形缓冲（只写日志，无敏感面）。
        FrontendCmd::PushConsoleLog { .. } => &[
            "hub",
            "chat-room",
            "deskpet",
            "settings",
            "agent-space",
            "console-room",
            "anima-starmap",
        ],
    }
}

/// 变体级 ACL：某窗口 label 是否被允许调用某 FrontendCmd。
/// 未知/未出现在任何列表的 label 一律拒绝（fail-closed，R4.4.1 每窗口最小授权）。
pub fn window_allows_app_cmd(window_label: &str, cmd: &FrontendCmd) -> bool {
    allowed_windows(cmd).contains(&window_label)
}

#[cfg(test)]
mod tests;
