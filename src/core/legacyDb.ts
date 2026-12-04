//! L5 前端服务层 — 旧独立记忆库文件名契约
//! 职责: 双库合并遗留文件名 / 备份前缀的唯一真相来源（TS 侧）
//! 对应规则: R2.5（单一数据库文件）
//!
//! ⚠️ 必须与 Rust 侧 `src-tauri/src/lib.rs` 的
//! LEGACY_MEMORY_DB_FILE / LEGACY_BACKUP_PREFIX 保持一致
//! —— 由 db-merge-drift 守护测试校验，禁止单独改动。

/** 旧版独立记忆库文件名（双库合并的搬迁源，ensureMerged 探测目标） */
export const LEGACY_MEMORY_DB_FILE = 'yeli_memory.db'

/** ensureMerged 备份旧库时的改名前缀: `${LEGACY_MEMORY_DB_FILE}.bak-<ts>` */
export const LEGACY_BACKUP_PREFIX = `${LEGACY_MEMORY_DB_FILE}.bak-`
