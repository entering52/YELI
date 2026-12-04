import type { ProviderInfo, ProviderConfig, McpConfig, TtsInfoEntry } from '@/types/config'
import type { ImConfig, ImChannelSecrets } from '@/core/im/types'
import { invokeRpc } from '@/api/rpc'

/** ConfigManager 降级时的类型安全默认（避免 null 穿透调用方属性访问崩溃，如 .wechat.loginTime） */
const EMPTY_IM_CONFIG: ImConfig = {
  qq: { enabled: false, appId: '', appSecretExists: false, botTokenExists: false, sandbox: false, ownerOpenId: null },
  wechat: { enabled: false, botTokenExists: false, botId: '', userId: '', loginTime: 0, ownerIlinkUserId: null },
}
const EMPTY_IM_SECRETS: ImChannelSecrets = {
  qqAppSecret: '',
  qqBotToken: '',
  wechatBotToken: '',
  wechatSyncBuf: '',
  wechatBaseUrl: '',
  wechatContextTokens: {},
}

// ── 读类：CONFIG_UNAVAILABLE → 返回类型安全降级值（null/[]/EMPTY_*），避免 onMounted 静默中止 ──

export function configGet<T>(key: string): Promise<T | null> {
  return invokeRpc<T | null>({ type: 'configGet', key }, null)
}
export function configGetBatch(keys: string[]): Promise<Record<string, unknown>> {
  return invokeRpc<Record<string, unknown>>({ type: 'configGetBatch', keys }, {})
}
export function getProviders(): Promise<ProviderInfo[]> {
  return invokeRpc<ProviderInfo[]>({ type: 'configGetProviders' }, [])
}
export function getMcpConfigs(): Promise<McpConfig[]> {
  return invokeRpc<McpConfig[]>({ type: 'configGet', key: 'mcp.configs' }, [])
}
export function getTtsList(): Promise<TtsInfoEntry[]> {
  return invokeRpc<TtsInfoEntry[]>({ type: 'configGetTtsList' }, [])
}
export function imGetConfig(): Promise<ImConfig> {
  return invokeRpc<ImConfig>({ type: 'imGetConfig' }, EMPTY_IM_CONFIG)
}
export function imGetChannelSecrets(): Promise<ImChannelSecrets> {
  return invokeRpc<ImChannelSecrets>({ type: 'imGetChannelSecrets' }, EMPTY_IM_SECRETS)
}

// ── 写类：不提供降级值 → 出错一律 rethrow（绝不虚报保存成功；降级态由 banner 统一呈现）──

export function configSet(key: string, value: unknown): Promise<void> {
  return invokeRpc<void>({ type: 'configSet', key, value })
}
export function clearAllData(): Promise<void> {
  return invokeRpc<void>({ type: 'clearAllData' })
}
export function setProviders(providers: ProviderConfig[]): Promise<void> {
  return invokeRpc<void>({ type: 'configSetProviders', providers })
}
export function setProviderApiKey(providerId: string, apiKey: string): Promise<void> {
  return invokeRpc<void>({ type: 'configSetProviderApiKey', providerId, apiKey })
}
export function setMcpConfigs(configs: McpConfig[]): Promise<void> {
  return invokeRpc<void>({ type: 'configSet', key: 'mcp.configs', value: configs })
}
