import { describe, expect, it, vi } from 'vitest'
import { buildChatRequest, type ChatRequestOptions } from '@/core/chatRequest'
import { getDelegationTools } from '@/core/persona/delegationBridge'
import { DEFAULT_PERSONA_PROMPT } from '@/core/persona/default'

vi.mock('@/core/persona/delegationBridge', () => ({ getDelegationTools: vi.fn(async () => []) }))
vi.mock('@/core/SkillManager', () => ({ smartFilterSkills: vi.fn(() => []), buildSkillPrompt: vi.fn(() => '') }))

const options: ChatRequestOptions = {
  sessionId: 'persona-test', userText: '今天好累啊', activeAiId: 'test',
  aiList: [{ id: 'test', name: 'test', provider: 'openai', baseUrl: 'http://localhost:1234/v1', modelName: 'test', apiKeyExists: false }],
  persona: null, workspacePath: '', agentSkills: [],
}

describe('chat request persona', () => {
  it.each(['minimal', 'full'] as const)('%s uses one shared persona even before config loads', async agentMode => {
    const request = await buildChatRequest({ ...options, agentMode })
    const messages = request!.messages
    expect(messages.filter(m => m.role === 'system' && m.content.includes(DEFAULT_PERSONA_PROMPT))).toHaveLength(1)
    expect(messages.at(-1)).toEqual({ role: 'user', content: options.userText })
    expect(request!.system_prompt).not.toContain(DEFAULT_PERSONA_PROMPT)
    expect(messages.map(m => m.content).join('\n')).not.toContain('当你思考时')
    // 目标提案协议与当前时间块已收口到 Rust turn.rs，前端任何模式都不再拼
    expect(messages.some(m => m.content.includes('GOAL_PROPOSAL') || m.content.includes('当前时间'))).toBe(false)
  })

  it('falls back to the default persona when blank, keeps customization and temperature', async () => {
    const blank = await buildChatRequest({ ...options, persona: { prompt: '  ', temperature: 0.6 } })
    expect(blank!.messages[1].content).toContain(DEFAULT_PERSONA_PROMPT)
    expect(blank!.temperature).toBe(0.6)
    const custom = '请称呼我小明'
    const request = await buildChatRequest({ ...options, persona: { prompt: custom } })
    expect(request!.messages[1].content).toContain(custom)
    expect(request!.messages[1].content).not.toContain(DEFAULT_PERSONA_PROMPT)
  })

  it('sends only stable system blocks: env + persona (time and goal protocol are built in Rust)', async () => {
    const request = await buildChatRequest({ ...options, agentMode: 'full' })
    const systems = request!.messages.filter(m => m.role === 'system')
    expect(systems).toHaveLength(2)
    expect(systems[0].content).toContain('<env>')
    // 操作系统由 Rust 运行准则「运行环境」节统一声明，前端 <env> 只留工作目录
    expect(systems[0].content).toContain('工作目录')
    expect(systems[0].content).not.toContain('操作系统')
    expect(systems.map(m => m.content).join('\n')).not.toMatch(/当前时间|GOAL_PROPOSAL|目标提案协议/)
  })

  it('preserves an explicit system prompt override', async () => {
    const request = await buildChatRequest({ ...options, systemPromptOverride: '测试专用提示' })
    expect(request!.messages[1].content).toBe('测试专用提示')
  })
})

describe('chat request tools', () => {
  const delegate = {
    type: 'function' as const,
    function: {
      name: 'delegate_to_opencode',
      description: '委托给 opencode',
      parameters: { type: 'object', properties: { goal: { type: 'string' } }, required: ['goal'] },
    },
  }

  it('minimal mode still sends locally available delegate_to_* tools but not memory (Rust injects it)', async () => {
    vi.mocked(getDelegationTools).mockResolvedValueOnce([delegate])
    const request = await buildChatRequest({ ...options, agentMode: 'minimal' })
    expect(request!.agent_mode).toBe('minimal')
    expect(request!.tools.map(t => t.name)).toEqual(['delegate_to_opencode'])
    expect(request!.tools[0].danger_level).toBe('confirm')
  })

  it('defaults to minimal and sends no tools when no delegate agent is available', async () => {
    const request = await buildChatRequest({ ...options })
    expect(request!.agent_mode).toBe('minimal')
    expect(request!.tools).toEqual([])
  })

  it('full mode sends delegate tools plus memory', async () => {
    vi.mocked(getDelegationTools).mockResolvedValueOnce([delegate])
    const request = await buildChatRequest({ ...options, agentMode: 'full' })
    expect(request!.tools.map(t => t.name)).toEqual(['delegate_to_opencode', 'memory'])
    expect(request!.tools.find(t => t.name === 'memory')!.danger_level).toBe('safe')
  })

  it('includeTools=false sends no tools in either mode', async () => {
    vi.mocked(getDelegationTools).mockResolvedValue([delegate])
    for (const agentMode of ['minimal', 'full'] as const) {
      const request = await buildChatRequest({ ...options, agentMode, includeTools: false })
      expect(request!.tools).toEqual([])
    }
    vi.mocked(getDelegationTools).mockResolvedValue([])
  })
})
