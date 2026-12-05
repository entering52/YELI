// tests/unit/core/orchestrator/briefing.test.ts
// B-12 回归锚：`TaskBriefing.context_excerpt` 不得恒为空串。
//
// 拦的错：`assembleTaskBriefing` 的历史来源之一 checkpoint.md 在全仓从没有写入方
// ⇒ 委托任务只拿到 objective、零背景。新增 chat_history 全量记录的近期对话原文后，
// 本文件的用例在**去掉该来源时必红**。
//
// 2026-12-01：checkpoint 来源（checkpoint.ts / trigger.ts 全链路）已删除——门槛
// 43200 token 在本产品规模从未达到，checkpoint.md 从未真正落盘。
// `context_excerpt` 现在只有两个来源：项目 MEMORY.md 与 chat_history 近期对话原文。
//
// 手法：沿用项目既有 mock 层（tests/setup.ts 全局 mock 掉 tauri 插件），
// DB 侧驱动 `mockInvoke`（fetchHistory 自阶段三 Commit 1 起走 rpc_handler 的 `chatHistoryFetch`，不再经 plugin-sql）、
// fs 侧驱动 `mockReadTextFile`（MEMORY.md 的真实下游）。

import { describe, it, expect, beforeEach } from 'vitest'
import {
  assembleTaskBriefing,
  CONTEXT_EXCERPT_MAX_TOKENS,
  RECENT_TURN_MAX_CHARS,
  RECENT_TURNS_TOKEN_BUDGET,
} from '@/core/orchestrator/briefing'
import { estimateTokens } from '@/core/tokenBudget'
import { mockInvoke } from '../../../mocks/tauri-core'
import { mockReadTextFile } from '../../../mocks/tauri-fs'

interface ChatRow {
  id: number
  role: string | null
  content: string | null
  tool_entries: string | null
  parts: string | null
  turn_id: string | null
  created_at: string
}

function row(id: number, role: string | null, content: string | null): ChatRow {
  return {
    id,
    role,
    content,
    tool_entries: null,
    parts: null,
    turn_id: `t${id}`,
    created_at: '2026-09-23 00:00:00',
  }
}

/** 组装参数（各用例只覆盖关心的字段） */
function params(overrides: Partial<Parameters<typeof assembleTaskBriefing>[0]> = {}) {
  return {
    taskId: 'T1',
    sessionId: 'session_test_1',
    objective: '修复登录表单校验',
    workspaceRoot: 'D:/ws',
    forbiddenPaths: ['D:/ws/secrets'],
    timeoutSecs: 300,
    ...overrides,
  }
}

/** 让「MEMORY.md 不存在」——即当前真实磁盘形态（checkpoint 来源已删除，不再需要模拟它） */
function noMemoryMdFile(): void {
  mockReadTextFile.mockRejectedValue(new Error('path not found'))
}

/** 让 `chatHistoryFetch` 返回给定行（fetchHistory 的真实下游 = rpc_handler） */
function mockChatRows(rows: ChatRow[]): void {
  mockInvoke.mockImplementation(async (name: string, args?: { cmd?: { type?: string } }) =>
    name === 'rpc_handler' && args?.cmd?.type === 'chatHistoryFetch' ? rows : undefined
  )
}

/** 让 `chatHistoryFetch` 整体失败（库打不开等） */
function mockChatFetchFails(message: string): void {
  mockInvoke.mockRejectedValue(new Error(message))
}

beforeEach(() => {
  mockInvoke.mockReset()
  mockChatRows([])
})

// ─── 验收 1：真实存在的数据源 ⇒ context_excerpt 非空 ──────────────

