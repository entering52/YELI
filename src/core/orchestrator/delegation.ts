// src/core/orchestrator/delegation.ts
// DelegationResult 回收 — 整合进 checkpoint §6/§7/§8/§12 + 校验流程

import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import { EVENT } from '@/types/events'
import { getIpcBridge } from '@/core/ipc'
import { createTask, transitionTask, listTasks } from '@/core/task/tree'
import { useRustConfig } from '@/composables/useRustConfig'
import { assembleTaskBriefing } from './briefing'
import {
  classifyRiskTier,
  createVerificationRecord,
  updateVerificationResult,
  runVerification,
  incrementRetryCount,
} from '@/core/delegation/verification'
import type {
  TaskStatusEvent,
  TaskProgressEvent,
  TaskTranscriptEvent,
  DelegationSessionRecord,
  OpenNativeHint,
  ExternalTaskHandle,
  AdapterName,
} from '@/core/delegation/types'

// ─── 委托发起 ──────────────────────────────────────────────────

/**
 * 发起一次外部委托（完整流程）
 * 1. 创建任务树节点（owner = external:<adapter>:<pending>）
 * 2. 组装 TaskBriefing
 * 3. 调用 Rust orchestrator_spawn
 * 4. 更新任务 owner 字段
 */
export async function delegateTask(params: {
  sessionId: string
  adapterName: AdapterName
  objective: string
  workspaceRoot: string
  forbiddenPaths?: string[]
  timeoutSecs?: number
  parentTaskId?: string | null
  projectId?: string
}): Promise<ExternalTaskHandle> {
  const {
    sessionId, adapterName, objective, workspaceRoot,
    forbiddenPaths = [], timeoutSecs = 300, parentTaskId = null, projectId,
  } = params

  // 1. 创建任务
  const owner = `external:${adapterName}:pending`
  const task = await createTask(sessionId, parentTaskId, objective, owner)

  // 2. 组装 Briefing（adapter_cmd 固定 null，不再读路径配置 D.5）
  const briefing = await assembleTaskBriefing({
    taskId: task.id,
    sessionId,
    objective,
    workspaceRoot,
    forbiddenPaths,
    timeoutSecs,
    projectId,
  })

  // 3. 调用 Rust spawn
  const handle = await getIpcBridge().orchestratorSpawn(adapterName, briefing)

  // 4. 更新任务状态为 in_progress + owner
  await transitionTask(sessionId, task.id, 'started')

  console.log(`[delegation] 已委托 ${adapterName}: task=${task.id}, handle=${handle.task_id}`)
  return handle
}

// ─── 委托取消 ──────────────────────────────────────────────────

/**
 * 取消一个正在运行的委托
 */
export async function cancelDelegation(taskId: string): Promise<void> {
  await getIpcBridge().orchestratorCancel(taskId)
  console.log(`[delegation] 已发送取消: task=${taskId}`)
}

// ─── 委托结果回收 ────────────────────────────────────────────────

/**
 * 收集委托结果并执行校验 + 整合（4.4/4.7 节）
 * 1. 调用 Rust collect_result 获取 DelegationResult
 * 2. 分类风险等级
 * 3. 执行自动校验
 * 4. 根据校验结果决定：采纳 / 回滚重试 / 升级人工
 * 5. 更新任务树状态
 */
export async function collectAndReconcile(
  sessionId: string,
  taskId: string,
  adapterName: string,
  declaredScope: string[],
): Promise<void> {
  // 1. 收集结果
  const result = await getIpcBridge().orchestratorCollectResult(taskId, 300)

  // 2. 风险分级
  const riskTier = classifyRiskTier(result)

  // 3. 创建校验记录
  const verificationId = await createVerificationRecord(
    sessionId, taskId, adapterName, riskTier, declaredScope, null,
  )

  // 4. 执行校验
  const { verificationResult, details } = await runVerification(
    sessionId, taskId, adapterName, result, declaredScope,
  )

  // 5. 决定最终动作
  let finalAction: 'accepted' | 'rolled_back' | 'escalated' | 'retrying' = 'accepted'

  if (verificationResult === 'hard_fail') {
    if (verificationId === 0) {
      finalAction = 'escalated'
      await transitionTask(sessionId, taskId, 'blocked', '校验记录创建失败，无法重试')
    } else {
      const chainRetries = await countChainRetries(sessionId, taskId)
      if (chainRetries < 1) {
        await incrementRetryCount(verificationId)
        const tasks = await listTasks(sessionId)
        const originalTask = tasks.find(t => t.id === taskId)
        const originalObjective = originalTask?.summary || taskId
        const workspaceRoot = await useRustConfig().getWorkspacePath()
        if (!workspaceRoot) {
          console.warn(`[delegation] 未配置工作区路径，无法重试: task=${taskId}`)
          finalAction = 'escalated'
          await transitionTask(sessionId, taskId, 'blocked', '未配置工作区路径，无法自动重试')
        } else {
          const retryObjective = `[重试] 上次校验失败: ${result.errors?.join('; ') || '未知错误'}\n原任务: ${originalObjective}`
          try {
            await delegateTask({
              sessionId,
              adapterName: adapterName as AdapterName,
              objective: retryObjective,
              workspaceRoot,
              parentTaskId: taskId,
              timeoutSecs: 300,
            })
            console.log(`[delegation] 已发起重试: parent=${taskId}`)
            finalAction = 'retrying'
            await transitionTask(sessionId, taskId, 'retrying', `已发起重试子任务`)
          } catch (e) {
            console.error(`[delegation] 重试发起失败:`, e)
            finalAction = 'escalated'
            await transitionTask(sessionId, taskId, 'blocked', `重试发起失败: ${e}`)
          }
        }
        console.warn(`[delegation] 校验失败，action=${finalAction}: task=${taskId}`)
      } else {
        finalAction = 'escalated'
        await transitionTask(sessionId, taskId, 'blocked', '校验失败，需要人工确认')
        console.warn(`[delegation] 重试后仍失败，已升级人工: task=${taskId}`)
      }
    }
  } else if (verificationResult === 'soft_fail') {
    finalAction = 'accepted'
    console.log(`[delegation] lint 警告但已采纳: task=${taskId}`)
  } else {
    finalAction = 'accepted'
  }

  // 6. 更新校验记录
  await updateVerificationResult(verificationId, verificationResult, details, finalAction)

  // 7. 更新任务树（采纳则标记 done）
  if (finalAction === 'accepted') {
    await transitionTask(sessionId, taskId, 'done', result.summary)
  }

  console.log(`[delegation] 回收完成: task=${taskId}, result=${verificationResult}, action=${finalAction}`)
}

