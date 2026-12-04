import { configGet, configGetBatch, configSet, getProviders as apiGetProviders, setProviders as apiSetProviders, getMcpConfigs as apiGetMcpConfigs, setMcpConfigs as apiSetMcpConfigs, getTtsList as apiGetTtsList, imGetConfig as apiImGetConfig, imGetChannelSecrets as apiImGetChannelSecrets } from '@/api/config'
import type { ThinkingDisplay } from '@/types/config'

/**
 * Rust ConfigManager 直连，无前端缓存层；此处提供 no-op 兼容旧调用点
 * （main.ts / HubView / SettingsView 在配置变更后调用以失效缓存）。
 */
export function clearConfigCache(_key?: string): void {}

/**
 * 读思考过程显示方式（chat.thinkingDisplay 三态）。未配置时从旧两开关
 * （chat.showThinking / chat.autoExpandThinking，语义重叠已合并）迁移推导：
 * showThinking=false → hidden；autoExpandThinking=false → collapsed；否则 expanded。
 */
export async function readThinkingDisplay(): Promise<ThinkingDisplay> {
  const current = await configGet<ThinkingDisplay>('chat.thinkingDisplay')
  if (current === 'hidden' || current === 'collapsed' || current === 'expanded') return current
  const show = await configGet<boolean>('chat.showThinking')
  if (show === false) return 'hidden'
  const expand = await configGet<boolean>('chat.autoExpandThinking')
  return expand === false ? 'collapsed' : 'expanded'
}

export function useRustConfig() {
  function get<T = unknown>(key: string): Promise<T | null> {
    return configGet<T>(key)
  }

  function getBatch(keys: string[]): Promise<Record<string, unknown>> {
    return configGetBatch(keys)
  }

  function set(key: string, value: unknown): Promise<void> {
    return configSet(key, value)
  }

  function getWorkspacePath(): Promise<string | null> {
    return configGet<string>('workspace.path')
  }
  function setWorkspacePath(path: string): Promise<void> {
    return configSet('workspace.path', path)
  }

  function getProviders() {
    return apiGetProviders()
  }
  function setProviders(providers: Parameters<typeof apiSetProviders>[0]) {
    return apiSetProviders(providers)
  }

  function getMcpConfigs() {
    return apiGetMcpConfigs()
  }
  function setMcpConfigs(configs: Parameters<typeof apiSetMcpConfigs>[0]) {
    return apiSetMcpConfigs(configs)
  }
  function getTtsList() {
    return apiGetTtsList()
  }

  function getImConfig() {
    return apiImGetConfig()
  }
  function getImChannelSecrets() {
    return apiImGetChannelSecrets()
  }

  return {
    get, set,
    getBatch,
    getWorkspacePath, setWorkspacePath,
    getProviders, setProviders,
    getMcpConfigs, setMcpConfigs,
    getTtsList,
    getImConfig, getImChannelSecrets,
  }
}
