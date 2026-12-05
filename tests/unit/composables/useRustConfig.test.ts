import { describe, it, expect, vi, beforeEach } from 'vitest'
import { useRustConfig } from '@/composables/useRustConfig'

vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(),
}))

import { invoke } from '@tauri-apps/api/core'

describe('useRustConfig', () => {
  beforeEach(() => {
    vi.mocked(invoke).mockReset()
  })

  it('getProviders calls config_get_providers', async () => {
    const mockProviders = [{ id: 'openai', name: 'OpenAI', base_url: 'https://api.openai.com', model_name: 'gpt-4o' }]
    vi.mocked(invoke).mockResolvedValue(mockProviders)
    const { getProviders } = useRustConfig()
    const result = await getProviders()
    // getProviders() → invoke('rpc_handler', { cmd: { type: 'configGetProviders' } })
    expect(invoke).toHaveBeenCalledWith('rpc_handler', { cmd: { type: 'configGetProviders' } })
    expect(result).toHaveLength(1)
    expect(result[0].id).toBe('openai')
    expect((result[0] as any).api_key).toBeUndefined()
  })

  it('getImConfig calls rpc_handler with imGetConfig', async () => {
    vi.mocked(invoke).mockResolvedValue({ qq: {}, wechat: {} })
    const { getImConfig } = useRustConfig()
    await getImConfig()
    expect(invoke).toHaveBeenCalledWith('rpc_handler', { cmd: { type: 'imGetConfig' } })
  })

  it('getImChannelSecrets calls rpc_handler with imGetChannelSecrets', async () => {
    vi.mocked(invoke).mockResolvedValue({})
    const { getImChannelSecrets } = useRustConfig()
    await getImChannelSecrets()
    expect(invoke).toHaveBeenCalledWith('rpc_handler', { cmd: { type: 'imGetChannelSecrets' } })
  })
})
