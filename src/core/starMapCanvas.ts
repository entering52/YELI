//! 记忆星图 Canvas2D 帧绘制 / 涟漪 / 相机计算（v1.3）— 从 useStarMap 拆出（2026-12-09 大文件拆分 Step 2）
//! 无 Vue 响应式依赖：调用方每帧把相机、节点、边、高亮/星座状态与 `StarMapTokens` 显式传入；
//! 涟漪队列是调用方持有的普通状态对象（本模块就地推进）。
//! 规则: R8.6.4，禁 >16ms 主线程帧预算（超预算跳过涟漪/框选/UI 装饰层）。

import type { GraphNode, GraphEdge } from '@/api/anima'
import {
  drawNode,
  drawEdges,
  nodeRadius,
  RADIUS_MIN,
  RADIUS_RANGE,
  type createEdgeLodFilter,
} from '@/core/starMapRender'
// 配色公式唯一来源（2026-09-22，Q6(f)）：涟漪描边取色相锚点，节点配色由 starMapRender 内部调用
import { CB_POS_HUE, HUE_POS_BASE } from '@/core/memoryColor'
import type { StarMapTokens } from '@/core/starMapTokens'
import { CULL_MARGIN, type StarMapCamera, type StarMapRect } from '@/core/starMapHitGrid'

/// 固定规格常量（**不在** docs/记忆系统.md §13.6 键表内 → 不接配置，裁决范围外）
const FRAME_BUDGET_MS = 16
const LOAD_BTN_W = 96 // 加载更多按钮宽度
const LOAD_BTN_H = 28 // 加载更多按钮高度
const LOAD_BTN_BOTTOM = 12 // 加载更多按钮距画布底部
const MAX_RIPPLES = 8 // 同时在飞的涟漪上限（超出丢最老的）

// ── 涟漪（激活扩散）──
export interface Ripple {
  /// 每跳 (ringIndex → nodeIds)，ring0 = 源节点 ∩ 当前页
  rings: string[][]
  startedAt: number
}

/// 涟漪队列（调用方持有）：list 为在飞涟漪；wereActive = 上帧仍有涟漪 → 涟漪耗尽后补一帧清除残影
export interface RippleState {
  list: Ripple[]
  wereActive: boolean
}

export function createRippleState(): RippleState {
  return { list: [], wereActive: false }
}

/// 涟漪参数（配置 `anima.starmap.ripple.*` + 色盲模式）
export interface RippleParams {
  hopIntervalMs: number
  decay: number
  durationMs: number
  colorBlind: boolean
}

/// 激活源 → 逐跳 BFS 环（只在当前页节点内扩散）；源节点都不在页内 → null
/// ultraThreshold：超大规模图收缩涟漪跳数（配置 `lodThresholds[1]`，原为自造的 LOD_ULTRA=2000，已与节点/边 LOD 同源）
export function buildRippleRings(
  sourceIds: string[],
  list: readonly GraphNode[],
  edgeList: readonly GraphEdge[],
  ultraThreshold: number,
): string[][] | null {
  if (list.length === 0) return null
  const nodeIds = new Set(list.map((n) => n.id))
  const onPage = sourceIds.filter((id) => nodeIds.has(id))
  if (onPage.length === 0) return null

  const adj = new Map<string, Set<string>>()
  for (const e of edgeList) {
    if (!nodeIds.has(e.fromId) || !nodeIds.has(e.toId)) continue
    if (!adj.has(e.fromId)) adj.set(e.fromId, new Set())
    if (!adj.has(e.toId)) adj.set(e.toId, new Set())
    adj.get(e.fromId)!.add(e.toId)
    adj.get(e.toId)!.add(e.fromId)
  }

  const rings: string[][] = [onPage]
  const visited = new Set<string>(onPage)
  let frontier = onPage
  const maxHops = list.length > ultraThreshold ? 1 : 4
  for (let hop = 0; hop < maxHops; hop++) {
    const next: string[] = []
    for (const id of frontier) {
      for (const nb of adj.get(id) ?? []) {
        if (!visited.has(nb)) {
          visited.add(nb)
          next.push(nb)
        }
      }
    }
    if (next.length === 0) break
    rings.push(next)
    frontier = next
  }
  return rings
}

