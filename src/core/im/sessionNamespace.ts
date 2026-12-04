import type { IMChannelId } from './types'

/**
 * 单用户口径（2026-11-02 收敛）：owner 消息跨通道统一映射到固定会话 `im-owner`。
 * 本应用只有一位主人——QQ/微信只是传输方式，换通道不换人：会话、上下文、
 * 历史跨通道共享（产品前提，见 wiki/13-安全模型.md IM 行）。
 * router 在 owner 绑定校验通过后使用本常量，不再按通道/会话分账。
 */
export const OWNER_SESSION_ID = 'im-owner'

/**
 * 按「通道 + 会话」分账的命名（旧口径，2026-11-02 起不再被 router 使用）。
 * 保留原因：当前非 owner 消息一律静默丢弃，但若未来开放多用户/多人会话，
 * 非 owner 身份必须用本函数按通道+身份分账——绝不允许映射进 im-owner，
 * 否则会把不同的人混进同一会话（隐私事故，见 wiki/13-安全模型.md §8）。
 */
export function sessionNamespace(channel: IMChannelId, conversationId: string): string {
  return `im-${channel}-${conversationId}`
}