describe('assembleTaskBriefing · 对话原文来源（chat_history）', () => {
  it('test_assemble_task_briefing_context_excerpt_non_empty_from_chat_history', async () => {
    noMemoryMdFile()
    mockChatRows([
      row(1, 'user', '登录表单在密码为空时也提交了'),
      row(2, 'assistant', '我先看一下 Login.vue 的校验逻辑'),
      row(3, 'user', '顺便把错误提示改成中文'),
    ])

    const briefing = await assembleTaskBriefing(params())

    // 核心断言：恒空串的旧行为已不复存在
    expect(briefing.context_excerpt.length).toBeGreaterThan(0)
    expect(briefing.context_excerpt).toContain('--- Recent Conversation ---')
    expect(briefing.context_excerpt).toContain('登录表单在密码为空时也提交了')
    expect(briefing.context_excerpt).toContain('顺便把错误提示改成中文')
    // 时间正序输出（旧 → 新）
    expect(briefing.context_excerpt.indexOf('登录表单在密码为空时也提交了'))
      .toBeLessThan(briefing.context_excerpt.indexOf('顺便把错误提示改成中文'))
  })

  it('role=tool 的工具结果行不进背景上下文（是 JSON 噪音，不是对话）', async () => {
    noMemoryMdFile()
    mockChatRows([
      row(1, 'user', '跑一下测试'),
      row(2, 'tool', '{"tool":"bash","stdout":"PASS 42 tests"}'),
      row(3, 'assistant', '42 项全过'),
    ])

    const briefing = await assembleTaskBriefing(params())

    expect(briefing.context_excerpt).toContain('跑一下测试')
    expect(briefing.context_excerpt).toContain('42 项全过')
    expect(briefing.context_excerpt).not.toContain('"tool":"bash"')
  })

  it('单条超长消息被按字符钳制，无法独自吃光 token 预算', async () => {
    noMemoryMdFile()
    mockChatRows([
      row(1, 'user', '长'.repeat(5000)),
    ])

    const briefing = await assembleTaskBriefing(params())

    expect(briefing.context_excerpt).toContain('…')
    expect(estimateTokens(briefing.context_excerpt))
      .toBeLessThanOrEqual(CONTEXT_EXCERPT_MAX_TOKENS)
  })

  it('预算用尽时丢最旧、保最新（从最新往回取）', async () => {
    noMemoryMdFile()
    const rows: ChatRow[] = []
    for (let i = 1; i <= 20; i++) {
      rows.push(row(i, i % 2 === 1 ? 'user' : 'assistant', `第${i}条` + '填'.repeat(200)))
    }
    mockChatRows(rows)

    const briefing = await assembleTaskBriefing(params())

    // 最新一条必在；最早的几条超出 800 token 预算 ⇒ 不在
    expect(briefing.context_excerpt).toContain('第20条')
    expect(briefing.context_excerpt).not.toContain('第1条填')
  })
})

// ─── 验收 2：空数据退化 —— 与改动前逐位一致 ──────────────────────

describe('assembleTaskBriefing · 空数据源退化', () => {
  it('test_assemble_task_briefing_empty_sources_return_empty_string', async () => {
    noMemoryMdFile()
    mockChatRows([])

    const briefing = await assembleTaskBriefing(params())

    // 与今天逐位一致：仍是空串（process_manager.rs 走空分支），且不抛错
    expect(briefing.context_excerpt).toBe('')
    expect(briefing.objective).toBe('修复登录表单校验')
  })

  it('DB 查询抛错时降级为空串（背景是增强不是依赖）', async () => {
    noMemoryMdFile()
    mockChatFetchFails('db closed')

    const briefing = await assembleTaskBriefing(params())

    expect(briefing.context_excerpt).toBe('')
  })

  it('会话不存在（DB 里没有任何该 session 的行）不出背景段', async () => {
    noMemoryMdFile()
    mockChatRows([])

    const briefing = await assembleTaskBriefing(params({ sessionId: 'session_does_not_exist' }))

    expect(briefing.context_excerpt).not.toContain('--- Recent Conversation ---')
    expect(briefing.context_excerpt).toBe('')
  })
})

