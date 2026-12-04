import type { IMChannelAdapter, IMChannelId } from './types'

/**
 * 渠道工厂注册中心（静态声明）+ 运行实例注册表（lifecycle 启动后存在）。
 * 新增 IM 平台：在 channels/index.ts 注册工厂一项即可被 lifecycle 发现。
 */

export interface IMChannelFactory {
  channelId: IMChannelId
  /** 展示名（设置页/会话标题/日志用） */
  label: string
  create(): IMChannelAdapter
}

const factories = new Map<IMChannelId, IMChannelFactory>()
const adapters = new Map<IMChannelId, IMChannelAdapter>()

/** 注册渠道工厂（幂等：首注册优先，HMR/重复导入不覆盖） */
export function registerChannelFactory(factory: IMChannelFactory): void {
  if (factories.has(factory.channelId)) return
  factories.set(factory.channelId, factory)
}

export function getChannelFactory(channelId: IMChannelId): IMChannelFactory | undefined {
  return factories.get(channelId)
}

export function listChannelFactories(): IMChannelFactory[] {
  return Array.from(factories.values())
}

/** 清空工厂注册表（测试用） */
export function clearChannelFactories(): void {
  factories.clear()
}

// ── 运行实例（lifecycle 经工厂创建后注册于此；router 按 channelId 取用）──

export function registerAdapter(adapter: IMChannelAdapter): void {
  adapters.set(adapter.channelId, adapter)
}

export function getAdapter(channelId: IMChannelId): IMChannelAdapter | undefined {
  return adapters.get(channelId)
}

export function getAllAdapters(): IMChannelAdapter[] {
  return Array.from(adapters.values())
}

export function clearAdapters(): void {
  adapters.clear()
}
