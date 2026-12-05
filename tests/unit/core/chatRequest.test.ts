import { describe, expect, it, vi } from 'vitest'
import { buildChatRequest, type ChatRequestOptions } from '@/core/chatRequest'
import { DEFAULT_PERSONA_PROMPT } from '@/core/persona/default'
import legacyPrompt from '@/core/persona/legacy-default.txt?raw'

const legacyPrompts = legacyPrompt.replace(/\r\n/g, '\n').split('\n---\n').map(p => p.trim())

vi.mock('@/core/persona/delegationBridge', () => ({ getDelegationTools: vi.fn(async () => []) }))
vi.mock('@/core/SkillManager', () => ({ smartFilterSkills: vi.fn(() => []), buildSkillPrompt: vi.fn(() => '') }))

const options: ChatRequestOptions = {
  sessionId: 'persona-test', userText: '今天好累啊', activeAiId: 'test',
  aiList: [{ id: 'test', name: 'test', provider: 'openai', baseUrl: 'http://localhost:1234/v1', modelName: 'test', apiKeyExists: false }],
  persona: null, workspacePath: '', agentSkills: [],
}

describe('chat request persona', () => {
  it.each(['pure', 'chat', 'build'] as const)('%s uses one shared persona even before config loads', async agentMode => {
    const request = await buildChatRequest({ ...options, agentMode })
    const messages = request!.messages
    expect(messages.filter(m => m.role === 'system' && m.content.includes(DEFAULT_PERSONA_PROMPT))).toHaveLength(1)
    expect(messages.at(-1)).toEqual({ role: 'user', content: options.userText })
    expect(request!.system_prompt).not.toContain(DEFAULT_PERSONA_PROMPT)
    expect(messages.map(m => m.content).join('\n')).not.toContain('当你思考时')
    if (agentMode !== 'build') expect(messages.some(m => m.content.includes('GOAL_PROPOSAL'))).toBe(false)
  })

  it.each(legacyPrompts)('upgrades built-in version %# but preserves customization and temperature', async previous => {
    const old = await buildChatRequest({ ...options, persona: { prompt: previous, temperature: 0.6 } })
    expect(old!.messages[1].content).toContain(DEFAULT_PERSONA_PROMPT)
    expect(old!.temperature).toBe(0.6)
    const custom = `${previous}\n请称呼我小明`
    const request = await buildChatRequest({ ...options, persona: { prompt: custom } })
    expect(request!.messages[1].content).toContain(custom)
    expect(request!.messages[1].content).not.toContain(DEFAULT_PERSONA_PROMPT)
  })

  it('does not force ordinary delegated work through a goal proposal', async () => {
    const request = await buildChatRequest({ ...options, agentMode: 'build' })
    expect(request!.messages[1].content).toContain('普通多步骤任务直接规划或委托执行')
    expect(request!.messages[1].content).toContain('同一任务已派发时不要再输出目标提案')
  })

  it('preserves an explicit system prompt override', async () => {
    const request = await buildChatRequest({ ...options, systemPromptOverride: '测试专用提示' })
    expect(request!.messages[1].content).toBe('测试专用提示')
  })
})
