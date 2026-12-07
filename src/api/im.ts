// L5 前端服务层 — IM 通信线 API（1d IM 迁移）
// 规则: R5.1.1（invoke 仅在 api 层）
import { invokeRpc } from '@/api/rpc'
import type { IMChannelId } from '@/types/im'

// ── IM 渠道控制面（阶段四 Commit 3）：强类型 RPC，取代设置页经 im://* 事件向前端 IMLifecycle 发命令。 ──
// 执行体在 Rust ImManager；结果仍经 im://status-changed / im://login* / im://pairing* 事件回传（线格式不变）。
// ACL：仅 settings 窗口（acl.rs）。写类调用不提供降级值 → 出错一律 rethrow。

/** 配对码确认结果（同时经 im://pairing-result 广播） */
export interface PairingConfirmResult {
  ok: boolean
  externalUserId?: string
  error?: string
}

export function imStart(channel: IMChannelId): Promise<void> {
  return invokeRpc<void>({ type: 'imStart', channel })
}
export function imStop(channel: IMChannelId): Promise<void> {
  return invokeRpc<void>({ type: 'imStop', channel })
}
export function imRestart(channel: IMChannelId): Promise<void> {
  return invokeRpc<void>({ type: 'imRestart', channel })
}
/** 请求广播某渠道当前状态（结果走 im://status-changed） */
export function imRequestStatus(channel: IMChannelId): Promise<void> {
  return invokeRpc<void>({ type: 'imRequestStatus', channel })
}
/** 发起交互式登录（扫码）：后台执行，提示走 im://login-prompt，失败走 im://login-fail */
export function imLogin(channel: IMChannelId): Promise<void> {
  return invokeRpc<void>({ type: 'imLogin', channel })
}
/** 轮询登录状态：后台执行，结果走 im://login-result */
export function imLoginPoll(channel: IMChannelId): Promise<void> {
  return invokeRpc<void>({ type: 'imLoginPoll', channel })
}
/** 提交登录补充输入（如微信配对验证码） */
export function imLoginInput(channel: IMChannelId, input: string): Promise<void> {
  return invokeRpc<void>({ type: 'imLoginInput', channel, input })
}
export function imLoginCancel(channel: IMChannelId): Promise<void> {
  return invokeRpc<void>({ type: 'imLoginCancel', channel })
}
/** 提交主人配对码：码对上才把发起挑战的 IM 身份绑定为 owner（显式放行只能发生在本机） */
export function imPairingConfirm(channel: IMChannelId, code: string): Promise<PairingConfirmResult> {
  return invokeRpc<PairingConfirmResult>({ type: 'imPairingConfirm', channel, code })
}