export function addRipple(state: RippleState, rings: string[][], now: number): void {
  state.list.push({ rings, startedAt: now })
  if (state.list.length > MAX_RIPPLES) state.list.shift()
}

export function drawRipples(
  ctx: CanvasRenderingContext2D,
  state: RippleState,
  now: number,
  list: readonly GraphNode[],
  pos: Float32Array,
  ensureIndex: (list: readonly GraphNode[]) => Map<string, number>,
  cam: StarMapCamera,
  params: RippleParams,
): void {
  if (state.list.length === 0 && !state.wereActive) return
  state.list = state.list.filter((r) => now - r.startedAt < params.durationMs)
  // 耗尽的那一帧本身已清底重绘（本函数在帧绘制尾部），置位复位即可——
  // 不能在"空"分支无条件 invalidate（否则空闲时每帧自我置脏 → 循环永不停摆）
  state.wereActive = state.list.length > 0
  if (state.list.length === 0) return
  if (pos.length === 0) return
  const idx = ensureIndex(list) // 复用 id→下标索引（原实现每涟漪帧重建全量 posMap）
  const sc = cam.scale
  const ox = cam.offsetX
  const oy = cam.offsetY
  ctx.save()
  ctx.globalCompositeOperation = 'lighter'
  for (const r of state.list) {
    const elapsed = now - r.startedAt
    for (let ring = 0; ring < r.rings.length; ring++) {
      const t = elapsed - ring * params.hopIntervalMs
      if (t < 0) continue
      const intensity = Math.max(0, 1 - t / params.durationMs) * Math.pow(params.decay, ring)
      if (intensity <= 0.02) continue
      const hue = params.colorBlind ? CB_POS_HUE : HUE_POS_BASE
      ctx.strokeStyle = `hsla(${hue}, 85%, 70%, ${intensity})`
      ctx.lineWidth = 1.5
      for (const id of r.rings[ring]) {
        const i = idx.get(id)
        if (i === undefined) continue
        const px = pos[i * 2]
        const py = pos[i * 2 + 1]
        if (!Number.isFinite(px)) continue
        const baseR = RADIUS_MIN + RADIUS_RANGE // 最大半径
        const radius = baseR + 24 * (1 - intensity)
        ctx.beginPath()
        ctx.arc(px * sc + ox, py * sc + oy, radius, 0, Math.PI * 2)
        ctx.stroke()
      }
    }
  }
  ctx.restore()
}

// ── 帧绘制 ──
/// 一帧所需的全部输入（调用方每帧从 ref 读一次快照传入）
export interface StarMapFrame {
  width: number // 画布 CSS 宽
  height: number // 画布 CSS 高
  now: number
  startedAt: number // 帧开始时刻（帧预算起点）
  tokens: StarMapTokens
  nodes: readonly GraphNode[]
  positions: Float32Array
  edges: GraphEdge[]
  camera: StarMapCamera
  lodThresholds: readonly [number, number]
  ensureIndex: (list: readonly GraphNode[]) => Map<string, number>
  edgeFilter: ReturnType<typeof createEdgeLodFilter> // 调用方持有的 LOD 裁剪缓存
  colorBlind: boolean
  focusId: string
  constellation: { edges: ReadonlySet<string>; neighbors: ReadonlySet<string>; alpha: number }
  selectionRect: StarMapRect | null
  ripples: RippleState
  ripple: RippleParams
  loading: boolean
  truncated: boolean
  allLoaded: boolean
  maxTotalNodes: number
}

/// 绘制结果：超帧预算提前退出时 budgetExceeded=true（调用方保留上一帧的按钮命中区）；
/// 否则给出本帧「加载更多」按钮的命中区（未绘制按钮时为 null）
export type StarMapFrameResult =
  | { budgetExceeded: true }
  | { budgetExceeded: false; loadBtnRect: StarMapRect | null }

