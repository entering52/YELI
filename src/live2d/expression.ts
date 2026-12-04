// src/live2d/expression.ts
// 双通道表情系统（docs/Live2D驱动接入设计.md 方案2，AAAAGENT 方案、无指纹校验）
// - 预设目录 JSON（与模型资源同目录）：presetId → { face, gesture } 两个 exp3 文件
// - face 通道复用 pixi 内部 expressionManager（模型自带表情队列，动作/回落逻辑不变）
// - gesture 通道为独立的 Cubism4ExpressionManager，挂在 internalModel 的
//   beforeModelUpdate 事件上（物理之后、model.update() 之前 = "身体"帧序位）更新身体参数
// - 切换 0.12s 淡入淡出；ParamMouthOpenY 永不参与表情混合（B2：口型只跟播放时钟）
import { Cubism4ExpressionManager } from 'pixi-live2d-display/cubism4'
import type { Live2DModel, Cubism4ModelSettings } from 'pixi-live2d-display/cubism4'
import { normalizeEmotion } from './emotion'
import { queuedMotions, registerExpressionSource, unregisterExpressionSource } from './pose-context'
import { assetFileExists } from '@/core/live2dPreflight'

/** 表情切换淡入淡出（秒）——0.12s 指数感平滑（AAAAGENT 参数） */
export const EXPRESSION_FADE_S = 0.12

/** 口型参数：表情混合永不分流它（口型由 LipsyncController 播放时钟独占） */
const MOUTH_EXCLUDED_PARAMS = new Set(['ParamMouthOpenY'])

// ── 预设目录 ──

export interface ExpressionPresetDef {
  face?: string
  gesture?: string
}

export interface ParsedPresetDirectory {
  /** 模型名软校验（无 SHA-256）：与 settings.name 不一致仅告警，不阻断 */
  modelName?: string
  presets: Record<string, ExpressionPresetDef>
}

/**
 * 解析并校验预设目录 JSON。
 * 校验规则（测试规范）：presets 必须为对象；每个预设至少一个通道（缺文件报错）；
 * 通道值必须是非空字符串（通道校验）。model 字段可省略。
 */
export function parsePresetDirectory(json: unknown): ParsedPresetDirectory {
  if (typeof json !== 'object' || json === null) {
    throw new Error('表情预设目录必须是 JSON 对象')
  }
  const raw = json as { model?: unknown; presets?: unknown }
  if (typeof raw.presets !== 'object' || raw.presets === null || Array.isArray(raw.presets)) {
    throw new Error('表情预设目录缺少 presets 对象')
  }
  const presets: Record<string, ExpressionPresetDef> = {}
  for (const [presetId, def] of Object.entries(raw.presets as Record<string, unknown>)) {
    if (typeof def !== 'object' || def === null) {
      throw new Error(`预设 "${presetId}" 必须是对象`)
    }
    const { face, gesture } = def as { face?: unknown; gesture?: unknown }
    const faceFile = validateChannel(presetId, 'face', face)
    const gestureFile = validateChannel(presetId, 'gesture', gesture)
    if (!faceFile && !gestureFile) {
      throw new Error(`预设 "${presetId}" 缺少 face/gesture 通道文件`)
    }
    const preset: ExpressionPresetDef = {}
    if (faceFile) preset.face = faceFile
    if (gestureFile) preset.gesture = gestureFile
    presets[presetId] = preset
  }
  const modelName = typeof raw.model === 'string' && raw.model ? raw.model : undefined
  return { modelName, presets }
}

function validateChannel(presetId: string, channel: 'face' | 'gesture', value: unknown): string | undefined {
  if (value === undefined || value === null) return undefined
  if (typeof value !== 'string' || !value.trim()) {
    throw new Error(`预设 "${presetId}" 的 ${channel} 通道必须是非空字符串`)
  }
  return value.trim()
}

