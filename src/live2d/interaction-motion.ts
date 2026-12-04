// src/live2d/interaction-motion.ts
// 程序化头/身/眼/注意力驱动（docs/Live2D驱动接入设计.md 方案3）
// 移植自 AAAAGENT interaction-motion.mjs（纯语义时序，参数 ID/物理范围属于渲染层）
// - 待机正弦微动：yaw = sin(t*0.75) * (speaking?7:2)；thinking 头偏一侧；work 专注姿态
// - 注意力反应：beginAttention() 后 0.9s 曲线（pitch +12 点头 + 眨眼）
// - 指数平滑：v += (target-v)*(1-exp(-dt/τ))，头 τ=0.22s / 注意期 0.055s / 眨眼 τ=0.035s
// - 鼠标视线跟随（头 30x / 身 10x / 眼 1x）由 pixi 内部 focusController 实现
//   （cubism4.es.js updateFocus L5438-5444），本模块不重复
//
// 挂载方式：wrap internalModel.updateFocus —— 它位于 saveParameters 之后的瞬态区
// （帧尾 loadParameters 自动恢复，无跨帧累积）且在 physics.evaluate 之前
// （C2：耳朵/头发全交给 physics，代码只在物理前写头/身角度）。
import type { Live2DModel } from 'pixi-live2d-display/cubism4'
import { PoseLayer } from '@/live2d/pose-layer'
import { touchActivity } from '@/live2d/posture-store'

// ── 纯逻辑（AAAAGENT 移植）──

const smooth = (t: number): number => t * t * (3 - 2 * t)

/** 分段平滑曲线：points = [[end, value], ...]（首段起点 [0, startValue]） */
function curve(t: number, points: Array<[number, number]>): number {
  for (let i = 1; i < points.length; i++) {
    const [end, value] = points[i]
    const [start, previous] = points[i - 1]
    if (t <= end) return previous + (value - previous) * smooth(Math.max(0, (t - start) / (end - start)))
  }
  return points[points.length - 1][1]
}

export type InteractionState = 'idle' | 'listening' | 'speaking' | 'thinking'

export interface InteractionValues {
  yaw: number
  pitch: number
  roll: number
  body: number
  gazeX: number
  gazeY: number
  blink: number
}

export interface InteractionSampleInput {
  /** 当前时刻（ms） */
  now: number
  /** 距上一帧间隔（ms） */
  delta: number
  /** 会话累计时间（ms） */
  elapsed: number
  state: InteractionState
  /** 部位开关（默认全开；关闭的部位值归零） */
  head?: boolean
  body?: boolean
  blink?: boolean
  /** 专注工作姿态（覆盖 target，如通宵码字场景） */
  work?: boolean
  /** 无障碍：减弱运动 */
  reducedMotion?: boolean
}

/** 注意力反应持续时长（秒）——AAAAGENT 语义时序 */
export const ATTENTION_DURATION_S = 0.9

/**
 * 程序化驱动纯逻辑：无 DOM/模型依赖，sample() 输出各部位目标角度（度），
 * 内部指数平滑防瞬移。AAAAGENT interaction-motion.mjs 等价移植。
 */
export class InteractionMotion {
  public values: InteractionValues = { yaw: 0, pitch: 0, roll: 0, body: 0, gazeX: 0, gazeY: 0, blink: 0 }
  private attentionAt: number | null = null

  /** 用户开口/IM 语音到达 → 注意力反应（点头 + 眨眼，0.9s 曲线） */
  public start(now: number): void {
    this.attentionAt = now
  }

  /** 手动结束注意力（一般不需要：0.9s 后自动过期） */
  public release(): void {
    this.attentionAt = null
  }

  public isAttending(now: number): boolean {
    return this.attentionAt !== null && (now - this.attentionAt) / 1000 <= ATTENTION_DURATION_S
  }

