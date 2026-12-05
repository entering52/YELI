import { describe, it, expect, beforeEach, vi } from 'vitest'
import { setActivePinia, createPinia } from 'pinia'

const mocks = vi.hoisted(() => ({
  animaRemember: vi.fn(),
  animaRecall: vi.fn(),
  animaGetMood: vi.fn(),
  animaReflect: vi.fn(),
  animaWander: vi.fn(),
  animaStats: vi.fn(),
}))

vi.mock('@/api/anima', () => ({
  animaRemember: mocks.animaRemember,
  animaRecall: mocks.animaRecall,
  animaGetMood: mocks.animaGetMood,
  animaReflect: mocks.animaReflect,
  animaWander: mocks.animaWander,
  animaStats: mocks.animaStats,
}))

import { useAnima } from '@/composables/useAnima'

describe('useAnima', () => {
  beforeEach(() => {
    setActivePinia(createPinia())
    vi.clearAllMocks()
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
    mocks.animaStats.mockResolvedValue({ active_count: 0, subconscious_count: 0, dream_insights: 0, avg_retention: 1, mood: { valence: 0, arousal: 0 } })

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

  it('refreshStats silently handles errors', async () => {
    mocks.animaStats.mockRejectedValue(new Error('stats error'))

    const anima = useAnima()
    // Should not throw
    await anima.refreshStats()
  })
})
