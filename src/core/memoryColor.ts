//! 记忆配色公式唯一来源（v1.3 §13.6 / 设计文档第 10.2 步 `MemoryOrb`）
//! 无 Vue 依赖、无副作用：valence/arousal/retention → HSLA 四元组，便于单测与跨端复用。
//!
//! 为什么独立成文件（2026-09-22，裁决 Q6(f)）：同一套 hue/sat/alpha 公式原本被**逐字抄了两份**——
//! `core/starMapRender.ts::drawNode`（星图节点）与 `views/SettingsView.vue::memoryOrbStyle`（列表 orb），
//! 而设计文档 §13.6 把「星图和列表里同一条记忆是同一个颜色」称为**视觉一致性的底线**。
//! 两份手抄实际已经漂移：列表侧 lightness 60%、星图侧 55（差 5 个亮度点，肉眼可辨）。
//! 收敛到本模块后，任一侧再改公式都会立刻撕裂一致性锚测试（tests/unit/core/memoryColor.test.ts）。
//!
//! 规格约束（改动前必读）：hue/sat/alpha 三个公式**禁止另改**（docs/anima-design/v1.3.md:333
//! 明文「`force.k` 与 `render.hue/alpha/sat` 是常量公式，不进配置」）——本模块是「公式的落点」，
//! 不是可配置项；配置里只有开关（`colorBlindSafe`）能切换分支，没有任何数值可调。

/// 色相公式常数（规格 v1.3：禁止另改）
const HUE_POS_BASE = 30 // v ≥ 0: 30 + (1-v)*40（橙 → 黄绿）
const HUE_NEG_BASE = 220 // v < 0: 220 - (1+v)*30（蓝 → 紫）
const HUE_POS_SPAN = 40
const HUE_NEG_SPAN = 30
/// 色盲三联编码的双极色相（蓝 / 橙），与形状、亮度共同构成三重编码
const CB_POS_HUE = 210
const CB_NEG_HUE = 30
/// 饱和度 / 透明度公式常数（规格 v1.3：禁止另改）
const SAT_BASE = 30
const SAT_RANGE = 60
const ALPHA_MIN = 0.35
const ALPHA_RANGE = 0.65
/// 非色盲分支的统一亮度（2026-09-22 收敛：星图原 55、列表原 60，取 60——`MemoryOrb` 是文档
/// 指定的参照物「与第 10.2 步 MemoryOrb 完全一致」，且列表侧是用户日常看到的那一份）
const LIGHT_BASE = 60
/// 色盲分支亮度随 |valence| 抬升的幅度（保持全彩/色盲两种模式的「强情绪更亮」语义一致）
const CB_LIGHT_RANGE = 40

export interface MemoryColorInput {
  /// 情绪效价 [-1, 1]（负=不快，正=愉悦）
  valence: number
  /// 情绪唤醒度 [0, 1]（仅非色盲分支参与饱和度）
  arousal: number
  /// 记忆留存度 [0, 1] → 透明度
  retention: number
  /// 色盲安全模式：双极蓝/橙 + 亮度编码（默认 false，保持全彩）
  colorBlind?: boolean
}

export interface MemoryOrbColor {
  hue: number
  sat: number
  /// 亮度百分数（用于 `hsl(h, s%, l%)`）
  light: number
  /// 透明度（用于 `hsla(...)` 或 CSS `opacity`）
  alpha: number
}

/**
 * 记忆配色：星图节点与列表 orb **必须**都走这一个函数。
 * 三项数值语义固定——hue 表达情绪极性与强度、sat 表达唤醒度、alpha 表达留存度，
 * 色盲模式把 hue 压成双极并用亮度承载强度（不丢信息）。
 */
export function memoryOrbColor(input: MemoryColorInput): MemoryOrbColor {
  const { valence: v, arousal, retention, colorBlind = false } = input
  let hue: number
  let sat: number
  let light: number
  if (colorBlind) {
    hue = v >= 0 ? CB_POS_HUE : CB_NEG_HUE
    sat = SAT_BASE + Math.min(1, Math.abs(v)) * SAT_RANGE
    light = LIGHT_BASE + Math.abs(v) * CB_LIGHT_RANGE
  } else {
    hue = v >= 0 ? HUE_POS_BASE + (1 - v) * HUE_POS_SPAN : HUE_NEG_BASE - (1 + v) * HUE_NEG_SPAN
    sat = SAT_BASE + arousal * SAT_RANGE
    light = LIGHT_BASE
  }
  const alpha = ALPHA_MIN + retention * ALPHA_RANGE
  return { hue, sat, light, alpha }
}

/**
 * 列表 `MemoryOrb` 的左侧边框样式。**归档（潜意识）记忆用虚线**——
 * 用「形状」维度承载归档语义：实线 = 实存的记忆，虚线 = 潜意识里的记忆。
 *
 * 为什么不动 `opacity`：opacity 已被 `retention` 占用为「鲜活度」语义（见 `memoryOrbColor`）。
 * 再叠一层归档系数会让两个语义混在一起——用户无法分辨"这条变淡了"是因为快忘了还是因为已归档。
 * 形状 + 徽章（模板里的 🌙 潜意识）+ 底色三处共同表达，互不干扰（沿用本模块"不丢信息"的多重编码思路）。
 *
 * 为什么放在本模块：`hue/sat/light` 的唯一来源在这里，边框串必须由**同一份** `MemoryOrbColor`
 * 拼出；否则又会出现「颜色来自 A、边框来自 B」的手抄漂移——本模块头注释记的正是这类历史教训
 * （列表与星图曾各抄一份 hue/sat 公式，lightness 差 5 个点，肉眼可辨）。
 *
 * ⚠️ 本函数**不修改** hue/sat/alpha 任何公式，只决定 line-style。规格 v1.3:333
 * 「`render.hue/alpha/sat` 是常量公式，不进配置」的禁改范围不受影响。
 */
export function memoryOrbBorder(color: MemoryOrbColor, isArchived: boolean): string {
  const lineStyle = isArchived ? 'dashed' : 'solid'
  return `4px ${lineStyle} hsl(${color.hue}, ${color.sat}%, ${color.light}%)`
}

/// 供渲染/命中/涟漪共用的色相锚点（`useStarMap` 涟漪描边按 valence 极性取色，不逐节点算）
export { CB_POS_HUE, CB_NEG_HUE, HUE_POS_BASE, HUE_NEG_BASE, SAT_BASE, SAT_RANGE, ALPHA_MIN, ALPHA_RANGE, LIGHT_BASE }
