import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest'
import { setActivePinia, createPinia } from 'pinia'
import { defineComponent } from 'vue'
import { mount, flushPromises } from '@vue/test-utils'
import type { EmbeddingStatusResponse, EmbedderStatusPayload } from '@/api/anima'

const mocks = vi.hoisted(() => ({
  animaRemember: vi.fn(),
  animaRecall: vi.fn(),
  animaGetMood: vi.fn(),
  animaReflect: vi.fn(),
  animaWander: vi.fn(),
  animaStats: vi.fn(),
  animaGetEmbeddingStatus: vi.fn(),
  animaStartReembed: vi.fn(),
  animaStopReembed: vi.fn(),
  animaSetEmbedder: vi.fn(),
  onReembedProgress: vi.fn(),
  onEmbedderStatus: vi.fn(),
}))

vi.mock('@/api/anima', () => mocks)

import { useAnima } from '@/composables/useAnima'

const embeddingStatus = (overrides: Partial<EmbeddingStatusResponse> = {}): EmbeddingStatusResponse => ({
  kind: 'hash', dim: 512, status: 'degraded', degraded: true, reason: '模型文件缺失',
  pending: 3, processed: 1, model_dir: 'D:/Yeli/models/bge-small-zh',
  missing_files: ['model.safetensors'], ...overrides,
})

function deferred<T>() {
  let resolve!: (value: T) => void
  let reject!: (reason: Error) => void
  const promise = new Promise<T>((res, rej) => { resolve = res; reject = rej })
  return { promise, resolve, reject }
}

