// src/core/memory/types.ts
// 记忆系统核心类型定义

/** 记忆根目录子目录名 */
export const MEMORY_ROOT_SUBDIR = 'memory'

/** 记忆文件的作用域 */
export type MemoryScope = 'global' | 'projects' | 'sessions' | 'personas'

/** 记忆文件类型 */
export type MemoryFileType = 'memory' | 'checkpoint' | 'notes' | 'progress' | 'free'
