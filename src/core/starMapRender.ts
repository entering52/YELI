//! 记忆星图纯渲染辅助（v1.3）— 从 useStarMap 拆出（P9）
//! 无 Vue 响应式依赖、无闭包状态：节点半径/配色/形状绘制与边 LOD 裁剪，
//! 参数显式传入（colorBlind/screenScale/lod），便于单元测试与复用。
//! 规则: R8.6.4，禁 >16ms 主线程帧预算；配色公式唯一来源 = core/memoryColor.ts（规格 v1.3 禁改）。

import type { GraphEdge, GraphNode } from '@/api/anima'
import { memoryOrbColor } from '@/core/memoryColor'

/// 渲染映射常量（规格 v1.3：禁止另改公式）
/// 配色公式已收敛至 core/memoryColor.ts（2026-09-22，Q6(f)：与列表 orb 共用同一函数，
/// 防「两份手抄静默漂移」——历史上已经漂移出一个 5 点亮度差）——本文件不再持有 hue/sat/alpha 常量
const RADIUS_MIN = 1.5
const RADIUS_RANGE = 3.5

/// LOD 三档边界默认值（文档 §13.6 `anima.starmap.lodThresholds` = [800, 2000]）。
/// 前端唯一默认来源：`useStarMap` 从配置读到值就用配置，读不到回落本常量；
/// 两条 LOD 轴（边裁剪 + 节点绘制降级）共用**同一个二元组**（裁决 Q6(b)：原本节点侧自造
/// 1000/2000，与文档的 800/2000 是第二真相源，已删）。
export const DEFAULT_LOD_THRESHOLDS: readonly [number, number] = [800, 2000]

// 供渲染/命中共用（useStarMap 命中半径、涟漪色相另从 core/memoryColor 取）
export { RADIUS_MIN, RADIUS_RANGE }

export function nodeRadius(n: GraphNode): number {
  return RADIUS_MIN + n.retention * RADIUS_RANGE
}

export interface DrawNodeOpts {
  /** 色盲模式（双极蓝/橙配色） */
  colorBlind: boolean
  /** 当前屏幕缩放（世界半径 → 屏幕半径换算，用于 LOD 快速路径） */
  screenScale: number
  /** 星座邻居微光增量（px） */
  glowBoost?: number
  /** 节点 LOD 档位（0 全量 / 1 简单圆 / 2 单像素点） */
  lod?: number
}

