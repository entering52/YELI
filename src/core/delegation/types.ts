// src/core/delegation/types.ts
// 跨边界类型由 ts-rs 从 Rust worker.rs 自动生成 — 手工同步已废弃
// 运行 `cargo run --bin export_bindings` 更新生成文件
// 首次 clone 后运行 `node scripts/ensure-bindings-stub.cjs` 创建临时 stub

// Re-export ts-rs generated types
export type { TaskBriefing } from '@bindings/TaskBriefing'
export type { DelegationResult } from '@bindings/DelegationResult'
export type { DelegationStatus } from '@bindings/DelegationStatus'
export type { ExternalTaskHandle } from '@bindings/ExternalTaskHandle'
export type { TaskStatusEvent } from '@bindings/TaskStatusEvent'
export type { FileChange } from '@bindings/FileChange'
export type { ChangeType } from '@bindings/ChangeType'
export type { TaskProgressEvent } from '@bindings/TaskProgressEvent'
export type { AgentDescriptor } from '@bindings/AgentDescriptor'
export type { TaskTranscriptEvent } from '@bindings/TaskTranscriptEvent'
export type { DelegationSessionRecord } from '@bindings/DelegationSessionRecord'
export type { NativeSessionRef } from '@bindings/NativeSessionRef'
export type { OpenNativeHint } from '@bindings/OpenNativeHint'

// ─── TS-only 类型（不跨 Rust/TS 边界）───────────────────────────

/** 风险等级（设计文档 4.7.1） */
export type RiskTier = 0 | 1 | 2

/** 校验结果 */
export type VerificationResult = 'passed' | 'soft_fail' | 'hard_fail' | 'pending' | 'skipped'

/** 最终动作 */
export type FinalAction = 'accepted' | 'rolled_back' | 'escalated' | 'retrying' | null

/** 委托校验记录（delegation_verification 表） */
export interface DelegationVerificationRow {
  id: number
  session_id: string
  task_id: string
  target_agent: string
  risk_tier: RiskTier
  declared_scope: string | null
  snapshot_ref: string | null
  started_at: number
  completed_at: number | null
  verification_result: VerificationResult | null
  verification_details: string | null
  final_action: FinalAction
  retry_count: number
}

/** 校验详情结构 */
export interface VerificationDetails {
  scope: { passed: boolean; message: string }
  lint: { passed: boolean; message: string } | null
  build: { passed: boolean; message: string } | null
  test: { passed: boolean; message: string } | null
}

/** adapter 名称 — 与 Rust agent_registry 白名单对齐（ACP：opencode / deepseek / command_code；Claude CLI：claude） */
export type AdapterName =
  | 'opencode'
  | 'claude'
  | 'deepseek'
  | 'command_code'