export function drawStarMapFrame(ctx: CanvasRenderingContext2D, f: StarMapFrame): StarMapFrameResult {
  const w = f.width
  const h = f.height
  const tokens = f.tokens
  const list = f.nodes
  const pos = f.positions

  // 底色（画布固定深色）
  ctx.fillStyle = tokens.bgColor
  ctx.fillRect(0, 0, w, h)

  if (list.length > 0 && pos.length >= list.length * 2) {
    const sc = f.camera.scale
    const ox = f.camera.offsetX
    const oy = f.camera.offsetY
    // 节点 LOD（v1.4）：大数据集按缩放切换廉价绘制路径
    // 节点 LOD 与边 LOD 共用同一组 `lodThresholds`（裁决 Q6(b)：原节点侧自造 1000/2000）
    const lod = f.lodThresholds
    const nodeLod = list.length > lod[1] ? 2 : list.length > lod[0] ? 1 : 0

    // 视口剔除：可见世界坐标 AABB（R8.3 — 屏外节点/边直接跳过绘制）
    const margin = CULL_MARGIN / sc
    const viewL = (0 - ox) / sc - margin
    const viewR = (w - ox) / sc + margin
    const viewT = (0 - oy) / sc - margin
    const viewB = (h - oy) / sc + margin
    const inViewX = (x: number) => x >= viewL && x <= viewR
    const inViewY = (y: number) => y >= viewT && y <= viewB

    // id→index 缓存：list 引用变化时重建（消除每帧 findIndex O(E×N)，R8.3）
    const nodeIndexMap = f.ensureIndex(list)

    // 边按透明度桶批量提交 path；星座高亮保留独立桶，避免每条边 beginPath/stroke。
    const edgeList = f.edgeFilter(list, f.edges, lod)
    drawEdges(ctx, edgeList, nodeIndexMap, pos, {
      scale: sc,
      offsetX: ox,
      offsetY: oy,
      width: w,
      height: h,
      edgeColor: tokens.edgeColor,
      highlightColor: tokens.constellationColor,
      highlighted: f.constellation.edges,
      highlightAlpha: f.constellation.alpha,
    })
    ctx.globalAlpha = 1

    const cbMode = f.colorBlind // 帧内一次读取，热路径免重复读取
    const focused = f.focusId
    const constellNb = f.constellation.neighbors
    for (let i = 0; i < list.length; i++) {
      const n = list[i]
      const px = pos[i * 2]
      const py = pos[i * 2 + 1]
      if (!inViewX(px) || !inViewY(py)) continue
      const x = px * sc + ox
      const y = py * sc + oy
      if (n.id === focused) {
        ctx.save()
        ctx.strokeStyle = tokens.focusColor
        ctx.lineWidth = 2
        ctx.beginPath()
        ctx.arc(x, y, nodeRadius(n) + 3, 0, Math.PI * 2)
        ctx.stroke()
        ctx.restore()
      }
      // 星座邻居微光（+2px，随渐隐衰减）
      const glowBoost = constellNb.has(n.id) ? 2 * f.constellation.alpha : 0
      drawNode(ctx, n, x, y, { colorBlind: cbMode, screenScale: sc, glowBoost, lod: nodeLod })
    }
  }

  // 帧预算检查：超 16ms 提前退出（规格 v1.3 — 跳过涟漪/框选/UI 装饰层）
  if (performance.now() - f.startedAt > FRAME_BUDGET_MS) return { budgetExceeded: true }

  // 涟漪在最上层
  drawRipples(ctx, f.ripples, f.now, list, pos, f.ensureIndex, f.camera, f.ripple)

  // 框选矩形（颜色随主题：暗色画布用亮色、亮色画布用暗色，走 --starmap-* token）
  const selectionRect = f.selectionRect
  if (selectionRect) {
    ctx.save()
    ctx.strokeStyle = tokens.focusColor
    ctx.lineWidth = 1
    ctx.setLineDash([4, 4])
    ctx.strokeRect(selectionRect.x, selectionRect.y, selectionRect.w, selectionRect.h)
    ctx.fillStyle = tokens.edgeColor
    ctx.fillRect(selectionRect.x, selectionRect.y, selectionRect.w, selectionRect.h)
    ctx.restore()
  }

  // 加载状态提示 + 加载更多按钮（底部居中，可点击翻页）/ 已达上限提示
  let loadBtnRect: StarMapRect | null = null
  if (list.length > 0) {
    ctx.save()
    ctx.font = '12px system-ui, -apple-system, sans-serif'
    ctx.textAlign = 'right'
    ctx.textBaseline = 'bottom'
    if (f.loading) {
      ctx.globalAlpha = 0.8
      ctx.fillStyle = tokens.focusColor
      ctx.fillText('加载中…', w - 12, h - 12)
    }
    ctx.restore()
    if (f.truncated) {
      // 已达上限：显示 "已达上限 (N/MAX)"，不再绘制可点击的加载按钮
      ctx.save()
      ctx.font = '12px system-ui, -apple-system, sans-serif'
      const label = `已达上限 (${list.length}/${f.maxTotalNodes})`
      ctx.textAlign = 'center'
      ctx.textBaseline = 'middle'
      const tw = ctx.measureText(label).width
      const bx = (w - tw) / 2 - 12
      const by = h - LOAD_BTN_H - LOAD_BTN_BOTTOM
      ctx.globalAlpha = 0.4
      ctx.fillStyle = tokens.edgeColor
      ctx.fillRect(bx, by, tw + 24, LOAD_BTN_H)
      ctx.globalAlpha = 0.85
      ctx.strokeStyle = tokens.edgeColor
      ctx.lineWidth = 1
      ctx.strokeRect(bx + 0.5, by + 0.5, tw + 23, LOAD_BTN_H - 1)
      ctx.fillStyle = tokens.focusColor
      ctx.fillText(label, w / 2, by + LOAD_BTN_H / 2)
      ctx.restore()
    } else if (!f.allLoaded && !f.loading) {
      const bx = (w - LOAD_BTN_W) / 2
      const by = h - LOAD_BTN_H - LOAD_BTN_BOTTOM
      loadBtnRect = { x: bx, y: by, w: LOAD_BTN_W, h: LOAD_BTN_H }
      ctx.save()
      // 玻璃风格加载更多按钮
      ctx.globalAlpha = 0.5
      ctx.fillStyle = tokens.edgeColor
      ctx.fillRect(bx, by, LOAD_BTN_W, LOAD_BTN_H)
      ctx.globalAlpha = 0.85
      ctx.strokeStyle = tokens.edgeColor
      ctx.lineWidth = 1
      ctx.strokeRect(bx + 0.5, by + 0.5, LOAD_BTN_W - 1, LOAD_BTN_H - 1)
      ctx.fillStyle = tokens.focusColor
      ctx.textAlign = 'center'
      ctx.textBaseline = 'middle'
      ctx.fillText('加载更多', bx + LOAD_BTN_W / 2, by + LOAD_BTN_H / 2)
      ctx.restore()
    }
  }
  return { budgetExceeded: false, loadBtnRect }
}