/** 单节点绘制：配色（valence/arousal/retention → HSLA）+ LOD 快速路径 + 光晕/描边/形状 */
export function drawNode(
  ctx: CanvasRenderingContext2D,
  n: GraphNode,
  x: number,
  y: number,
  opts: DrawNodeOpts,
): void {
  const { colorBlind: colorBlindMode, screenScale, glowBoost = 0, lod = 0 } = opts
  // 配色唯一来源 core/memoryColor.ts（2026-09-22，Q6(f)）：与列表 orb 同入参逐位相等
  const { hue, sat, light, alpha } = memoryOrbColor({
    valence: n.valence,
    arousal: n.arousal,
    retention: n.retention,
    colorBlind: colorBlindMode,
  })
  const r = nodeRadius(n)
  ctx.fillStyle = `hsla(${hue}, ${sat}%, ${light}%, ${alpha})`

  // 节点 LOD 快速路径（v1.4）：大数据集缩到亚像素级时跳过形状分支/描边/光晕
  const screenR = r * screenScale
  if (lod >= 2 && screenR < 2) {
    // 节点数超过 lodThresholds[1]（默认 2000）且屏幕半径 <2px → 单像素点（fillRect 无 path/arc 开销）
    ctx.fillRect(x, y, 1, 1)
    return
  }
  if (lod >= 1 && screenR < 3) {
    // 节点数超过 lodThresholds[0]（默认 800）且屏幕半径 <3px → 简单实心圆（无形状/描边/光晕）
    ctx.beginPath()
    ctx.arc(x, y, screenR, 0, Math.PI * 2)
    ctx.fill()
    return
  }

  // 光晕 ∝ arousal；星座邻居额外微光（radius +2px）
  if (glowBoost > 0 || n.arousal > 0.4) {
    ctx.save()
    ctx.globalCompositeOperation = 'lighter'
    ctx.fillStyle = `hsla(${hue}, ${sat}%, ${light}%, ${0.08 + n.arousal * 0.12 + (glowBoost > 0 ? 0.1 : 0)})`
    ctx.beginPath()
    ctx.arc(x, y, r * (1.6 + n.arousal) + glowBoost, 0, Math.PI * 2)
    ctx.fill()
    ctx.restore()
  }

  // degree 高连通 1px 描边
  if (n.degree >= 8) {
    ctx.save()
    ctx.strokeStyle = `hsla(${hue}, ${sat}%, ${light}%, 0.9)`
    ctx.lineWidth = 1
    ctx.beginPath()
    ctx.arc(x, y, r + 1.5, 0, Math.PI * 2)
    ctx.stroke()
    ctx.restore()
  }

  // 形状：episodic=圆 / semantic=菱形 / procedural=方块 / dream=三角
  ctx.beginPath()
  switch (n.memoryType) {
    case 'Semantic': {
      ctx.moveTo(x, y - r)
      ctx.lineTo(x + r * 0.8, y)
      ctx.lineTo(x, y + r)
      ctx.lineTo(x - r * 0.8, y)
      ctx.closePath()
      break
    }
    case 'Procedural': {
      ctx.rect(x - r * 0.85, y - r * 0.85, r * 1.7, r * 1.7)
      break
    }
    case 'Dream': {
      ctx.moveTo(x, y - r)
      ctx.lineTo(x + r * 0.9, y + r * 0.7)
      ctx.lineTo(x - r * 0.9, y + r * 0.7)
      ctx.closePath()
      break
    }
    default: {
      ctx.arc(x, y, r, 0, Math.PI * 2)
    }
  }
  ctx.fill()
}

// ── 边批量绘制（R8.3：stroke() 从 O(E) 降到 ≤17 次）──
// 边透明度原为逐边 0.25 + strength*0.75 连续值 → 每条边一次 beginPath/stroke。
// 量化到 EDGE_BUCKETS 档后同档边共享一条 path，视觉差 ≤1/15 alpha（不可辨），
// stroke 调用降到桶数。桶结构按 edges 数组引用缓存（WeakMap），
// 跨帧复用——平移/缩放/涟漪帧零分配（LOD 裁剪结果引用稳定，见 createEdgeLodFilter）。
const EDGE_BUCKETS = 16
const EDGE_ALPHA_MIN = 0.25
const EDGE_ALPHA_RANGE = 0.75
const EDGE_CULL_PAD = 40 // 屏幕坐标剔除余量（对齐 useStarMap CULL_MARGIN）

interface PreparedEdges {
  /** 边下标按 strength 桶分组后的扁平顺序 */
  order: Int32Array
  /** 桶区间：order[offsets[b] .. offsets[b+1]) 属于桶 b */
  offsets: Int32Array
}

const preparedCache = new WeakMap<readonly GraphEdge[], PreparedEdges>()

/** 计数排序把边下标按 strength 桶分组；结果按数组引用缓存，仅边数据变更时重建 */
function prepareEdges(edges: readonly GraphEdge[]): PreparedEdges {
  const cached = preparedCache.get(edges)
  if (cached) return cached
  const n = edges.length
  const bucketOf = new Int32Array(n)
  const offsets = new Int32Array(EDGE_BUCKETS + 1)
  for (let i = 0; i < n; i++) {
    const s = edges[i].strength
    const b = Math.round((s < 0 ? 0 : s > 1 ? 1 : s) * (EDGE_BUCKETS - 1))
    bucketOf[i] = b
    offsets[b + 1]++
  }
  for (let b = 0; b < EDGE_BUCKETS; b++) offsets[b + 1] += offsets[b]
  const cursor = offsets.slice(0, EDGE_BUCKETS)
  const order = new Int32Array(n)
  for (let i = 0; i < n; i++) order[cursor[bucketOf[i]]++] = i
  const prepared: PreparedEdges = { order, offsets }
  preparedCache.set(edges, prepared)
  return prepared
}

