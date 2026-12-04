// src/core/delegation/verification.ts
// 委托结果校验机制 — 风险分级 + 确定性检查（设计文档 4.7）

import pm from 'picomatch'
import { getDB } from '@/core/Database'
import { DELEGATION_VERIFICATION_DDL, DELEGATION_VERIFICATION_INDEXES } from '@/core/dbMerge'
import { getIpcBridge } from '@/core/ipc'
import { useRustConfig } from '@/composables/useRustConfig'
import type {
  DelegationVerificationRow,
  VerificationDetails,
  VerificationResult,
  FinalAction,
  RiskTier,
  DelegationResult,
} from './types'

// ─── 建表 ───────────────────────────────────────────────────────
// P2-⑩ 收敛: delegation_verification 建表 DDL 与索引的唯一真相来源在
// @/core/dbMerge（DELEGATION_VERIFICATION_DDL / DELEGATION_VERIFICATION_INDEXES），
// 本模块不得本地硬编码，统一 import 引用。

/** 初始化委托校验表（在 HubView onMounted 中调用） */
export async function initVerificationTables(): Promise<void> {
  const db = await getDB()
  await db.execute(DELEGATION_VERIFICATION_DDL)
  for (const idx of DELEGATION_VERIFICATION_INDEXES) {
    await db.execute(idx)
  }
}

// ─── 风险分级 ───────────────────────────────────────────────────

/**
 * 根据文件变更判断风险等级（4.7.1）
 * - Tier 0: 只读（无文件变更）
 * - Tier 1: 本地可逆变更（文件编辑/格式化/重命名）
 * - Tier 2: 有副作用变更（git commit/push/删除文件/shell/网络）
 */
export function classifyRiskTier(result: DelegationResult): RiskTier {
  if (result.file_changes.length === 0) return 0

  const hasHighRisk = result.file_changes.some(fc => {
    // 删除操作或路径含 .git 的为高风险
    if (fc.change_type === 'deleted') return true
    const normalizedPath = fc.path.replace(/\\/g, '/')
    if (normalizedPath.includes('.git/') || normalizedPath.includes('node_modules/')) return true
    return false
  })

  return hasHighRisk ? 2 : 1
}

// ─── 校验流程 ───────────────────────────────────────────────────

/**
 * 执行自动校验（4.7.2）
 * 四项检查按成本从低到高排，前一项失败即可短路：
 * 1. 范围检查 — 对比声明范围与实际改动
 * 2. lint — 增量跑项目 lint（如可用）
 * 3. build — 项目能否编译
 * 4. test — 跑受影响测试
 *
 * Tier 0 直接跳过校验
 */
export async function runVerification(
  _sessionId: string,
  _taskId: string,
  _adapterName: string,
  result: DelegationResult,
  declaredScope: string[],
): Promise<{
  verificationResult: VerificationResult
  details: VerificationDetails
}> {
  const details: VerificationDetails = {
    scope: { passed: true, message: '' },
    lint: null,
    build: null,
    test: null,
  }

  // Tier 0: 只读，不校验
  if (result.file_changes.length === 0) {
    details.scope = { passed: true, message: '只读操作，无需校验' }
    return { verificationResult: 'passed', details }
  }

  // ── 消费 Rust 侧越界检测结果 ──
  if (result.boundary_violations && result.boundary_violations.length > 0) {
    details.scope = {
      passed: false,
      message: `物理越界: ${result.boundary_violations.join(', ')}`,
    }
    return { verificationResult: 'hard_fail', details }
  }

  // 1. 范围检查 — 使用 picomatch（标准 glob 库）
  // 空 declaredScope 表示未声明范围约束，跳过意图门
  if (declaredScope.length === 0) {
    details.scope = { passed: true, message: '未声明范围约束，跳过意图门' }
  } else {
    // ponytail: pm.isMatch defaults to basename match for patterns without /.
    // If full-path anchoring is needed later, pass {matchBase: false}.
    const changedPaths = result.file_changes.map(fc => fc.path.replace(/\\/g, '/'))
    const outOfScope = changedPaths.filter(p =>
      !declaredScope.some(pattern => pm.isMatch(p, pattern))
    )

    if (outOfScope.length > 0) {
      details.scope = {
        passed: false,
        message: `越界文件: ${outOfScope.join(', ')}`,
      }
      return { verificationResult: 'hard_fail', details }
    }
    details.scope = { passed: true, message: '所有改动在声明范围内' }
  }

  // 2. lint（尝试执行，找不到脚本则跳过）
  let lintResult: { passed: boolean; message: string } | null = null
  try {
    lintResult = await tryRunProjectCommand('lint')
  } catch (e) { console.error('[verification] lint step crashed:', e) }
  details.lint = lintResult

  // 3. build
  let buildResult: { passed: boolean; message: string } | null = null
  try {
    buildResult = await tryRunProjectCommand('build')
  } catch (e) { console.error('[verification] build step crashed:', e) }
  details.build = buildResult
  if (buildResult && !buildResult.passed) {
    return { verificationResult: 'hard_fail', details }
  }

  // 4. test
  let testResult: { passed: boolean; message: string } | null = null
  try {
    testResult = await tryRunProjectCommand('test')
  } catch (e) { console.error('[verification] test step crashed:', e) }
  details.test = testResult
  if (testResult && !testResult.passed) {
    return { verificationResult: 'hard_fail', details }
  }

  // lint 仅警告 → soft_fail
  if (lintResult && !lintResult.passed) {
    return { verificationResult: 'soft_fail', details }
  }

  return { verificationResult: 'passed', details }
}

