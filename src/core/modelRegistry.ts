// src/core/modelRegistry.ts
// L3-3 内置默认 Live2D 模型 seed —— 空库时从随包 resources 注入内置条目（幂等）。
// 与用户上传条目同构（path 为 convertFileSrc 的 asset:// URL），供 hub/deskpet/settings
// 三窗口共用（loadRegistry / loadModels 同型入口收敛，避免各自实现双份 seed）。
import { convertFileSrc, invoke } from '@tauri-apps/api/core'
import type { ModelEntry } from '@/types/config'
import { useRustConfig } from '@/composables/useRustConfig'
import { isConfigDegradedError } from '@/api/rpc'

/** 内置默认模型的稳定 id（origin='builtin'，不可删、可恢复）。 */
export const BUILTIN_MODEL_ID = 'builtin_default'

/**
 * 空库时注入内置默认模型。
 * - config `yeli_models` 非空 → 返回 null（不覆盖用户已有模型，幂等）
 * - `get_builtin_model_path` 返回 null（无内置资产）→ 返回 null，前端走空态引导
 * - 成功 → 写 `yeli_models` + `yeli_active_id`，返回内置条目
 */
export async function ensureBuiltinModel(): Promise<ModelEntry | null> {
  const rc = useRustConfig()
  const existing = (await rc.get<ModelEntry[]>('yeli_models')) ?? []
  if (existing.length > 0) return null

  // ACL 不可用 / 命令失败 / 资源不存在 → 静默返回 null（不打断加载流程）
  const absPath = await invoke<string | null>('get_builtin_model_path').catch(() => null)
  if (!absPath) return null

  const entry: ModelEntry = {
    id: BUILTIN_MODEL_ID,
    name: '默认',
    path: convertFileSrc(absPath),
    origin: 'builtin',
    defScale: 0.1,
    defX: 0,
    defY: 0,
  }
  try {
    await rc.set('yeli_models', [entry])
    await rc.set('yeli_active_id', BUILTIN_MODEL_ID)
  } catch (err) {
    if (!isConfigDegradedError(err)) throw err
    // CONFIG_UNAVAILABLE：降级状态由全局 ConfigDegradedBanner 呈现，此处吞掉（绝不虚报保存成功）
  }
  return entry
}
