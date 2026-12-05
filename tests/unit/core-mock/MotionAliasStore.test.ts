import { describe, it, expect, beforeEach, vi } from 'vitest'
import { mockInvoke } from '../../mocks/tauri-core'
import { MotionAliasStore } from '@/core/MotionAliasStore'

describe('MotionAliasStore', () => {
  beforeEach(() => {
    mockInvoke.mockReset()
  })

  it('getAliases returns empty object when no aliases exist', async () => {
    mockInvoke.mockResolvedValue(null)
    const store = new MotionAliasStore('http://example.com/model.model3.json')
    const aliases = await store.getAliases()
    expect(aliases).toEqual({})
  })

  it('getAliases returns model-specific aliases', async () => {
    mockInvoke.mockResolvedValue({
      'model': { 'tap': 'Pat', 'caress': 'Stroke' },
    })
    const store = new MotionAliasStore('http://example.com/model/model.model3.json')
    const aliases = await store.getAliases()
    expect(aliases).toEqual({ 'tap': 'Pat', 'caress': 'Stroke' })
  })

  it('getDisplayName returns alias or original name', async () => {
    mockInvoke.mockResolvedValue({
      'model': { 'tap': 'Pat' },
    })
    const store = new MotionAliasStore('http://example.com/model/model.model3.json')
    expect(await store.getDisplayName('tap')).toBe('Pat')
    expect(await store.getDisplayName('unknown')).toBe('unknown')
  })

  it('saveAliases stores and saves', async () => {
    mockInvoke.mockResolvedValue(null)   // getAliases may be called during init, but saveAliases doesn't call getAliases
    const store = new MotionAliasStore('http://example.com/model/model.model3.json')
    await store.saveAliases({ 'tap': 'Touch' })
    // saveAliases calls motionAliasSet(modelId, aliases) → invoke('rpc_handler', { cmd: { type: 'motionAliasSet', modelId, aliases } })
    expect(mockInvoke).toHaveBeenCalledWith('rpc_handler', {
      cmd: { type: 'motionAliasSet', modelId: 'model', aliases: { 'tap': 'Touch' } },
    })
  })
})
