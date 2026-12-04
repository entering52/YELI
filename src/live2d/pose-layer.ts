// src/live2d/pose-layer.ts
// 姿态层（心境 → 微表情）+ 状态层（活动叠加）+ 参数直驱（live2d_act parameter）的模型挂载层。
//
// 不是平行系统：由 interaction-motion.ts 的 InteractionMotionController 在其 updateFocus 包装里
// 每帧调用 apply()——与既有头/身/眼微动同一挂载点（save 后瞬态区、physics 前），同一种写法：
// 只用 `addParameterValueById(id, delta, weight)` 叠加，绝不 set（docs/Live2D标准参数参考.md 约束 2）。
//
// 参数归属遵守 param-policy.ts（约束 1/3/5）：
//   - 缺参数静默跳过（以模型真实参数表为准；绝不对未知 id 调 getParameterIndex——它会为未知 id 登记
//     「不存在参数」并返回 ≥count 的索引而不是 -1）；
//   - 不写头发/胸部物理参数；眼开闭在声明 Groups.EyeBlink 时让位；嘴开合在 LipSync 组 / motionsync3 /
//     当前动作曲线 / 说话中时让位（姿态层本身从不写 ParamMouthOpenY）；避开当前表情 Overwrite 的参数；
//   - 幅度按模型**实际** min/max 折算；Cubism 2 整体停用。
import { checkParam, collectOverwriteIds, extractCurveIds, isCubism2Model, normalizedToDelta, parseCdi3, type OwnershipContext, type ParamRange, type ParamRefusal } from '@/live2d/param-policy'
import { DirectDrive, sanitizeRequest } from '@/live2d/param-direct-drive'
import { assetFileExists } from '@/core/live2dPreflight'
import {
  CHANNEL_CAPS,
  NEUTRAL_POSTURE,
  breathValue,
  composeTargets,
  easeToward,
  mapActivity,
  mapPosture,
  resolveActivity,
  type PoseTargets,
} from '@/live2d/posture-map'
import { getActivitySignals, getPostureSnapshot } from '@/live2d/posture-store'
import { getExpressionMotions, getPoseLayerFor, registerPoseLayer, unregisterPoseLayer } from '@/live2d/pose-context'
import type { InteractionState } from '@/live2d/interaction-motion'

export interface PoseModelLike {
  internalModel: unknown
}

export interface PoseLayerOptions {
  /** 取 JSON（cdi3 / motionsync3 探测）。返回 null = 不存在/失败。测试注入；默认走 fetch */
  fetcher?: (url: string) => Promise<unknown | null>
  /** 墙钟（空闲时长计算）；测试注入 */
  wallNow?: () => number
}

export interface CatalogEntry {
  id: string
  /** 来自 .cdi3.json 的可读名；无则缺省（调用方退回 id） */
  name?: string
  min: number
  max: number
}

export interface ParameterCatalog {
  parameters: CatalogEntry[]
  blocked: Array<{ id: string; reason: string }>
}

export type DriveOutcome =
  | { ok: true; id: string; value: number; durationMs: number }
  | { ok: false; code: ParamRefusal | 'invalid_request' | 'drive_rejected' | 'destroyed'; reason: string }

interface CoreLike {
  addParameterValueById: (id: string, value: number, weight?: number) => void
  getParameterCount?: () => number
  getParameterMinimumValue?: (i: number) => number
  getParameterMaximumValue?: (i: number) => number
  getParameterDefaultValue?: (i: number) => number
  _parameterIds?: unknown
  _model?: { parameters?: { ids?: unknown } }
}

/** 通道目标的指数平滑时间常数（慢：心境是缓变量，状态切换要柔和） */
const TAU_MS = 1000
/** 判据上下文（动作曲线 / 表情 Overwrite / 说话）最长陈旧时间 */
const REFRESH_MS = 250
const SWAY_HZ = 0.28
const CATALOG_MAX_PARAMS = 160
const CATALOG_MAX_BLOCKED = 60