// ─── 验收 3：总长被钳住 ──────────────────────────────────────────
//
// 2026-12-01 更正：checkpoint 来源删除后，两个来源各自的预算上限是
// MEMORY.md ≤1500 字符（中文 ≈2700 token，`readMemoryExcerpt` 内部截断）
// + 近期对话 ≤800 token（`RECENT_TURNS_TOKEN_BUDGET`，`readRecentConversation`
// 内部截断）——两者之和 ≈3500 token 恒小于 `CONTEXT_EXCERPT_MAX_TOKENS`(4000)。
// 旧测试靠 checkpoint 段把总量推过 4000 来验证整体钳制；checkpoint 删除后，
// 合法输入已**不可能**再触发这一步钳制（两个子预算的硬顶本身就低于总顶）。
// 整体钳制代码保留作防御（未来任一子来源的截断逻辑被误改时的最后一道闸），
// 但这里改为验证「两来源同时顶满预算，总量仍稳稳落在总预算之内，内容不丢」，
// 而不是继续断言一个已经不可能发生的分支。

describe('assembleTaskBriefing · 总预算钳制', () => {
  it('两来源同时顶满各自预算：总量仍在总预算内，两段内容都完整保留（整体钳制不触发）', async () => {
    // MEMORY.md 顶到 1500 字符上限（readMemoryExcerpt 会在此处内部截断，
    // 尾部哨兵 ENDMARK 应该消失——这是「MEMORY.md 自身截断」的验证，不是总体钳制）
    const memoryRaw = '背'.repeat(1500) + 'ENDMARK'
    mockReadTextFile.mockResolvedValue(memoryRaw)
    // 近期对话顶到 800 token 预算上限（足够多的长消息把预算吃满）
    const rows: ChatRow[] = []
    for (let i = 1; i <= 10; i++) {
      rows.push(row(i, i % 2 === 1 ? 'user' : 'assistant', `第${i}句` + '话'.repeat(100)))
    }
    mockChatRows(rows)

    const briefing = await assembleTaskBriefing(params({ projectId: 'P1' }))

    // 总长仍在总预算内（两个子预算之和 ≈3500 < 4000，整体钳制是防御不是依赖）
    expect(estimateTokens(briefing.context_excerpt))
      .toBeLessThan(CONTEXT_EXCERPT_MAX_TOKENS)
    // MEMORY.md 自身的 1500 字符截断生效（尾部哨兵被切掉）
    expect(briefing.context_excerpt).not.toContain('ENDMARK')
    expect(briefing.context_excerpt).toContain('--- Project Memory ---')
    // 近期对话没有被总钳制牺牲（它独占自己的份额）
    expect(briefing.context_excerpt).toContain('--- Recent Conversation ---')
    expect(briefing.context_excerpt).toContain(`第10句`)
  })

  it('常态（仅对话来源）远低于总预算 —— 钳制不触发、内容零损失', async () => {
    noMemoryMdFile()
    mockChatRows([row(1, 'user', '喂'.repeat(100))])

    const briefing = await assembleTaskBriefing(params())

    expect(estimateTokens(briefing.context_excerpt))
      .toBeLessThan(CONTEXT_EXCERPT_MAX_TOKENS)
    // 未被截断（无省略号截断痕迹：内容长度 < 单条字符上限）
    expect(briefing.context_excerpt).toContain('喂'.repeat(100))
  })
})

// ─── 常量自检：防「参数副本漂移」（本项目历史坑）─────────────────

describe('briefing 预算常量自检', () => {
  it('RECENT_TURN_MAX_CHARS 必须小于等于单条预算可容纳的字符量级', () => {
    // 300 个 CJK 字符 ≈ 540 token < 800 ⇒ 至少一条消息一定进得来
    expect(estimateTokens('好'.repeat(RECENT_TURN_MAX_CHARS))).toBeLessThan(RECENT_TURNS_TOKEN_BUDGET)
  })
})