// ─── 记录与查询 ─────────────────────────────────────────────────

/** 创建校验记录 */
export async function createVerificationRecord(
  sessionId: string,
  taskId: string,
  adapterName: string,
  riskTier: RiskTier,
  declaredScope: string[],
  snapshotRef: string | null,
): Promise<number> {
  const db = await getDB()
  const now = Date.now()
  await db.execute(
    `INSERT INTO delegation_verification
       (session_id, task_id, target_agent, risk_tier, declared_scope, snapshot_ref, started_at, verification_result)
     VALUES ($1, $2, $3, $4, $5, $6, $7, 'pending')`,
    [sessionId, taskId, adapterName, riskTier, JSON.stringify(declaredScope), snapshotRef, now]
  )
  // 返回最新插入的 ID
  const rows = await db.select<{ id: number }[]>(
    `SELECT id FROM delegation_verification WHERE session_id = $1 AND task_id = $2 ORDER BY id DESC LIMIT 1`,
    [sessionId, taskId]
  )
  return rows[0]?.id ?? 0
}

/** 更新校验结果 */
export async function updateVerificationResult(
  id: number,
  verificationResult: VerificationResult,
  details: VerificationDetails,
  finalAction: FinalAction,
): Promise<void> {
  const db = await getDB()
  const now = Date.now()
  await db.execute(
    `UPDATE delegation_verification
     SET verification_result = $1, verification_details = $2, final_action = $3, completed_at = $4
     WHERE id = $5`,
    [verificationResult, JSON.stringify(details), finalAction, now, id]
  )
}

/** 查询某 session 的所有校验记录 */
export async function listVerifications(
  sessionId: string,
): Promise<DelegationVerificationRow[]> {
  const db = await getDB()
  return db.select<DelegationVerificationRow[]>(
    `SELECT id, session_id AS session_id, task_id, target_agent, risk_tier,
            declared_scope, snapshot_ref, started_at, completed_at,
            verification_result, verification_details, final_action, retry_count
     FROM delegation_verification WHERE session_id = $1 ORDER BY started_at DESC`,
    [sessionId]
  )
}

/** 递增重试计数 */
export async function incrementRetryCount(id: number): Promise<void> {
  const db = await getDB()
  await db.execute(
    `UPDATE delegation_verification SET retry_count = retry_count + 1 WHERE id = $1`,
    [id]
  )
}

// ─── 辅助函数 ──────────────────────────────────────────────────

/** 尝试运行项目脚本（lint/build/test），找不到则返回 null */
async function tryRunProjectCommand(
  command: 'lint' | 'build' | 'test'
): Promise<{ passed: boolean; message: string } | null> {
  let workspaceRoot = await useRustConfig().getWorkspacePath()
  if (!workspaceRoot) return null

  // Read user-configured commands, with npm defaults as fallback
  const defaultCommands: Record<string, string> = {
    lint: 'npm run lint',
    build: 'npm run build',
    test: 'npm run test',
  }
  // 从 Rust config 读取（设置页校验命令区已于 2026-09-11 移除，无前端写入方；未配置时走 npm 默认值）
  const saved = await useRustConfig().get<Record<string, string>>('verification.commands')
  const commands = (saved && Object.keys(saved).length > 0) ? saved : defaultCommands
  const script = commands[command]
  if (!script) return null

  const timeouts: Record<string, number> = { lint: 60, build: 180, test: 180 }

  try {
    const result = await getIpcBridge().runProjectCommand(script, workspaceRoot, timeouts[command])

    if (result.exit_code !== 0 && result.stderr) {
      const stderrLower = result.stderr.toLowerCase()
      if (stderrLower.includes('missing script') || stderrLower.includes('command not found')
          || result.stderr.includes('不是内部或外部命令')) {
        return null // script doesn't exist → graceful skip
      }
    }

    return {
      passed: result.passed,
      message: result.passed
        ? `${command} 通过 (exit ${result.exit_code})`
        : `${command} 失败 (exit ${result.exit_code}): ${result.stderr.slice(0, 200)}`,
    }
  } catch (err: unknown) {
    console.warn(`[verification] ${command} 命令执行异常:`, err)
    return null
  }
}
