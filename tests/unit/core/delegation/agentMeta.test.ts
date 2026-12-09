import { describe, it, expect, beforeEach, vi } from 'vitest'

const mocks = vi.hoisted(() => ({
  mockListAgents: vi.fn(),
}))

// mock getIpcBridge().orchestratorListAgents（沿用 useChatTool.test.ts 的 mock 模式）
vi.mock('@/core/ipc', () => ({
  getIpcBridge: vi.fn(() => ({
    orchestratorListAgents: mocks.mockListAgents,
  })),
}))

import { agentMeta, loadAvailableAgents, delegationStatusLabel } from '@/core/delegation/agentMeta'

describe('agentMeta', () => {
  beforeEach(() => {
    vi.clearAllMocks()
  })

  it('agentMeta("opencode") 返回 OpenCode/terminal', () => {
    expect(agentMeta('opencode')).toEqual({ label: 'OpenCode', icon: 'terminal' })
  })

  it('agentMeta 未知名称兜底为 name + smart_toy', () => {
    expect(agentMeta('unknown-agent')).toEqual({ label: 'unknown-agent', icon: 'smart_toy' })
  })

  it('agentMeta 未知名称不抛错且返回可展示 label', () => {
    expect(() => agentMeta('')).not.toThrow()
    expect(agentMeta('')).toEqual({ label: '', icon: 'smart_toy' })
  })

  it('loadAvailableAgents 映射已知 agent 的 label 为 OpenCode', async () => {
    mocks.mockListAgents.mockResolvedValue([{ name: 'opencode', default_args: ['acp'] }])

    const result = await loadAvailableAgents()

    expect(result).toEqual([{ name: 'opencode', default_args: ['acp'], label: 'OpenCode' }])
  })

  it('loadAvailableAgents 未知名称 label 兜底为 name', async () => {
    mocks.mockListAgents.mockResolvedValue([{ name: 'unknown-agent', default_args: [] }])

    const result = await loadAvailableAgents()

    expect(result).toEqual([{ name: 'unknown-agent', default_args: [], label: 'unknown-agent' }])
  })

  it('agentMeta 白名单 4 项均有专属 label，已移除的 agent 只剩兜底展示', () => {
    expect(agentMeta('claude')).toEqual({ label: 'Claude Code', icon: 'psychology' })
    expect(agentMeta('deepseek')).toEqual({ label: 'DeepSeek Harness', icon: 'smart_toy' })
    expect(agentMeta('command_code')).toEqual({ label: 'Command Code', icon: 'terminal' })
    for (const removed of ['codex', 'qoder', 'trae', 'workbuddy', 'pi']) {
      expect(agentMeta(removed)).toEqual({ label: removed, icon: 'smart_toy' })
    }
  })

  it('loadAvailableAgents command_code（已知 agent）映射 label 并透传 available', async () => {
    mocks.mockListAgents.mockResolvedValue([
      { name: 'command_code', command: 'cmd', default_args: ['acp'], available: false, kind: 'acp' },
    ])

    const result = await loadAvailableAgents()

    expect(result).toEqual([
      {
        name: 'command_code',
        command: 'cmd',
        default_args: ['acp'],
        available: false,
        kind: 'acp',
        label: 'Command Code',
      },
    ])
  })

  it('loadAvailableAgents 透传 default_args', async () => {
    mocks.mockListAgents.mockResolvedValue([
      { name: 'opencode', default_args: ['acp', '--model', 'fast'] },
    ])

    const result = await loadAvailableAgents()

    expect(result[0].default_args).toEqual(['acp', '--model', 'fast'])
  })

  it('delegationStatusLabel：五种已知状态转中文，未知原样回显，缺省为「未知」', () => {
    expect(['running', 'completed', 'failed', 'timeout', 'cancelled', 'retrying'].map(delegationStatusLabel))
      .toEqual(['运行中', '已完成', '失败', '超时', '已取消', 'retrying'])
    expect(delegationStatusLabel('')).toBe('')
    expect(delegationStatusLabel(undefined)).toBe('未知')
    expect(delegationStatusLabel(null)).toBe('未知')
  })
})
