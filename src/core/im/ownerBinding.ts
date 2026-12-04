import { useRustConfig } from '@/composables/useRustConfig'
import type { IMChannelId, ImConfig } from './types'

/**
 * Owner 绑定（渠道无关）：
 * - 既有渠道沿用 Rust ImConfig 镜像字段的配置键
 * - 新渠道零配置接入：默认约定 im.<channel>.ownerId（channels/index.ts 注册时声明）
 */
const OWNER_CONFIG_KEYS: Record<string, string> = {
  qq: 'im.qq.ownerOpenId',
  wechat: 'im.wechat.ownerIlinkUserId',
}

function ownerKey(channel: IMChannelId): string {
  return OWNER_CONFIG_KEYS[channel] ?? `im.${channel}.ownerId`
}

/**
 * im.qq / im.wechat 命中 config.rs 的 SENSITIVE_KEY_PREFIXES，而 rpc.rs 读侧
 * ConfigGet 对敏感前缀一律返回 Null（写侧对这两个前缀有豁免、读侧没有——读/写不对称）。
 * 故 qq/wechat 的 owner 必须经 imGetConfig 结构体读取（Rust 侧直读存储，与设置页同源）。
 * 若走 configGet 会恒读回 null → isOwner 恒 false → router 把登录者本人的消息当
 * 「非 owner」静默丢弃（微信接入后收不到回复的根因）。
 */
const OWNER_FROM_IM_CONFIG: Record<string, (cfg: ImConfig) => string | null | undefined> = {
  qq: (cfg) => cfg.qq.ownerOpenId,
  wechat: (cfg) => cfg.wechat.ownerIlinkUserId,
}

export const OwnerBinding = {
  async isOwner(channel: IMChannelId, externalUserId: string): Promise<boolean> {
    const bound = await this.getBoundOwner(channel)
    return bound === externalUserId
  },

  async getBoundOwner(channel: IMChannelId): Promise<string | null> {
    const readFromConfig = OWNER_FROM_IM_CONFIG[channel]
    if (readFromConfig) {
      const cfg = await useRustConfig().getImConfig()
      return readFromConfig(cfg) ?? null
    }
    return useRustConfig().get<string>(ownerKey(channel))
  },

  async bind(channel: IMChannelId, externalUserId: string): Promise<void> {
    await useRustConfig().set(ownerKey(channel), externalUserId)
  },

  async unbind(channel: IMChannelId): Promise<void> {
    await useRustConfig().set(ownerKey(channel), null)
  },
}
