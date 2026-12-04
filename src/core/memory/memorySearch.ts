//! L5 前端服务层 — memory 根目录路径工具
//! 职责: memory 根目录（getMemoryRoot）与作用域子目录（ensureMemoryDir）的创建与路径拼接。
//! 对应规则: R2.5（单一数据库文件）。
//!
//! 已退役文件记忆索引（2026-09-23）：本模块现只提供 memory 根目录路径工具。
//! 原「文件记忆索引」整链（memory_meta 表 + contentless memory_fts + 单文件增量
//! 同步 reconcilePath）已物理退役——索引自建表以来 0 行 0 读者，形态结构性坏
//! （contentless + unicode61 对中文召回由排版决定、snippet 恒 NULL），且
//! memory_meta.body 存 .md 全文原文构成隐私残留。全部量级去向：
//!   · 对话「全量记录」的检索索引 = Rust 侧 chat_history_fts（external-content
//!     FTS5 + trigram + 触发器），语义召回仍由 anima（memory 工具）承担；
//!   · memory_meta / memory_fts 由前端迁移 v8 / v9 DROP（见 Database.ts
//!     TABLE_MIGRATIONS），其 DDL 常量已从 dbMerge.ts 删除。
//! 文件名保留（避免 6 处 import churn；改名 memoryPaths.ts 见裁决 §12 后续项）。

import { appDataDir, join } from '@tauri-apps/api/path'
import { getFileSystem } from '@/core/fs'
import type { MemoryScope } from './types'
import { MEMORY_ROOT_SUBDIR } from './types'

// ─── §1 Path Utilities ─────────────────────────────────────────

/** Get memory root directory, ensure it exists */
export async function getMemoryRoot(): Promise<string> {
  const appData = await appDataDir()
  const root = await join(appData, MEMORY_ROOT_SUBDIR)
  const hasDir = await getFileSystem().exists(root)
  if (!hasDir) {
    await getFileSystem().mkdir(root, { recursive: true })
  }
  return root
}

/** Ensure memory/<scope>/<scopeId>/ subdirectory exists */
export async function ensureMemoryDir(scope: MemoryScope, scopeId: string): Promise<string> {
  const root = await getMemoryRoot()
  let dir: string
  if (scopeId) {
    dir = await join(root, scope, scopeId)
  } else {
    dir = await join(root, scope)
  }
  const hasDir = await getFileSystem().exists(dir)
  if (!hasDir) {
    await getFileSystem().mkdir(dir, { recursive: true })
  }
  return dir
}
