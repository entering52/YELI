import { describe, it, expect, beforeEach, vi } from 'vitest'

const mockInvoke = vi.hoisted(() => vi.fn())

vi.mock('@tauri-apps/api/core', () => ({
  invoke: mockInvoke,
}))

import { startChatStream, cancelChatStream } from '@/api/chat'

describe('API: chat', () => {
  beforeEach(() => {
    mockInvoke.mockReset()
  })

  it('startChatStream calls rpc_handler with startChatStream cmd', async () => {
    mockInvoke.mockResolvedValue('task-1')
    await startChatStream({
      sessionId: 'test-session',
      messages: [{ role: 'user', content: 'hello' }],
      providerId: 'openai',
    } as any)

    expect(mockInvoke).toHaveBeenCalled()
    const [cmd, args] = mockInvoke.mock.calls[0] as any[]
    expect(cmd).toBe('rpc_handler')
    expect(args.cmd.type).toBe('startChatStream')
    expect(args.cmd.request.sessionId).toBe('test-session')
    expect(args.cmd.request.messages).toHaveLength(1)
  })

  it('cancelChatStream calls rpc_handler with cancelChatStream cmd', async () => {
    mockInvoke.mockResolvedValue(null)
    await cancelChatStream('task-123')
    const [cmd, args] = mockInvoke.mock.calls[0] as any[]
    expect(cmd).toBe('rpc_handler')
    expect(args.cmd.type).toBe('cancelChatStream')
    expect(args.cmd.taskId).toBe('task-123')
  })
})
