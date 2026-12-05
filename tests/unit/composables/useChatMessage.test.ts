import { beforeEach, describe, expect, it, vi } from 'vitest'

const { fetchHistory, clearHistoryDB, configGet, listen, emit, currentWindow } = vi.hoisted(() => ({
  fetchHistory: vi.fn(),
  clearHistoryDB: vi.fn(),
  configGet: vi.fn(),
  listen: vi.fn(),
  emit: vi.fn(),
  currentWindow: vi.fn(() => ({ label: 'test' })),
}))

vi.mock('@/core/Database', () => ({ fetchHistory, clearHistoryDB }))
vi.mock('@/composables/useRustConfig', () => ({ useRustConfig: () => ({ get: configGet }) }))
vi.mock('@tauri-apps/api/event', () => ({ emit, listen }))
vi.mock('@tauri-apps/api/window', () => ({ getCurrentWindow: currentWindow }))
vi.mock('@/core/chatFlow', () => ({
  deserializeParts: (value: string | null) => value ? JSON.parse(value) : null,
  deserializeToolEntries: () => [],
  migrateLegacyToParts: () => [],
}))

import { useChatMessage } from '@/composables/useChatMessage'

const row = (id: number, content: string) => ({
  id, role: 'assistant', content, tool_entries: null, parts: JSON.stringify([{ kind: 'text', text: content }]),
  turn_id: null, created_at: '2026-01-01 00:00:00',
})

function deferred<T>() {
  let resolve!: (value: T) => void
  let reject!: (reason?: unknown) => void
  const promise = new Promise<T>((res, rej) => { resolve = res; reject = rej })
  return { promise, resolve, reject }
}

let sessionHandler: ((event: { payload: { sessionId: string } }) => void) | undefined
let historyHandler: ((event: { payload?: unknown }) => void) | undefined

beforeEach(() => {
  vi.resetAllMocks()
  sessionHandler = undefined
  historyHandler = undefined
  listen.mockImplementation((name: string, cb: any) => {
    if (name === 'session://changed') sessionHandler = cb
    else historyHandler = cb
    return Promise.resolve(vi.fn())
  })
  configGet.mockResolvedValue('default')
  clearHistoryDB.mockResolvedValue(undefined)
  emit.mockResolvedValue(undefined)
})

describe('useChatMessage history generation', () => {
  it('keeps history and live protection when clear fails, with a retryable error', async () => {
    const api = useChatMessage()
    const live = { id: 'live', role: 'assistant' as const, parts: [{ kind: 'text' as const, text: 'stream' }], timestamp: 1 }
    api.chatHistory.value = [live]
    api.setProtectedLive(live, 'default')
    clearHistoryDB.mockRejectedValue(new Error('locked'))
    expect(await api.clearChatHistory()).toBe(false)
    expect(api.chatHistory.value).toEqual([live])
    expect(emit).not.toHaveBeenCalled()
    expect(api.bubbleMessage.value).toContain('清除失败')
    fetchHistory.mockResolvedValue([])
    await api.loadChatHistory('default')
    expect(api.chatHistory.value).toEqual([live])
  })

  it('applies only the newest A/B request when completion is out of order', async () => {
    const a = deferred<ReturnType<typeof row>[]>(); const b = deferred<ReturnType<typeof row>[]>()
    fetchHistory.mockReturnValueOnce(a.promise).mockReturnValueOnce(b.promise)
    const api = useChatMessage()
    const pa = api.loadChatHistory('A'); const pb = api.loadChatHistory('B')
    b.resolve([row(2, 'B')]); await pb
    a.resolve([row(1, 'A')]); await pa
    expect(api.chatHistory.value.map(x => x.id)).toEqual(['2'])
  })

  it('supports A/B/A and ignores the middle and first results', async () => {
    const a1 = deferred<any[]>(); const b = deferred<any[]>(); const a2 = deferred<any[]>()
    fetchHistory.mockReturnValueOnce(a1.promise).mockReturnValueOnce(b.promise).mockReturnValueOnce(a2.promise)
    const api = useChatMessage(); const p1 = api.loadChatHistory('A'); const p2 = api.loadChatHistory('B'); const p3 = api.loadChatHistory('A')
    a2.resolve([row(3, 'A2')]); await p3; b.resolve([row(2, 'B')]); a1.resolve([row(1, 'A1')]); await Promise.all([p1, p2])
    expect(api.chatHistory.value.map(x => x.id)).toEqual(['3'])
  })

  it('does not let an old error clear newer history', async () => {
    const old = deferred<any[]>(); const newer = deferred<any[]>()
    fetchHistory.mockReturnValueOnce(old.promise).mockReturnValueOnce(newer.promise)
    const api = useChatMessage(); const p1 = api.loadChatHistory('A'); const p2 = api.loadChatHistory('B')
    newer.resolve([row(2, 'new')]); await p2; old.reject(new Error('old')); await p1
    expect(api.chatHistory.value.map(x => x.id)).toEqual(['2'])
  })

  it('allocates generation before a late config result', async () => {
    const config = deferred<string>(); configGet.mockReturnValue(config.promise)
    const history = deferred<any[]>(); fetchHistory.mockReturnValue(history.promise)
    const api = useChatMessage(); const late = api.loadChatHistory(); const direct = api.loadChatHistory('B')
    fetchHistory.mockReturnValueOnce(history.promise)
    history.resolve([row(2, 'B')]); await direct; config.resolve('A'); await late
    expect(api.chatHistory.value.map(x => x.id)).toEqual(['2'])
  })

  it('invalidates an in-flight load on destroy and clear, while refetch preserves protected live', async () => {
    const pending = deferred<any[]>(); fetchHistory.mockReturnValue(pending.promise)
    const api = useChatMessage(); const live = row(9, 'live') as any
    api.setProtectedLive(live, 'A'); const load = api.loadChatHistory('A'); api.destroySessionListener()
    pending.resolve([row(1, 'db')]); await load
    expect(api.chatHistory.value).toEqual([])
    const fresh = deferred<any[]>(); fetchHistory.mockReturnValue(fresh.promise)
    const reload = api.loadChatHistory('A'); fresh.resolve([row(1, 'db')]); await reload
    expect(api.chatHistory.value.map(x => x.id)).toEqual(['1', 9])
    const clear = api.clearChatHistory()
    const later = deferred<any[]>()
    fetchHistory.mockReturnValueOnce(later.promise)
    const newerLoad = api.loadChatHistory('B')
    await clear
    later.resolve([row(4, 'late')])
    await newerLoad
    expect(api.chatHistory.value.map(x => x.id)).toEqual(['4'])
  })
})
