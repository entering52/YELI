/** im-owner：单用户口径下 owner 跨通道统一会话（2026-11-02 收敛）；
 * im-qq/im-wechat 为旧口径历史会话，保留用于存量数据显示。 */
export type SessionType = 'local' | 'im-owner' | 'im-qq' | 'im-wechat'
export type IMChannelStatus = 'disconnected' | 'connecting' | 'connected' | 'error'

export interface SessionMeta {
  id: string
  title: string
  updatedAt: number
  type: SessionType
  /** IM 渠道标识（开放字符串，与 `types/im` 的 IMChannelId 对齐） */
  channel?: string
  externalUserId?: string
  externalConversationId?: string
  /**
   * 分叉来源会话 id（纯前端血缘展示用；运行时线程血缘另存于 StoredThread.forkedFrom）。
   * 源会话被删除后此字段成为悬空引用——展示端须容忍查不到源会话。
   */
  forkedFrom?: string
  /** 分叉边界回合 id（P0 整段分叉 = undefined；消息级分叉待 turn_id 落库后填充） */
  forkedAtTurnId?: string
}

export interface IMIncomingMessageEvent {
  sessionId: string
  channel: string
  title: string
  updatedAt: number
}

export interface IMStatusChangedEvent {
  channel: string
  status: IMChannelStatus
}

export interface SessionChangedEvent {
  sessionId: string
}