/** 统计整条任务链的总重试次数（当前任务 + 所有祖先），防止无限嵌套 */
async function countChainRetries(sessionId: string, taskId: string): Promise<number> {
  const { getDB } = await import('@/core/Database')
  const db = await getDB()

  // 从当前任务向上遍历到根，收集整条链的 task_id
  const chainIds: string[] = []
  let currentId: string | null = taskId
  while (currentId) {
    chainIds.push(currentId)
    const rows: { parentTaskId: string | null }[] = await db.select(
      `SELECT parent_task_id AS parentTaskId FROM task WHERE session_id = $1 AND id = $2`,
      [sessionId, currentId]
    )
    currentId = rows[0]?.parentTaskId ?? null
  }

  if (chainIds.length === 0) return 0

  const placeholders = chainIds.map((_, i) => `$${i + 2}`).join(',')
  const rows = await db.select<{ total: number }[]>(
    `SELECT COALESCE(SUM(retry_count), 0) AS total
     FROM delegation_verification
     WHERE session_id = $1 AND task_id IN (${placeholders})`,
    [sessionId, ...chainIds]
  )
  return rows[0]?.total ?? 0
}

// ─── 事件订阅 ──────────────────────────────────────────────────

/**
 * 订阅委托状态变更事件（Rust emit → TS listen）
 * 返回 unlisten 函数
 */
export async function subscribeToTaskStatus(
  callback: (event: TaskStatusEvent) => void,
): Promise<UnlistenFn> {
  return await listen<TaskStatusEvent>(
    EVENT.TASK_STATUS,
    (event) => callback(event.payload),
  )
}

/**
 * 订阅委托进度事件（Rust emit EVENT_TASK_PROGRESS → TS listen）
 * v1 只更新进度摘要，不做流式渲染
 * 返回 unlisten 函数
 */
export async function subscribeToTaskProgress(
  callback: (event: TaskProgressEvent) => void,
): Promise<UnlistenFn> {
  return await listen<TaskProgressEvent>(
    EVENT.TASK_PROGRESS,
    (event) => callback(event.payload),
  )
}

// ─── 查询接口 ──────────────────────────────────────────────────

/** 列出当前活跃的委托任务 */
export async function listActiveDelegations(): Promise<ExternalTaskHandle[]> {
  return await getIpcBridge().orchestratorListActive()
}

// ─── 会话档案 / 实时观察 / 原生界面（2026-11-14 多 Agent 升级）──────

/** 订阅实时记录流（文本增量/工具调用/原生会话绑定） */
export async function subscribeToTaskTranscript(
  callback: (event: TaskTranscriptEvent) => void,
): Promise<UnlistenFn> {
  return await listen<TaskTranscriptEvent>(EVENT.TASK_TRANSCRIPT, (event) =>
    callback(event.payload),
  )
}

/** 订阅委托会话档案变化 */
export async function subscribeToTaskSession(
  callback: (record: DelegationSessionRecord) => void,
): Promise<UnlistenFn> {
  return await listen<DelegationSessionRecord>(EVENT.TASK_SESSION, (event) =>
    callback(event.payload),
  )
}

/** 全量委托会话档案（含历史落盘记录） */
export async function listDelegationRecords(limit = 100): Promise<DelegationSessionRecord[]> {
  return await getIpcBridge().orchestratorListRecords(limit)
}

/** 读取落盘 transcript（JSONL），用于历史任务回看 */
export async function readDelegationTranscript(taskId: string): Promise<TaskTranscriptEvent[]> {
  const text = await getIpcBridge().orchestratorReadTranscript(taskId)
  const events: TaskTranscriptEvent[] = []
  for (const line of text.split('\n')) {
    const trimmed = line.trim()
    if (!trimmed) continue
    try {
      events.push(JSON.parse(trimmed) as TaskTranscriptEvent)
    } catch {
      // 尾部可能被截断的单行直接丢弃，不影响其它行回放
    }
  }
  return events
}

/** 推导「打开原生工作界面」动作（程序与参数由 Rust 白名单拼装） */
export async function openNativeHint(taskId: string): Promise<OpenNativeHint> {
  return await getIpcBridge().orchestratorOpenNative(taskId)
}
