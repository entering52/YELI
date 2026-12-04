// L5 前端服务层 — Agent 工具 API（会话 grant / todo 状态快照）
// 规则: R5.1.1（invoke 仅在 api 层）
import { invoke } from '@tauri-apps/api/core'
import { invokeRpc } from '@/api/rpc'
import type { TodoState } from '@bindings/TodoState'

/** ask 结构化提问的单题作答（2026-09-13） */
export interface AskAnswer {
  question: string
  /** 选中的选项 label 列表（单选 1 项，多选 ≥1 项） */
  selected: string[]
}

/** ask 结构化提问的整卷答案（SubmitToolConfirmation.answers） */
export interface AskAnswers {
  answers: AskAnswer[]
  /** 用户补充备注（可选） */
  notes?: string
}

/** 「会话始终允许」：写入 Rust SessionGrants，后续同会话同工具跳过确认门 */
export function grantToolApproval(sessionId: string, toolName: string): Promise<void> {
  return invokeRpc<void>({ type: 'grantToolApproval', sessionId, toolName })
}

/**
 * 工具确认回应（**唯一回应路径**，R5.1.1 invoke 只在 api 层）。
 * `rememberCommand`：「始终允许此命令」（2026-09-12 命令白名单）——仅 bash 有意义。
 * 前端只传布尔量、**不传命令文本**：Rust 侧据当前待确认任务状态把该命令的规范形写入
 * `command_allowlist.txt`（规范形定义在 Rust 一处，前端复刻即第二真相源）。
 * 落盘失败不影响本次批准（命令照常执行，仅留 warn）。
 * `answers`：ask 表单态的整卷答案（2026-09-13）——仅 AskQuestionPopup 提交时携带，
 * Rust 侧格式化为「用户回答」文本回传 LLM；其余确认一律不传。
 */
export function submitToolConfirmation(
  toolCallId: string,
  approved: boolean,
  rememberCommand = false,
  answers?: AskAnswers,
): Promise<void> {
  return invokeRpc<void>({ type: 'submitToolConfirmation', toolCallId, approved, rememberCommand, answers })
}

/** 拉取 todo/plan 会话内存态快照（独立 command，不走 rpc_handler） */
export function getTodoState(): Promise<TodoState> {
  return invoke<TodoState>('get_todo_state')
}

/**
 * 用户编辑计划/待办（Agent 工作空间编辑模式）：与 LLM 的 todo/plan/task_* 工具
 * 共用同一 TodoStore，变更同样广播 todo://changed 并持久化。
 * op: add（title）/ remove（id）/ update（id + title?/status?）/ clear_completed / plan_clear
 * id 支持完整 id 或 ≥4 位短 id 前缀。
 */
export function todoEdit(params: {
  op: string
  id?: string
  title?: string
  status?: string
}): Promise<string> {
  return invoke<string>('todo_edit', params)
}
