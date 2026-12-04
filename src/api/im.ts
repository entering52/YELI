// L5 前端服务层 — IM 通信线 API（1d IM 迁移）
// 规则: R5.1.1（invoke 仅在 api 层）
import { invoke } from '@tauri-apps/api/core'

/**
 * 投递 IM 用户消息进 SessionLoop 队列（独立 command，不走 rpc_handler）。
 * 2026-08-14 收口：IM 消息全量经 SessionLoop 串行驱动（唯一路径），
 * 回复经 turn://completed 事件回传（见 src/core/im/router.ts handleChatViaSessionLoop）。
 * ACL：hub + chat-room（IM 生命周期在 hub，chat-room IM 面板可能直接回复）。
 * delegated 参数已于 2026-11-02 从 wire 移除：单用户口径下非 owner 消息在
 * router 即被丢弃，不存在「非机主委托」形态。
 */
export function pushImMessage(sessionId: string, userId: string, content: string): Promise<void> {
  return invoke<void>('push_im_message', { sessionId, userId, content })
}

/**
 * im_send 工具回执（2026-08-22）：hub IMLifecycle 调 adapter.send() 完成后调用，
 * 按 requestId 唤醒 Rust 侧 ImSendWaiters。ACL：仅 hub。
 */
export function imSendResult(requestId: string, ok: boolean, error?: string): Promise<void> {
  return invoke<void>('im_send_result', { requestId, ok, error: error ?? null })
}
