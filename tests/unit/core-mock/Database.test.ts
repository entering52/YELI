import { describe, it, expect, beforeEach, vi } from 'vitest'
import { mockInvoke } from '../../mocks/tauri-core'
import { fetchHistory, insertMessage, clearHistoryDB, getDatabaseStats, copySessionHistory } from '@/core/Database'

/** rpc_handler 收到的全部命令（`invoke('rpc_handler', { cmd })` 的 cmd） */
const sentCmds = () =>
  mockInvoke.mock.calls
    .filter((c: unknown[]) => c[0] === 'rpc_handler')
    .map((c: unknown[]) => (c[1] as { cmd: Record<string, unknown> }).cmd)

describe('Database', () => {
  beforeEach(() => {
    mockInvoke.mockReset()
  })

  // ── 6 个导出函数从阶段三 Commit 1 起走 rpc_handler（强类型命令），契约不变；getDB / initDB 已在 Commit 3 删除 ──
  it('fetchHistory returns empty array', async () => {
    mockInvoke.mockResolvedValue([])
    const history = await fetchHistory(10, 'test-session')
    expect(history).toEqual([])
    expect(sentCmds()).toEqual([{ type: 'chatHistoryFetch', sessionId: 'test-session', limit: 10 }])
  })

  it('fetchHistory 缺省参数 = 最近 50 条 / default 会话（原签名缺省值不变）', async () => {
    mockInvoke.mockResolvedValue([])
    await fetchHistory()
    expect(sentCmds()).toEqual([{ type: 'chatHistoryFetch', sessionId: 'default', limit: 50 }])
  })

  it('fetchHistory 原样透传行（字段名沿用 SQL 列名 snake_case）', async () => {
    const row = { id: 1, role: 'user', content: 'hi', tool_entries: null, parts: null, turn_id: 't1', created_at: '2026-12-05 10:00:00', source: 'local' }
    mockInvoke.mockResolvedValue([row])
    await expect(fetchHistory(5, 's')).resolves.toEqual([row])
  })

  it('fetchHistory 失败 ⇒ [] + console.error，不抛（原契约）', async () => {
    mockInvoke.mockRejectedValue({ code: 'INTERNAL_ERROR', message: '聊天记录库打不开', retryable: false })
    const spy = vi.spyOn(console, 'error').mockImplementation(() => {})
    await expect(fetchHistory(10, 's')).resolves.toEqual([])
    expect(spy.mock.calls.map((c: unknown[]) => String(c[1])).join('')).toContain('聊天记录库打不开')
    spy.mockRestore()
  })

  it('insertMessage 发送 chatHistoryInsert，7 个入参逐个对位（含 null 缺省）', async () => {
    mockInvoke.mockResolvedValue(7)
    await expect(insertMessage('user', 'hello', 'session-1')).resolves.toBe(7)
    await insertMessage('assistant', 'x', 's2', 'im', '[{"a":1}]', '[{"kind":"text"}]', 'turn-9')
    expect(sentCmds()).toEqual([
      { type: 'chatHistoryInsert', role: 'user', content: 'hello', sessionId: 'session-1', source: 'local', toolEntries: null, parts: null, turnId: null },
      { type: 'chatHistoryInsert', role: 'assistant', content: 'x', sessionId: 's2', source: 'im', toolEntries: '[{"a":1}]', parts: '[{"kind":"text"}]', turnId: 'turn-9' },
    ])
  })

  it('clearHistoryDB 发送 chatHistoryClear', async () => {
    mockInvoke.mockResolvedValue(null)
    await clearHistoryDB('session-1')
    expect(sentCmds()).toEqual([{ type: 'chatHistoryClear', sessionId: 'session-1' }])
  })

  it('insertMessage rejects storage errors rather than reporting null success', async () => {
    const error = new Error('disk full')
    mockInvoke.mockRejectedValue(error)
    await expect(insertMessage('user', 'retry me')).rejects.toBe(error)
  })

  it('clearHistoryDB rejects storage errors', async () => {
    const error = new Error('database locked')
    mockInvoke.mockRejectedValue(error)
    await expect(clearHistoryDB('s1')).rejects.toBe(error)
  })

  it('allows successful insert without lastInsertId and empty-session deletion', async () => {
    mockInvoke.mockResolvedValue(null)
    await expect(insertMessage('user', 'saved')).resolves.toBeNull()
    await expect(clearHistoryDB('empty')).resolves.toBeUndefined()
  })

  it('getDatabaseStats returns counts', async () => {
    mockInvoke.mockResolvedValue({ total: 5 })
    const stats = await getDatabaseStats()
    expect(stats.total).toBe(5)
    expect(sentCmds()).toEqual([{ type: 'chatHistoryStats' }])
  })

  it('getDatabaseStats 失败 ⇒ { total: 0 }，不抛（原契约）', async () => {
    mockInvoke.mockRejectedValue(new Error('boom'))
    const spy = vi.spyOn(console, 'error').mockImplementation(() => {})
    await expect(getDatabaseStats()).resolves.toEqual({ total: 0 })
    spy.mockRestore()
  })

  // ── copySessionHistory：边界入参经同一个 wire（Rust 侧 ForkBoundarySpec）──
  it('copySessionHistory 省略边界 ⇒ boundary: null（= latest 全复制），返回复制行数', async () => {
    mockInvoke.mockResolvedValue(12)
    await expect(copySessionHistory('src', 'dst')).resolves.toBe(12)
    expect(sentCmds()).toEqual([{ type: 'chatHistoryCopySession', sourceSessionId: 'src', targetSessionId: 'dst', boundary: null }])
  })

  it('copySessionHistory 的 through_turn / before_turn 边界原样上送', async () => {
    mockInvoke.mockResolvedValue(3)
    await copySessionHistory('src', 'dst', { kind: 'through_turn', turnId: 't2' })
    await copySessionHistory('src', 'dst', { kind: 'before_turn', turnId: 't3' })
    expect(sentCmds().map((c) => c.boundary)).toEqual([
      { kind: 'through_turn', turnId: 't2' },
      { kind: 'before_turn', turnId: 't3' },
    ])
  })

  it('copySessionHistory 失败 ⇒ null（调用方据此提示「历史未复制」，不当成功）', async () => {
    mockInvoke.mockRejectedValue({ code: 'INTERNAL_ERROR', message: 'x', retryable: false })
    const spy = vi.spyOn(console, 'error').mockImplementation(() => {})
    await expect(copySessionHistory('src', 'dst')).resolves.toBeNull()
    spy.mockRestore()
  })

  it('这 6 个入口只经 rpc_handler：前端不持有任何其它数据库通道', async () => {
    mockInvoke.mockResolvedValue([])
    await fetchHistory(1, 's')
    await getDatabaseStats()
    await clearHistoryDB('s').catch(() => {})
    await insertMessage('user', 'x').catch(() => {})
    await copySessionHistory('a', 'b')
    expect(mockInvoke.mock.calls.length).toBeGreaterThanOrEqual(5)
    expect(mockInvoke.mock.calls.every((c: unknown[]) => c[0] === 'rpc_handler')).toBe(true)
  })
})
