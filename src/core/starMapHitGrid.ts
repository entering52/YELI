//! 记忆星图空间索引与图/配置纯函数（v1.3）— 从 useStarMap 拆出（2026-12-09 大文件拆分 Step 2）
//! 无 Vue 响应式依赖：命中网格 / id→下标索引 / 星座邻接表等状态容器由调用方（useStarMap）持有，
//! 按显式参数传入；本模块只做计算与容器内的就地重建，便于单元测试与复用。
//! 规则: R8.3（hover 从 O(n) 降到 O(邻域 cell)、边查找走索引），R8.6.4 禁 >16ms 主线程帧预算。

import type { GraphNode, GraphEdge, GraphPage } from '@/api/anima'
import { nodeRadius, RADIUS_MIN, RADIUS_RANGE, DEFAULT_LOD_THRESHOLDS } from '@/core/starMapRender'

/// 视口剔除余量 px（覆盖最大半径 5 + 光晕 ~13 + 描边/焦点环）；绘制剔除与命中剔除共用
export const CULL_MARGIN = 40
const HIT_CELL = 50 // 命中网格边长（世界坐标 px）

/// 星座邻接过滤阈值：规格「仅 strength ≥ 0.3 的关联边」。
/// 与请求体 `minStrength` 是**同一个规格参数**，曾在 useStarMap 硬编码两份（裁决 Q6(e) 合一）。
/// 权威值仍在后端 —— 前端传 `GraphQueryRequest::default().min_strength`（`anima/graph.rs:46`）时
/// 后端才套用 `anima.starmap.minStrength` 配置，故此处只需保证两处同源，**不读配置**。
export const EDGE_MIN_STRENGTH_DEFAULT = 0.3

/// 视图变换（平移/缩放）的纯值快照：screen = world × scale + offset
export interface StarMapCamera {
  scale: number
  offsetX: number
  offsetY: number
}

/// 屏幕坐标矩形（框选 / 加载更多按钮命中区）
export interface StarMapRect {
  x: number
  y: number
  w: number
  h: number
}

/// 点是否落在矩形内（含边界）；矩形为 null → false
export function pointInRect(r: StarMapRect | null, sx: number, sy: number): boolean {
  return !!r && sx >= r.x && sx <= r.x + r.w && sy >= r.y && sy <= r.y + r.h
}

// ── 悬停命中空间索引（R8.3：hover 从 O(n) 降到 O(邻域 cell)）──
/// 命中网格容器：positions/list 变更时由调用方置 dirty，hitTest 懒重建
export interface HitGrid {
  dirty: boolean
  bounds: { x0: number; y0: number; cols: number; rows: number }
  cells: Map<number, number[]>
  src: readonly GraphNode[] | null // cells 对应的 list 引用
}

export function createHitGrid(): HitGrid {
  return { dirty: true, bounds: { x0: 0, y0: 0, cols: 1, rows: 1 }, cells: new Map(), src: null }
}

/// 命中网格 key：row-major 编码
export function cellKeyFor(ix: number, iy: number, cols: number): number {
  return iy * cols + ix
}

export function clampCell(v: number, max: number): number {
  return v < 0 ? 0 : v >= max ? max - 1 : v
}

/// 重建命中网格：按节点世界坐标分桶到 HIT_CELL 网格（O(n)；positions/list 变更时置 dirty 懒重建）
export function rebuildHitGrid(grid: HitGrid, list: readonly GraphNode[], pos: Float32Array): void {
  const n = list.length
  grid.cells.clear()
  if (n === 0 || pos.length < n * 2) {
    grid.bounds = { x0: 0, y0: 0, cols: 1, rows: 1 }
    grid.src = list
    grid.dirty = false
    return
  }
  // 先扫出世界包围盒，再分桶（两次 O(n)，远低于 O(n²) 全扫）
  let x0 = Infinity
  let y0 = Infinity
  let x1 = -Infinity
  let y1 = -Infinity
  for (let i = 0; i < n; i++) {
    const px = pos[i * 2]
    const py = pos[i * 2 + 1]
    if (px < x0) x0 = px
    if (py < y0) y0 = py
    if (px > x1) x1 = px
    if (py > y1) y1 = py
  }
  const cols = Math.max(1, Math.ceil((x1 - x0 + 1) / HIT_CELL))
  const rows = Math.max(1, Math.ceil((y1 - y0 + 1) / HIT_CELL))
  grid.bounds = { x0, y0, cols, rows }
  for (let i = 0; i < n; i++) {
    const ix = clampCell(Math.floor((pos[i * 2] - x0) / HIT_CELL), cols)
    const iy = clampCell(Math.floor((pos[i * 2 + 1] - y0) / HIT_CELL), rows)
    const key = cellKeyFor(ix, iy, cols)
    const cell = grid.cells.get(key)
    if (cell) cell.push(i)
    else grid.cells.set(key, [i])
  }
  grid.src = list
  grid.dirty = false
}