const defaultFetcher = async (url: string): Promise<unknown | null> => {
  if (typeof fetch !== 'function') return null
  if (await assetFileExists(url) === false) return null
  try {
    const res = await fetch(url)
    if (!res.ok) return null
    return await res.json().catch(() => ({}))
  } catch {
    // 资源不存在 / 协议不支持：探测型读取，失败即「没有这个文件」，不是错误
    return null
  }
}

const isRecord = (x: unknown): x is Record<string, unknown> => typeof x === 'object' && x !== null

const ZERO_TARGETS = (): PoseTargets => composeTargets(mapPosture(NEUTRAL_POSTURE), {})

export class PoseLayer {
  private readonly model: PoseModelLike
  private readonly disabled: boolean
  private destroyed = false
  private readonly core: CoreLike | null = null
  private readonly meta = new Map<string, ParamRange>()
  private readonly names = new Map<string, string>()
  private readonly eyeBlinkDeclared: boolean = true
  private readonly lipSyncDeclared: boolean = false
  private motionSync: OwnershipContext['motionSync'] = 'unknown'
  private curveIds = new Set<string>()
  private overwriteIds = new Set<string>()
  private ctx: OwnershipContext
  private verdicts = new Map<string, boolean>()
  private dirty = true
  private lastRefreshMs = -Infinity
  private speaking = false
  private busy = false
  private clockMs = 0
  private breathPhase = 0
  private swayPhase = 0
  private smoothed: PoseTargets = ZERO_TARGETS()
  private readonly driveEngine = new DirectDrive()
  private readonly fetcher: (url: string) => Promise<unknown | null>
  private readonly wallNow: () => number
  private readonly ready: Promise<void>
  private motionManager: { on?: (e: string, f: (...a: unknown[]) => void) => void; off?: (e: string, f: (...a: unknown[]) => void) => void; motionGroups?: unknown; expressionManager?: { currentExpression?: unknown } } | null = null

  constructor(model: PoseModelLike, options: PoseLayerOptions = {}) {
    this.model = model
    this.fetcher = options.fetcher ?? defaultFetcher
    this.wallNow = options.wallNow ?? Date.now
    this.disabled = isCubism2Model(model)
    this.ctx = this.buildContext()
    if (this.disabled) {
      this.ready = Promise.resolve()
      registerPoseLayer(model, this)
      return
    }
    const internal = isRecord(model.internalModel) ? model.internalModel : null
    const core = internal && isRecord(internal.coreModel) ? (internal.coreModel as unknown as CoreLike) : null
    if (core && typeof core.addParameterValueById === 'function') {
      this.core = core
      this.readMeta(core)
    }
    this.eyeBlinkDeclared = Array.isArray(internal?.eyeBlinkIds) ? internal.eyeBlinkIds.length > 0 : true
    this.lipSyncDeclared = this.readLipSyncDeclared(internal)
    const mm = internal?.motionManager
    if (isRecord(mm)) {
      this.motionManager = mm as NonNullable<PoseLayer['motionManager']>
      this.motionManager.on?.('motionStart', this.onMotionStart)
      this.motionManager.on?.('motionFinish', this.onMotionFinish)
    }
    this.ready = this.probeFiles(internal)
    registerPoseLayer(model, this)
  }

  // ── 模型能力读取 ──

  private readMeta(core: CoreLike): void {
    const raw = core._parameterIds ?? core._model?.parameters?.ids
    const ids = Array.isArray(raw) ? raw : null
    if (!ids || typeof core.getParameterMinimumValue !== 'function' || typeof core.getParameterMaximumValue !== 'function' || typeof core.getParameterDefaultValue !== 'function') return
    ids.forEach((id, i) => {
      if (typeof id !== 'string') return
      const min = core.getParameterMinimumValue!(i)
      const max = core.getParameterMaximumValue!(i)
      const def = core.getParameterDefaultValue!(i)
      if ([min, max, def].every(Number.isFinite)) this.meta.set(id, { min, def, max })
    })
  }

