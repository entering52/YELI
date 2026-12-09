// src/core/orchestrator/briefing.ts
// L5 前端服务（core 纯 TS，编排线 ④）— TaskBriefing 组装：从项目 MEMORY.md、
// 近期对话原文 摘取相关内容，按各自预算打包并整体钳制
// 规范：R44（strict，禁 any）、R12（禁 panic 类裸调用）、二轮裁决 B-12（下）
//
// ── 2026-12-01：删除 checkpoint 来源 ──
// checkpoint 全链路（checkpoint.ts / trigger.ts / boundary.ts / sectionExtractor.ts /
// writerCoordinator.ts）已整体删除：门槛 43200 token 在本产品规模从未达到（实测单会话
// 上限 ≈16,197），生产中 checkpoint.md 从未真正落盘，本函数此前对该来源的读取恒产出空串。
// `context_excerpt` 现在只有两个来源：项目 MEMORY.md 与本会话的 chat_history 全量原文
// （全量原文每回合必写、永不陈旧，是本来就在运行的真实数据源）。
//
// ── 第二来源「近期对话原文」的来历（2026-09-23，用户逐字授权「关于这个你可以做」）──
// `chat_history` 是全量逐字原文库（每回合必写、永不缺数据），前端本就有连接 ⇒
// 零新写入方、永不陈旧。
//
// 预算纪律（`estimateTokens` 单一真相源，见 @/core/tokenBudget）：
//   逐段预算 = MEMORY.md 1500 字符上限（既有，未动）+ 近期对话
//   {@link RECENT_TURNS_TOKEN_BUDGET}；整体再由 {@link CONTEXT_EXCERPT_MAX_TOKENS}
//   钳一次（两段拼完后的兜底上界）。

import { estimateTokens, truncateToTokenBudget } from '@/core/tokenBudget'
import { fetchHistory } from '@/core/Database'
import { getFileSystem } from '@/core/fs'
import { join } from '@tauri-apps/api/path'
import { getMemoryRoot } from '@/core/memory/memorySearch'
import type { TaskBriefing } from '@/core/delegation/types'

// ─── 近期对话摘要的预算 ──────────────────────────────────────────
export const RECENT_TURNS_TOKEN_BUDGET = 800
/** 单条消息保留的最大字符数（先按字符钳一次 ⇒ 单条超长消息无法独自吃光整个 token 预算） */
export const RECENT_TURN_MAX_CHARS = 300
/** 从 DB 取回的候选行数上限（实际保留几条由 token 预算从最新往回决定） */
export const RECENT_TURNS_FETCH_LIMIT = 20
/**
 * `context_excerpt` 整体上界（token）。
 * 两段各自有预算，但 MEMORY.md(≤1500 字符，中文可达 ≈2700 token) + 近期对话(800)
 * 在极端组合下可超出常态总量，故拼完后再钳一次。
 * 常态下（MEMORY.md 不存在）总长 ≈800 token，钳制不触发。
 */
export const CONTEXT_EXCERPT_MAX_TOKENS = 4000

/** 段间分隔符（预算计算里按 token 计入——否则拼接后的总长会超出上界） */
const PART_SEPARATOR = '\n\n'

/** `chat_history` 中代表「人类可读对话」的角色；`tool` 行是工具结果 JSON，不进背景上下文 */
const CONVERSATION_ROLES = new Set(['user', 'assistant'])

/**
 * 读取该会话最近的对话原文（`chat_history` 全量记录），按 token 预算从最新往回取。
 *
 * - 数据源：`fetchHistory`（全量逐字原文库；每回合必写）
 * - 预算：从**最新**一条往回累加，超预算即停 ⇒ 老消息被丢弃、新消息一定保留，
 *   输出仍按时间正序（阅读/喂 prompt 均为正序）
 * - 空数据 / 无 DB / 查询失败 → 返回 `''`（不抛错，调用方拼出的仍是今天的行为）
 */
