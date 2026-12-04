// src/composables/useEmotionExpression.ts
// 情绪 → 表情/动作 的**唯一入口**（2026-09-20 收口五个遗留中的 #2/#3/#4）
//
// 收口前的问题：
//   ① HubView 内联 40 行处理 EMOTION_TRIGGER（emotionMotions 动作 + emotionExpressions
//      旧单表情），DeskPetView 完全没接 EMOTION_TRIGGER——两个窗口行为不一致；
//   ② 同一情绪同时打两处（HubView 内联 + useTTS 的 applyEmotionPreset），且 preset 通道
//      只有 useTTS/DeskPetView 走，HubView 永远走旧路径；
//   ③ 三套情绪词表不一致（LLM / SenseVoice / 旧设置页），缺键即静默失效。
//
// 收口后：
//   - 表情：preset 通道优先，无预设目录时回退旧 emotionExpressions 单表情（保留既有用户配置）；
//   - 动作：emotionMotions 随机挑一条播（NORMAL 优先级，可被用户点选 FORCE 打断）；
//   - 词表：一律先经 normalizeEmotion 归一化到 canonical（无情绪 → null → 回落默认表情）；
//   - 触发：**只认全局 EVENT.EMOTION_TRIGGER**。LLM 标签由 Rust 全局 emit；STT 情绪由前端
//     经 `broadcastEmotion` RPC 转成同一条全局事件 → 所有窗口一致（修 realm 隔离）。
//     幂等：preset 通道内部对同一 presetId 早退，重复触发无副作用。
import { listen } from '@tauri-apps/api/event'
import { getActiveManager } from '@/live2d/bridge'
import { normalizeEmotion, type CanonicalEmotion } from '@/live2d/emotion'
import { EVENT } from '@/types/events'
import { useRustConfig } from '@/composables/useRustConfig'
import { useConsole } from '@/composables/useConsole'
import type { ModelSetting } from '@/types/config'
import type { Live2DManager } from '@/core/Live2DManager'
import { listenBodyAct } from '@/composables/useBodyAct'
import { startPostureFeed } from '@/live2d/posture-feed'

/** EMOTION_TRIGGER 节流窗口（ms）：同一情绪 2s 内只落地一次 */
export const EMOTION_TRIGGER_THROTTLE_MS = 2000

/** 表情来源（诊断用）：preset = 双通道预设；legacy = 旧 emotionExpressions；none = 无可用绑定 */
export type EmotionExpressionSource = 'preset' | 'legacy' | 'none'

export interface EmotionApplyResult {
  /** 原始情绪串（可能来自 LLM 标签 / SenseVoice / 用户配置） */
  raw: string
  /** 归一化结果；null = 无情绪（已回落到默认表情） */
  canonical: CanonicalEmotion | null
  /** 表情实际走通的通道 */
  expression: EmotionExpressionSource
  /** 是否播放了情绪动作 */
  motion: boolean
  /** 未生效原因（仅在 expression === 'none' / motion === false 时有值） */
  reason?: string
}

/** 读激活模型 id（与 useLive2D 同源配置键；此处在 composable 内自读，避免依赖 per-call 状态） */
async function readActiveModelId(): Promise<string> {
  try {
    return (await useRustConfig().get<string>('yeli_active_id')) ?? ''
  } catch {
    return ''
  }
}

async function readModelSetting(modelId: string): Promise<ModelSetting> {
  if (!modelId) return {}
  try {
    return (await useRustConfig().get<ModelSetting>(`yeli_model_setting_${modelId}`)) ?? {}
  } catch {
    return {}
  }
}

/**
 * 应用表情（preset 优先，legacy 回退）。返回实际通道。
 * 无情绪（canonical === null）→ 回落默认表情（resetExpressionPreset + resetExpression）。
 */
