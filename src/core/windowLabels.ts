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
  /** Agent 浮窗第 0 号槽位（show_float 实例池；Rust 动态建窗，不参与位置保存/恢复） */
  floatOverlay: 'float-overlay',
} as const

/** 是否为浮窗实例池窗口：`float-overlay`（槽位 0）或 `float-overlay-1..7` */
export function isFloatOverlayLabel(label: string): boolean {
  return label === WINDOW_LABELS.floatOverlay || label.startsWith(`${WINDOW_LABELS.floatOverlay}-`)
}
