// src/core/persona/delegationBridge.ts
// Phase 4 §5.1/5.3 — persona↔orchestrator 桥接层（AI 工具调用版）
// 职责：工具定义 → 委托执行 → 进度跟踪 → 结果人设化复述

import { collectAndReconcile, cancelDelegation } from '@/core/orchestrator/delegation'
import { loadAvailableAgents } from '@/core/delegation/agentMeta'
import { openTaskView } from '@/api/orchestrator'
import { getErrorMessage } from '@/core/errors'
import type { AgentDescriptor, DelegationResult, TaskStatusEvent } from '@/core/delegation/types'
import type { FunctionToolDef } from '@/types/config'

// ─── 活跃委托状态（纯数据接口，不持有响应式状态）────────────────

export interface ActiveDelegation {
  taskId: string
  adapterName: string
  objective: string
  status: 'running' | 'completed' | 'failed' | 'timeout' | 'cancelled'
  startedAt: number
  elapsedSecs: number
  summary: string | null
  /** 最近一次 tool_call 进度摘要（序列化 SessionUpdate JSON，v1 只展示摘要不做流式渲染） */
  progress: string | null
  originThreadId?: TaskStatusEvent['origin_thread_id']
}

// ─── 委托工具定义（按可用 registry 动态生成，注册为 AI 可用工具）──────

/** 统一任务书字段：目标、背景/依赖、范围、验收、短标题；工作目录继承会话。 */
function toolForAgent(name: string, label: string): FunctionToolDef {
  return {
    type: 'function',
    function: {
      name: `delegate_to_${name}`,
      description: `把一项任务委托给 ${label} 在本机执行。任务书字段：goal（目标，必填）、context（背景/依赖）、scope（可改与禁改范围）、acceptance（验收标准）、title（短标题）；工作目录继承当前会话，未注明范围时默认现有工作区。完成后须回报改动摘要与验收结果。`,
      parameters: {
        type: 'object',
        properties: {
          goal: { type: 'string', description: '目标：要达成的结果，须可验证' },
          title: { type: 'string', description: '任务短标题，用于任务列表（可选）' },
          context: { type: 'string', description: '背景与依赖：现状、约束、需先读的上下文（可选）' },
          scope: { type: 'string', description: '范围：允许修改的路径/模块，以及禁止修改的路径（可选）' },
          acceptance: { type: 'string', description: '验收标准：如何判定完成（可选）' },
        },
        required: ['goal'],
      },
    },
  }
}

/** 获取委托工具定义列表（供 AI 工具注册使用）。
 *  async：按可用性过滤 —— 后端 available=false 的 agent 不注入对应工具，
 *  避免 LLM 选中后才在 spawn 阶段失败（spawn 侧另有前置检测兜底报错）。 */
export async function getDelegationTools(): Promise<FunctionToolDef[]> {
  let agents: Array<AgentDescriptor & { label: string }>
  try {
    agents = await loadAvailableAgents()
  } catch {
    return []
  }
  return agents.filter(a => a.available).map(a => toolForAgent(a.name, a.label))
}

// ─── 事件处理（委托状态变更 → persona 层响应）──────────────────
// 注：委托工具的执行已收口 Rust（builtin.rs delegate_to_* 分支直连 task action=create，
// 统一 TodoStore 登记 + ProcessManager spawn；2026-08-22 P0 ID 断裂修复的一部分）。
// 前端旧执行路径 executeDelegationTool 已删除——唯一保留的是工具定义注入
//（getDelegationTools）与状态事件消费（handleDelegationEvent）。

/**
 * 处理委托状态变更事件
 * 返回需要在气泡中显示的 persona 风格消息（null 表示不显示）
 */
export async function handleDelegationEvent(
  event: TaskStatusEvent,
  onDelegationUpdate?: (taskId: string, status: ActiveDelegation['status'], summary?: string | null, originThreadId?: string, adapterName?: string) => void,
): Promise<string | null> {
  const { task_id, adapter_name, status, summary, result } = event
  const adapterLabel = adapter_name

  switch (status) {
    case 'started':
      return null

    case 'completed': {
      onDelegationUpdate?.(task_id, 'completed', summary, event.origin_thread_id)
      try {
        await collectAndReconcile(event.session_id, task_id, adapter_name, [])
      } catch (err) {
        console.error('[delegationBridge] 结果回收失败:', err)
      }
      return formatCompletionMessage(adapterLabel, summary, result)
    }

    case 'failed': {
      onDelegationUpdate?.(task_id, 'failed', summary, event.origin_thread_id, adapter_name)
      return `${adapterLabel}那边出了点问题... ${summary || '执行失败了'}，要我再试一次吗？`
    }

    case 'timeout': {
      onDelegationUpdate?.(task_id, 'timeout', undefined, event.origin_thread_id)
      return `${adapterLabel}跑太久了，我已经让它停下来了。要不要换个方式试试？`
    }

    case 'cancelled': {
      onDelegationUpdate?.(task_id, 'cancelled', undefined, event.origin_thread_id)
      return null
    }

    default:
      return null
  }
}

function formatCompletionMessage(
  adapterLabel: string,
  summary: string | null,
  result: DelegationResult | null,
): string {
  if (!result || result.status !== 'success') {
    return `${adapterLabel}回来了，不过结果不太理想... `
  }

  const fileCount = result.file_changes?.length ?? 0
  const parts: string[] = []

  if (summary) {
    parts.push(`${adapterLabel}搞定啦！${summary}`)
  } else {
    parts.push(`${adapterLabel}搞定啦！`)
  }

  if (fileCount > 0) {
    parts.push(`改动了 ${fileCount} 个文件`)
  }

  return `${parts.join('，')}`
}

// ─── 取消委托 ─────────────────────────────────────────────────

export async function cancelActiveDelegation(
  taskId: string,
  onDelegationUpdate?: (taskId: string, status: ActiveDelegation['status']) => void,
): Promise<void> {
  await cancelDelegation(taskId)
  onDelegationUpdate?.(taskId, 'cancelled')
}

// ─── 查看详情（主窗委托面板 → Agent 空间实时页）─────────────────

/**
 * 先确保 Agent 空间窗口存在（未预热时由主窗建窗），再由 Rust `open_task_view` show/focus 并定位任务。
 * 窗口刚建、监听未就绪的冷启动竞态由 Rust 暂存 + Agent 空间挂载后 `getPendingTaskView` 兜住。
 * 失败不抛出：经 `report` 告诉用户为什么没跳过去。
 */
export async function inspectDelegation(
  taskId: string,
  openAgentSpace: () => Promise<void>,
  report: (message: string) => void,
): Promise<void> {
  try {
    await openAgentSpace()
    await openTaskView(taskId, 'live')
  } catch (e) {
    console.warn('[delegationBridge] 打开任务详情失败:', e)
    report(`没能打开任务详情：${getErrorMessage(e)}`)
  }
}
