// getDelegationTools：按可用 registry 动态生成委托工具 + 统一任务书字段
import { describe, it, expect, beforeEach, vi } from 'vitest'

const mocks = vi.hoisted(() => ({
  mockLoadAvailableAgents: vi.fn(),
}))

vi.mock('@/core/delegation/agentMeta', () => ({
  loadAvailableAgents: mocks.mockLoadAvailableAgents,
}))

vi.mock('@/composables/useRustConfig', () => ({ useRustConfig: vi.fn() }))
vi.mock('@/core/errors', () => ({ getErrorMessage: vi.fn() }))
vi.mock('@/core/orchestrator/delegation', () => ({
  delegateTask: vi.fn(),
  collectAndReconcile: vi.fn(),
  cancelDelegation: vi.fn(),
}))

import { getDelegationTools } from '@/core/persona/delegationBridge'

function agent(name: string, available: boolean, label = name) {
  return { name, command: 'node', default_args: ['bridge.mjs'], available, label }
}

const ALL_AGENTS = ['opencode', 'claude', 'codex', 'deepseek', 'qoder', 'trae', 'workbuddy', 'pi']

describe('getDelegationTools 可用性过滤与任务书字段', () => {
  beforeEach(() => {
    vi.clearAllMocks()
  })

  it('全部 8 个 agent 可用 → 按 registry 动态生成 8 个工具', async () => {
    mocks.mockLoadAvailableAgents.mockResolvedValue(ALL_AGENTS.map(n => agent(n, true)))

    const tools = await getDelegationTools()

    expect(tools.map(t => t.function.name)).toEqual(ALL_AGENTS.map(n => `delegate_to_${n}`))
  })

  it('混合可用性 → 只注入 available=true 的 agent 工具', async () => {
    mocks.mockLoadAvailableAgents.mockResolvedValue([
      agent('opencode', true),
      agent('claude', false),
      agent('qoder', true),
      agent('trae', false),
      agent('pi', true),
    ])

    const tools = await getDelegationTools()

    expect(tools.map(t => t.function.name)).toEqual([
      'delegate_to_opencode',
      'delegate_to_qoder',
      'delegate_to_pi',
    ])
  })

  it('全部不可用 → 空数组', async () => {
    mocks.mockLoadAvailableAgents.mockResolvedValue(ALL_AGENTS.map(n => agent(n, false)))

    expect(await getDelegationTools()).toEqual([])
  })

  it('检测 IPC 异常 → fail-closed，不注入委托工具', async () => {
    mocks.mockLoadAvailableAgents.mockRejectedValue(new Error('ipc down'))

    expect(await getDelegationTools()).toEqual([])
  })

  it('schema 统一为任务书五字段，goal 必填，其余可选', async () => {
    mocks.mockLoadAvailableAgents.mockResolvedValue([agent('qoder', true, 'Qoder')])

    const [tool] = await getDelegationTools()
    const params = tool.function.parameters as {
      properties: Record<string, unknown>
      required: string[]
    }

    expect(Object.keys(params.properties).sort()).toEqual(['acceptance', 'context', 'goal', 'scope', 'title'])
    expect(params.required).toEqual(['goal'])
    expect(tool.function.description).toContain('Qoder')
    expect(tool.function.description).toContain('验收')
    expect(tool.function.description).toContain('工作目录继承当前会话')
  })

  it('描述不绑定品牌能力：8 个工具使用同一中性模板', async () => {
    mocks.mockLoadAvailableAgents.mockResolvedValue(ALL_AGENTS.map(n => agent(n, true)))

    const tools = await getDelegationTools()
    // 模板只差「委托给 <label>」前缀；后半段必须完全一致
    const tails = tools.map(t => t.function.description.split('在本机执行。')[1])
    expect(new Set(tails).size).toBe(1)
    for (const tool of tools) {
      expect(tool.function.description).not.toContain('复杂')
      expect(tool.function.description).not.toContain('优先')
    }
  })
})
