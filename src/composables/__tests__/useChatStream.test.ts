import { describe, it, expect, vi, beforeEach } from 'vitest'
import { createToolJsonStripper, streamToPromise } from '@/composables/useChatStream'

const { mockListenImpl, mockStartChatStream, mockCancelChatStream } = vi.hoisted(() => ({
  mockListenImpl: vi.fn(),
  mockStartChatStream: vi.fn(),
  mockCancelChatStream: vi.fn(),
}))

vi.mock('@tauri-apps/api/event', () => ({
  listen: mockListenImpl,
}))
vi.mock('@/api/chat', () => ({
  startChatStream: mockStartChatStream,
  cancelChatStream: mockCancelChatStream,
}))

describe('createToolJsonStripper', () => {
  const TOOL_JSON = '{"tool_calls":[{"function":{"arguments":"{\\"command\\": \\"python3 fib.py\\"}","name":"bash"},"id":"call_123","type":"function"}]}'

  it('普通文本原样吐出（无 JSON）', () => {
    const strip = createToolJsonStripper()
    expect(strip('你好，夜璃来写脚本')).toBe('你好，夜璃来写脚本')
    expect(strip('然后运行它~')).toBe('然后运行它~')
  })

  it('单个 chunk 内完整 tool_calls JSON 被剥离', () => {
    const strip = createToolJsonStripper()
    expect(strip('好的' + TOOL_JSON + '完成')).toBe('好的完成')
  })

  it('纯 tool_calls JSON chunk 被剥离为空', () => {
    const strip = createToolJsonStripper()
    expect(strip(TOOL_JSON)).toBe('')
  })

  it('跨多个 delta 片段的 tool_calls JSON 被剥离', () => {
    const strip = createToolJsonStripper()
    // 模拟 SSE 分片：{"tool_calls" 与结构被切碎到不同 delta
    const fragments = [
      '{"to',               // {" 起始（可能是 tool_calls）
      'ol_cal',             // 继续拼成 {"tool_cal
      'ls":[{"func',        // 拼成 {"tool_calls":[{"func
      'tion":{"arguments":"{\\"command\\": \\"python3 fib.py\\"}","name":"bash"},"id":"call_123","type":"function"}]}',
    ]
    const out = fragments.map(f => strip(f)).join('')
    expect(out).toBe('')
  })

  it('跨片段的 JSON 前后文本都被保留', () => {
    const strip = createToolJsonStripper()
    const parts = [
      '前面文本',
      '{"tool_c', // JSON 片段开始
      'alls":[{"function":{"arguments":"{}","name":"bash"},"id":"c1","type":"function"}]}',
      '后面文本',
    ]
    const out = parts.map(p => strip(p)).join('')
    expect(out).toBe('前面文本后面文本')
  })

  it('合法 JSON（非 tool_calls）被保留', () => {
    const strip = createToolJsonStripper()
    expect(strip('结果：{"count": 5} 完成')).toBe('结果：{"count": 5} 完成')
  })

  it('正文含多个 tool_calls JSON 全部剥离', () => {
    const strip = createToolJsonStripper()
    const a = '{"tool_calls":[{"function":{"arguments":"{}","name":"bash"},"id":"a","type":"function"}]}'
    const b = '{"tool_calls":[{"function":{"arguments":"{}","name":"bash"},"id":"b","type":"function"}]}'
    expect(strip('start' + a + 'mid' + b + 'end')).toBe('startmidend')
  })

  it('未闭合 JSON 超限兜底释放（不悬挂）', () => {
    const strip = createToolJsonStripper()
    const big = '{' + 'a'.repeat(9000) // 超过 BUF_MAX=8192
    const out = strip(big)
    expect(out.length).toBeGreaterThan(0)
  })

  it('工具定义数组 dump（[{"type":"function",...}]）被剥离（2026-08-15 实测模型行为）', () => {
    const strip = createToolJsonStripper()
    const dump = '[{"type": "function", "function": {"description": "委托给 opencode 执行", "name": "delegate_to_opencode", "parameters": {"properties": {"goal": {"type": "string"}}, "required": ["goal"], "type": "object"}, "strict": false}, "defer_loading": null}]'
    // 单 chunk
    expect(strip('好的喵~\n\n' + dump + '\n\n继续')).toBe('好的喵~\n\n\n\n继续')
    // 跨 delta 分片
    const strip2 = createToolJsonStripper()
    const parts = [dump.slice(0, 40), dump.slice(40, 120), dump.slice(120)]
    expect(parts.map(p => strip2(p)).join('')).toBe('')
  })

  it('普通 JSON（非工具 dump）仍原样保留', () => {
    const strip = createToolJsonStripper()
    expect(strip('结果：{"count": 5} 完成')).toBe('结果：{"count": 5} 完成')
    // 含 type 字段但非 function 的 JSON 保留
    expect(strip('{"type": "text", "content": "x"}')).toBe('{"type": "text", "content": "x"}')
  })
})