async function applyExpression(
  manager: Live2DManager,
  canonical: CanonicalEmotion | null,
  setting: ModelSetting,
): Promise<{ source: EmotionExpressionSource; reason?: string }> {
  if (canonical === null) {
    manager.resetExpressionPreset()
    manager.resetExpression()
    return { source: 'none', reason: '无情绪（已回落默认表情）' }
  }
  if (manager.hasExpressionPresets()) {
    const ok = await manager.setExpressionPreset(canonical)
    // setExpressionPreset 内部已按 presetId 去重打日志（含可用键列表/通道不可用原因），
    // 此处回传结果。**关键**：失败时不再假装成功 —— 2026-09-21 前这里返回
    // { source:'none' } 但调用方仍因 hasExpressionPresets=true 而不回退 legacy。
    if (ok) return { source: 'preset' }
    // 预设通道存在但本次未落地 → 尝试 legacy 兜底（此前直接放弃，表情完全不动）
    const fallback = setting.emotionExpressions?.[canonical]
    if (fallback) {
      const legacyOk = await manager.setExpression(fallback)
      if (legacyOk) return { source: 'legacy' }
    }
    return {
      source: 'none',
      reason: `预设 "${canonical}" 未生效（见 Live2D 日志：多为模型未声明 Expressions，face 通道不可用）`,
    }
  }
  // 无预设目录 → 回退旧单表情绑定（保留既有用户配置可用）
  const legacyName = setting.emotionExpressions?.[canonical]
  if (!legacyName) {
    return { source: 'none', reason: `无预设目录且未绑定情绪表情（${canonical}）` }
  }
  const ok = await manager.setExpression(legacyName)
  return ok
    ? { source: 'legacy' }
    : {
        source: 'none',
        reason: `旧表情绑定 "${legacyName}" 未生效（旧单表情通道仅在增强调度开启时可用；建议改用 expressions.json 预设通道）`,
      }
}

/**
 * 播放情绪绑定动作（emotionMotions 随机一条）。
 * 模型动作列表可能尚未就绪（换装/首帧），按 HubView 既有节奏重试 ≤10×50ms。
 */
async function applyMotion(
  manager: Live2DManager,
  canonical: CanonicalEmotion | null,
  setting: ModelSetting,
): Promise<{ played: boolean; reason?: string }> {
  if (canonical === null) return { played: false, reason: '无情绪' }
  const bound = setting.emotionMotions?.[canonical] ?? []
  if (bound.length === 0) return { played: false, reason: `情绪 [${canonical}] 未关联任何动作` }

  let motions = manager.getMotionList() ?? {}
  for (let retry = 0; Object.keys(motions).length === 0 && retry < 10; retry++) {
    await new Promise((resolve) => setTimeout(resolve, 50))
    motions = manager.getMotionList() ?? {}
  }

  const name = bound[Math.floor(Math.random() * bound.length)]
  let group = ''
  let index = -1
  for (const [groupName, list] of Object.entries(motions)) {
    const found = (list as string[]).indexOf(name)
    if (found !== -1) { group = groupName; index = found; break }
  }
  if (index === -1) return { played: false, reason: `找不到动作索引: [${name}]` }

  // 增强调度：情绪动作走 NORMAL 优先级（2）——可被用户点选（FORCE=3）打断；
  // 关闭增强时 playMotion 内部退化为直接播放（历史行为）
  const played = await manager.playMotion(group, index, 2)
  return played ? { played: true } : { played: false, reason: `动作 [${name}] 被更高优先级动作压制` }
}

/**
 * 情绪 → 模型（表情 + 动作）统一落地。
 * `playMotions=false` 用于「只补表情」的调用方（如 TTS 起播复核），避免与 EMOTION_TRIGGER 双播动作。
 */