/// 屏幕坐标 (sx, sy) 命中的节点（viewW/viewH = 画布 CSS 尺寸）
export function hitTest(
  grid: HitGrid,
  list: readonly GraphNode[],
  pos: Float32Array,
  cam: StarMapCamera,
  viewW: number,
  viewH: number,
  sx: number,
  sy: number,
): GraphNode | null {
  if (list.length === 0 || pos.length < list.length * 2) return null
  // 视口剔除：把屏幕坐标反算到世界 AABB，屏外节点跳过（R8.3 — 5000 节点 hover 仍 O(可见数)）
  const safe = CULL_MARGIN + 6 // 命中半径上限
  const ox = cam.offsetX
  const oy = cam.offsetY
  const sc = cam.scale
  const wx0 = (0 - ox) / sc - safe
  const wx1 = (viewW - ox) / sc + safe
  const wy0 = (0 - oy) / sc - safe
  const wy1 = (viewH - oy) / sc + safe

  // 空间索引懒重建：positions 变更（dirty）或 list 引用变化时重建一次
  if (grid.dirty || grid.src !== list) rebuildHitGrid(grid, list, pos)

  // 指针反算到世界坐标，命中半径（最大节点命中半径 8 屏 px）换算世界单位 → 圈出待查 cell
  const b = grid.bounds
  const wpx = (sx - ox) / sc
  const wpy = (sy - oy) / sc
  const hitRWorld = (RADIUS_MIN + RADIUS_RANGE + 3) / sc
  const radiusCells = Math.max(1, Math.ceil(hitRWorld / HIT_CELL))
  const cx = Math.floor((wpx - b.x0) / HIT_CELL)
  const cy = Math.floor((wpy - b.y0) / HIT_CELL)
  let best: GraphNode | null = null
  let bestD = Infinity
  for (let gy = Math.max(0, cy - radiusCells); gy <= Math.min(b.rows - 1, cy + radiusCells); gy++) {
    for (let gx = Math.max(0, cx - radiusCells); gx <= Math.min(b.cols - 1, cx + radiusCells); gx++) {
      const cell = grid.cells.get(cellKeyFor(gx, gy, b.cols))
      if (!cell) continue
      for (let k = 0; k < cell.length; k++) {
        const i = cell[k]
        const n = list[i]
        const px = pos[i * 2]
        const py = pos[i * 2 + 1]
        if (px < wx0 || px > wx1 || py < wy0 || py > wy1) continue
        const x = px * sc + ox
        const y = py * sc + oy
        const d = Math.hypot(sx - x, sy - y)
        if (d < Math.max(6, nodeRadius(n) + 3) && d < bestD) {
          bestD = d
          best = n
        }
      }
    }
  }
  return best
}

/// 框选：屏幕矩形内的节点 id（内联坐标换算——框选拖拽热路径，不逐节点分配 [x,y] 元组）
export function nodesInRect(
  list: readonly GraphNode[],
  pos: Float32Array,
  cam: StarMapCamera,
  rect: StarMapRect,
): string[] {
  const sel: string[] = []
  const sc = cam.scale
  const ox = cam.offsetX
  const oy = cam.offsetY
  for (let i = 0; i < list.length; i++) {
    const n = list[i]
    const x = pos[i * 2] * sc + ox
    const y = pos[i * 2 + 1] * sc + oy
    if (x >= rect.x && x <= rect.x + rect.w && y >= rect.y && y <= rect.y + rect.h) {
      sel.push(n.id)
    }
  }
  return sel
}

