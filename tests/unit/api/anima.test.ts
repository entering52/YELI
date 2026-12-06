import { describe, it, expect, beforeEach, vi } from 'vitest'

const mockInvoke = vi.hoisted(() => vi.fn())
const mockListen = vi.hoisted(() => vi.fn())

vi.mock('@tauri-apps/api/core', () => ({
  invoke: mockInvoke,
}))

vi.mock('@tauri-apps/api/event', () => ({
  listen: mockListen,
}))

import {
  animaRemember,
  animaRecall,
  animaExport,
  animaOpenEmbeddingDir,
  animaGetEmbeddingStatus,
  animaStartReembed,
  animaSetEmbedder,
  onMemoryRevised,
} from '@/api/anima'
import type { MemoryRevisedPayload } from '@/api/anima'
import { EVENT } from '@/types/events'

describe('API: anima', () => {
  beforeEach(() => {
    mockInvoke.mockReset()
    mockListen.mockReset()
  })

  it('animaRemember sends correct payload', async () => {
    mockInvoke.mockResolvedValue({ id: 'm1', content: 'test' })
    await animaRemember({ content: '用户喜欢 Rust', importance: 0.8, tags: ['编程'] })

    const [cmd, args] = mockInvoke.mock.calls[0] as any[]
    expect(cmd).toBe('anima_remember')
    expect(args.input.content).toBe('用户喜欢 Rust')
    expect(args.input.importance).toBe(0.8)
    expect(args.input.tags).toEqual(['编程'])
  })

  it('animaRecall sends query and topK', async () => {
    mockInvoke.mockResolvedValue([])
    await animaRecall('编程语言', 5)

    const [cmd, args] = mockInvoke.mock.calls[0] as any[]
    expect(cmd).toBe('anima_recall')
    expect(args.query).toBe('编程语言')
    expect(args.topK).toBe(5)
  })

  it('animaExport calls correct command', async () => {
    mockInvoke.mockResolvedValue(42)
    await animaExport('/tmp/memories.jsonl')

    const [cmd, args] = mockInvoke.mock.calls[0] as any[]
    expect(cmd).toBe('anima_export')
    expect(args.path).toBe('/tmp/memories.jsonl')
  })

  it('opens the embedding directory with a no-argument invoke', async () => {
    mockInvoke.mockResolvedValue(undefined)
    await expect(animaOpenEmbeddingDir()).resolves.toBeUndefined()
    expect(mockInvoke.mock.calls).toEqual([['anima_open_embedding_dir']])
  })

  it('propagates directory opening errors to the caller', async () => {
    const error = new Error('目录无法打开')
    mockInvoke.mockRejectedValue(error)
    await expect(animaOpenEmbeddingDir()).rejects.toBe(error)
    expect(mockInvoke.mock.calls).toEqual([['anima_open_embedding_dir']])
  })

  it.each([
    ['status', animaGetEmbeddingStatus, ['anima_get_embedding_status']],
    ['start', animaStartReembed, ['anima_start_reembed']],
    ['set', () => animaSetEmbedder('bge-small-zh', 'abc123'), ['anima_set_embedder', { input: { model: 'bge-small-zh', sha256: 'abc123' } }]],
  ] as const)('%s preserves the directory and missing-file response fields', async (_name, call, invocation) => {
    const response = {
      kind: 'hash', dim: 512, status: 'degraded', degraded: true, reason: '缺少模型文件',
      pending: 2, processed: 0, model_dir: 'D:/Yeli/models/bge-small-zh',
      missing_files: ['tokenizer.json', 'model.safetensors'],
    }
    mockInvoke.mockResolvedValue(response)
    await expect(call()).resolves.toBe(response)
    expect(mockInvoke.mock.calls).toEqual([invocation])
  })

  // ── 记忆修订事件（v1.6 四点齐全的第三、四点）────────────────────
  // 事件名是跨端契约：Rust `events.rs::EVENT_ANIMA_MEMORY_REVISED` 与这里必须逐字相同
  // （`listen` 收到不匹配的字符串时**静默不触发**——不会报错，只会永远不刷新）。
  it('ANIMA_MEMORY_REVISED 事件名与 Rust 常量逐字一致', () => {
    expect(EVENT.ANIMA_MEMORY_REVISED).toBe('anima://memory-revised')
    // 与相邻的 revoked 成对（同为「记忆免疫」事件族）
    expect(EVENT.ANIMA_MEMORY_REVOKED).toBe('anima://memory-revoked')
  })

  it('onMemoryRevised 订阅 anima://memory-revised 并透传 payload，返回 unlisten', async () => {
    const unlisten = vi.fn()
    mockListen.mockImplementation(() => unlisten)
    const seen: MemoryRevisedPayload[] = []

    const fn = await onMemoryRevised((p) => seen.push(p))
    expect(mockListen.mock.calls[0][0]).toBe('anima://memory-revised')

    // 模拟事件到达：listen 的第二个实参即回调；payload 四字段原样透出（camelCase）
    const cb = mockListen.mock.calls[0][1] as (e: { payload: MemoryRevisedPayload }) => void
    const payload: MemoryRevisedPayload = {
      memoryId: 'm-new',
      supersededId: 'm-old',
      revision: 2,
      confidence: 0.9,
    }
    cb({ payload })
    expect(seen).toEqual([payload])

    expect(fn).toBe(unlisten)
    fn()
    expect(unlisten).toHaveBeenCalledTimes(1)
  })
})