  private readLipSyncDeclared(internal: Record<string, unknown> | null): boolean {
    const settings = internal?.settings
    const json = isRecord(settings) && isRecord(settings.json) ? settings.json : null
    const groups = json?.Groups
    if (Array.isArray(groups)) {
      return groups.some((g) => isRecord(g) && g.Name === 'LipSync' && Array.isArray(g.Ids) && g.Ids.length > 0)
    }
    // 无原始 JSON：退回库解析后的 lipSyncIds（可能已被 Live2DManager.detachLibraryLipSync 摘掉 ParamMouthOpenY）
    return Array.isArray(internal?.lipSyncIds) && internal.lipSyncIds.length > 0
  }

  /** 异步探测：.cdi3.json（可读名）与 .motionsync3.json（口型主人之一）。失败 = 没有 */
  private async probeFiles(internal: Record<string, unknown> | null): Promise<void> {
    const settings = internal?.settings
    const url = isRecord(settings) && typeof settings.url === 'string' ? settings.url : ''
    if (!url) {
      this.motionSync = 'absent' // 无 URL 无从探测：不能让嘴开合永远处于「探测中」
      this.dirty = true
      return
    }
    const slash = url.lastIndexOf('/')
    const dir = slash >= 0 ? url.slice(0, slash + 1) : ''
    const base = url.slice(slash + 1).replace(/\?.*$/, '')
    const msUrl = dir + base.replace(/\.model3?\.json$/i, '') + '.motionsync3.json'
    const files = isRecord(settings) && isRecord(settings.json) && isRecord(settings.json.FileReferences) ? settings.json.FileReferences : {}
    const cdiFile = typeof files.DisplayInfo === 'string' ? files.DisplayInfo : null
    const [ms, cdi] = await Promise.all([
      this.fetcher(msUrl).catch(() => null),
      cdiFile ? this.fetcher(dir + cdiFile).catch(() => null) : Promise.resolve(null),
    ])
    if (this.destroyed) return
    this.motionSync = ms !== null ? 'present' : 'absent'
    if (cdi) for (const [id, name] of parseCdi3(cdi)) this.names.set(id, name)
    this.dirty = true
  }

  /** 异步探测全部完成（测试 / 目录读取前的就绪点） */
  public whenReady(): Promise<void> {
    return this.ready
  }

  // ── 动作曲线 / 表情 ──

  private onMotionStart = (group: unknown, index: unknown): void => {
    const groups = this.motionManager?.motionGroups
    const list = isRecord(groups) && typeof group === 'string' ? groups[group] : undefined
    const motion = Array.isArray(list) && typeof index === 'number' ? list[index] : undefined
    this.curveIds = extractCurveIds(motion)
    this.dirty = true
  }

  private onMotionFinish = (): void => {
    this.curveIds = new Set()
    this.dirty = true
  }

  private buildContext(): OwnershipContext {
    return {
      cubism2: this.disabled,
      knownIds: new Set(this.meta.keys()),
      eyeBlinkDeclared: this.eyeBlinkDeclared,
      lipSyncDeclared: this.lipSyncDeclared,
      motionSync: this.disabled ? 'absent' : this.motionSync,
      motionCurveIds: this.curveIds,
      overwriteIds: this.overwriteIds,
      speaking: this.speaking,
    }
  }

  private refresh(): void {
    const expressions = [...getExpressionMotions(this.model)]
    const face = this.motionManager?.expressionManager?.currentExpression
    if (face) expressions.push(face)
    this.overwriteIds = collectOverwriteIds(expressions)
    this.ctx = this.buildContext()
    this.verdicts.clear()
    this.lastRefreshMs = this.clockMs
    this.dirty = false
  }