export async function applyEmotionToModel(
  rawEmotion: string,
  options: { playMotions?: boolean } = {},
): Promise<EmotionApplyResult> {
  const { playMotions = true } = options
  const canonical = normalizeEmotion(rawEmotion)
  const manager = getActiveManager()
  if (!manager) {
    return { raw: rawEmotion, canonical, expression: 'none', motion: false, reason: 'Live2D 引擎未就绪' }
  }
  const setting = await readModelSetting(await readActiveModelId())
  // 顺序：先动作，后表情。理由（2026-09-20）：当 preserveExpressionOnMotion=false
  //（增强调度关闭**且**无预设目录）时，启动优先级 > IDLE 的动作会调
  // expressionManager.resetExpression() 把脸部表情当场抹掉；表情放在动作之后落地，
  // 保证「情绪表情」是最后一次写入（帧内 pixi 亦按 motion → expression 顺序更新参数）。
  let motion = false
  let motionReason: string | undefined
  if (playMotions) {
    const res = await applyMotion(manager, canonical, setting)
    motion = res.played
    motionReason = res.reason
  }
  const expr = await applyExpression(manager, canonical, setting)
  // 两个子步骤的失败原因都保留（此前只回传其一，动作失败会被表情成功掩盖）
  const reason = canonical === null
    ? undefined // 无情绪是正常回落，不算失败（避免日志噪音）
    : [expr.reason, motionReason].filter(Boolean).join('；') || undefined
  return {
    raw: rawEmotion,
    canonical,
    expression: expr.source,
    motion,
    reason,
  }
}
export interface UseEmotionExpressionOptions {
  /** 是否同时播情绪动作（默认 true） */
  playMotions?: boolean
  /** 节流窗口覆盖（测试注入；默认 EMOTION_TRIGGER_THROTTLE_MS） */
  throttleMs?: number
  /** 节流时钟（测试注入；默认 Date.now） */
  now?: () => number
}

/**
 * 注册全局 EMOTION_TRIGGER 监听：两个窗口（hub / deskpet）行为完全一致。
 * 返回 { dispose }；组件卸载时必须调用（R47：监听器不得悬挂）。
 */
export function useEmotionExpression(options: UseEmotionExpressionOptions = {}) {
  const { playMotions = true, throttleMs = EMOTION_TRIGGER_THROTTLE_MS, now = Date.now } = options
  const { addLog } = useConsole()
  let lastAt = 0
  let unlisten: (() => void) | null = null
  let unlistenBody: (() => void) | null = null
  let unlistenPosture: (() => void) | null = null
  let disposed = false

  const handle = async (emotion: string): Promise<EmotionApplyResult> => {
    const at = now()
    // 节流只作用于**动作**（可见的一次性事件：防 LLM 重复标签、多源同情绪重复触发）；
    // 表情是幂等的状态覆盖，必须每次落地——否则被节流丢弃的那次会让表情与动作脱节。
    const throttled = at - lastAt < throttleMs
    if (!throttled) lastAt = at
    return applyEmotionToModel(emotion, { playMotions: playMotions && !throttled })
  }

  const init = async (): Promise<void> => {
    if (disposed) return
    const fn = await listen<string>(EVENT.EMOTION_TRIGGER, (event) => {
      const emotion = event.payload
      handle(emotion)
        .then((res) => {
          if (res.canonical === null) return // 无情绪是正常回落，不打日志
          if (res.expression !== 'none') {
            addLog('success', 'EmotionLink', `🎭 情绪 [${emotion}] → 表情(${res.expression})${res.motion ? ' + 动作' : ''}`)
          } else {
            addLog('warning', 'EmotionLink', `⚠️ 情绪 [${emotion}] 表情未生效：${res.reason ?? '未知原因'}`)
          }
        })
        .catch((err: unknown) => addLog('error', 'MotionLink', `❌ 情绪 [${emotion}] 处理异常: ${String(err)}`))
    })
    if (disposed) { fn(); return }
    unlisten = fn
    // LLM 身体表达工具（live2d_act / speak）：同窗口同生命周期挂载
    const fnBody = await listenBodyAct()
    if (disposed) { fnBody(); return }
    unlistenBody = fnBody
    // 姿态/状态层事件源（心境微表情 + busy/sleepy 信号）：同窗口同生命周期
    const fnPosture = await startPostureFeed()
    if (disposed) { fnPosture(); return }
    unlistenPosture = fnPosture
  }

  const dispose = (): void => {
    disposed = true
    unlisten?.()
    unlisten = null
    unlistenBody?.()
    unlistenBody = null
    unlistenPosture?.()
    unlistenPosture = null
  }

  return { init, dispose, handle }
}
