// src/live2d/param-policy.ts
// 「这个参数现在归谁管、我能不能写」的纯判据（docs/Live2D标准参数参考.md 约束 1/3/5/7）。
// 姿态层（posture）与 live2d_act 的 parameter 直驱共用同一份判据——单一事实源。
// 全部纯函数：模型对象一律以 unknown / 结构化最小接口传入，便于在 node/vitest 下单测。

export type ParamRefusal =
  | 'invalid_id'
  | 'cubism2'
  | 'unknown_param'
  | 'physics_owned'
  | 'blink_owned'
  | 'lipsync_owned'
  | 'probe_pending'
  | 'motion_curve'
  | 'expression_overwrite'

export type ParamVerdict = { ok: true } | { ok: false; code: ParamRefusal; reason: string }

/** 参数 ID 合法字符集（官方警告：含 `@` 的参数 ID 会让动态无法导出，这里一并挡掉） */
const ID_PATTERN = /^[A-Za-z0-9_.\-]{1,64}$/

/** 头发/胸部类：通常由 physics3.json 驱动，程序写入会与物理打架 */
const PHYSICS_PATTERN = /^Param(Hair|Bust)/i

export const EYE_OPEN_IDS = ['ParamEyeLOpen', 'ParamEyeROpen'] as const
export const MOUTH_OPEN_ID = 'ParamMouthOpenY'

export interface OwnershipContext {
  /** Cubism 2 模型：整体禁用（ID 体系不同） */
  cubism2: boolean
  /** 模型实际存在的参数 id；空 = 参数表不可得（一律拒绝，不去碰库） */
  knownIds: ReadonlySet<string>
  /** model3.json 的 Groups.EyeBlink 声明了参数 → 眼开闭归库自动眨眼 */
  eyeBlinkDeclared: boolean
  /** Groups.LipSync 声明了参数 → 嘴开合归口型 */
  lipSyncDeclared: boolean
  /** `.motionsync3.json` 是否存在（动态同步驱动口型）；unknown = 探测未完成 */
  motionSync: 'present' | 'absent' | 'unknown'
  /** 当前播放动作的曲线 id（含烧入的 EyeBlink/LipSync Model 曲线折算出的眼/嘴 id） */
  motionCurveIds: ReadonlySet<string>
  /** 当前表情里 Blend=Overwrite 的参数 id */
  overwriteIds: ReadonlySet<string>
  /** yeli 的口型控制器正在说话（它在写 ParamMouthOpenY） */
  speaking: boolean
}

const no = (code: ParamRefusal, reason: string): ParamVerdict => ({ ok: false, code, reason })

/** 判定能否写入 `id`。顺序 = 先「根本不能写」再「此刻被别人占着」。 */
export function checkParam(id: string, ctx: OwnershipContext): ParamVerdict {
  if (typeof id !== 'string' || !ID_PATTERN.test(id)) {
    return no('invalid_id', `参数 id 非法（仅允许字母/数字/下划线/点/连字符，≤64 字符；含 @ 的 id 会让动态无法导出）：${String(id).slice(0, 32)}`)
  }
  if (ctx.cubism2) {
    return no('cubism2', 'Cubism 2 模型（.model.json）的参数 ID 体系不同，姿态/参数驱动整体停用')
  }
  if (!ctx.knownIds.has(id)) {
    return no('unknown_param', ctx.knownIds.size === 0
      ? '当前模型的参数表不可得，无法确认该参数存在'
      : `当前模型没有参数 ${id}`)
  }
  if (PHYSICS_PATTERN.test(id)) {
    return no('physics_owned', `${id} 属头发/胸部类，由模型物理（physics3.json）驱动，程序写入会与物理打架`)
  }
  const isEye = (EYE_OPEN_IDS as readonly string[]).includes(id)
  if (isEye && ctx.eyeBlinkDeclared) {
    return no('blink_owned', `${id} 由模型声明的自动眨眼（Groups.EyeBlink）掌管，不可手动写入`)
  }
  if (id === MOUTH_OPEN_ID) {
    if (ctx.lipSyncDeclared) return no('lipsync_owned', `${id} 由模型声明的口型组（Groups.LipSync）掌管`)
    if (ctx.motionSync === 'present') return no('lipsync_owned', `${id} 由模型的动态同步（.motionsync3.json）掌管`)
    if (ctx.motionSync === 'unknown') return no('probe_pending', '正在探测模型是否带动态同步（.motionsync3.json），稍后再试')
    if (ctx.speaking) return no('lipsync_owned', `${id} 正由说话口型（lipsync）驱动，说话期间不可写入`)
  }
  if (ctx.motionCurveIds.has(id)) {
    return no('motion_curve', `${id} 正被当前播放动作的曲线占用，动作持续期间跳过`)
  }
  if (ctx.overwriteIds.has(id)) {
    return no('expression_overwrite', `${id} 被当前表情以 Overwrite 方式覆盖，写入会与表情互相抢`)
  }
  return { ok: true }
}