  private allowed(id: string): boolean {
    let v = this.verdicts.get(id)
    if (v === undefined) {
      v = checkParam(id, this.ctx).ok
      this.verdicts.set(id, v)
    }
    return v
  }

  /** 该参数此刻是否被当前播放动作的曲线占用（供既有眨眼兜底等调用方让位） */
  public isCurveOccupied(id: string): boolean {
    return this.curveIds.has(id)
  }

  // ── 每帧 ──

  /** 由 InteractionMotionController.onUpdateFocus 每帧调用（位于其它叠加写入之后） */
  public apply(dtMs: number, state: InteractionState): void {
    if (this.disabled || this.destroyed || !this.core || this.meta.size === 0) return
    const dt = Number.isFinite(dtMs) ? Math.max(0, dtMs) : 0
    this.clockMs += dt
    const speaking = state === 'speaking'
    if (speaking !== this.speaking) {
      this.speaking = speaking
      this.dirty = true
    }
    if (this.dirty || this.clockMs - this.lastRefreshMs >= REFRESH_MS) this.refresh()

    const snap = getPostureSnapshot().posture
    const sig = getActivitySignals(this.wallNow())
    this.busy = sig.busy
    const kind = resolveActivity({ interaction: state, busy: sig.busy, idleMs: sig.idleMs, sleeping: sig.sleeping, energy: snap.energy })
    const target = composeTargets(mapPosture(snap), mapActivity(kind))
    for (const k of Object.keys(this.smoothed) as Array<keyof PoseTargets>) {
      this.smoothed[k] = easeToward(this.smoothed[k], target[k], dt, TAU_MS)
    }
    this.breathPhase = (this.breathPhase + (2 * Math.PI * this.smoothed.breathHz * dt) / 1000) % (2 * Math.PI)
    this.swayPhase = (this.swayPhase + (2 * Math.PI * SWAY_HZ * dt) / 1000) % (2 * Math.PI)

    // 1) 直驱（LLM 显式指令）优先；被直驱的 id 本帧姿态层不再叠加
    const driven = this.driveEngine.sample(this.clockMs)
    const drivenIds = new Set<string>()
    for (const d of driven) {
      drivenIds.add(d.id)
      this.put(d.id, d.delta)
    }
    // 2) 姿态 + 状态：通道 → 参数（归一化 × 通道上限 → 按模型范围折算）
    const s = this.smoothed
    const w = (ids: readonly string[], n: number): void => {
      for (const id of ids) if (!drivenIds.has(id) && this.allowed(id)) this.putNormalized(id, n)
    }
    w(['ParamAngleY'], s.headPitch * CHANNEL_CAPS.headPitch)
    w(['ParamAngleZ'], s.headTilt * CHANNEL_CAPS.headTilt)
    w(['ParamBodyAngleY'], s.bodyLean * CHANNEL_CAPS.bodyLean)
    w(['ParamBodyAngleZ'], s.bodySway * CHANNEL_CAPS.bodySway * Math.sin(this.swayPhase))
    // 呼吸：只取正半周（吸气方向偏移，ParamBreath 通常 0..1）；叠加在库自带呼吸之上
    w(['ParamBreath'], s.breathAmp * CHANNEL_CAPS.breath * (1 + breathValue(this.breathPhase / (2 * Math.PI), 1, 1)) / 2)
    w(['ParamBrowLY', 'ParamBrowRY'], s.brow * CHANNEL_CAPS.brow)
    w(['ParamMouthForm'], s.mouthForm * CHANNEL_CAPS.mouthForm)
    w(['ParamEyeLSmile', 'ParamEyeRSmile'], s.eyeSmile * CHANNEL_CAPS.eyeSmile)
    w(['ParamCheek'], s.cheek * CHANNEL_CAPS.cheek)
    w(['ParamEyeLOpen', 'ParamEyeROpen'], s.eyeOpen * CHANNEL_CAPS.eyeOpen)
  }

