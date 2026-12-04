// src/composables/useBodyAct.ts
// LLM 身体表达工具（live2d_act / speak）的前端落地端：订阅全局 `agent://body-act`。
// Rust 侧载荷：yeli-core ai_chat/tools/live2d_act.rs::BodyActPayload（camelCase，None 字段不下发）。
//   - motion / expression / emotion：所有窗口（hub / deskpet）一致落地，复用既有入口
//     （playMotion / setExpressionPreset|setExpression / applyEmotionToModel），不新造通道。
//   - speak：**只在 hub 窗口**朗读——两个窗口各有一份 useTTS 队列，同时响应会双重出声。
//   - 动作名解析：先按原名匹配 getMotionList()，再按用户重命名（MotionAliasStore 的显示名）反查。
import { listen } from '@tauri-apps/api/event'
import { getCurrentWindow } from '@tauri-apps/api/window'
import { getActiveManager } from '@/live2d/bridge'
import { EVENT } from '@/types/events'
import { WINDOW_LABELS } from '@/core/windowLabels'
import { applyEmotionToModel } from '@/composables/useEmotionExpression'
import { getPoseLayer } from '@/live2d/pose-layer'
import type { Live2DManager } from '@/core/Live2DManager'

/** 镜像 Rust BodyActPayload */
export interface BodyActPayload {
  kind: 'motion' | 'expression' | 'emotion' | 'speak' | 'parameter'
  group?: string
  index?: number
  name?: string
  emotion?: string
  text?: string
  /** parameter：Live2D 参数 ID（如 ParamAngleX）；value ∈ [-1,1] 归一化；durationMs ≤ 10000 */
  id?: string
  value?: number
  durationMs?: number
}

type MotionList = Record<string, string[]>

/** 纯函数：(group,index,name) → 具体 (group,index)；找不到返回 null */
export function resolveMotion(
  list: MotionList,
  req: { group?: string; index?: number; name?: string },
  aliases: Record<string, string> = {},
): { group: string; index: number } | null {
  if (req.group) {
    const g = list[req.group]
    if (!g) return null
    const index = req.index ?? 0
    return index >= 0 && index < g.length ? { group: req.group, index } : null
  }
  const name = req.name
  if (!name) return null
  const find = (n: string) => {
    for (const [group, names] of Object.entries(list)) {
      const index = names.indexOf(n)
      if (index !== -1) return { group, index }
    }
    return null
  }
  const direct = find(name)
  if (direct) return direct
  const original = Object.entries(aliases).find(([, alias]) => alias === name)?.[0]
  return original ? find(original) : null
}

export interface BodyActDeps {
  speak?: (text: string, emotion: string) => Promise<void>
  loadAliases?: () => Promise<Record<string, string>>
  getManager?: () => Live2DManager | null
  currentLabel?: () => string
}

// 动态导入：useTTS 反向依赖 useEmotionExpression（本模块由其 init 挂载），静态导入会成环
const defaultSpeak = async (text: string, emotion: string): Promise<void> => {
  const { useTTS } = await import('@/composables/useTTS')
  await useTTS().speakSentence(text, emotion)
}

const defaultLoadAliases = async (): Promise<Record<string, string>> => {
  const [{ useRustConfig }, { getModelById }, { MotionAliasStore }] = await Promise.all([
    import('@/composables/useRustConfig'),
    import('@/composables/useLive2D'),
    import('@/core/MotionAliasStore'),
  ])
  const activeId = (await useRustConfig().get<string>('yeli_active_id')) ?? ''
  const model = await getModelById(activeId)
  return new MotionAliasStore(model?.path ?? 'default_model').getAliases()
}

/** 单条 body-act 的落地（导出供测试）。返回 false = 本窗口未处理（无模型/被忽略） */
export async function handleBodyAct(p: BodyActPayload, deps: BodyActDeps = {}): Promise<boolean> {
  const manager = (deps.getManager ?? getActiveManager)()
  switch (p.kind) {
    case 'motion': {
      if (!manager) return false
      let aliases: Record<string, string> = {}
      if (!p.group) aliases = await (deps.loadAliases ?? defaultLoadAliases)().catch(() => ({}))
      const hit = resolveMotion(manager.getMotionList() ?? {}, p, aliases)
      if (!hit) return false
      return manager.playMotion(hit.group, hit.index, 2) // NORMAL：可被用户点选（FORCE）打断，与情绪动作同级
    }
    case 'expression': {
      if (!manager || !p.name) return false
      // 先试预设 id（canonical 情绪名），再试模型自带表情名
      if (manager.hasExpressionPresets() && (await manager.setExpressionPreset(p.name))) return true
      return manager.setExpression(p.name)
    }
    case 'emotion': {
      if (!p.emotion) return false
      const r = await applyEmotionToModel(p.emotion)
      return r.expression !== 'none' || r.motion
    }
    case 'parameter': {
      // 参数直驱：判据（禁写/缺参/曲线占用/Cubism2）与钳制、自动释放全在 PoseLayer；被拒只记日志
      const layer = getPoseLayer(manager?.getModel())
      if (!layer) return false
      const r = layer.drive({ id: p.id, value: p.value, durationMs: p.durationMs })
      if (!r.ok) console.info(`[BodyAct] 参数直驱被拒绝（${r.code}）：${r.reason}`)
      return r.ok
    }
    case 'speak': {
      const label = (deps.currentLabel ?? (() => getCurrentWindow().label))()
      if (label !== WINDOW_LABELS.hub || !p.text) return false
      const speak = deps.speak ?? defaultSpeak
      await speak(p.text, p.emotion ?? 'normal')
      return true
    }
    default:
      return false
  }
}

/** 注册监听；返回 dispose（R47：监听器不得悬挂） */
export async function listenBodyAct(deps: BodyActDeps = {}): Promise<() => void> {
  return listen<BodyActPayload>(EVENT.BODY_ACT, (e) => {
    void handleBodyAct(e.payload, deps).catch((err) => console.warn('[BodyAct] 处理失败', err))
  })
}