/// 方向键焦点移动：从下标 from 出发，按 key 方向找世界坐标最近的节点下标（无则 -1）
export function nearestInDirection(pos: Float32Array, count: number, from: number, key: string): number {
  const cx = pos[from * 2]
  const cy = pos[from * 2 + 1]
  let best = -1
  let bestD = Infinity
  for (let i = 0; i < count; i++) {
    if (i === from) continue
    const dx = pos[i * 2] - cx
    const dy = pos[i * 2 + 1] - cy
    const matches =
      (key === 'ArrowRight' && dx > 0) ||
      (key === 'ArrowLeft' && dx < 0) ||
      (key === 'ArrowDown' && dy > 0) ||
      (key === 'ArrowUp' && dy < 0)
    if (!matches) continue
    const d = dx * dx + dy * dy
    if (d < bestD) {
      bestD = d
      best = i
    }
  }
  return best
}

// ── 每帧热路径缓存（R8.3：边查找 / LOD 裁剪结果仅数据变更时重建）──
/// id→下标索引工厂：list 引用变化时重建一次（draw 边绘制 / applyLayout 重投影 / 涟漪共用）
export function createNodeIndex(): (list: readonly GraphNode[]) => Map<string, number> {
  const nodeIndexMap = new Map<string, number>() // id → list 下标，边绘制查 index 代替 findIndex
  let nodeIndexSrc: readonly GraphNode[] | null = null // nodeIndexMap 对应的 list 引用
  return function ensureNodeIndex(list) {
    if (nodeIndexSrc !== list) {
      nodeIndexMap.clear()
      for (let i = 0; i < list.length; i++) nodeIndexMap.set(list[i].id, i)
      nodeIndexSrc = list
    }
    return nodeIndexMap
  }
}

/// 星座揭示邻居邻接索引重建：O(E) 建一次，hover 后 O(1) 查邻居（仅 strength ≥ 默认下限的关联边）
export function rebuildAdjacency(adjacencyMap: Map<string, string[]>, edgeList: readonly GraphEdge[]): void {
  adjacencyMap.clear()
  for (const e of edgeList) {
    if (e.strength < EDGE_MIN_STRENGTH_DEFAULT) continue // 规格：仅 strength ≥ 0.3 的关联边（与请求同源）
    const a = adjacencyMap.get(e.fromId)
    if (a) a.push(e.toId)
    else adjacencyMap.set(e.fromId, [e.toId])
    const b = adjacencyMap.get(e.toId)
    if (b) b.push(e.fromId)
    else adjacencyMap.set(e.toId, [e.fromId])
  }
}

/// 星座揭示：节点 id → 关联边 key 集合 + 邻居集合（走邻接索引 O(邻居数)，索引仅含 strength ≥ 0.3 关联边）
export function constellationFor(
  adjacencyMap: ReadonlyMap<string, string[]>,
  id: string,
): { edges: Set<string>; neighbors: Set<string> } {
  const nb = adjacencyMap.get(id) ?? []
  const keys = new Set<string>()
  for (const n of nb) {
    // 双向 key 覆盖实际边的两种朝向，draw 里按真实 fromId|toId 查命中
    keys.add(id + '|' + n)
    keys.add(n + '|' + id)
  }
  return { edges: keys, neighbors: new Set(nb) }
}

/// keyset 分页合并：节点按 id 后到覆盖、边按 "fromId|toId" 去重；首页（prev = null）原样返回
export function mergeGraphPages(prev: GraphPage | null, p: GraphPage): GraphPage {
  if (!prev) return p
  const byId = new Map<string, GraphNode>()
  for (const n of prev.nodes) byId.set(n.id, n)
  for (const n of p.nodes) byId.set(n.id, n)
  const seen = new Set<string>()
  const edgesMerged: GraphEdge[] = []
  for (const e of [...prev.edges, ...p.edges]) {
    const key = e.fromId + '|' + e.toId
    if (!seen.has(key)) {
      seen.add(key)
      edgesMerged.push(e)
    }
  }
  return {
    nodes: [...byId.values()],
    edges: edgesMerged,
    nextCursor: p.nextCursor,
    truncated: p.truncated,
    totalActive: p.totalActive,
    earliestCreated: Math.min(prev.earliestCreated, p.earliestCreated),
    latestCreated: Math.max(prev.latestCreated, p.latestCreated),
  }
}