/**
 * 星座高亮边下标集合，按 (edges, highlighted) 双引号引用缓存。
 * 主 pass 据此跳过高亮边——**避免每帧对每条边做 `fromId + '|' + toId` 字符串拼接**
 * （未揭示星座时 highlighted 为空，整段短路，热路径零字符串操作）。
 */
const highlightCache = new WeakMap<
  readonly GraphEdge[],
  { keys: ReadonlySet<string>; indices: Set<number> }
>()

function highlightedIndices(
  edges: readonly GraphEdge[],
  keys: ReadonlySet<string>,
): Set<number> {
  const cached = highlightCache.get(edges)
  if (cached && cached.keys === keys) return cached.indices
  const indices = new Set<number>()
  for (let i = 0; i < edges.length; i++) {
    if (keys.has(edges[i].fromId + '|' + edges[i].toId)) indices.add(i)
  }
  highlightCache.set(edges, { keys, indices })
  return indices
}

export interface DrawEdgesOpts {
  scale: number
  offsetX: number
  offsetY: number
  /** 画布 CSS 像素宽高（屏幕坐标剔除用） */
  width: number
  height: number
  edgeColor: string
  highlightColor: string
  /** 星座揭示关联边 key（"fromId|toId" 双向），空集 = 未揭示 */
  highlighted: ReadonlySet<string>
  highlightAlpha: number
}

/**
 * 边批量绘制：同 alpha 桶合并为单条 path（stroke 调用 ≤ EDGE_BUCKETS + 1），
 * 星座高亮边单独一桶（紫色 + 1.5px）。两端同侧出屏的边整边跳过。
 */
export function drawEdges(
  ctx: CanvasRenderingContext2D,
  edges: readonly GraphEdge[],
  index: ReadonlyMap<string, number>,
  positions: Float32Array,
  opts: DrawEdgesOpts,
): void {
  if (edges.length === 0) return
  const { scale, offsetX: ox, offsetY: oy } = opts
  const left = -EDGE_CULL_PAD
  const right = opts.width + EDGE_CULL_PAD
  const top = -EDGE_CULL_PAD
  const bottom = opts.height + EDGE_CULL_PAD
  // 星座未揭示（常态）→ hi 为 null，主 pass 完全不做高亮判定
  const active = opts.highlighted.size > 0 && opts.highlightAlpha > 0
  const hi = active ? highlightedIndices(edges, opts.highlighted) : null

  /// 单边求屏幕端点 + 剔除，命中则并入当前 path；返回是否入 path
  const emit = (edgeIndex: number): boolean => {
    const e = edges[edgeIndex]
    const a = index.get(e.fromId)
    const b = index.get(e.toId)
    if (a === undefined || b === undefined) return false
    const x1 = positions[a * 2] * scale + ox
    const y1 = positions[a * 2 + 1] * scale + oy
    const x2 = positions[b * 2] * scale + ox
    const y2 = positions[b * 2 + 1] * scale + oy
    if (!Number.isFinite(x1 + y1 + x2 + y2)) return false
    if (
      (x1 < left && x2 < left) ||
      (x1 > right && x2 > right) ||
      (y1 < top && y2 < top) ||
      (y1 > bottom && y2 > bottom)
    )
      return false
    ctx.moveTo(x1, y1)
    ctx.lineTo(x2, y2)
    return true
  }

  const { order, offsets } = prepareEdges(edges)
  ctx.lineWidth = 1
  ctx.strokeStyle = opts.edgeColor
  for (let b = 0; b < EDGE_BUCKETS; b++) {
    const from = offsets[b]
    const to = offsets[b + 1]
    if (from === to) continue
    let drawn = 0
    ctx.beginPath()
    for (let p = from; p < to; p++) {
      const ei = order[p]
      if (hi !== null && hi.has(ei)) continue // 高亮边留给后面的高亮 pass
      if (emit(ei)) drawn++
    }
    ctx.globalAlpha = EDGE_ALPHA_MIN + (b / (EDGE_BUCKETS - 1)) * EDGE_ALPHA_RANGE
    if (drawn > 0) ctx.stroke()
  }

  // 星座高亮 pass：只遍历高亮边下标（O(邻居数)），不再全量扫描
  if (hi !== null && hi.size > 0) {
    let drawn = 0
    ctx.beginPath()
    for (const ei of hi) {
      if (emit(ei)) drawn++
    }
    ctx.strokeStyle = opts.highlightColor
    ctx.globalAlpha = opts.highlightAlpha
    ctx.lineWidth = 1.5
    if (drawn > 0) ctx.stroke()
  }
  ctx.globalAlpha = 1
  ctx.lineWidth = 1
}

