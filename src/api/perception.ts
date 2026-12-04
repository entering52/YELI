// L5 前端服务层 — 感知关怀只读视图 API（PR-12）
//
// 职责：封装「Windows 本地上下文感知与关怀系统」的三条**独立 Tauri command**
//   ① anima_deferred_care_list()  → 延迟关怀池（未消费且未过期）
//   ② anima_care_decisions({limit}) → 关怀决策审计（最新在前，后端钳制 1..200）
//   ③ anima_perception_stats({day}) → 某本地日分档统计（day 缺省 = 今天）
//   外加 `env://changed` 订阅辅助（本文件是该项目事件的首个消费方）。
//
// 为什么不用 `invokeRpc`：`invokeRpc`（src/api/rpc.ts）固定走 `rpc_handler` 分发器，
//   而这三条是独立命令。降级约定**照抄** rpc.ts：读类命令传类型安全降级值（`[]` /
//   空统计对象），CONFIG_UNAVAILABLE 时返回降级值而不 reject（否则 onMounted 静默中止、
//   面板白屏）；其余错误（如 PERCEPTION_ERROR）**原样 rethrow**，由面板显示人性化提示——
//   绝不把真实失败伪装成"今天没有数据"。
//
// 规则：R23（`invoke` 只允许出现在 src/api/ 内）、R44（禁 any）、R47（订阅方负责 unlisten）、
//       R59（错误提示人性化）、R73（文件头注释）

import { invoke } from '@tauri-apps/api/core'
import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import { isConfigDegradedError } from '@/api/rpc'
import { EVENT, type EnvSnapshotPayload } from '@/types/events'
// 2026-11-25：四个 IPC 类型改用 ts-rs 生成物（此前是 src/types/perception.ts 手工镜像，原因是 i64 被生成成 bigint；
// Rust 侧已对这些字段加 `#[ts(type = "number")]`）。时间字段 createdAt / expiresAt / consumedAt 一律是
// **epoch 秒**，渲染前 ×1000 再交给 Date（与 EnvSnapshotPayload.sampledAt 同口径）。
import type { CareDecisionItem } from '@bindings/CareDecisionItem'
import type { DeferredCareItem } from '@bindings/DeferredCareItem'
import type { PerceptionStatsDay } from '@bindings/PerceptionStatsDay'

export type { CareDecisionItem, DeferredCareItem, PerceptionStatsDay }
export type { RouteCount } from '@bindings/RouteCount'

/** 决策审计默认条数（与 Rust `DECISIONS_DEFAULT_LIMIT` 一致）；后端钳制到 [1, 200] */
export const CARE_DECISIONS_DEFAULT_LIMIT = 50

/** ConfigManager 降级时的类型安全默认（绝不返回半截对象，避免调用方属性访问崩溃） */
const EMPTY_STATS: PerceptionStatsDay = { day: '', total: 0, byRoute: [] }

/**
 * 独立命令的读类统一入口（降级约定见文件头）。
 * @param cmd      Tauri 命令名
 * @param args     入参对象（与 Rust 形参 camelCase 对齐；无参命令传 undefined）
 * @param fallback CONFIG_UNAVAILABLE 时的降级值
 */
async function invokePerceptionRead<T>(
  cmd: string,
  args: Record<string, unknown> | undefined,
  fallback: T,
): Promise<T> {
  try {
    return await invoke<T>(cmd, args)
  } catch (err) {
    if (isConfigDegradedError(err)) {
      console.error(`[perception] ${cmd} 配置存储不可用 → 返回降级空值`)
      return fallback
    }
    throw err
  }
}

/** 延迟关怀素材池（未消费且未过期，最新在前） */
export function animaDeferredCareList(): Promise<DeferredCareItem[]> {
  return invokePerceptionRead<DeferredCareItem[]>('anima_deferred_care_list', undefined, [])
}

/**
 * 最近 N 条关怀决策审计（最新在前）。
 * @param limit 条数，缺省 50；后端钳制到 [1, 200]（前端不重复钳制，避免两套边界漂移）
 */
export function animaCareDecisions(
  limit: number = CARE_DECISIONS_DEFAULT_LIMIT,
): Promise<CareDecisionItem[]> {
  return invokePerceptionRead<CareDecisionItem[]>('anima_care_decisions', { limit }, [])
}

/**
 * 某本地日的分档统计。
 * @param day "YYYY-MM-DD"；缺省（不传）= 今天。格式非法后端**报错**（不会静默当今天），
 *            因此这里不做本地兜底转换——非法入参属于调用方 bug，应显式暴露。
 */
export function animaPerceptionStats(day?: string): Promise<PerceptionStatsDay> {
  return invokePerceptionRead<PerceptionStatsDay>(
    'anima_perception_stats',
    { day: day ?? null },
    EMPTY_STATS,
  )
}

/**
 * 订阅环境快照变化（30s tick + diff 后广播）。
 * ⚠️ 调用方必须在组件/窗口卸载时 `unlisten()`（R47）——直接用返回的函数即可。
 */
export function onEnvChanged(
  handler: (payload: EnvSnapshotPayload) => void,
): Promise<UnlistenFn> {
  return listen<EnvSnapshotPayload>(EVENT.ENV_CHANGED, (e) => handler(e.payload))
}
