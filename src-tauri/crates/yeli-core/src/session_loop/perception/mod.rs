// L3 Agent 核心层 — session_loop::perception（Windows 本地上下文感知与关怀系统）
//
// 职责：把「Windows 上正在发生什么」变成「此刻该不该关心 / 该不该打扰」，
//       并以唯一出口（gate）决定是否产生主动 UI。具身智能阶段 3。
//
// 数据流（单向下行，各段不得越权）：
//   win_events（事件泵：WinEvent 钩子 / WTS / 电源，回调只置脏位）
//     → snapshot（瞬时事实采集 + 隐私遮蔽 + 稳定去重）        [PR-0 已就位]
//     → activity（ActivitySession 五态 + end_reason + ContextState）
//     → scores（本地事件价值评分 WPM，纯本地零 LLM）
//     → llm_gate（后台 LLM 唯一入口：批窗 + 最小间隔 + 双预算 + 状态闸）
//     → care（LLM 关怀分析；不变量 I-1：成功返回必写 anima）
//     → neva / timing（决策论净收益 + 时机引擎）→ deferred（素材池）
//     → gate（交互权限门，含 HARD_BLOCK，fail-closed）        ← 唯一出口
//     → 投递（float-overlay / 轻气泡 / IM 路由；用户对话中降级为对话内素材注入）
//
// 铁律：`LLM → UI` 在类型层面不存在（CareDecision 不含窗口句柄与 UI 能力），
//       唯一出口是 `gate::evaluate`。HARD_BLOCK 为编译期常量，配置与 LLM 均不可覆盖。
//
// 规则：R73（文件头注释）、R16（后台任务可取消）、R26（不在主线程做 DB/截图）、
//       R12（无 unwrap）、R15（锁不跨 await）

pub mod activity;
pub mod app_categories;
pub mod blockers;
pub mod candidates;
pub mod care;
pub mod care_runner;
pub mod care_window;
pub mod commands;
pub mod deferred_inject;
pub mod delivery;
pub mod gate;
pub mod llm_gate;
pub mod scores;
pub mod snapshot;
pub mod store;
pub mod types;
pub mod ui_cooldown;
pub mod win_events;