describe('useAnima', () => {
  beforeEach(() => {
    setActivePinia(createPinia())
    vi.resetAllMocks()
    mocks.animaGetEmbeddingStatus.mockResolvedValue(embeddingStatus())
  })

  it('exports expected API surface', () => {
    const anima = useAnima()
    expect(typeof anima.remember).toBe('function')
    expect(typeof anima.recall).toBe('function')
    expect(typeof anima.reflect).toBe('function')
    expect(typeof anima.wander).toBe('function')
    expect(typeof anima.refreshMood).toBe('function')
    expect(typeof anima.refreshStats).toBe('function')
  })

  it('remember calls animaRemember with correct args', async () => {
    mocks.animaRemember.mockResolvedValue({ id: 'm1', content: 'test' })
    mocks.animaGetMood.mockResolvedValue({ valence: 0, arousal: 0, description: '平静' })

    const anima = useAnima()
    await anima.remember('测试记忆', { importance: 0.7 })

    expect(mocks.animaRemember).toHaveBeenCalledWith({
      content: '测试记忆',
      memory_type: undefined,
      valence: undefined,
      arousal: undefined,
      importance: 0.7,
      tags: undefined,
    })
    expect(mocks.animaGetMood).toHaveBeenCalled()
  })

  it('recall returns results and updates lastRecall', async () => {
    const mockResults = [
      { id: '1', content: '记忆1', valence: 0.5, arousal: 0.3 },
      { id: '2', content: '记忆2', valence: -0.2, arousal: 0.1 },
    ]
    mocks.animaRecall.mockResolvedValue(mockResults)
    mocks.animaGetMood.mockResolvedValue({ valence: 0, arousal: 0, description: '平静' })

    const anima = useAnima()
    const results = await anima.recall('查询', 3)

    expect(results).toHaveLength(2)
    expect(mocks.animaRecall).toHaveBeenCalledWith('查询', 3)
    expect(anima.lastRecall.value).toEqual(mockResults)
  })

  it('recall calls animaRecall without topK when undefined', async () => {
    mocks.animaRecall.mockResolvedValue([])
    mocks.animaGetMood.mockResolvedValue({ valence: 0, arousal: 0, description: '平静' })

    const anima = useAnima()
    await anima.recall('查询')

    expect(mocks.animaRecall).toHaveBeenCalledWith('查询', undefined)
  })

  it('reflect calls animaReflect and refreshes mood', async () => {
    mocks.animaReflect.mockResolvedValue('反思内容')
    mocks.animaGetMood.mockResolvedValue({ valence: 0.5, arousal: 0.3, description: '若有所思' })

    const anima = useAnima()
    const text = await anima.reflect()

    expect(text).toBe('反思内容')
    expect(mocks.animaReflect).toHaveBeenCalled()
    expect(mocks.animaGetMood).toHaveBeenCalled()
  })

  it('wander calls animaWander with fromId and steps', async () => {
    mocks.animaWander.mockResolvedValue([{ id: 'm1', content: 'wander-result' }])

    const anima = useAnima()
    const result = await anima.wander('memory-id-123', 5)

    expect(result).toHaveLength(1)
    expect(mocks.animaWander).toHaveBeenCalledWith('memory-id-123', 5)
  })

  it('handles errors in remember (sets error ref and rethrows)', async () => {
    mocks.animaRemember.mockRejectedValue(new Error('记忆失败'))

    const anima = useAnima()
    await expect(anima.remember('测试')).rejects.toThrow('记忆失败')
    expect(anima.error.value).toContain('记忆失败')
    expect(anima.loading.value).toBe(false)
  })

  it('handles errors in recall', async () => {
    mocks.animaRecall.mockRejectedValue(new Error('检索失败'))

    const anima = useAnima()
    await expect(anima.recall('查询')).rejects.toThrow('检索失败')
    expect(anima.error.value).toContain('检索失败')
    expect(anima.loading.value).toBe(false)
  })

  it('startPolling initializes mood and stats refresh, stopPolling clears timers', () => {
    vi.useFakeTimers()
    mocks.animaGetMood.mockResolvedValue({ valence: 0, arousal: 0, description: '平静' })
    mocks.animaStats.mockResolvedValue({ active_count: 0, dream_insights: 0, avg_retention: 1, mood: { valence: 0, arousal: 0 } })

    const anima = useAnima()
    anima.startPolling()

    expect(mocks.animaGetMood).toHaveBeenCalledTimes(1)
    expect(mocks.animaStats).toHaveBeenCalledTimes(1)

    // stopPolling should exist as a cleanup function
    expect(typeof anima.stopPolling).toBe('function')
    anima.stopPolling()

    vi.useRealTimers()
  })

  it('refreshMood silently handles errors', async () => {
    mocks.animaGetMood.mockRejectedValue(new Error('mood error'))

    const anima = useAnima()
    // Should not throw
    await anima.refreshMood()
    // Error is caught silently
  })

  it('refreshStats preserves the current memory counters', async () => {
    const stats = { active_count: 12, dream_insights: 3, avg_retention: 0.7, mood: { valence: 0, arousal: 0 } }
    mocks.animaStats.mockResolvedValue(stats)

    const anima = useAnima()
    await anima.refreshStats()

    expect(mocks.animaStats).toHaveBeenCalledTimes(1)
    expect(anima.stats.value).toEqual(stats)
  })

  it('refreshStats silently handles errors', async () => {
    mocks.animaStats.mockRejectedValue(new Error('stats error'))

    const anima = useAnima()
    // Should not throw
    await anima.refreshStats()
  })
})