  public sample(input: InteractionSampleInput): InteractionValues {
    const { now, delta, elapsed, state } = input
    const age = this.attentionAt === null ? Infinity : Math.max(0, (now - this.attentionAt) / 1000)
    if (age > ATTENTION_DURATION_S) this.attentionAt = null
    // 注意力点头曲线（tap ∈ [-1, 0.42]）+ 眨眼曲线（eye ∈ [0, 1]）
    const tap = age <= ATTENTION_DURATION_S
      ? curve(age, [[0, 0], [0.12, -1], [0.32, 0.42], [0.7, 0], [ATTENTION_DURATION_S, 0]])
      : 0
    const eye = age <= 0.4 ? curve(age, [[0, 0], [0.09, 1], [0.16, 1], [0.35, 0], [0.4, 0]]) : 0

    const speaking = state === 'speaking'
    const thinking = state === 'thinking'
    const listening = state === 'listening'
    const e = elapsed / 1000
    const target: InteractionValues = {
      yaw: thinking ? 4 + Math.sin(e * 0.45) * 0.7 : Math.sin(e * 0.75) * (speaking ? 7 : 2),
      pitch: (thinking ? -4 : listening ? 3 : Math.sin(e * 1.1) * 2) + tap * 12,
      roll: (thinking ? -7 + Math.sin(e * 0.35) * 0.6 : Math.sin(e * 0.65) * (speaking ? 5 : 2)) + tap * 2,
      body: Math.sin(e * 0.75) * (speaking ? 3 : 1) + tap * 1.8,
      gazeX: thinking ? 0.3 + Math.sin(e * 0.4) * 0.035 : 0,
      gazeY: thinking ? 0.18 : age < ATTENTION_DURATION_S ? 0.1 : 0,
      blink: eye,
    }
    if (input.work) {
      const cycle = input.reducedMotion ? 0 : e
      target.yaw = 1.5 + Math.sin(cycle * 0.55) * 0.7
      target.pitch = -8 + Math.sin(cycle * 0.8) * 0.9
      target.roll = -2.5 + Math.sin(cycle * 0.4) * 0.4
      target.body = Math.sin(cycle * 0.55) * 0.55
      target.gazeX = 0.14 + Math.sin(cycle * 0.4) * 0.03
      target.gazeY = -0.28
      target.blink = 0.16
    }
    const head = input.head !== false
    const body = input.body !== false
    const blink = input.blink !== false
    for (const key of Object.keys(target) as Array<keyof InteractionValues>) {
      const allowed = key === 'body' ? body : key === 'blink' ? blink : head
      if (!allowed) {
        this.values[key] = 0
        continue
      }
      // 头 τ=0.22s（注意期 0.055s）/ 眨眼 τ=0.035s：指数平滑，禁止瞬移
      const tau = key === 'blink' ? 0.035 : age < ATTENTION_DURATION_S ? 0.055 : 0.22
      this.values[key] += (target[key] - this.values[key]) * (1 - Math.exp(-Math.max(0, delta) / 1000 / tau))
    }
    return this.values
  }
}

// ── 挂载层：pixi 模型参数写入 ──

interface WritableInternal {
  updateFocus: () => void
  coreModel: {
    addParameterValueById: (id: string, value: number, weight?: number) => void
  }
}

export interface InteractionMotionOptions {
  /** 部位开关（默认全开） */
  head?: boolean
  body?: boolean
  blink?: boolean
  /** 专注工作姿态 */
  work?: boolean
  reducedMotion?: boolean
}

/**
 * 参数权重（2026-09-21 参数仲裁）。
 *
 * **为什么需要**：库自身 `updateFocus()`（`cubism4.es.js:5438-5444`）每帧已写
 * `ParamAngleX/Y/Z`、`ParamBodyAngleX`、`ParamEyeBallX/Y`，值域是
 * `focusController.x * 30`（头部偏转 ±30°）。yeli 的程序化驱动若以 weight=1 再 `add`
 * 一遍同一批参数，两者**相加**后直接撞参数 clamp → 头部迟钝/打满/跟随鼠标时抖。
 * 因此程序化驱动对这些「库已占用的参数」只施加低权重增量，作为**气息/微动**叠加，
 * 而非争夺主控权。
 */