/**
 * 布局重投影：Worker 顺序 (layoutIds/layoutPos) → 当前 list 顺序。
 * 两端顺序一致（常态：worker 保持 IPC 顺序）时零拷贝直用 transferable buffer（返回 layoutPos 本身）；
 * 不一致（时间轴裁剪/本地删除后）按 id 查表重排；缺位（新节点坐标未返回）填 NaN
 * → draw/hitTest 的视口比较对 NaN 恒 false，自然跳过，不闪原点。
 * 布局或节点为空 → null（调用方置空坐标）。
 */
export function reprojectLayout(
  list: readonly GraphNode[],
  layoutIds: readonly string[],
  layoutPos: Float32Array,
  ensureIndex: (list: readonly GraphNode[]) => Map<string, number>,
): Float32Array | null {
  if (layoutIds.length === 0 || list.length === 0) return null
  let identical = layoutIds.length === list.length
  if (identical) {
    for (let i = 0; i < list.length; i++) {
      if (list[i].id !== layoutIds[i]) {
        identical = false
        break
      }
    }
  }
  if (identical) return layoutPos
  const idx = ensureIndex(list)
  const aligned = new Float32Array(list.length * 2).fill(Number.NaN)
  for (let i = 0; i < layoutIds.length; i++) {
    const t = idx.get(layoutIds[i])
    if (t !== undefined) {
      aligned[t * 2] = layoutPos[i * 2]
      aligned[t * 2 + 1] = layoutPos[i * 2 + 1]
    }
  }
  return aligned
}

/// 时间轴裁剪（渲染层过滤）：cutoff = null 表示全量
export function applyTimeline(list: GraphNode[], cutoff: number | null): GraphNode[] {
  if (cutoff === null) return list
  return list.filter((n) => n.createdAt <= cutoff)
}

// ── 配置值守卫 ──
/// 数值守卫：配置里可能是字符串/NaN/负数（手改 yeli_rust.json），一律回落默认值并留默认行为
export function cfgNumber(raw: unknown, fallback: number): number {
  return typeof raw === 'number' && Number.isFinite(raw) ? raw : fallback
}
export function cfgBool(raw: unknown, fallback: boolean): boolean {
  return typeof raw === 'boolean' ? raw : fallback
}
/// LOD 二元组守卫：必须恰好两个有限数值且升序，否则整组回落默认
export function cfgLod(raw: unknown, fallback: readonly [number, number]): readonly [number, number] {
  if (Array.isArray(raw) && raw.length === 2) {
    const [a, b] = raw
    if (typeof a === 'number' && typeof b === 'number' && Number.isFinite(a + b) && a < b) return [a, b]
  }
  return fallback
}

// ── 配置（`anima.starmap.*`）：键表 / 文档默认值 / 单键归一（读取与 ref 写入留在 useStarMap）──
/// 配置键全清单（开窗时并发读；热更新按 key 前缀匹配后再查这张表）
export const STAR_MAP_CONFIG_KEYS = [
  'anima.starmap.enabled',
  'anima.starmap.colorBlindSafe',
  'anima.starmap.maxNodes',
  'anima.starmap.lodThresholds',
  'anima.starmap.ripple.hopIntervalMs',
  'anima.starmap.ripple.decay',
  'anima.starmap.ripple.durationMs',
  'anima.starmap.force.iterationsPerFrame',
  'anima.starmap.force.temperatureDecay',
] as const

/// ── 与后端同源的默认值（配置缺失时回落；改了必须同时对齐 Rust 侧）──
/// 累计节点上限默认值：文档 §13.6 / 附录 C 均为 `maxNodes = 2000`
/// （perf_budget 明写「BFS 有 maxNodes=2000 硬顶」）。原代码自造 3000，是第二真相源，已删。
export const MAX_TOTAL_NODES_DEFAULT = 2000
/// 涟漪参数默认值（文档 §13.6：hopIntervalMs=350 / decay=0.6 / durationMs=1400）
export const RIPPLE_HOP_INTERVAL_MS_DEFAULT = 350
export const RIPPLE_DECAY_DEFAULT = 0.6
export const RIPPLE_DURATION_MS_DEFAULT = 1400
/// FR 力导向参数默认值（文档 §13.6：iterationsPerFrame=1 / temperatureDecay=0.95）
export const FORCE_ITERATIONS_PER_FRAME_DEFAULT = 1
export const FORCE_TEMPERATURE_DECAY_DEFAULT = 0.95

