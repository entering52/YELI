//! Binary to export ts-rs bindings for development.
//! Run: cargo run --bin export_bindings
//! Generates TypeScript types from Rust structs in src-tauri/bindings/
//! 见 lib.rs：压掉 link.exe"正在创建库"信息性 stdout 的 linker_messages 告警
#![allow(linker_messages)]

use ts_rs::TS;

fn main() {
    // 骨架对齐后类型定义分布于 yeli-protocol / yeli-core / app 壳三个 crate，
    // ts-rs 的 export_all 默认写到各类型 derive 处 crate 的 bindings/。
    // 统一重定向到 src-tauri/bindings（前端 @bindings/* 别名的唯一指向，见
    // tsconfig.json），避免导出分裂到 crates/*/bindings。
    let export_dir = std::env::current_dir().unwrap().join("bindings");
    std::env::set_var("TS_RS_EXPORT_DIR", &export_dir);
    yeli_lib::orchestrator::worker::TaskBriefing::export_all().unwrap_or_default();
    yeli_lib::orchestrator::worker::DelegationResult::export_all().unwrap_or_default();
    yeli_lib::orchestrator::worker::DelegationStatus::export_all().unwrap_or_default();
    yeli_lib::orchestrator::worker::FileChange::export_all().unwrap_or_default();
    yeli_lib::orchestrator::worker::ChangeType::export_all().unwrap_or_default();
    yeli_lib::orchestrator::worker::ExternalTaskHandle::export_all().unwrap_or_default();
    yeli_lib::orchestrator::worker::TaskStatusEvent::export_all().unwrap_or_default();
    yeli_lib::anima::model::Memory::export_all().unwrap_or_default();
    yeli_lib::anima::model::MemoryType::export_all().unwrap_or_default();
    yeli_lib::anima::model::Mood::export_all().unwrap_or_default();
    yeli_lib::anima::model::RecalledMemory::export_all().unwrap_or_default();
    yeli_lib::anima::model::AnimaStats::export_all().unwrap_or_default();
    yeli_lib::anima::model::MoodResponse::export_all().unwrap_or_default();
    yeli_lib::events::TaskProgressEvent::export_all().unwrap_or_default();
    yeli_lib::anima::model::EmbeddingStatusResponse::export_all().unwrap_or_default();
    yeli_lib::anima::model::ReembedProgressPayload::export_all().unwrap_or_default();
    yeli_lib::anima::model::EmbedderStatusPayload::export_all().unwrap_or_default();
    // R4.2.3: v1.3 记忆星图跨 IPC structs
    yeli_lib::anima::graph::GraphQueryRequest::export_all().unwrap_or_default();
    yeli_lib::anima::graph::GraphCursor::export_all().unwrap_or_default();
    yeli_lib::anima::graph::GraphDetailRequest::export_all().unwrap_or_default();
    yeli_lib::anima::graph::GraphNode::export_all().unwrap_or_default();
    yeli_lib::anima::graph::GraphEdge::export_all().unwrap_or_default();
    yeli_lib::anima::graph::GraphPage::export_all().unwrap_or_default();
    yeli_lib::anima::graph::GraphActivationPayload::export_all().unwrap_or_default();
    yeli_lib::anima::graph::GraphChangedPayload::export_all().unwrap_or_default();
    // R4.2.3: v2.0 关系记忆跨 IPC structs（Relation / 更新入参 / 变更与删除事件 payload）
    yeli_lib::anima::relations::Relation::export_all().unwrap_or_default();
    yeli_lib::events::RelationChangedPayload::export_all().unwrap_or_default();
    // 矛盾检测/记忆修订（2026-09-22）：L2 判定结果 + 修订事件 payload。
    // 两侧 .ts 已随 W2 生成，但此前未登记进本 bin —— 重跑 export_bindings 会不产出。
    yeli_lib::anima::immune::ConflictVerdict::export_all().unwrap_or_default();
    yeli_lib::events::MemoryRevisedPayload::export_all().unwrap_or_default();
    // 同上根因、2026-09-25 补齐的另一批：这 4 个类型的 .ts 此前只存在于磁盘上，
    // 从未登记进本 bin ⇒ 重跑 codegen 不再产出，而 src/ 仍在 import 它们，
    // 于是类型检查落在**过期副本**上（bindings/ 被 .gitignore，差异无人可见）。
    yeli_lib::anima::immune::EraseFilter::export_all().unwrap_or_default();
    yeli_lib::anima::immune::MemoryVersion::export_all().unwrap_or_default();
    // 记忆册（管理面）：列表查询 / 条目 / 置顶·更正·忘掉结果
    yeli_lib::anima::memory_book::MemoryListQuery::export_all().unwrap_or_default();
    yeli_lib::anima::memory_book::MemoryEntry::export_all().unwrap_or_default();
    yeli_lib::anima::memory_book::MemoryListPage::export_all().unwrap_or_default();
    yeli_lib::anima::memory_book::PinResult::export_all().unwrap_or_default();
    yeli_lib::anima::memory_book::CorrectResult::export_all().unwrap_or_default();
    yeli_lib::anima::memory_book::ForgetResult::export_all().unwrap_or_default();
    yeli_lib::orchestrator::process_manager::AgentDescriptor::export_all().unwrap_or_default();
    // 多 Agent 委托升级（2026-11-14）：会话档案 / 原生界面动作 / 实时记录事件
    yeli_lib::orchestrator::worker::DelegationSessionRecord::export_all().unwrap_or_default();
    yeli_lib::orchestrator::worker::NativeSessionRef::export_all().unwrap_or_default();
    yeli_lib::orchestrator::worker::OpenNativeHint::export_all().unwrap_or_default();
    yeli_lib::events::TaskTranscriptEvent::export_all().unwrap_or_default();
    yeli_lib::events::TaskViewRequest::export_all().unwrap_or_default();
    yeli_lib::events::TaskViewResult::export_all().unwrap_or_default();
    // R4.2.3: AI Chat 跨 IPC structs
    yeli_lib::ai_chat::types::ProviderConfig::export_all().unwrap_or_default();
    yeli_lib::ai_chat::types::ToolDefinition::export_all().unwrap_or_default();
    yeli_lib::ai_chat::types::DangerLevel::export_all().unwrap_or_default();
    yeli_lib::ai_chat::types::TurnKind::export_all().unwrap_or_default();
    yeli_lib::ai_chat::types::ChatRequest::export_all().unwrap_or_default();
    yeli_lib::ai_chat::types::ChatMessage::export_all().unwrap_or_default();
    // R4.2.3: SessionLoop（1c 渲染交接 / 1d IM 迁移 / L2 GoalEngine）跨 IPC structs
    yeli_lib::session_loop::types::TurnClaimResult::export_all().unwrap_or_default();
    yeli_lib::session_loop::types::UnclaimedTurn::export_all().unwrap_or_default();
    yeli_lib::events::TurnAvailablePayload::export_all().unwrap_or_default();
    yeli_lib::events::TurnCompletedPayload::export_all().unwrap_or_default();
    // runtime 上下文压缩事件（agent://context-compacted，2026-08-28 前端出口补齐）
    yeli_lib::events::ContextCompactedPayload::export_all().unwrap_or_default();
    // 前端直接 import 的其余事件 payload（2026-09-25 补齐，根因同上：磁盘上有 .ts
    // 但本 bin 不产出 ⇒ codegen 结果与前端依赖不一致，且 bindings/ 被 gitignore 无从发现）
    yeli_lib::events::AgentStatePayload::export_all().unwrap_or_default();
    yeli_lib::events::ConfigChangedPayload::export_all().unwrap_or_default();
    yeli_lib::events::ImSendRequestPayload::export_all().unwrap_or_default();
    // R4.2.3: L2 GoalEngine 跨 IPC structs
    yeli_lib::session_loop::goal_engine::GoalStatus::export_all().unwrap_or_default();
    yeli_lib::session_loop::goal_engine::PauseReason::export_all().unwrap_or_default();
    yeli_lib::events::GoalDecompStepWire::export_all().unwrap_or_default();
    yeli_lib::events::GoalDecompositionPayload::export_all().unwrap_or_default();
    yeli_lib::events::GoalPauseReasonPayload::export_all().unwrap_or_default();
    yeli_lib::events::GoalStatePayload::export_all().unwrap_or_default();
    // R4.2.3: todo/plan 会话态跨 IPC structs（2026-08-11 任务工具扩展 exec_task_id/output；
    // TodoChangedPayload 依赖 TodoState → TodoItem，递归导出三份绑定）
    yeli_lib::events::TodoChangedPayload::export_all().unwrap_or_default();
    // R4.2.3: Agent 任务进度事件（agent://progress，步骤/工具级感知）
    yeli_lib::events::AgentProgressPayload::export_all().unwrap_or_default();
    // R4.2.3: 配置跨 IPC structs
    yeli_lib::config::ProviderInfo::export_all().unwrap_or_default();
    yeli_lib::config::McpConfig::export_all().unwrap_or_default();
    // R4.2.3: TTS 语音测试跨 IPC structs（S1 P1-2 测试/热切换迁移 Rust）
    yeli_lib::tts::TtsTestVoiceConfig::export_all().unwrap_or_default();
    // R4.2.3: IM 配置跨 IPC structs
    yeli_lib::im::ImConfig::export_all().unwrap_or_default();
    yeli_lib::im::QqChannelConfig::export_all().unwrap_or_default();
    yeli_lib::im::WeChatChannelConfig::export_all().unwrap_or_default();
    yeli_lib::im::ImChannelSecrets::export_all().unwrap_or_default();
    yeli_lib::im::ImChannelStatus::export_all().unwrap_or_default();
    // A2A 服务配置跨 IPC struct（2026-08-21）
    yeli_lib::a2a::A2aConfig::export_all().unwrap_or_default();
    // 设置页技能管理跨 IPC struct（2026-09-11：文件源列表取代前端 fs 插件扫描）
    yeli_lib::ai_chat::tools::skill_tool::SkillFileEntry::export_all().unwrap_or_default();
    // ask 结构化提问（2026-09-13）：确认载荷（askForm 字段递归带出
    // AskForm/AskQuestion/AskOption 三件套绑定）
    yeli_lib::events::ToolConfirmRequiredPayload::export_all().unwrap_or_default();
    // PTY 会话信息（2026-08-24：随统一 TS_RS_EXPORT_DIR 迁入，前端 PtyInfoDto 镜像源）
    yeli_lib::exec_runtime::pty::PtyInfo::export_all().unwrap_or_default();
    // 线程管理（2026-08-28 前端桥: listThreads/threadStatusSnapshot/forkSessionThread）——
    // StoredThread + ThreadStatusSnapshot（递归带出 ThreadStatus/ActiveTurnSnapshot）;
    // ForkBoundarySpec 为内部 tag 枚举，前端 src/api/threads.ts 手写镜像（wire 由
    // rpc.rs 契约测试守护）。
    yeli_lib::runtime::thread_store::StoredThread::export_all().unwrap_or_default();
    yeli_lib::runtime::protocol::ThreadStatusSnapshot::export_all().unwrap_or_default();
    // 感知关怀系统只读视图（延迟关怀池 / 决策审计 / 当日统计）跨 IPC structs
    yeli_lib::session_loop::perception::commands::DeferredCareItem::export_all()
        .unwrap_or_default();
    yeli_lib::session_loop::perception::commands::CareDecisionItem::export_all()
        .unwrap_or_default();
    yeli_lib::session_loop::perception::commands::RouteCount::export_all().unwrap_or_default();
    yeli_lib::session_loop::perception::commands::PerceptionStatsDay::export_all()
        .unwrap_or_default();
    // 姿态事件 payload（anima://posture → src/live2d/posture-map.ts）
    yeli_lib::events::PosturePayload::export_all().unwrap_or_default();
    // 媒体任务台账（2026-09-25 视频任务卡）：`mediaListTasks` 的返回体。
    // 前端**必须**用生成类型而不是手抄 interface——本仓库已经因为"磁盘上有 .ts 但
    // codegen 不产出"漂移过一轮（scripts/bindings-contract.test.mjs 就是那次的锚）。
    yeli_lib::media::task::MediaTask::export_all().unwrap_or_default();
    yeli_lib::media::task::TaskStatus::export_all().unwrap_or_default();
    println!("✅ bindings exported to src-tauri/bindings/");
}