/** 模型名软校验：目录声明与实际模型不一致 → 返回告警文案（null = 通过/无法校验） */
export function softCheckModelName(directory: ParsedPresetDirectory, settingsName: string | undefined): string | null {
  if (!directory.modelName || !settingsName) return null
  if (directory.modelName !== settingsName) {
    return `表情预设目录声明模型 "${directory.modelName}"，当前模型为 "${settingsName}"（软校验告警，继续加载）`
  }
  return null
}

// ── exp3 清洗 ──

interface RawExpressionParameter {
  Id?: unknown
  Value?: unknown
  Blend?: unknown
}

/**
 * exp3 JSON 清洗（应用前）：
 * 1. 剔除 ParamMouthOpenY —— 口型永远跟播放时钟，表情不参与（B2）
 * 2. FadeInTime/FadeOutTime 缺省时补 0.12s（切换平滑；文件显式声明则尊重原值）
 * 返回浅拷贝，不改入参。
 */
export function sanitizeExpressionJson(json: unknown): { Parameters: Array<Record<string, unknown>>; FadeInTime: number; FadeOutTime: number } {
  if (typeof json !== 'object' || json === null) {
    throw new Error('表情文件必须是 JSON 对象')
  }
  const raw = json as { Parameters?: unknown; FadeInTime?: unknown; FadeOutTime?: unknown }
  const parameters = Array.isArray(raw.Parameters) ? (raw.Parameters as RawExpressionParameter[]) : []
  const kept = parameters.filter(p => p && typeof p.Id === 'string' && !MOUTH_EXCLUDED_PARAMS.has(p.Id))
  return {
    Parameters: kept as Array<Record<string, unknown>>,
    FadeInTime: typeof raw.FadeInTime === 'number' ? raw.FadeInTime : EXPRESSION_FADE_S,
    FadeOutTime: typeof raw.FadeOutTime === 'number' ? raw.FadeOutTime : EXPRESSION_FADE_S,
  }
}

// ── 目录加载 ──

export type PresetFileLoader = (url: string) => Promise<unknown>

const defaultLoader: PresetFileLoader = async (url) => {
  if (await assetFileExists(url) === false) throw new Error('HTTP 404')
  const resp = await fetch(url)
  if (!resp.ok) throw new Error(`HTTP ${resp.status}`)
  return resp.json()
}

/** 预设目录加载结果（带失败原因 —— 2026-09-20：此前失败原因被吞，界面误判「代码没生效」） */
export interface PresetDirectoryLoadResult {
  directory: ParsedPresetDirectory | null
  /** 失败原因（directory 为 null 时有值）：'missing' 无此文件 / 'invalid' 解析校验失败 */
  failure: 'missing' | 'invalid' | null
  /** 可读原因（含 HTTP 状态码或校验错误文案），供日志使用 */
  reason: string | null
  url: string
}

const isNotFound = (err: unknown): boolean =>
  /HTTP 404|HTTP 405|Failed to fetch|NetworkError|not found/i.test(String(err))

/**
 * 加载预设目录并**保留失败原因**（诊断入口）。
 * 约定路径：与 model3.json 同目录的 expressions.json。任何失败都不阻断模型加载（表情系统停用）。
 */
export async function loadPresetDirectoryDetailed(
  url: string,
  loader: PresetFileLoader = defaultLoader,
): Promise<PresetDirectoryLoadResult> {
  try {
    const json = await loader(url)
    return { directory: parsePresetDirectory(json), failure: null, reason: null, url }
  } catch (err) {
    const reason = err instanceof Error ? err.message : String(err)
    return {
      directory: null,
      failure: isNotFound(err) ? 'missing' : 'invalid',
      reason,
      url,
    }
  }
}

/** 加载预设目录（约定：与 model3.json 同目录的 expressions.json）。不存在/失败 → null（表情系统停用，不阻断模型） */
export async function loadPresetDirectory(url: string, loader: PresetFileLoader = defaultLoader): Promise<ParsedPresetDirectory | null> {
  return (await loadPresetDirectoryDetailed(url, loader)).directory
}

