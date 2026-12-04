import { invokeRpc } from '@/api/rpc'

export function motionAliasSet(modelId: string, aliases: Record<string, string>): Promise<void> {
  // 写类：不提供降级值 → 出错一律 rethrow（绝不虚报保存成功）
  return invokeRpc<void>({ type: 'motionAliasSet', modelId, aliases })
}