async function readRecentConversation(
  sessionId: string,
  budgetTokens: number = RECENT_TURNS_TOKEN_BUDGET
): Promise<string> {
  let rows: { role: string | null; content: string | null }[]
  try {
    rows = await fetchHistory(RECENT_TURNS_FETCH_LIMIT, sessionId)
  } catch (e) {
    // fetchHistory 内部已 catch 并返回 []；此处是防御（错误不静默吞：先留日志）
    console.warn('[briefing] 读取会话近期对话失败:', e)
    return ''
  }

  const picked: string[] = []
  let used = 0
  for (let i = rows.length - 1; i >= 0; i--) {
    const role = rows[i].role ?? ''
    if (!CONVERSATION_ROLES.has(role)) continue
    const content = (rows[i].content ?? '').trim()
    if (!content) continue

    const clipped = content.slice(0, RECENT_TURN_MAX_CHARS)
    const line = `${role}: ${clipped}${content.length > RECENT_TURN_MAX_CHARS ? '…' : ''}`
    const tokens = estimateTokens(line)
    if (used + tokens > budgetTokens) break
    used += tokens
    picked.unshift(line)
  }
  return picked.join('\n\n')
}

/**
 * 组装 TaskBriefing
 * 从项目 MEMORY.md、本会话近期对话原文摘取与该任务相关的内容，
 * 总长由 {@link CONTEXT_EXCERPT_MAX_TOKENS} 钳住
 */
export async function assembleTaskBriefing(params: {
  taskId: string
  sessionId: string
  objective: string
  workspaceRoot: string
  forbiddenPaths: string[]
  timeoutSecs: number
  projectId?: string
}): Promise<TaskBriefing> {
  const { taskId, sessionId, objective, workspaceRoot, forbiddenPaths, timeoutSecs, projectId } = params

  // 1. 从项目 MEMORY.md 摘取（如果有）
  let memoryExcerpt = ''
  if (projectId) {
    memoryExcerpt = await readMemoryExcerpt(projectId)
  }

  // 2. 从本会话的「全量记录」（chat_history）摘取近期对话原文
  const recentExcerpt = await readRecentConversation(sessionId)
  const recentPart = recentExcerpt ? `--- Recent Conversation ---\n${recentExcerpt}` : ''

  // 3. 项目记忆段独占「总预算 − 新来源份额」的剩余额度，近期对话**独占**自己的 800
  //    额度后再拼接 ⇒ 总钳制不会把近期对话整段吞掉（若只做一次整体截断，超预算时
  //    先被砍掉的恰是最后追加的这一段）。
  const headParts: string[] = []
  if (memoryExcerpt) {
    headParts.push(`--- Project Memory ---\n${memoryExcerpt}`)
  }
  const headBudget = Math.max(
    0,
    CONTEXT_EXCERPT_MAX_TOKENS - estimateTokens(recentPart) - estimateTokens(PART_SEPARATOR)
  )
  const head = truncateToTokenBudget(headParts.join(PART_SEPARATOR), headBudget)

  // 4. 拼接 + 整体兜底钳制（headBudget 已扣掉新来源份额与分隔符 ⇒ 常态下这一步是
  //    恒等操作：预算内原样返回；留着防后续编辑破坏上述分配）
  const context_excerpt = truncateToTokenBudget(
    [head, recentPart].filter(Boolean).join(PART_SEPARATOR),
    CONTEXT_EXCERPT_MAX_TOKENS
  )

  return {
    task_id: taskId,
    session_id: sessionId,
    objective,
    context_excerpt,
    workspace_root: workspaceRoot,
    forbidden_paths: forbiddenPaths,
    timeout_secs: timeoutSecs,
    // 路径配置已被白名单架空（D.5）：adapter_cmd 固定为 null，Rust 侧 acp_validate 的 override 参数保留（向后兼容）
    adapter_cmd: null,
    // 前端入口委派均为工程任务：完整模板（只读轻量模板仅由 task 工具 read_only=true 触发）
    read_only: false,
  }
}

/**
 * 读取项目 MEMORY.md 的摘要（前 N 行，预算内）
 */
async function readMemoryExcerpt(projectId: string): Promise<string> {
  try {
    const root = await getMemoryRoot()
    const memoryPath = await join(root, 'projects', projectId, 'MEMORY.md')
    const content = await getFileSystem().readTextFile(memoryPath)

    // 简单截断：取前 1500 字符
    if (content.length <= 1500) return content
    return content.slice(0, 1500) + '\n\n*[...truncated]*'
  } catch (e) {
    // ENOENT / not found is expected; log only unexpected errors
    if (!String(e).includes('not found') && !String(e).includes('ENOENT')) {
      console.warn('[briefing] read MEMORY.md failed:', e)
    }
    return ''
  }
}
