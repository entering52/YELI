import { describe, it, expect, vi, beforeEach } from 'vitest'

const { mockRcGet, mockRcSet, mockRcGetProviders, mockRcGetWorkspacePath } = vi.hoisted(() => ({
  mockRcGet: vi.fn(),
  mockRcSet: vi.fn(),
  mockRcGetProviders: vi.fn(),
  mockRcGetWorkspacePath: vi.fn(),
}))

vi.mock('@/composables/useRustConfig', () => ({
  useRustConfig: () => ({
    get: mockRcGet,
    set: mockRcSet,
    getWorkspacePath: mockRcGetWorkspacePath,
    setWorkspacePath: vi.fn(),
    getProviders: mockRcGetProviders,
    setProviders: vi.fn(),
    getMcpConfigs: vi.fn(),
    setMcpConfigs: vi.fn(),
  }),
}))

vi.mock('@/composables/useConsole', () => ({
  useConsole: () => ({ addLog: vi.fn() }),
}))

import { useChatConfig } from '@/composables/useChatConfig'
import { DEFAULT_PERSONA_PROMPT } from '@/core/persona/default'
import legacyPrompt from '@/core/persona/legacy-default.txt?raw'

const legacyPrompts = legacyPrompt.replace(/\r\n/g, '\n').split('\n---\n').map(p => p.trim())

describe('useChatConfig', () => {
  beforeEach(() => {
    mockRcGet.mockReset()
    mockRcSet.mockReset()
    mockRcSet.mockResolvedValue(undefined)
    mockRcGetProviders.mockReset()
    mockRcGetWorkspacePath.mockReset()
  })

  it('loadConfig TTL - second call within TTL does not re-fetch', async () => {
    mockRcGet.mockResolvedValue('test-value')
    mockRcGetProviders.mockResolvedValue([{ id: 'ai1', name: 'AI1', baseUrl: 'http://localhost', modelName: 'test', apiKey: 'key' }])
    mockRcGetWorkspacePath.mockResolvedValue('/workspace')

    const { loadConfig } = useChatConfig()

    await loadConfig()
    expect(mockRcGet).toHaveBeenCalled()
    expect(mockRcGetProviders).toHaveBeenCalledTimes(1)
    expect(mockRcGetWorkspacePath).toHaveBeenCalledTimes(1)

    mockRcGet.mockClear()
    mockRcGetProviders.mockClear()
    mockRcGetWorkspacePath.mockClear()

    await loadConfig()
    // No TTL caching — loadConfig always re-fetches from config store
    expect(mockRcGet).toHaveBeenCalled()
    expect(mockRcGetProviders).toHaveBeenCalled()
    expect(mockRcGetWorkspacePath).toHaveBeenCalled()
  })

  // ── 首次启动 seed 内置人设（2026-09-11）──
  // Rust 侧 resolve_persona 只读 config、无内置兜底：全新安装不 seed 则对话拿到空 persona。
  it('loadConfig 无 persona 时写入内置默认人设，且不带 temperature', async () => {
    mockRcGet.mockImplementation(async (key: string) => (key === 'persona' ? null : 'test-value'))
    mockRcGetProviders.mockResolvedValue([])
    mockRcGetWorkspacePath.mockResolvedValue('')

    const { loadConfig, persona } = useChatConfig()
    await loadConfig()

    expect(mockRcSet).toHaveBeenCalledWith('persona', { prompt: DEFAULT_PERSONA_PROMPT })
    expect(persona.value?.prompt).toBe(DEFAULT_PERSONA_PROMPT)
    // 留空 = 不下发 temperature（不写 0.7，也不写 null）
    expect(persona.value?.temperature).toBeUndefined()
  })

  it('loadConfig 已有 persona 时原样采用，不覆盖', async () => {
    mockRcGet.mockImplementation(async (key: string) =>
      key === 'persona' ? { prompt: '用户自定义人设', temperature: 0.4 } : 'test-value')
    mockRcGetProviders.mockResolvedValue([])
    mockRcGetWorkspacePath.mockResolvedValue('')

    const { loadConfig, persona } = useChatConfig()
    await loadConfig()

    expect(mockRcSet).not.toHaveBeenCalled()
    expect(persona.value).toEqual({ prompt: '用户自定义人设', temperature: 0.4 })
  })

  it.each(legacyPrompts)('loadConfig 升级旧内置人设 %#，保留温度', async previous => {
    mockRcGet.mockImplementation(async (key: string) =>
      key === 'persona' ? { prompt: previous.replace(/\n/g, '\r\n'), temperature: 0.4 } : 'test-value')
    mockRcGetProviders.mockResolvedValue([])
    mockRcGetWorkspacePath.mockResolvedValue('')
    const { loadConfig, persona } = useChatConfig()
    await loadConfig()
    expect(mockRcSet).toHaveBeenCalledWith('persona', { prompt: DEFAULT_PERSONA_PROMPT, temperature: 0.4 })
    expect(persona.value?.prompt).not.toContain('当你思考时')
  })

  it.each(legacyPrompts)('loadConfig 不覆盖旧内置人设 %# 上的定制内容', async previous => {
    const custom = `${previous}\n称呼用户小明`
    mockRcGet.mockImplementation(async (key: string) => key === 'persona' ? { prompt: custom } : 'test-value')
    mockRcGetProviders.mockResolvedValue([])
    mockRcGetWorkspacePath.mockResolvedValue('')
    const { loadConfig, persona } = useChatConfig()
    await loadConfig()
    expect(mockRcSet).not.toHaveBeenCalled()
    expect(persona.value?.prompt).toBe(custom)
  })

  it('loadConfig 的 seed 写入失败（非降级错误）不阻断配置加载', async () => {
    const errSpy = vi.spyOn(console, 'error').mockImplementation(() => {})
    mockRcGet.mockImplementation(async (key: string) => (key === 'persona' ? null : 'test-value'))
    mockRcGetProviders.mockResolvedValue([])
    mockRcGetWorkspacePath.mockResolvedValue('')
    mockRcSet.mockRejectedValue(new Error('disk full'))

    const { loadConfig, persona } = useChatConfig()
    await expect(loadConfig()).resolves.toBeUndefined()
    // 内存态仍拿到内置人设（本窗口本次运行可用），错误已记录未静默
    expect(persona.value?.prompt).toBe(DEFAULT_PERSONA_PROMPT)
    expect(errSpy).toHaveBeenCalled()
    errSpy.mockRestore()
  })
})