describe('useAnima embedding status', () => {
  let anima: ReturnType<typeof useAnima>
  let wrapper: ReturnType<typeof mount>

  beforeEach(() => {
    vi.resetAllMocks()
    mocks.animaGetEmbeddingStatus.mockResolvedValue(embeddingStatus())
    mocks.onReembedProgress.mockResolvedValue(vi.fn())
    mocks.onEmbedderStatus.mockResolvedValue(vi.fn())
    wrapper = mount(defineComponent({
      setup() { anima = useAnima(); return () => null },
    }))
  })
  afterEach(() => wrapper.unmount())

  it('refreshes file readiness without treating all files present as model readiness', async () => {
    await anima.refreshEmbeddingStatus()
    expect(anima.embedStatus.value?.missing_files).toEqual(['model.safetensors'])
    const fresh = embeddingStatus({ missing_files: [], reason: 'SHA-256 校验失败' })
    mocks.animaGetEmbeddingStatus.mockResolvedValue(fresh)
    await anima.refreshEmbeddingStatus()
    expect(mocks.animaGetEmbeddingStatus).toHaveBeenCalledTimes(2)
    expect(anima.embedStatus.value).toEqual(fresh)
    expect(anima.embedStatus.value?.degraded).toBe(true)
  })

  it('restores refresh loading after failure, keeps the last status and clears stale errors on retry', async () => {
    await anima.refreshEmbeddingStatus()
    const pending = deferred<EmbeddingStatusResponse>()
    mocks.animaGetEmbeddingStatus.mockReturnValueOnce(pending.promise)
    const refresh = anima.refreshEmbeddingStatus()
    expect(anima.embeddingStatusLoading.value).toBe(true)
    pending.reject(new Error('状态读取失败'))
    await refresh
    expect(anima.embeddingStatusLoading.value).toBe(false)
    expect(anima.embedStatus.value).toEqual(embeddingStatus())
    expect(anima.embedderError.value).toContain('状态读取失败')
    await anima.refreshEmbeddingStatus()
    expect(anima.embedderError.value).toBeNull()
  })

  it('fetches the full response when an event arrives before the first status, never inventing a path', async () => {
    const pending = deferred<EmbeddingStatusResponse>()
    mocks.animaGetEmbeddingStatus.mockReturnValue(pending.promise)
    await anima.initEmbeddingEvents()
    const receive = mocks.onEmbedderStatus.mock.calls[0][0] as (s: EmbedderStatusPayload) => void
    receive({ kind: 'hash', dim: 512, status: 'degraded', degraded: true, reason: '模型文件缺失' })
    expect(mocks.animaGetEmbeddingStatus).toHaveBeenCalledTimes(1)
    expect(anima.embedStatus.value).toBeNull()
    pending.resolve(embeddingStatus())
    await flushPromises()
    expect(anima.embedStatus.value).toEqual(embeddingStatus())
  })

  it('merges status events while preserving directory, file readiness and counters', async () => {
    await anima.refreshEmbeddingStatus()
    await anima.initEmbeddingEvents()
    const receive = mocks.onEmbedderStatus.mock.calls[0][0] as (s: EmbedderStatusPayload) => void
    const event = { kind: 'hash', dim: 512, status: 'degraded', degraded: true, reason: '加载失败' }
    receive(event)
    expect(anima.embedStatus.value).toEqual({ ...embeddingStatus(), ...event })
    expect(mocks.animaGetEmbeddingStatus).toHaveBeenCalledTimes(1)
  })

  it('keeps progress during a refresh while reembedding', async () => {
    const progress = { processed: 2, total: 4, percent: 50 }
    anima.reembedProgress.value = progress
    mocks.animaGetEmbeddingStatus.mockResolvedValue(embeddingStatus({ status: 'reembedding' }))
    await anima.refreshEmbeddingStatus()
    expect(anima.reembedProgress.value).toEqual(progress)
    mocks.animaGetEmbeddingStatus.mockResolvedValue(embeddingStatus({ status: 'ready', degraded: false }))
    await anima.refreshEmbeddingStatus()
    expect(anima.reembedProgress.value).toBeNull()
  })

  it('sets the model once without starting a duplicate reembed task and restores loading', async () => {
    const pending = deferred<EmbeddingStatusResponse>()
    const ready = embeddingStatus({ kind: 'bge-small-zh', status: 'reembedding', degraded: false, reason: null, missing_files: [] })
    mocks.animaSetEmbedder.mockReturnValueOnce(pending.promise)
    const save = anima.setEmbedder('bge-small-zh', 'saved-sha')
    expect(anima.embedderLoading.value).toBe(true)
    pending.resolve(ready)
    await expect(save).resolves.toEqual(ready)
    expect(mocks.animaSetEmbedder).toHaveBeenCalledWith('bge-small-zh', 'saved-sha')
    expect(mocks.animaStartReembed).not.toHaveBeenCalled()
    expect(anima.embedStatus.value).toEqual(ready)
    expect(anima.embedderLoading.value).toBe(false)
    mocks.animaSetEmbedder.mockRejectedValueOnce(new Error('保存失败'))
    await expect(anima.setEmbedder('hash', '')).rejects.toThrow('保存失败')
    expect(anima.embedderLoading.value).toBe(false)
    expect(anima.embedderError.value).toContain('保存失败')
  })
})
