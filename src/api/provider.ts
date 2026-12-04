import { invokeRpc, CONFIG_UNAVAILABLE_MSG } from '@/api/rpc'

export interface TestConnectionInput {
  base_url: string
  api_key: string
  model_name: string
  provider: string
  /** 引擎配置 id：编辑已保存引擎时 key 不回传，Rust 按 id 精确解析密钥链中的 key */
  provider_id?: string
}

/** 连通性/模型列表失败的错误分类（Rust classify_probe_failure）：
 * network=网络/DNS/超时、api_key=鉴权/额度、base_url=URL 格式或路径、
 * model=模型名不认识、server=5xx、unknown=其余、none=成功 */
export type ProbeErrorKind = 'network' | 'api_key' | 'base_url' | 'model' | 'server' | 'unknown' | 'none'

export interface ProbeResult {
  ok: boolean
  message: string
  errorKind?: ProbeErrorKind
}

export function providerTestConnection(input: TestConnectionInput): Promise<ProbeResult> {
  // 读类：CONFIG_UNAVAILABLE → 降级为「连接测试失败 + 降级原因」，让 AiProviderSettings 的
  // testResult 直接呈现原因，而非吞错或无提示。
  return invokeRpc<ProbeResult>(
    {
      type: 'providerTestConnection',
      baseUrl: input.base_url,
      apiKey: input.api_key,
      modelName: input.model_name,
      provider: input.provider,
      providerId: input.provider_id,
    },
    { ok: false, message: CONFIG_UNAVAILABLE_MSG },
  )
}

export interface ListModelsInput {
  base_url: string
  api_key: string
  provider: string
  /** 引擎配置 id：同 providerTestConnection（多同类型引擎时唯一定位 key） */
  provider_id?: string
}

export function providerListModels(input: ListModelsInput): Promise<ProbeResult & { models?: string[] }> {
  // 读类：CONFIG_UNAVAILABLE → 降级为「获取失败 + 降级原因」，调用方按 ok=false 呈现
  return invokeRpc<ProbeResult & { models?: string[] }>(
    {
      type: 'providerListModels',
      baseUrl: input.base_url,
      apiKey: input.api_key,
      provider: input.provider,
      providerId: input.provider_id,
    },
    { ok: false, message: CONFIG_UNAVAILABLE_MSG },
  )
}
