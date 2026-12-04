// readThinkingDisplay（chat.thinkingDisplay 三态）：新 key 优先 + 旧两开关
// （chat.showThinking / chat.autoExpandThinking）迁移推导。
import { describe, it, expect, vi, beforeEach } from 'vitest'

const { mockConfigGet } = vi.hoisted(() => ({ mockConfigGet: vi.fn() }))

vi.mock('@/api/config', () => ({
  configGet: mockConfigGet,
  configGetBatch: vi.fn(),
  configSet: vi.fn(),
  getProviders: vi.fn(),
  setProviders: vi.fn(),
  getMcpConfigs: vi.fn(),
  setMcpConfigs: vi.fn(),
  getTtsList: vi.fn(),
  imGetConfig: vi.fn(),
  imGetChannelSecrets: vi.fn(),
}))

import { readThinkingDisplay } from '../useRustConfig'

describe('readThinkingDisplay（三态 + 旧配置迁移）', () => {
  beforeEach(() => {
    mockConfigGet.mockReset().mockResolvedValue(null)
  })

  it('新 key 优先：hidden/collapsed/expanded 直接返回', async () => {
    for (const v of ['hidden', 'collapsed', 'expanded'] as const) {
      mockConfigGet.mockResolvedValue(v)
      expect(await readThinkingDisplay()).toBe(v)
    }
  })

  it('迁移：showThinking=false → hidden（旧「不显示思考」）', async () => {
    mockConfigGet.mockImplementation((key: string) =>
      Promise.resolve(key === 'chat.showThinking' ? false : null))
    expect(await readThinkingDisplay()).toBe('hidden')
  })

  it('迁移：showThinking=true + autoExpandThinking=false → collapsed（旧「显示但收起」）', async () => {
    mockConfigGet.mockImplementation((key: string) =>
      Promise.resolve(key === 'chat.showThinking' ? true
        : key === 'chat.autoExpandThinking' ? false : null))
    expect(await readThinkingDisplay()).toBe('collapsed')
  })

  it('迁移：showThinking=true + autoExpandThinking=true → expanded', async () => {
    mockConfigGet.mockImplementation((key: string) =>
      Promise.resolve(key === 'chat.thinkingDisplay' ? null : true))
    expect(await readThinkingDisplay()).toBe('expanded')
  })

  it('全未配置 → 默认 expanded（opencode 方式）', async () => {
    expect(await readThinkingDisplay()).toBe('expanded')
  })

  it('新 key 非法值 → 回退迁移推导', async () => {
    mockConfigGet.mockImplementation((key: string) =>
      Promise.resolve(key === 'chat.thinkingDisplay' ? 'bogus' : null))
    expect(await readThinkingDisplay()).toBe('expanded')
  })
})
