// 阶段三 Commit 2：任务树 / 委托校验记录收口到 Rust 之后的前端 wire 契约。
//
// 钉三件事：
//  ① `core/task/tree.ts` 与 `core/delegation/verification.ts` 里**保持原签名**的导出函数，发出的就是
//    Rust `FrontendCmd` 期望的 JSON（字段名 / 显式 null / 省略的可选项）——Rust 侧有同形 wire 测试
//    （src-tauri/src/rpc/tests/task_store.rs），两边各钉一半；
//  ② 失败原样抛出：写类不得虚报成功；`countChainRetries` 是「还能不能再重试」的闸，读失败不得读成 0；
//  ③ 这些模块与 `useAppInit` 不再直连 plugin-sql（`getDB` / `Database`），也不再有 initTaskTables /
//    initVerificationTables。

import { describe, it, expect, beforeEach } from 'vitest'
import { readFileSync } from 'node:fs'
import { dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { mockInvoke } from '../../mocks/tauri-core'
import { listTasks, createTask, transitionTask, deleteTask } from '@/core/task/tree'
import {
  createVerificationRecord,
  updateVerificationResult,
  listVerifications,
  incrementRetryCount,
} from '@/core/delegation/verification'
import { verificationCountChainRetries } from '@/api/taskStore'
import type { VerificationDetails } from '@/core/delegation/types'

/** rpc_handler 收到的全部命令（`invoke('rpc_handler', { cmd })` 的 cmd） */
const sentCmds = () =>
  mockInvoke.mock.calls
    .filter((c: unknown[]) => c[0] === 'rpc_handler')
    .map((c: unknown[]) => (c[1] as { cmd: Record<string, unknown> }).cmd)

const taskRow = {
  id: 'T1', sessionId: 's', parentTaskId: null, status: 'open', summary: 'x',
  owner: null, createdAt: 1, lastEventAt: 1, endedAt: null,
}

beforeEach(() => {
  mockInvoke.mockReset()
})

describe('任务树 wire（core/task/tree.ts → rpc_handler）', () => {
  it('listTasks 发 taskList 并原样返回行', async () => {
    mockInvoke.mockResolvedValue([taskRow])
    await expect(listTasks('s')).resolves.toEqual([taskRow])
    expect(sentCmds()).toEqual([{ type: 'taskList', sessionId: 's' }])
  })

  it('createTask：没给的可选参数发显式 null，给了就原样发；返回 Rust 生成的行', async () => {
    mockInvoke.mockResolvedValue(taskRow)
    await expect(createTask('s', null, '实现登录')).resolves.toEqual(taskRow)
    await createTask('s', 'T1', '子任务', 'external:claude:pending')
    expect(sentCmds()).toEqual([
      { type: 'taskCreate', sessionId: 's', parentTaskId: null, summary: '实现登录', owner: null },
      { type: 'taskCreate', sessionId: 's', parentTaskId: 'T1', summary: '子任务', owner: 'external:claude:pending' },
    ])
  })

  it('transitionTask：summary 缺省 ⇒ 不带该键语义（undefined 经 JSON 被丢弃 = 保留原摘要）', async () => {
    mockInvoke.mockResolvedValue(taskRow)
    await transitionTask('s', 'T1', 'started')
    await transitionTask('s', 'T1', 'done', '完成')
    const [a, b] = sentCmds()
    expect(a).toMatchObject({ type: 'taskTransition', sessionId: 's', taskId: 'T1', kind: 'started' })
    expect(JSON.parse(JSON.stringify(a))).not.toHaveProperty('summary')
    expect(b).toEqual({ type: 'taskTransition', sessionId: 's', taskId: 'T1', kind: 'done', summary: '完成' })
  })

  it('deleteTask 发 taskDelete，返回删除的节点数', async () => {
    mockInvoke.mockResolvedValue(4)
    await expect(deleteTask('s', 'T1')).resolves.toBe(4)
    expect(sentCmds()).toEqual([{ type: 'taskDelete', sessionId: 's', taskId: 'T1' }])
  })

  it('写类失败原样抛出，不虚报成功（ErrorPayload 对象也不被吞）', async () => {
    const payload = { code: 'INTERNAL_ERROR', message: '内部错误', retryable: false }
    mockInvoke.mockRejectedValue(payload)
    await expect(createTask('s', null, 'x')).rejects.toBe(payload)
    await expect(transitionTask('s', 'T1', 'started')).rejects.toBe(payload)
    await expect(deleteTask('s', 'T1')).rejects.toBe(payload)
  })
})

describe('委托校验记录 wire（core/delegation/verification.ts → rpc_handler）', () => {
  const details: VerificationDetails = {
    scope: { passed: true, message: 'ok' },
    lint: null,
    build: { passed: false, message: 'boom' },
    test: null,
  }

  it('createVerificationRecord：7 个入参逐个对位，返回新行 id', async () => {
    mockInvoke.mockResolvedValue(7)
    await expect(
      createVerificationRecord('s', 'T1', 'claude', 2, ['src/**'], null)
    ).resolves.toBe(7)
    expect(sentCmds()).toEqual([{
      type: 'delegationVerificationCreate', sessionId: 's', taskId: 'T1', targetAgent: 'claude',
      riskTier: 2, declaredScope: ['src/**'], snapshotRef: null,
    }])
  })

  it('updateVerificationResult：details 以对象发（键序由 Rust 结构体决定，不再 JSON.stringify 两次）', async () => {
    mockInvoke.mockResolvedValue(null)
    await updateVerificationResult(3, 'hard_fail', details, 'escalated')
    await updateVerificationResult(3, 'passed', details, null)
    expect(sentCmds()).toEqual([
      { type: 'delegationVerificationUpdate', id: 3, verificationResult: 'hard_fail', details, finalAction: 'escalated' },
      { type: 'delegationVerificationUpdate', id: 3, verificationResult: 'passed', details, finalAction: null },
    ])
  })

  it('listVerifications / incrementRetryCount', async () => {
    mockInvoke.mockResolvedValue([])
    await expect(listVerifications('s')).resolves.toEqual([])
    await incrementRetryCount(9)
    expect(sentCmds()).toEqual([
      { type: 'delegationVerificationList', sessionId: 's' },
      { type: 'delegationVerificationIncrementRetry', id: 9 },
    ])
  })

  it('写类失败原样抛出（创建失败不得返回 0 假装有记录）', async () => {
    const payload = { code: 'INTERNAL_ERROR', message: '内部错误', retryable: false }
    mockInvoke.mockRejectedValue(payload)
    await expect(createVerificationRecord('s', 'T1', 'claude', 0, [], null)).rejects.toBe(payload)
    await expect(updateVerificationResult(1, 'passed', details, 'accepted')).rejects.toBe(payload)
    await expect(incrementRetryCount(1)).rejects.toBe(payload)
  })

  it('链式重试计数：一次命令走完祖先链；读失败抛错，不读成 0 放行重试', async () => {
    mockInvoke.mockResolvedValue(2)
    await expect(verificationCountChainRetries('s', 'T1.1.1')).resolves.toBe(2)
    expect(sentCmds()).toEqual([
      { type: 'delegationVerificationCountChainRetries', sessionId: 's', taskId: 'T1.1.1' },
    ])
    const payload = { code: 'INTERNAL_ERROR', message: '内部错误', retryable: false }
    mockInvoke.mockRejectedValue(payload)
    await expect(verificationCountChainRetries('s', 'T1')).rejects.toBe(payload)
  })
})

describe('不再直连 plugin-sql', () => {
  const root = resolve(dirname(fileURLToPath(import.meta.url)), '../../..')
  const src = (rel: string) => readFileSync(resolve(root, rel), 'utf8')
  // 剥注释：文件头注释里要解释"原先走 getDB"，那不算引用
  const code = (rel: string) => src(rel).replace(/\/\*[\s\S]*?\*\//g, '').replace(/^\s*\/\/.*$/gm, '')

  it.each([
    'src/core/task/tree.ts',
    'src/core/delegation/verification.ts',
    'src/core/orchestrator/delegation.ts',
    'src/composables/useAppInit.ts',
  ])('%s 不 import @/core/Database 的 getDB，也不碰 plugin-sql', (rel) => {
    const c = code(rel)
    expect(c).not.toMatch(/\bgetDB\b/)
    expect(c).not.toMatch(/plugin-sql/)
    expect(c).not.toMatch(/\bdb\.(execute|select)\b/)
  })

  it('initTaskTables / initVerificationTables 已删（建表在 Rust 的每个入口幂等 ensure）', () => {
    for (const rel of [
      'src/core/task/tree.ts',
      'src/core/delegation/verification.ts',
      'src/composables/useAppInit.ts',
    ]) {
      expect(code(rel)).not.toMatch(/initTaskTables|initVerificationTables/)
    }
  })
})