/// 配置值快照（字段名 = useStarMap 里对应 ref 的名字）
export interface StarMapConfigValues {
  enabled: boolean
  colorBlind: boolean
  maxTotalNodes: number
  lodThresholds: readonly [number, number]
  rippleHopIntervalMs: number
  rippleDecay: number
  rippleDurationMs: number
  forceIterationsPerFrame: number
  forceTemperatureDecay: number
}

/// 单键归一结果：写哪个字段、写什么值、副作用类型（redraw = 重绘，none = 下次自然生效）
export type StarMapConfigPatch = {
  [K in keyof StarMapConfigValues]: { field: K; value: StarMapConfigValues[K]; effect: 'redraw' | 'none' }
}[keyof StarMapConfigValues]

/// 单键 → 归一后的字段值（越界/类型错误按守卫回落默认）；非星图键 → null
export function normalizeStarMapConfig(key: string, raw: unknown): StarMapConfigPatch | null {
  switch (key) {
    case 'anima.starmap.enabled':
      return { field: 'enabled', value: cfgBool(raw, true), effect: 'redraw' }
    case 'anima.starmap.colorBlindSafe':
      return { field: 'colorBlind', value: cfgBool(raw, false), effect: 'redraw' }
    case 'anima.starmap.maxNodes':
      return {
        field: 'maxTotalNodes',
        value: Math.max(1, Math.floor(cfgNumber(raw, MAX_TOTAL_NODES_DEFAULT))),
        effect: 'redraw',
      }
    case 'anima.starmap.lodThresholds':
      return { field: 'lodThresholds', value: cfgLod(raw, DEFAULT_LOD_THRESHOLDS), effect: 'redraw' }
    case 'anima.starmap.ripple.hopIntervalMs':
      // 下一次涟漪起效（已在飞的涟漪保持原节奏，不闪断）
      return {
        field: 'rippleHopIntervalMs',
        value: Math.max(1, cfgNumber(raw, RIPPLE_HOP_INTERVAL_MS_DEFAULT)),
        effect: 'none',
      }
    case 'anima.starmap.ripple.decay':
      return { field: 'rippleDecay', value: cfgNumber(raw, RIPPLE_DECAY_DEFAULT), effect: 'none' }
    case 'anima.starmap.ripple.durationMs':
      return {
        field: 'rippleDurationMs',
        value: Math.max(1, cfgNumber(raw, RIPPLE_DURATION_MS_DEFAULT)),
        effect: 'none',
      }
    case 'anima.starmap.force.iterationsPerFrame':
      // 上限 8：该值直接进 Worker 的每帧迭代循环（`starmap-layout.ts:298`），
      // 键可被手改 yeli_rust.json 写进任意大数 → 不设上限会让布局线程整帧空转（R8.6.4 帧预算）
      // effect none：随下一次 set-graph 消息下发 Worker（见 useStarMap.layoutNodes）
      return {
        field: 'forceIterationsPerFrame',
        value: Math.min(8, Math.max(1, Math.floor(cfgNumber(raw, FORCE_ITERATIONS_PER_FRAME_DEFAULT)))),
        effect: 'none',
      }
    case 'anima.starmap.force.temperatureDecay':
      // 冷却系数必须落在 (0, 1]：>1 会让温度逐帧发散（`starmap-layout.ts:284` 的
      // `temperature * temperatureDecay`）→ 节点坐标 NaN/飞散，属配置可引入的自伤
      return {
        field: 'forceTemperatureDecay',
        value: Math.min(1, Math.max(0.1, cfgNumber(raw, FORCE_TEMPERATURE_DECAY_DEFAULT))),
        effect: 'none',
      }
    default:
      return null
  }
}
