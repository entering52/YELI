// src/api/a2a.ts — A2A 服务直连 command 封装（设置页 A2aSettings 消费）
// 职责：a2a_get_config / a2a_set_enabled / a2a_set_port / a2a_set_token /
//       a2a_set_bind / a2a_set_max_calls 六个 Tauri command 的类型化薄包装。
// 直连 command（非 rpc_handler 通道）：启动失败时后端返回 Err 字符串，由调用方呈现，不降级吞错。
// ★ 令牌不经 config action=get：它存 keyring，只能整体覆写、无法读回（故无 get_token）。

import { invoke } from '@tauri-apps/api/core'
import type { A2aConfig } from '@bindings/A2aConfig'

/** 读取 A2A 配置 + 运行状态快照 */
export function a2aGetConfig(): Promise<A2aConfig> {
  return invoke<A2aConfig>('a2a_get_config')
}

/**
 * 开关 A2A 服务（写配置 → 启动/停止）。
 * 启动失败（未设令牌 / 端口占用）后端回滚 enabled=false 并抛 Err，调用方需回滚 UI 开关。
 */
export function a2aSetEnabled(enabled: boolean): Promise<A2aConfig> {
  return invoke<A2aConfig>('a2a_set_enabled', { enabled })
}

/**
 * 修改监听端口；运行中则在新端口重启（失败回滚旧端口配置并抛 Err）。
 */
export function a2aSetPort(port: number): Promise<A2aConfig> {
  return invoke<A2aConfig>('a2a_set_port', { port })
}

/**
 * 设置访问令牌（存 keyring/DPAPI）。传空串 = 清除令牌。
 * 运行中改令牌会就地重启服务以使新令牌生效。
 */
export function a2aSetToken(token: string): Promise<A2aConfig> {
  return invoke<A2aConfig>('a2a_set_token', { token })
}

/** 设置监听模式：'lan' = 所有网卡（远端设备可达）；'loopback' = 仅本机 */
export function a2aSetBind(bind: 'lan' | 'loopback'): Promise<A2aConfig> {
  return invoke<A2aConfig>('a2a_set_bind', { bind })
}

/**
 * 设置每日调用次数上限（0 = 紧急刹车，拒绝所有远端调用）。
 * ★ 传普通 number 而非 BigInt：`A2aConfig.maxCallsPerDay` 因为是 i64 被 ts-rs
 *   映射成 bigint，但**入参**方向走 JSON.stringify，BigInt 会直接抛错。
 */
export function a2aSetMaxCalls(maxCallsPerDay: number): Promise<A2aConfig> {
  return invoke<A2aConfig>('a2a_set_max_calls', { maxCallsPerDay })
}

