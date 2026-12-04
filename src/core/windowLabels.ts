//! L5 前端服务层 — Tauri 窗口 label 集中常量
//! 职责: 7 个窗口 label 的前端唯一真相来源，镜像 Rust 侧裸字符串
//!       （src-tauri/src/acl.rs ALL_WINDOWS / window_manager.rs）。
//!       新增窗口或改动 label 时必须两端同步，禁止单侧发明。
//!
//! ⚠️ 与 Rust 侧保持一致：`hub / settings / chat-room / console-room /
//!    deskpet / agent-space / anima-starmap`（acl.rs `ConfigGet` 全量窗口清单）。

export const WINDOW_LABELS = {
  hub: 'hub',
  settings: 'settings',
  chatRoom: 'chat-room',
  consoleRoom: 'console-room',
  deskpet: 'deskpet',
  agentSpace: 'agent-space',
  animaStarmap: 'anima-starmap',
  /** Agent 浮窗（show_float 工具；Rust 动态定位，不参与位置保存/恢复） */
  floatOverlay: 'float-overlay',
} as const