/**
 * 无 expressions.json 时的**自动派生**（2026-09-20，遗留 #1 的实质修复）：
 * 用模型自带 `Expressions` 定义的名字直接匹配 canonical 情绪（含别名，如 脸红→shy、
 * happy→happy），命中即生成 face-only 预设 —— 无需额外美术资源、无需手写目录。
 *
 * 命不中的情绪不生成条目（宁缺毋滥：不猜文件、不做模糊匹配）。
 * 名字通常无情感语义的模型（如 Haru 的 F01..F08）派生结果为空 → 调用方按「通道未就绪」
 * 处理并提示放置 expressions.json。
 *
 * @param definitions 模型 model3.json 的 FileReferences.Expressions（{Name, File}）
 */
export function derivePresetsFromExpressionDefinitions(
  definitions: ReadonlyArray<{ Name?: string; File?: string }> | undefined,
): ParsedPresetDirectory | null {
  if (!Array.isArray(definitions) || definitions.length === 0) return null
  const presets: Record<string, ExpressionPresetDef> = {}
  for (const def of definitions) {
    const file = typeof def?.File === 'string' ? def.File.trim() : ''
    const name = typeof def?.Name === 'string' ? def.Name.trim() : ''
    if (!file || !name) continue
    const canonical = normalizeEmotion(name)
    if (!canonical || presets[canonical]) continue // 未命中 / 同名取先到者
    presets[canonical] = { face: file }
  }
  const keys = Object.keys(presets)
  if (keys.length === 0) return null
  return { presets }
}

// ── 双通道控制器 ──

export type ExpressionChannel = 'face' | 'gesture'

export interface ExpressionEventPayload {
  presetId: string
  channel: ExpressionChannel
  action: 'start' | 'stop' | 'error'
  /** 仅 action='error' 时有值：该通道不可用的具体原因 */
  reason?: string
}

/**
 * 通道可用性（2026-09-21）。
 *
 * **为什么需要它**：模型 `model3.json` 的 `FileReferences` 未必登记 `Expressions`。
 * 高分辨率导出模型（如 llny）磁盘上 `expressions/` 资源齐全，但入口 JSON 只登记
 * `Moc/Textures/Physics/DisplayInfo` → `motionManager.expressionManager === undefined`
 * → face 通道的写入全部落空。此前用 `faceManager?.` 兜底，**静默失败却仍报成功**，
 * 且 `currentPresetId` 照样写入 → 幂等早退把后续同情绪触发永久锁死。
 * 因此可用性必须在构造时探测一次，并作为「通道是否就绪」的唯一判据。
 */
export interface ChannelAvailability {
  /** face 通道：依赖模型内建 expressionManager（FileReferences.Expressions 登记后才存在） */
  face: boolean
  /** gesture 通道：独立 manager，只需 coreModel 可写，恒定可用 */
  gesture: boolean
}

export interface DualExpressionOptions {
  directory: ParsedPresetDirectory
  /** exp3 文件加载器（默认 fetch；测试注入） */
  loader?: PresetFileLoader
  /** 预设事件回调（Live2DManager 桥接到 live2d://expression 广播） */
  onEvent?: (payload: ExpressionEventPayload) => void
  /** 秒时钟（默认 performance.now()/1000；测试注入） */
  now?: () => number
}

/**
 * 双通道表情控制器：face（内部 expressionManager）+ gesture（独立 manager，身体参数）。
 * 两通道各自独立排队淡入淡出，互不覆盖（B1）；均剔除口型参数（B2）。
 */
export class DualExpressionController {
  private model: Live2DModel
  private directory: ParsedPresetDirectory
  private loader: PresetFileLoader
  private onEvent?: (payload: ExpressionEventPayload) => void
  private now: () => number
  /** gesture 通道：独立表情队列（pixi-live2d-display 内嵌 cubism4 framework 实例） */
  private gestureManager: Cubism4ExpressionManager
  /** exp3 motion 缓存（channel:file → motion），重复切换零 IO */
  private motionCache = new Map<string, ReturnType<Cubism4ExpressionManager['createExpression']>>()
  private currentPresetId: string | null = null
  private destroyed = false
  /** 构造时探测一次的通道可用性（判据是"能力是否存在"，不是"目录有没有"） */
  private availability: ChannelAvailability