const PROC_WEIGHT_HEAD = 0.35
const PROC_WEIGHT_BODY = 0.35
/** 视线：库 focusController 已写 ±1，程序化 gaze 只在思考/工作时有意义 → 低权重 */
const PROC_WEIGHT_GAZE = 0.5

/**
 * 程序化驱动挂载器：wrap internalModel.updateFocus（save 后瞬态区 + physics 前），
 * 每帧把 InteractionMotion 输出叠加（add）到 Cubism 参数：
 * yaw/pitch/roll → ParamAngleX/Y/Z；body → ParamBodyAngleX；
 * gaze → ParamEyeBallX/Y；blink → ParamEyeLOpen/ROpen（仅模型无眨眼能力时）。
 * 耳朵/头发零参数写入（C2：全交给 physics3.json）。
 *
 * **参数仲裁（2026-09-21）**：
 * - 目标参数经实测（llny physics3.json 全 40 rig）**全部是物理 INPUT、无一 OUTPUT**
 *   → 写在 physics 之前是正确的：物理会消费它们驱动头发/衣摆，不会覆盖。
 * - 库 `updateFocus()` 也写同一批参数 → 头/身/视线走**低权重增量**，不夺主控。
 * - `ParamEyeLOpen/ROpen` 由库 eyeBlink 掌管（`Groups.EyeBlink` 声明时）→ yeli
 *   **完全让位**，避免双写经 rig0-7 放大成眉毛抖动。
 */
export class InteractionMotionController {
  private motion = new InteractionMotion()
  private internal: WritableInternal
  private model: Live2DModel
  private origUpdateFocus: (() => void) | null = null
  private state: InteractionState = 'idle'
  private options: Required<Pick<InteractionMotionOptions, 'head' | 'body' | 'blink'>> & { work: boolean; reducedMotion: boolean }
  private destroyed = false
  /** 姿态层（心境微表情 + 状态叠加 + 参数直驱）：与头/身微动同一挂载点、同一叠加写法（pose-layer.ts） */
  private pose: PoseLayer | null = null
  /**
   * 库 eyeBlink 是否掌管眨眼参数。
   * false 表示模型确实没有眨眼能力（`eyeBlinkIds` 为空）→ 由 yeli 兜底写。
   * 默认 true（保守让位）：宁可不动，也不与库双写。
   */
  private libraryOwnsBlink = true
  /**
   * 自有时钟（ms，兜底用）。⚠️ 时钟字段归属与 NaN 事故（2026-09-21）：
   * pixi-live2d-display 里 `deltaTime/elapsedTime` 挂在 **Live2DModel 显示对象**上
   * （cubism4.es.js 4832-4833 初始化、4940-4941 累加），**Cubism4InternalModel 上没有**
   * ——单测替身却有（挂在 internalModel 上）。此前直接读 internal.deltaTime → undefined
   * → sample() 产出 NaN → addParameterValueById 写入 NaN → 物理输入污染 → 全部变形器
   * 塌缩 → 模型只剩零星碎片（dynamicFlags 冻结 IsVisible=7/Changed=0 即其指纹）。
   */
  private lastFrameAt = 0
  private clockMs = 0