// ── 相机（平移/缩放）计算 ──
export function toWorld(cam: StarMapCamera, sx: number, sy: number): [number, number] {
  return [(sx - cam.offsetX) / cam.scale, (sy - cam.offsetY) / cam.scale]
}

/// 以屏幕点 (sx, sy) 为锚点缩放 factor 倍（缩放钳制 0.2–6）
export function zoomAt(cam: StarMapCamera, sx: number, sy: number, factor: number): StarMapCamera {
  const ns = Math.min(6, Math.max(0.2, cam.scale * factor))
  const [wx, wy] = toWorld(cam, sx, sy)
  return { scale: ns, offsetX: sx - wx * ns, offsetY: sy - wy * ns }
}

/// 节点世界坐标包围盒；无节点 / 坐标未就绪 / 全部坐标未返回（NaN）→ null
export function positionBounds(
  list: readonly GraphNode[],
  pos: Float32Array,
): { minX: number; minY: number; maxX: number; maxY: number } | null {
  if (list.length === 0 || pos.length < list.length * 2) return null
  let minX = Infinity
  let minY = Infinity
  let maxX = -Infinity
  let maxY = -Infinity
  for (let i = 0; i < list.length; i++) {
    const x = pos[i * 2]
    const y = pos[i * 2 + 1]
    if (x < minX) minX = x
    if (y < minY) minY = y
    if (x > maxX) maxX = x
    if (y > maxY) maxY = y
  }
  if (!Number.isFinite(minX) || !Number.isFinite(minY)) return null
  return { minX, minY, maxX, maxY }
}