  constructor(model: Live2DModel, options: DualExpressionOptions) {
    this.model = model
    this.directory = options.directory
    this.loader = options.loader ?? defaultLoader
    this.onEvent = options.onEvent
    this.now = options.now ?? (() => performance.now() / 1000)
    const internal = model.internalModel
    // 可用性探测：face 通道只在模型内建 expressionManager 存在时可用。
    // 这正是 FileReferences.Expressions 是否登记的间接判据 —— 未登记时该 manager 为 undefined。
    this.availability = {
      face: internal?.motionManager?.expressionManager != null,
      gesture: true,
    }
    this.gestureManager = new Cubism4ExpressionManager(internal.settings as Cubism4ModelSettings)
    // gesture 帧序位：物理/姿势之后、model.update() 之前（beforeModelUpdate 事件）
    internal.on('beforeModelUpdate', this.onBeforeModelUpdate)
    // 姿态层避开「当前表情 Blend=Overwrite」的参数：登记 face/gesture 两队列的读取函数（pose-context）
    registerExpressionSource(model, () => [
      ...queuedMotions((internal.motionManager?.expressionManager as { queueManager?: unknown } | undefined)?.queueManager),
      ...queuedMotions(this.gestureManager.queueManager),
    ])
  }

  /** beforeModelUpdate 帧回调：以秒时钟驱动 gesture 队列（与 pixi 表情同一时间基） */
  private onBeforeModelUpdate = (): void => {
    if (this.destroyed) return
    this.gestureManager.update(this.model.internalModel.coreModel, this.now())
  }

  /** 通道可用性（构造时定值；调用方据此决定是否启用预设通道） */
  public getChannelAvailability(): ChannelAvailability {
    return { ...this.availability }
  }

  /** 是否存在**任一**可用通道 —— 双通道皆废时调用方应回退其他表情路径，不得假装就绪 */
  public hasUsableChannel(): boolean {
    return this.availability.face || this.availability.gesture
  }

  /** 可用预设 ID 列表 */
  public getPresetList(): string[] {
    return Object.keys(this.directory.presets)
  }

  /** 预设是否存在（诊断用：区分「目录里没这个键」与「通道加载失败」） */
  public hasPreset(presetId: string): boolean {
    return Object.prototype.hasOwnProperty.call(this.directory.presets, presetId)
  }

  /** 预设的通道文件（诊断用；null = 预设不存在） */
  public getPresetChannels(presetId: string): ExpressionPresetDef | null {
    return this.directory.presets[presetId] ?? null
  }

  public getCurrentPreset(): string | null {
    return this.currentPresetId
  }