  constructor(model: Live2DModel, options: InteractionMotionOptions = {}) {
    this.model = model
    this.internal = model.internalModel as unknown as WritableInternal
    this.options = {
      head: options.head !== false,
      body: options.body !== false,
      blink: options.blink !== false,
      work: options.work === true,
      reducedMotion: options.reducedMotion === true,
    }
    // 眨眼归属判定：模型 `Groups.EyeBlink` 的 ids 非空 → 库 eyeBlink 会写该参数 → yeli 让位。
    // 这是「同一参数只留一个权威写入者」的落地（此前双写导致眉毛随眨眼抖动）。
    // 容错：精简测试替身可能没有 eyeBlinkIds，此时保守取 true（让位）。
    const eyeBlinkIds = (model.internalModel as unknown as { eyeBlinkIds?: string[] })?.eyeBlinkIds
    if (Array.isArray(eyeBlinkIds) && eyeBlinkIds.length === 0) {
      this.libraryOwnsBlink = false
    }
    // wrap updateFocus：库的鼠标视线跟随先执行，程序化微动随后叠加。
    // 恢复用 bind 副本（行为等价原型方法），destroy 时还原。
    // 容错：非 cubism4 内部模型/精简测试替身可能无 updateFocus —— 挂载降级为停用
    // （setState/beginAttention 仍安全，仅不写参数），不阻断模型加载。
    if (typeof this.internal?.updateFocus !== 'function' || !this.internal.coreModel) return
    this.pose = new PoseLayer(model)
    this.origUpdateFocus = this.internal.updateFocus.bind(this.internal)
    this.internal.updateFocus = () => {
      this.origUpdateFocus?.()
      this.onUpdateFocus()
    }
  }

  /**
   * 帧时钟读取（ms）。来源优先级：
   * ① internalModel 上的 deltaTime/elapsedTime —— 测试替身的注入点（真模型上不存在）；
   * ② Live2DModel 显示对象的同名字段 —— 生产真源（pixi-live2d-display 4940-4941 每帧累加）；
   * ③ 自有时钟 performance.now 差分（两者皆缺时的兜底）。
   */
  private readClock(): { delta: number; elapsed: number } {
    const it = this.internal as unknown as { deltaTime?: unknown; elapsedTime?: unknown }
    if (Number.isFinite(it?.deltaTime) && Number.isFinite(it?.elapsedTime)) {
      return { delta: it.deltaTime as number, elapsed: it.elapsedTime as number }
    }
    const mo = this.model as unknown as { deltaTime?: unknown; elapsedTime?: unknown }
    if (Number.isFinite(mo?.deltaTime) && Number.isFinite(mo?.elapsedTime)) {
      return { delta: mo.deltaTime as number, elapsed: mo.elapsedTime as number }
    }
    const nowMs = performance.now()
    const delta = this.lastFrameAt > 0 ? Math.min(nowMs - this.lastFrameAt, 100) : 16.6
    this.lastFrameAt = nowMs
    this.clockMs += delta
    return { delta, elapsed: this.clockMs }
  }