/// 视图适配：全部节点包围盒 + 40px 内边距铺满视口（w/h = 画布 CSS 尺寸）；无可适配内容 → null
export function fitCamera(
  list: readonly GraphNode[],
  pos: Float32Array,
  w: number,
  h: number,
): StarMapCamera | null {
  const b = positionBounds(list, pos)
  if (!b) return null
  const PADDING = 40
  const bw = Math.max(1, b.maxX - b.minX)
  const bh = Math.max(1, b.maxY - b.minY)
  const ns = Math.min(6, Math.max(0.2, Math.min((w - PADDING * 2) / bw, (h - PADDING * 2) / bh)))
  return {
    scale: ns,
    offsetX: w / 2 - ((b.minX + b.maxX) / 2) * ns,
    offsetY: h / 2 - ((b.minY + b.maxY) / 2) * ns,
  }
}

/// 自动翻页判定：视口任一边落在内容包围盒内且贴近其边缘
/// （排除视口整体位于内容外/完全包含内容的情况，避免平移远离时级联翻页）
export function viewportNearContentEdge(
  list: readonly GraphNode[],
  pos: Float32Array,
  cam: StarMapCamera,
  w: number,
  h: number,
): boolean {
  const b = positionBounds(list, pos)
  if (!b) return false
  const [wx0, wy0] = toWorld(cam, 0, 0)
  const [wx1, wy1] = toWorld(cam, w, h)
  const mX = Math.max((wx1 - wx0) * 0.5, 80)
  const mY = Math.max((wy1 - wy0) * 0.5, 80)
  return (
    (wx0 >= b.minX && wx0 <= b.maxX && wx0 < b.minX + mX) ||
    (wx1 >= b.minX && wx1 <= b.maxX && wx1 > b.maxX - mX) ||
    (wy0 >= b.minY && wy0 <= b.maxY && wy0 < b.minY + mY) ||
    (wy1 >= b.minY && wy1 <= b.maxY && wy1 > b.maxY - mY)
  )
}

// ── 画布尺寸 / 坐标 ──
/// backing store 与 clientSize×devicePixelRatio 同步（比较必须同单位：
/// canvas.width/height 是设备像素，clientWidth/Height 是 CSS 像素）。
/// resize 事件与绘制帧共用此单一入口——原实现 draw() 与 resizeCanvas() 各测一份。
export function syncCanvasSize(canvas: HTMLCanvasElement): boolean {
  const dpr = window.devicePixelRatio || 1
  const w = Math.max(1, Math.floor(canvas.clientWidth * dpr))
  const h = Math.max(1, Math.floor(canvas.clientHeight * dpr))
  if (canvas.width === w && canvas.height === h) return false
  canvas.width = w
  canvas.height = h
  return true
}

/// 指针事件 → 画布内 CSS 像素坐标
export function canvasPoint(canvas: HTMLCanvasElement, e: { clientX: number; clientY: number }): [number, number] {
  const rect = canvas.getBoundingClientRect()
  return [e.clientX - rect.left, e.clientY - rect.top]
}