/**
 * 边 LOD 裁剪：> lod[1] 节点只留 strength≥0.6；> lod[0] 节点 strength≥0.45 且每节点 top-8。
 * `lod` 由调用方传配置值（`anima.starmap.lodThresholds`），缺省回落 DEFAULT_LOD_THRESHOLDS。
 */
export function filterEdgesForLOD(
  allEdges: GraphEdge[],
  activeIds: Set<string>,
  lod: readonly [number, number] = DEFAULT_LOD_THRESHOLDS,
): GraphEdge[] {
  const count = activeIds.size
  let list = allEdges.filter((e) => activeIds.has(e.fromId) && activeIds.has(e.toId))
  if (count > lod[1]) {
    list = list.filter((e) => e.strength >= 0.6)
  } else if (count > lod[0]) {
    list = list.filter((e) => e.strength >= 0.45)
    // 每节点 top-8
    const outCount = new Map<string, number>()
    const kept: GraphEdge[] = []
    for (const e of list.sort((a, b) => b.strength - a.strength)) {
      const c1 = outCount.get(e.fromId) ?? 0
      const c2 = outCount.get(e.toId) ?? 0
      if (c1 >= 8 || c2 >= 8) continue
      outCount.set(e.fromId, c1 + 1)
      outCount.set(e.toId, c2 + 1)
      kept.push(e)
    }
    return kept
  }
  return list
}

/**
 * LOD 裁剪结果缓存工厂（R8.3 — 平移/缩放/涟漪帧零 sort）：
 * 仅 nodes/edges 数据引用**或 lod 阈值**变更时重算，否则直接返回缓存结果
 * （2026-09-22：lod 进缓存键——它是配置可热更新的值，漏掉会让改 `lodThresholds`
 * 后旧裁剪结果一直复用，表现为「配置改了星图不变」）。
 */
export function createEdgeLodFilter(): (
  list: readonly GraphNode[],
  allEdges: GraphEdge[],
  lod?: readonly [number, number],
) => GraphEdge[] {
  let cache: {
    src: readonly GraphEdge[]
    activeRef: readonly GraphNode[]
    lod0: number
    lod1: number
    result: GraphEdge[]
  } | null = null
  return (list, allEdges, lod = DEFAULT_LOD_THRESHOLDS) => {
    const lo = lod[0]
    const hi = lod[1]
    if (cache && cache.src === allEdges && cache.activeRef === list && cache.lod0 === lo && cache.lod1 === hi) {
      return cache.result
    }
    const activeSet = new Set<string>()
    for (const n of list) {
      if (!n.isArchived) activeSet.add(n.id)
    }
    const result = filterEdgesForLOD(allEdges, activeSet, lod)
    cache = { src: allEdges, activeRef: list, lod0: lo, lod1: hi, result }
    return result
  }
}