// streamToPromise 输出验证：流事件 → 完整文本的累积规则
// （首 delta/ToolResult 前导换行剥离、request_id 归属过滤、tool_calls 中间态、错误、超时）。
describe('streamToPromise', () => {
  let handler: ((ev: { payload: Record<string, unknown> }) => void) | null = null

  beforeEach(() => {
    handler = null
    mockListenImpl.mockReset()
    mockStartChatStream.mockReset()
    mockCancelChatStream.mockReset()
    mockListenImpl.mockImplementation((_event: string, cb: (ev: { payload: Record<string, unknown> }) => void) => {
      handler = cb
      return Promise.resolve(() => {})
    })
    mockStartChatStream.mockResolvedValue('task-1')
    mockCancelChatStream.mockResolvedValue(undefined)
  })

  const fire = (payload: Record<string, unknown>) => handler!({ payload })
  const baseReq = () => ({ request_id: 'r1' } as never)
  const tick = () => new Promise(r => setTimeout(r, 0))

  it('TextDelta 累积 + 首个 delta 前导换行剥离 → resolve 完整文本', async () => {
    const p = streamToPromise(baseReq())
    await tick()
    fire({ type: 'TextDelta', content: '\n\n你好', request_id: 'r1' })
    fire({ type: 'TextDelta', content: '世界', request_id: 'r1' })
    fire({ type: 'Finish', finish_reason: 'stop', request_id: 'r1' })
    await expect(p).resolves.toEqual({ text: '你好世界', truncated: false })
  })

  it('Finish(tool_calls) 是工具循环中间态 → 不 resolve，等最终 stop', async () => {
    const p = streamToPromise(baseReq())
    await tick()
    fire({ type: 'TextDelta', content: '初始', request_id: 'r1' })
    fire({ type: 'Finish', finish_reason: 'tool_calls', request_id: 'r1' })
    let settled = false
    p.then(() => { settled = true }).catch(() => {})
    await tick()
    expect(settled).toBe(false)
    fire({ type: 'ToolResult', tool_call_id: 't', name: 'x', result_type: 'text', result_value: '结果', request_id: 'r1' })
    fire({ type: 'Finish', finish_reason: 'stop', request_id: 'r1' })
    await expect(p).resolves.toEqual({ text: '初始结果', truncated: false })
  })

  it('ToolResult 作为首个内容 → 前导换行剥离', async () => {
    const p = streamToPromise(baseReq())
    await tick()
    fire({ type: 'ToolResult', tool_call_id: 't', name: 'x', result_type: 'text', result_value: '\n\n结果A', request_id: 'r1' })
    fire({ type: 'Finish', finish_reason: 'stop', request_id: 'r1' })
    await expect(p).resolves.toEqual({ text: '结果A', truncated: false })
  })

  it('其他 request_id 的事件被过滤（fail-closed，防并发流交叉污染）', async () => {
    const p = streamToPromise(baseReq())
    await tick()
    fire({ type: 'TextDelta', content: '污染', request_id: 'other' })
    fire({ type: 'TextDelta', content: '本流', request_id: 'r1' })
    fire({ type: 'Finish', finish_reason: 'stop', request_id: 'r1' })
    await expect(p).resolves.toEqual({ text: '本流', truncated: false })
  })

  it('Error 事件 → reject 带消息', async () => {
    const p = streamToPromise(baseReq())
    await tick()
    fire({ type: 'Error', code: 'Authentication', message: 'bad key', request_id: 'r1' })
    await expect(p).rejects.toThrow('bad key')
  })

  it('超时 → truncated=true 并取消后端流', async () => {
    vi.useFakeTimers()
    try {
      const p = streamToPromise(baseReq(), 30)
      // fake timers 下 setTimeout(0) 不会自动执行——用微任务让 listen 链就绪
      await Promise.resolve()
      await Promise.resolve()
      vi.advanceTimersByTime(31)
      await expect(p).resolves.toEqual({ text: '', truncated: true })
      expect(mockCancelChatStream).toHaveBeenCalledWith('task-1')
    } finally {
      vi.useRealTimers()
    }
  })
})