  /**
   * 应用预设：两通道分别入队各自的 exp3（缺省通道不动）。
   *
   * 返回 false 的四种情形（**均不得写 currentPresetId**，否则幂等早退会锁死后续尝试）：
   *   ① 已销毁；② 目录里没有该 presetId；③ 两通道皆不可用（模型未声明 Expressions）；
   *   ④ 该预设声明的通道文件全部加载失败。
   *
   * 2026-09-21 修复：此前 face 通道用 `faceManager?.` 兜底 ——
   * 模型 `FileReferences` 未登记 `Expressions` 时静默 no-op，却仍 return true、
   * 仍 emit action:'start'、仍写 currentPresetId，导致「日志报成功 + 画面无变化 +
   * 后续同情绪永久不再尝试」。现在改为显式判空 + 上报 error + 不写状态。
   */
  public async setPreset(presetId: string): Promise<boolean> {
    if (this.destroyed) return false
    const preset = this.directory.presets[presetId]
    if (!preset) return false
    if (presetId === this.currentPresetId) return true

    // 双通道皆不可用 → 整体失败，绝不写 currentPresetId
    if (!this.hasUsableChannel()) {
      this.onEvent?.({
        presetId,
        channel: 'face',
        action: 'error',
        reason: '模型 model3.json 的 FileReferences 未登记 Expressions，face/gesture 通道均不可用',
      })
      return false
    }

    let applied = 0
    if (preset.face) {
      // 文件已加载但通道不可用（无 expressionManager）→ 上报错误，不计入 applied
      if (!this.availability.face) {
        this.onEvent?.({
          presetId,
          channel: 'face',
          action: 'error',
          reason: '模型未声明 Expressions（FileReferences 缺该字段），face 通道不可用；建议改用 gesture 通道或补登记',
        })
      } else {
        const motion = await this.loadMotion('face', preset.face)
        if (this.destroyed) return false
        // 运行时实际为 Cubism4ExpressionManager（基类类型未暴露 queueManager）
        const faceManager = this.model.internalModel.motionManager.expressionManager as Cubism4ExpressionManager | undefined
        if (!faceManager) {
          // 竞态兜底：构造后被换装/销毁 → 与上面同一条错误路径
          this.onEvent?.({ presetId, channel: 'face', action: 'error', reason: 'face 通道在应用时已不可用（模型可能已被替换）' })
        } else {
          // 复用 pixi 内部表情队列：入队自动对前一表情做 fadeOut（平滑切换，B1 无跳帧）
          faceManager.queueManager.startMotion(motion, false, 0)
          this.onEvent?.({ presetId, channel: 'face', action: 'start' })
          applied++
        }
      }
    }
    if (preset.gesture) {
      const motion = await this.loadMotion('gesture', preset.gesture)
      if (this.destroyed) return false
      this.gestureManager.queueManager.startMotion(motion, false, 0)
      this.onEvent?.({ presetId, channel: 'gesture', action: 'start' })
      applied++
    }

    // 无任何通道成功落地 → 视为失败（不写状态，允许下次重试）
    if (applied === 0) return false

    this.currentPresetId = presetId
    return true
  }

  /** 清空两通道（各自淡出回落默认） */
  public stop(): void {
    if (this.destroyed) return
    const presetId = this.currentPresetId
    // 不可用通道无需 reset（face 不可用时 expressionManager 为 undefined，调用也是 no-op）
    if (this.availability.face) {
      this.model.internalModel.motionManager.expressionManager?.resetExpression()
    }
    this.gestureManager.resetExpression()
    this.currentPresetId = null
    if (presetId) {
      this.onEvent?.({ presetId, channel: 'face', action: 'stop' })
      this.onEvent?.({ presetId, channel: 'gesture', action: 'stop' })
    }
  }

  /** 注销帧回调（模型卸载/换装时由 Live2DManager 调用） */
  public destroy(): void {
    if (this.destroyed) return
    this.destroyed = true
    try {
      this.model.internalModel.off('beforeModelUpdate', this.onBeforeModelUpdate)
    } catch {
      // 模型可能已销毁 ⇒ 没有可解绑的对象了，回调随模型一起消失；下面的 motionCache.clear() 照常执行
    }
    unregisterExpressionSource(this.model)
    this.motionCache.clear()
  }

  /** 加载 + 清洗 + 构建 exp3 motion（带缓存）。文件路径相对模型目录。 */
  private async loadMotion(channel: ExpressionChannel, file: string) {
    const cacheKey = `${channel}:${file}`
    const cached = this.motionCache.get(cacheKey)
    if (cached) return cached
    const baseUrl = this.modelBaseUrl()
    const url = `${baseUrl}${file}`
    const raw = await this.loader(url)
    const sanitized = sanitizeExpressionJson(raw)
    // createExpression 即 CubismExpressionMotion.create（内嵌 framework 工厂）
    const motion = this.gestureManager.createExpression(sanitized, undefined)
    this.motionCache.set(cacheKey, motion)
    return motion
  }

  /** 模型 URL → 资源目录（preset 文件相对它解析；与 model3.json 同目录约定） */
  private modelBaseUrl(): string {
    const settings = this.model.internalModel.settings as { url?: string }
    const url = settings?.url
    if (typeof url === 'string' && url) {
      const idx = url.lastIndexOf('/')
      return idx >= 0 ? url.slice(0, idx + 1) : ''
    }
    return ''
  }
}
