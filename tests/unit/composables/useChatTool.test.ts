import { describe, it, expect, beforeEach, vi } from 'vitest'
import { setActivePinia, createPinia } from 'pinia'

const mocks = vi.hoisted(() => ({
  mockAddLog: vi.fn(),
}))

vi.mock('@/composables/useConsole', () => ({
  useConsole: vi.fn(() => ({
    addLog: mocks.mockAddLog,
  })),
}))

import { useChatTool } from '@/composables/useChatTool'
import { useDelegationStore } from '@/stores'

describe('useChatTool', () => {
  beforeEach(() => {
    setActivePinia(createPinia())
    vi.clearAllMocks()
  })

  it('exports expected API surface', () => {
    const tools = useChatTool()
    expect(typeof tools.handleDelegateRequest).toBe('function')
  })

  it('handleDelegateRequest registers local delegation card with same task_id (P0: Rust 直连派发，前端仅登记)', async () => {
    const tools = useChatTool()
    const delegationStore = useDelegationStore()

    await tools.handleDelegateRequest(
      'task-1',
      'delegate_to_opencode',
      '{"goal":"写代码"}',
    )

    expect(delegationStore.activeDelegations).toHaveLength(1)
    const entry = delegationStore.activeDelegations[0]
    expect(entry.taskId).toBe('task-1')
    expect(entry.adapterName).toBe('opencode')
    expect(entry.objective).toBe('写代码')
    expect(entry.status).toBe('running')
    // 登记后 HubView isLocalDispatch 判定成立（完成态可更新本地卡）
    expect(delegationStore.activeDelegations.some(d => d.taskId === 'task-1')).toBe(true)
  })

  it('handleDelegateRequest resolves adapter name from tool prefix', async () => {
    const tools = useChatTool()
    const delegationStore = useDelegationStore()

    await tools.handleDelegateRequest(
      'task-2',
      'delegate_to_claude',
      '{"goal":"深度重构"}',
    )

    expect(delegationStore.activeDelegations[0].adapterName).toBe('claude')
  })

  it('handleDelegateRequest falls back to task_id when args are not valid JSON', async () => {
    const tools = useChatTool()
    const delegationStore = useDelegationStore()

    await tools.handleDelegateRequest('task-3', 'delegate_to_opencode', 'not-json')

    expect(delegationStore.activeDelegations[0].taskId).toBe('task-3')
    expect(delegationStore.activeDelegations[0].objective).toBe('task-3')
  })

  it('handleDelegateRequest prefers objective field when goal is absent', async () => {
    const tools = useChatTool()
    const delegationStore = useDelegationStore()

    await tools.handleDelegateRequest(
      'task-4',
      'delegate_to_codex',
      '{"objective":"快速修改"}',
    )

    expect(delegationStore.activeDelegations[0].objective).toBe('快速修改')
  })

  it('handleDelegateRequest logs dispatch with task_id', async () => {
    const tools = useChatTool()

    await tools.handleDelegateRequest(
      'task-5',
      'delegate_to_opencode',
      '{"goal":"写代码"}',
    )

    expect(mocks.mockAddLog).toHaveBeenCalledWith(
      'info',
      'Delegation',
      expect.stringContaining('task-5'),
    )
  })
})
