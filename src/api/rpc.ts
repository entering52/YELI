// src/api/rpc.ts — rpc_handler invoke 全局 wrapper（第 4 轮 ConfigManager 可选化后的降级统一呈现）
// 职责：拦截 code==='CONFIG_UNAVAILABLE' 的 rpc_handler 错误 → 一次性降级标记 + 类型安全降级值；
//       其余错误原样 rethrow。规则：错误不静默吞（降级仍输出 console.error + UI banner）；
//       写类调用不提供降级值 → rethrow，绝不虚报"保存成功"。
// 多窗口注意：Tauri 每窗口独立 JS 上下文，模块级 configDegraded / configWriteFailed 为 per-window 状态。

import { invoke } from '@tauri-apps/api/core'
import { ref } from 'vue'

/** 与 src-tauri/src/rpc.rs config_unavailable() 的 ErrorPayload.message 保持一致的降级文案 */
export const CONFIG_UNAVAILABLE_MSG =
  '配置存储不可用（ConfigManager 初始化失败），请检查 yeli_rust.json 或重启应用'

/** 仅"配置存储不可用"降级态的专用错误码（Rust rpc.rs::config_unavailable）。
 *  通用 CONFIG_ERROR（AppError::Config：路径/文件名门禁、参数非法、config.rs 写失败）
 *  语义是**普通失败**——不得据此降级，否则删除背景文件被门禁拒绝会误报成
 *  "ConfigManager 初始化失败"并吞掉真实原因（2026-09-11 拆分，勿再合并）。 */
const DEGRADED_CODE = 'CONFIG_UNAVAILABLE'

/**
 * ConfigManager 降级全局标记（每窗口独立模块态）。首个 CONFIG_UNAVAILABLE 触发后置 true，
 * 由 ConfigDegradedBanner 呈现一次性 banner（Hub / Settings 窗口挂载）。
 */
export const configDegraded = ref(false)

/** 写类最近一次保存是否失败（每窗口独立模块态）。仅写类调用（不传 degraded）会置位/清除：
 *  写类 CONFIG_UNAVAILABLE → true；写类成功 → false；读类调用完全不触碰该标记。
 *  由 ConfigDegradedBanner 在降级 banner 上追加副行"最近一次保存未生效"。 */
export const configWriteFailed = ref(false)

interface RpcErrorPayload {
  code?: string
  message?: string
  retryable?: boolean
}

/** 判定错误是否为 ConfigManager 降级（兼容 ErrorPayload 对象 / 字符串两种形态）。
 *  code 优先；message 兜底（旧路径/序列化丢失 code 时按降级文案识别）。 */
export function isConfigDegradedError(err: unknown): boolean {
  if (typeof err === 'string') {
    return err.includes(DEGRADED_CODE) || err.includes('配置存储不可用')
  }
  if (err && typeof err === 'object') {
    const e = err as RpcErrorPayload
    return (
      e.code === DEGRADED_CODE ||
      (typeof e.message === 'string' && e.message.includes('配置存储不可用'))
    )
  }
  return false
}

function markConfigDegraded(): void {
  if (configDegraded.value) return
  configDegraded.value = true
  console.error(`[rpc] ${CONFIG_UNAVAILABLE_MSG} → 已切换为降级默认值`)
}

/**
 * rpc_handler 统一入口。
 * - 成功：透传 invoke 结果；写类调用（degraded 缺省）同时清除 configWriteFailed。
 * - CONFIG_UNAVAILABLE 且提供了 degraded：标记降级 + 返回类型安全降级值（读类，避免 onMounted 静默中止）；
 *   不触碰 configWriteFailed。
 * - CONFIG_UNAVAILABLE 且未提供 degraded：标记降级 + 置位 configWriteFailed + rethrow（写类，绝不虚报保存成功）。
 * - 其余错误（含通用 CONFIG_ERROR：门禁拒绝/参数非法/配置写失败）：原样 rethrow，不降级、不点横幅。
 */
export async function invokeRpc<T>(cmd: Record<string, unknown>, degraded?: T): Promise<T> {
  try {
    const result = await invoke<T>('rpc_handler', { cmd })
    // 写类调用（未提供 degraded）成功 → 清除"最近一次保存未生效"；读类不触碰该标记
    if (degraded === undefined) configWriteFailed.value = false
    return result
  } catch (err) {
    if (isConfigDegradedError(err)) {
      markConfigDegraded()
      // 写类调用失败 → 置位"最近一次保存未生效"后 rethrow；读类不触碰该标记
      if (degraded === undefined) configWriteFailed.value = true
      if (degraded !== undefined) return degraded
    }
    throw err
  }
}