  private onUpdateFocus(): void {
    if (this.destroyed) return
    const { delta, elapsed } = this.readClock()
    // 委托任务/工具调用进行中且空闲时 → 复用既有 work 专注姿态（低头+视线下垂）作为 busy 状态层；
    // speaking/thinking/listening 时不覆盖（work 会整体改写目标，压掉说话摆动）
    const busyWork = this.state === 'idle' && (this.pose?.isBusy() ?? false)
    this.motion.sample({
      now: elapsed,
      delta,
      elapsed,
      state: this.state,
      ...this.options,
      work: this.options.work || busyWork,
    })
    const v = this.motion.values
    // 防御：任何非有限值都不得进入核心参数（一条 NaN 经 physics 即可污染全部变形器）
    for (const key of Object.keys(v) as Array<keyof typeof v>) {
      if (!Number.isFinite(v[key])) {
        this.motion.values = { yaw: 0, pitch: 0, roll: 0, body: 0, gazeX: 0, gazeY: 0, blink: 0 }
        return
      }
    }
    // ⚠️ 只取「对象」引用，不得解构/提取「方法」本身：
    // `addParameterValueById` 是原型方法，内部靠 `this.getParameterIndex` 与 `this._parameterIds`
    // 取参数索引。若写成 `const add = coreModel.addParameterValueById` 再裸调用，`this` 变 undefined
    // → 抛 `Cannot read properties of undefined (reading 'getParameterIndex')`。
    // 该异常发生在 updateFocus 内，而 updateFocus 由模型 update() 在渲染帧里调用
    // → **整帧渲染被中断** → 节点 visible/renderable 全正常但一个像素都画不出（2026-09-21 定位）。
    const core = this.internal.coreModel
    // 头/身：库 updateFocus 为主控（±30°），程序化只作低权重气息叠加
    core.addParameterValueById('ParamAngleX', v.yaw, PROC_WEIGHT_HEAD)
    core.addParameterValueById('ParamAngleY', v.pitch, PROC_WEIGHT_HEAD)
    core.addParameterValueById('ParamAngleZ', v.roll, PROC_WEIGHT_HEAD)
    core.addParameterValueById('ParamBodyAngleX', v.body, PROC_WEIGHT_BODY)
    core.addParameterValueById('ParamEyeBallX', v.gazeX, PROC_WEIGHT_GAZE)
    core.addParameterValueById('ParamEyeBallY', v.gazeY, PROC_WEIGHT_GAZE)
    // 眨眼：库 eyeBlink 掌管时 yeli 完全不写（避免双写 → 眉毛抖动）；
    // 仅当模型确无眨眼能力时才由 yeli 兜底（正值=闭眼程度 → 参数负偏移，clamp 到 [0,1]）
    // 当前动作曲线若烧入了该眼参数（约束 5），动作期间同样让位
    if (!this.libraryOwnsBlink) {
      if (!this.pose?.isCurveOccupied('ParamEyeLOpen')) core.addParameterValueById('ParamEyeLOpen', -v.blink)
      if (!this.pose?.isCurveOccupied('ParamEyeROpen')) core.addParameterValueById('ParamEyeROpen', -v.blink)
    }
    // 姿态层 + 状态层 + 参数直驱（心境微表情 / sleepy / speaking 摆动 / live2d_act parameter）
    this.pose?.apply(delta, this.state)
  }

  /** 姿态层（参数直驱 / 目录读取入口；未挂载 → null） */
  public getPoseLayer(): PoseLayer | null {
    return this.pose
  }

  /** 眨眼参数是否已让位给库 eyeBlink（诊断用） */
  public isBlinkDelegated(): boolean {
    return this.libraryOwnsBlink
  }

  /** 交互状态：idle/listening/speaking/thinking（speaking 微动幅度 ×3.5） */
  public setState(state: InteractionState): void {
    if (state !== 'idle') touchActivity(Date.now()) // 状态层：任何交互都算「有活动」（长时间无活动才犯困）
    this.state = state
  }

  public getState(): InteractionState {
    return this.state
  }

  /** 注意力反应（用户开口/IM 语音到达时调用） */
  public beginAttention(): void {
    this.motion.start(this.readClock().elapsed)
  }

  public releaseAttention(): void {
    this.motion.release()
  }

  /** 专注工作姿态开关 */
  public setWork(work: boolean): void {
    this.options.work = work
  }

  /** 部位开关热更新 */
  public setEnabled(parts: { head?: boolean; body?: boolean; blink?: boolean }): void {
    if (parts.head !== undefined) this.options.head = parts.head
    if (parts.body !== undefined) this.options.body = parts.body
    if (parts.blink !== undefined) this.options.blink = parts.blink
  }

  /** 注销挂载（模型卸载/换装时由 Live2DManager 调用） */
  public destroy(): void {
    if (this.destroyed) return
    this.destroyed = true
    this.pose?.destroy()
    this.pose = null
    if (!this.origUpdateFocus) return // 未成功挂载（无 updateFocus 的降级路径）
    try {
      this.internal.updateFocus = this.origUpdateFocus
    } catch {
      // 模型可能已销毁 ⇒ 还原 updateFocus 已无对象可还原，随模型整体丢弃，不留悬挂引用
    }
  }
}
