//! L5 前端服务层 — Tauri 窗口尺寸集中常量（内容优先设计）
//! 职责: 7 个窗口宽高的前端唯一真相来源，镜像 windowLabels.ts 模式。
//!
//! 设计原则: 内容优先，不为凑比例牺牲可用性 —
//!   · 主窗口族（hub/settings/agent-space）统一 680 高度，并排时顶边对齐
//!   · chat 高度优先（多显示消息），console 宽度优先（等宽字体长行）
//!   · 黄金比例 φ 仅用于纵向伴随窗口（agent-space/deskpet），横向窗口按内容定宽
//!
//! ⚠️ hub 窗口由 src-tauri/tauri.conf.json 静态声明（Tauri 无法读 TS 常量），
//!    改动 hub 尺寸时必须与 tauri.conf.json 手动同步，禁止单侧发明。

/** 黄金比例 φ = (1 + √5) / 2 */
export const PHI = 1.618033988749895

/** 纵向黄金矩形：高 = 宽 × φ */
const goldenPortrait = (width: number): number => Math.round(width * PHI)

export const WINDOW_SIZES = {
  /** 主控台（Live2D 立绘需高度；宽度容纳侧栏+输入区即可） */
  hub: { width: 980, height: 680, minWidth: 720, minHeight: 520 },
  /** 设置中心（硬约束：侧栏 200 + 内容区 max 720 + 边距，完整展示不留白） */
  settings: { width: 1040, height: 680 },
  /** 聊天室（高度优先：640 比 520 多显示约 4 条消息） */
  chatRoom: { width: 880, height: 640 },
  /** 日志中心（等宽字体长行，宽度优先；900/560 ≈ φ） */
  consoleRoom: { width: 900, height: 560 },
  /** Agent Space（纵向黄金矩形：宽 = 680 ÷ φ，与 hub 等高） */
  agentSpace: { width: Math.round(680 / PHI), height: 680 },
  /** 桌宠（纵向黄金矩形，放大一档保证模型居中完整显示） */
  deskpet: { width: 400, height: goldenPortrait(400) },
  /** 记忆星图（全画布可视化，标准分辨率） */
  animaStarmap: { width: 1280, height: 800, minWidth: 960, minHeight: 600 },
} as const