// ── 从运行时对象/文件里抽取判据输入（全部容错：垃圾输入 → 空集，绝不抛） ──

const isRecord = (x: unknown): x is Record<string, unknown> => typeof x === 'object' && x !== null

/** framework 动作曲线目标枚举：Model=0 / Parameter=1 / PartOpacity=2（对应 raw JSON 的 Target 字符串） */
function curveTarget(c: Record<string, unknown>): 'Model' | 'Parameter' | 'PartOpacity' | null {
  const t = c.type ?? c.Target
  if (t === 0 || t === 'Model') return 'Model'
  if (t === 1 || t === 'Parameter') return 'Parameter'
  if (t === 2 || t === 'PartOpacity') return 'PartOpacity'
  return null
}

/**
 * 动作的参数曲线 id 集合。接受两种形态：
 *   ① pixi-live2d-display 加载后的 CubismMotion（`_motionData.curves[{type,id}]`，id 为字符串）；
 *   ② 原始 motion3.json（`Curves[{Target,Id}]`）。
 * Model 目标的 `EyeBlink` / `LipSync` 曲线 = 动作里**烧入**了眨眼/口型（官方导出选项），
 * 折算为对应的眼开闭 / 嘴开合参数 id（约束 5）。
 */
export function extractCurveIds(motion: unknown): Set<string> {
  const out = new Set<string>()
  if (!isRecord(motion)) return out
  const md = motion._motionData
  const raw = isRecord(md) && Array.isArray(md.curves) ? md.curves : Array.isArray(motion.Curves) ? motion.Curves : null
  if (!raw) return out
  for (const c of raw) {
    if (!isRecord(c)) continue
    const id = c.id ?? c.Id
    if (typeof id !== 'string') continue
    const target = curveTarget(c)
    if (target === 'Parameter') out.add(id)
    else if (target === 'Model') {
      if (id === 'EyeBlink') EYE_OPEN_IDS.forEach((e) => out.add(e))
      else if (id === 'LipSync') out.add(MOUTH_OPEN_ID)
    }
  }
  return out
}

/** 表情运动对象（`_parameters[{parameterId, blendType}]`，blendType 2 = Overwrite）里被 Overwrite 的参数 id */
export function collectOverwriteIds(expressionMotions: readonly unknown[]): Set<string> {
  const out = new Set<string>()
  for (const m of expressionMotions) {
    if (!isRecord(m) || !Array.isArray(m._parameters)) continue
    for (const p of m._parameters) {
      if (isRecord(p) && p.blendType === 2 && typeof p.parameterId === 'string') out.add(p.parameterId)
    }
  }
  return out
}

/** `.cdi3.json` → id→可读名（空名不收；缺文件/坏结构 → 空表）。参数可读名的唯一来源（约束 6） */
export function parseCdi3(json: unknown): Map<string, string> {
  const out = new Map<string, string>()
  if (!isRecord(json) || !Array.isArray(json.Parameters)) return out
  for (const p of json.Parameters) {
    if (!isRecord(p)) continue
    const id = p.Id
    const name = p.Name
    if (typeof id === 'string' && typeof name === 'string' && name.trim()) out.set(id, name.trim())
  }
  return out
}

export interface ParamRange {
  min: number
  def: number
  max: number
}

/**
 * 归一化目标 v ∈ [-1,1] → 参数增量（叠加用）。
 * 正向取 (max − def)，负向取 (def − min)：对称参数（头 ±30/±45）即「± 半幅」，
 * 单边参数（0..1 的笑眼）正向可打满、负向无空间 → 0。**以模型实际 min/max 为准，不写死 ±30**（约束 4）。
 */
export function normalizedToDelta(v: number, r: ParamRange): number {
  if (!Number.isFinite(v)) return 0
  const n = Math.min(1, Math.max(-1, v))
  const extent = n >= 0 ? r.max - r.def : r.def - r.min
  const d = n * (Number.isFinite(extent) ? Math.max(0, extent) : 0)
  return d === 0 ? 0 : d // 抹掉 -0
}

/**
 * Cubism 2 判定：`.model.json`（非 model3）扩展名，或 coreModel 缺 `addParameterValueById` 且有 `setParamFloat`。
 * 姿态层对 Cubism 2 整体停用（约束：Cubism 2 的 ID 体系是 PARAM_ANGLE_X，不能套用）。
 */
export function isCubism2Model(model: unknown): boolean {
  if (!isRecord(model)) return false
  const internal = model.internalModel
  if (!isRecord(internal)) return false
  const settings = internal.settings
  const url = isRecord(settings) && typeof settings.url === 'string' ? settings.url : ''
  if (/\.model\.json(\?|#|$)/i.test(url)) return true
  const core = internal.coreModel
  return isRecord(core) && typeof core.addParameterValueById !== 'function' && typeof core.setParamFloat === 'function'
}
