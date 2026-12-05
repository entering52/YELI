import { describe, it, expect, vi, beforeEach } from 'vitest'
import { useChatStream, streamToPromise } from '@/composables/useChatStream'
import { mockListen } from '../../mocks/tauri-event'

vi.mock('@/api/chat', () => ({
  startChatStream: vi.fn(async () => 'task-1'),
  cancelChatStream: vi.fn(async () => undefined),
}))

import type { ChatRequest } from '@/types/config'

type StreamHandler = (event: { payload: unknown }) => void

function captureStreamListen() {
  let handler: StreamHandler | null = null
  mockListen.mockImplementation((_name: string, cb: StreamHandler) => {
    handler = cb
    return Promise.resolve(() => {})
  })
  return () => handler
}

function emitPayload(handler: StreamHandler, payload: unknown) {
  handler({ payload })
}

function makeRequest(rid: string): ChatRequest {
  return {
    session_id: 's1',
    messages: [{ role: 'user', content: 'hi' }],
    system_prompt: 'be nice',
    provider: {
      id: 'p1', name: 't', provider: 'openai', baseUrl: 'http://localhost', modelName: 'm', apiKey: '',
    },
    tools: [],
    workspace_path: '',
    temperature: null,
    round: 0,
    request_id: rid,
  }
}

describe('useChatStream', () => {
  beforeEach(() => {
    mockListen.mockReset()
  })

  it('deduplicates Finish events - onFinish called only once', async () => {
    const onFinish = vi.fn()
    const mockUnlisten = vi.fn()
    mockListen.mockResolvedValue(mockUnlisten)

    const stream = useChatStream()
    const isSendingRef = { value: true }
    let cb: any
    mockListen.mockImplementation((_event: string, callback: any) => {
      cb = callback
      return Promise.resolve(mockUnlisten)
    })

    await stream.init({
      onTextDelta: vi.fn(),
      onToolCall: vi.fn(),
      onDelegateRequest: vi.fn(),
      onUsage: vi.fn(),
      onError: vi.fn(),
      onToolError: vi.fn(),
      onFinish,
    }, isSendingRef)

    stream.setActiveRequestId('rid-a')
    cb({ payload: { type: 'Finish', finish_reason: 'stop', request_id: 'rid-a' } })
    cb({ payload: { type: 'Finish', finish_reason: 'stop', request_id: 'rid-a' } })

    expect(onFinish).toHaveBeenCalledTimes(2)
    expect(onFinish).toHaveBeenCalledWith('stop')
  })

  it('strips leading newlines from first TextDelta in streamToPromise (R3.2.x)', async () => {
    let cb: ((event: any) => void) | null = null
    mockListen.mockImplementation((_event: string, callback: (event: any) => void) => {
      cb = callback
      return Promise.resolve(() => {})
    })

    const request = makeRequest('rid-newline')
    const promise = streamToPromise(request, 60000)
    await new Promise(r => setTimeout(r, 0))

    cb!({ payload: { type: 'TextDelta', content: '\n\n正文', request_id: 'rid-newline' } })
    cb!({ payload: { type: 'TextDelta', content: '继续', request_id: 'rid-newline' } })
    cb!({ payload: { type: 'Finish', request_id: 'rid-newline' } })

    const result = await promise
    expect(result.text).toBe('正文继续')
    expect(result.truncated).toBe(false)
  })
})

describe('streamToPromise request_id isolation (B1)', () => {
  beforeEach(() => {
    mockListen.mockReset()
  })

  it('收集本请求事件，丢弃他流事件（并发交叉污染回归防护）', async () => {
    const getHandler = captureStreamListen()
    const p = streamToPromise(makeRequest('rid-a'), 60_000)

    await vi.waitFor(() => { expect(getHandler()).toBeTruthy() })
    const handler = getHandler()!

    // 他流事件（hub 聊天 / 另一 IM 流）——必须被丢弃
    emitPayload(handler, { type: 'TextDelta', content: '别的流的内容', request_id: 'rid-other' })
    emitPayload(handler, { type: 'Finish', finish_reason: 'stop', request_id: 'rid-other' })
    // 旧请求废弃事件（Rule#17 取消的旧请求）——也丢弃
    emitPayload(handler, { type: 'Error', code: 'Cancelled', message: '已取消', retryable: false, request_id: 'rid-old' })

    // 本请求事件——收集
    emitPayload(handler, { type: 'TextDelta', content: '你好', request_id: 'rid-a' })
    emitPayload(handler, { type: 'TextDelta', content: '世界', request_id: 'rid-a' })
    emitPayload(handler, { type: 'Finish', finish_reason: 'stop', request_id: 'rid-a' })

    const result = await p
    expect(result.text).toBe('你好世界')
    expect(result.truncated).toBe(false)
  })

  it('Error 事件仅在本请求 id 时 reject', async () => {
    const getHandler = captureStreamListen()
    const p = streamToPromise(makeRequest('rid-a'), 60_000)
    await vi.waitFor(() => { expect(getHandler()).toBeTruthy() })
    const handler = getHandler()!

    // 他流 Error 不影响本流
    emitPayload(handler, { type: 'Error', code: 'RateLimit', message: 'x', retryable: true, request_id: 'rid-other' })
    emitPayload(handler, { type: 'TextDelta', content: '还在输出', request_id: 'rid-a' })
    emitPayload(handler, { type: 'Error', code: 'Unknown', message: '本流挂了', retryable: false, request_id: 'rid-a' })

    await expect(p).rejects.toThrow('本流挂了')
  })
})

describe('useChatStream active request isolation (B1)', () => {
  let onTextDelta: ReturnType<typeof vi.fn>

  beforeEach(() => {
    mockListen.mockReset()
    onTextDelta = vi.fn()
  })

  async function setup() {
    const getHandler = captureStreamListen()
    const s = useChatStream()
    await s.init({
      onTextDelta, onToolCall: vi.fn(), onDelegateRequest: vi.fn(), onUsage: vi.fn(),
      onRetry: vi.fn(), onError: vi.fn(), onToolError: vi.fn(), onFinish: vi.fn(),
    }, { value: true })
    return { s, emit: (payload: unknown) => getHandler()!({ payload }) }
  }

  it('无活动请求时全部丢弃', async () => {
    const { emit } = await setup()
    emit({ type: 'TextDelta', content: 'x', request_id: 'any' })
    expect(onTextDelta).not.toHaveBeenCalled()
  })

  it('仅活动请求的事件触达回调，他流丢弃', async () => {
    const { s, emit } = await setup()
    s.setActiveRequestId('rid-main')
    emit({ type: 'TextDelta', content: '主聊天内容', request_id: 'rid-main' })
    emit({ type: 'TextDelta', content: 'IM 流内容', request_id: 'rid-im' })
    expect(onTextDelta).toHaveBeenCalledTimes(1)
    expect(onTextDelta).toHaveBeenCalledWith('主聊天内容')
  })

  it('活动请求切换后旧请求事件不再触达（Rule#17 取消竞态）', async () => {
    const { s, emit } = await setup()
    s.setActiveRequestId('rid-old')
    emit({ type: 'TextDelta', content: '旧流', request_id: 'rid-old' })
    s.setActiveRequestId('rid-new')
    emit({ type: 'TextDelta', content: '旧流尾包', request_id: 'rid-old' })
    emit({ type: 'TextDelta', content: '新流', request_id: 'rid-new' })
    expect(onTextDelta.mock.calls.map((c: string[]) => c[0])).toEqual(['旧流', '新流'])
  })
})