  private putNormalized(id: string, n: number): void {
    const range = this.meta.get(id)
    if (!range) return
    this.put(id, normalizedToDelta(n, range))
  }

  private put(id: string, delta: number): void {
    // 只经 addParameterValueById 叠加；非有限值 / 近零不写（一条 NaN 经 physics 可污染全部变形器）
    if (!Number.isFinite(delta) || Math.abs(delta) < 1e-4) return
    this.core?.addParameterValueById(id, delta, 1)
  }

  // ── 直驱 / 目录 / 状态读取 ──

  /** live2d_act parameter：{id, value∈[-1,1], durationMs≤10000}；钳制 + 判据 + 缓入缓出自动释放 */
  public drive(raw: { id?: unknown; value?: unknown; durationMs?: unknown }): DriveOutcome {
    if (this.destroyed) return { ok: false, code: 'destroyed', reason: '模型已卸载' }
    const s = sanitizeRequest(raw)
    if (!s.ok) return { ok: false, code: 'invalid_request', reason: s.reason }
    this.refresh() // 判据取最新（动作/表情/说话态可能在两次 250ms 刷新之间变化）
    const verdict = checkParam(s.id, this.ctx)
    if (!verdict.ok) return { ok: false, code: verdict.code, reason: verdict.reason }
    const range = this.meta.get(s.id)
    if (!range || !this.driveEngine.start(s.id, s.value, s.durationMs, range, this.clockMs)) {
      return { ok: false, code: 'drive_rejected', reason: '该方向无可写空间，或同时直驱的参数已达上限（8 个）' }
    }
    return { ok: true, id: s.id, value: s.value, durationMs: s.durationMs }
  }

  public isDriving(id: string): boolean {
    return this.driveEngine.isActive(id)
  }

  public isBusy(): boolean {
    return this.busy
  }

  public isDisabled(): boolean {
    return this.disabled
  }

  /** 可驱动参数清单（含 .cdi3.json 可读名）+ 被禁参数及原因；Cubism2 / 参数表不可得 → null */
  public getCatalog(): ParameterCatalog | null {
    if (this.disabled || this.meta.size === 0) return null
    this.refresh()
    const parameters: CatalogEntry[] = []
    const blocked: ParameterCatalog['blocked'] = []
    for (const [id, r] of this.meta) {
      const v = checkParam(id, this.ctx)
      if (v.ok) {
        if (parameters.length < CATALOG_MAX_PARAMS) {
          const name = this.names.get(id)
          parameters.push(name ? { id, name, min: r.min, max: r.max } : { id, min: r.min, max: r.max })
        }
      } else if (blocked.length < CATALOG_MAX_BLOCKED) {
        blocked.push({ id, reason: v.reason })
      }
    }
    return { parameters, blocked }
  }

  public destroy(): void {
    if (this.destroyed) return
    this.destroyed = true
    try {
      this.motionManager?.off?.('motionStart', this.onMotionStart)
      this.motionManager?.off?.('motionFinish', this.onMotionFinish)
    } catch {
      // 模型已销毁 ⇒ 事件源随之丢弃，无需也无法解绑
    }
    this.driveEngine.clear()
    unregisterPoseLayer(this.model)
  }
}

/** 该模型的姿态层（未挂载 / 已销毁 → null） */
export function getPoseLayer(model: object | null | undefined): PoseLayer | null {
  if (!model) return null
  return getPoseLayerFor(model) as PoseLayer | null
}

/** `motion://reply-current` 应答里附带的参数清单片段（无模型/Cubism2/参数表不可得 → 空对象，调用方直接展开） */
export function getParameterCatalogForReply(model: object | null | undefined): { parameters?: CatalogEntry[]; blocked?: ParameterCatalog['blocked'] } {
  const cat = getPoseLayer(model)?.getCatalog()
  return cat ? { parameters: cat.parameters, blocked: cat.blocked } : {}
}
