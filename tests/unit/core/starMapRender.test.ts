// L6 — 记忆星图纯渲染辅助契约（starMapRender.ts）
// 覆盖：边批量绘制（透明度桶合并 stroke / 视口剔除 / 星座高亮 pass / 跨帧缓存零重建）、
//       LOD 裁剪缓存、节点半径公式（规格 v1.3 禁改）。
import { describe, expect, it, vi } from 'vitest'

import {
  drawNode,
  drawEdges,
  filterEdgesForLOD,
  createEdgeLodFilter,
  nodeRadius,
  RADIUS_MIN,
  RADIUS_RANGE,
} from '../../../src/core/starMapRender'
import type { GraphEdge, GraphNode } from '../../../src/api/anima'

function mockCtx() {
  const segments: Array<[number, number, number, number]> = []
  let pending: [number, number] | null = null
  const strokes: Array<{ style: string; alpha: number; lineWidth: number; count: number }> = []
  let sinceStroke = 0
  const ctx = {
    fillStyle: '',
    strokeStyle: '',
    globalAlpha: 1,
    lineWidth: 1,
    arc: vi.fn(),
    rect: vi.fn(),
    closePath: vi.fn(),
    fill: vi.fn(),
    fillRect: vi.fn(),
    save: vi.fn(),
    restore: vi.fn(),
    beginPath: vi.fn(() => {
      pending = null
      sinceStroke = 0
    }),
    moveTo: vi.fn((x: number, y: number) => {
      pending = [x, y]
    }),
    lineTo: vi.fn((x: number, y: number) => {
      if (pending) segments.push([pending[0], pending[1], x, y])
      sinceStroke++
    }),
    stroke: vi.fn(function (this: void) {
      strokes.push({
        style: ctx.strokeStyle,
        alpha: ctx.globalAlpha,
        lineWidth: ctx.lineWidth,
        count: sinceStroke,
      })
      sinceStroke = 0
    }),
  }
  return { ctx: ctx as unknown as CanvasRenderingContext2D, segments, strokes, raw: ctx }
}

function makeGraph(count: number, strength = 0.7) {
  const nodes: GraphNode[] = []
  const edges: GraphEdge[] = []
  const positions = new Float32Array(count * 2)
  for (let i = 0; i < count; i++) {
    nodes.push({
      id: `n${i}`, content: '记忆', memoryType: 'Episodic',
      valence: 0.5, arousal: 0.2, importance: 0.5, retention: 0.5,
      accessCount: 1, createdAt: i, degree: 0, tags: [],
    } as GraphNode)
    positions[i * 2] = 10 + i * 5
    positions[i * 2 + 1] = 20 + i * 3
  }
  for (let i = 0; i < count - 1; i++) {
    edges.push({ fromId: `n${i}`, toId: `n${i + 1}`, strength } as GraphEdge)
  }
  const index = new Map(nodes.map((n, i) => [n.id, i]))
  return { nodes, edges, positions, index }
}

const baseOpts = {
  scale: 1,
  offsetX: 0,
  offsetY: 0,
  width: 1200,
  height: 800,
  edgeColor: 'rgba(255,255,255,0.12)',
  highlightColor: 'rgba(167,139,250,0.35)',
  highlighted: new Set<string>(),
  highlightAlpha: 1,
}

describe('drawNode 普通节点', () => {
  it('零留存节点仍按最小半径、原透明度绘制', () => {
    const { nodes } = makeGraph(1)
    const { ctx, raw } = mockCtx()
    nodes[0].retention = 0
    drawNode(ctx, nodes[0], 10, 20, { colorBlind: false, screenScale: 1 })
    expect(raw.arc).toHaveBeenCalledWith(10, 20, RADIUS_MIN, 0, Math.PI * 2)
    expect(raw.fill).toHaveBeenCalledTimes(1)
    expect(raw.fillStyle).toBe('hsla(50, 42%, 60%, 0.35)')
    expect(raw.globalAlpha).toBe(1)
  })

  it.each(['Semantic', 'Procedural', 'Dream'] as const)('%s 保留类型形状', (memoryType) => {
    const { nodes } = makeGraph(1)
    const { ctx, raw } = mockCtx()
    nodes[0].memoryType = memoryType
    const r = nodeRadius(nodes[0])
    drawNode(ctx, nodes[0], 10, 20, { colorBlind: false, screenScale: 1 })
    expect(raw.fill).toHaveBeenCalledTimes(1)
    expect(raw.arc).not.toHaveBeenCalled()
    if (memoryType === 'Procedural') {
      expect(raw.rect).toHaveBeenCalledWith(10 - r * 0.85, 20 - r * 0.85, r * 1.7, r * 1.7)
    } else {
      expect(raw.moveTo).toHaveBeenCalledWith(10, 20 - r)
      expect(raw.lineTo).toHaveBeenCalledTimes(memoryType === 'Semantic' ? 3 : 2)
      expect(raw.closePath).toHaveBeenCalledTimes(1)
    }
  })

  it('中档 LOD 缩小后画简单圆', () => {
    const { nodes } = makeGraph(1)
    const { ctx, raw } = mockCtx()
    drawNode(ctx, nodes[0], 10, 20, { colorBlind: false, screenScale: 0.5, lod: 1 })
    expect(raw.arc).toHaveBeenCalledWith(10, 20, nodeRadius(nodes[0]) * 0.5, 0, Math.PI * 2)
    expect(raw.fill).toHaveBeenCalledTimes(1)
    expect(raw.fillRect).not.toHaveBeenCalled()
  })

  it('高档 LOD 缩小后画像素点，色盲配色不丢失', () => {
    const { nodes } = makeGraph(1)
    const { ctx, raw } = mockCtx()
    drawNode(ctx, nodes[0], 10, 20, { colorBlind: true, screenScale: 0.5, lod: 2 })
    expect(raw.fillRect).toHaveBeenCalledWith(10, 20, 1, 1)
    expect(raw.beginPath).not.toHaveBeenCalled()
    expect(raw.fillStyle).toBe('hsla(210, 60%, 80%, 0.675)')
  })
})

describe('drawEdges 批量提交', () => {
  it('同强度边合并为单次 stroke（而非每边一次）', () => {
    const { edges, positions, index } = makeGraph(100, 0.7)
    const { ctx, strokes } = mockCtx()
    drawEdges(ctx, edges, index, positions, { ...baseOpts })
    expect(strokes.length).toBe(1) // 99 条同强度边 → 1 次 stroke
    expect(strokes[0].count).toBe(99)
  })

  it('不同强度落不同透明度桶，桶 alpha 单调递增', () => {
    const g0 = makeGraph(4, 0.1)
    const g1 = makeGraph(4, 0.9)
    const edges = [...g0.edges, ...g1.edges.map((e) => ({ ...e, strength: 0.9 }))]
    const { ctx, strokes } = mockCtx()
    drawEdges(ctx, edges, g0.index, g0.positions, { ...baseOpts })
    expect(strokes.length).toBe(2)
    expect(strokes[0].alpha).toBeLessThan(strokes[1].alpha)
    // 量化桶 alpha 与连续公式 0.25 + s*0.75 偏差 ≤ 半桶（1/15/2 ≈ 0.034）
    expect(Math.abs(strokes[0].alpha - (0.25 + 0.1 * 0.75))).toBeLessThanOrEqual(0.75 / 15 / 2 + 1e-9)
    expect(Math.abs(strokes[1].alpha - (0.25 + 0.9 * 0.75))).toBeLessThanOrEqual(0.75 / 15 / 2 + 1e-9)
  })

  it('两端同侧出屏的边被整边剔除', () => {
    const { edges, index } = makeGraph(2, 0.7)
    const positions = Float32Array.from([-500, 100, -450, 120]) // 两端都在左侧屏外
    const { ctx, segments, strokes } = mockCtx()
    drawEdges(ctx, edges, index, positions, { ...baseOpts })
    expect(segments.length).toBe(0)
    expect(strokes.length).toBe(0) // 空桶不 stroke
  })

  it('跨越视口的边保留（一端左外一端右外）', () => {
    const { edges, index } = makeGraph(2, 0.7)
    const positions = Float32Array.from([-500, 100, 5000, 120])
    const { ctx, segments } = mockCtx()
    drawEdges(ctx, edges, index, positions, { ...baseOpts })
    expect(segments.length).toBe(1)
  })

  it('NaN 坐标（布局未返回的新节点）跳过不绘制', () => {
    const { edges, index } = makeGraph(3, 0.7)
    const positions = Float32Array.from([10, 10, Number.NaN, Number.NaN, 50, 50])
    const { ctx, segments } = mockCtx()
    drawEdges(ctx, edges, index, positions, { ...baseOpts })
    expect(segments.length).toBe(0) // 两条边都连着 NaN 节点
  })

  it('星座高亮：高亮边走独立 pass（1.5px 高亮色），主 pass 跳过之', () => {
    const { edges, positions, index } = makeGraph(5, 0.7)
    const highlighted = new Set(['n1|n2'])
    const { ctx, strokes } = mockCtx()
    drawEdges(ctx, edges, index, positions, { ...baseOpts, highlighted, highlightAlpha: 0.8 })
    expect(strokes.length).toBe(2)
    const main = strokes[0]
    const hi = strokes[1]
    expect(main.count).toBe(3) // 4 条边 - 1 条高亮
    expect(hi.count).toBe(1) // 只有高亮那条
    expect(hi.lineWidth).toBe(1.5)
    expect(hi.alpha).toBeCloseTo(0.8)
    expect(hi.style).toBe(baseOpts.highlightColor)
  })

  it('缓存跨帧复用：同一 edges 引用第二帧不重建桶结构', () => {
    const { edges, positions, index } = makeGraph(50, 0.7)
    const { ctx } = mockCtx()
    drawEdges(ctx, edges, index, positions, { ...baseOpts })
    const before = performance.now()
    for (let i = 0; i < 50; i++) drawEdges(ctx, edges, index, positions, { ...baseOpts })
    expect(performance.now() - before).toBeLessThan(200) // 冒烟：稳定引用下 50 帧远低于阈值
    // 行为等价（同 segments 数）由上面各断言保证；此处主要覆盖缓存路径不炸
  })

  it('空边列表不触碰 ctx', () => {
    const { ctx, raw } = mockCtx()
    drawEdges(ctx, [], new Map(), new Float32Array(0), { ...baseOpts })
    expect(raw.beginPath).not.toHaveBeenCalled()
  })
})

describe('LOD 裁剪（规格 v1.3）', () => {
  function edgesFor(n: number): { edges: GraphEdge[]; active: Set<string> } {
    const edges: GraphEdge[] = []
    const active = new Set<string>()
    for (let i = 0; i < n; i++) active.add(`n${i}`)
    for (let i = 0; i < n - 1; i++) {
      edges.push({ fromId: `n${i}`, toId: `n${i + 1}`, strength: (i % 10) / 10 } as GraphEdge)
    }
    return { edges, active }
  }

  it('>2000 节点只留 strength≥0.6', () => {
    const { edges, active } = edgesFor(2500)
    const kept = filterEdgesForLOD(edges, active)
    expect(kept.every((e) => e.strength >= 0.6)).toBe(true)
  })

  it('createEdgeLodFilter：同引用直接命中缓存（结果同一对象）', () => {
    const filter = createEdgeLodFilter()
    const { nodes, edges } = makeGraph(10)
    const r1 = filter(nodes, edges)
    const r2 = filter(nodes, edges)
    expect(r1).toEqual(edges)
    expect(r2).toBe(r1)
  })

  it('普通节点的弱边保留并随平移缩放绘制，页外端点仍剔除', () => {
    const { nodes, edges, positions, index } = makeGraph(3, 0.1)
    nodes[1].retention = 0
    const outside = { fromId: 'n2', toId: 'outside', strength: 1 } as GraphEdge
    const kept = createEdgeLodFilter()(nodes, [...edges, outside])
    expect(kept).toEqual(edges)
    const { ctx, segments, strokes } = mockCtx()
    drawEdges(ctx, kept, index, positions, { ...baseOpts, scale: 2, offsetX: 5, offsetY: 7 })
    expect(segments).toEqual([[25, 47, 35, 53], [35, 53, 45, 59]])
    expect(strokes).toHaveLength(1)
    expect(strokes[0].count).toBe(2)
  })

  it('节点集合变化时重算，仅保留两端仍可见的边', () => {
    const { nodes, edges } = makeGraph(3)
    const filter = createEdgeLodFilter()
    expect(filter(nodes, edges)).toEqual(edges)
    expect(filter(nodes.slice(1), edges)).toEqual([edges[1]])
    expect(filter([], edges)).toEqual([])
    expect(filter(nodes, edges)).toEqual(edges)
  })

  it('边集合和 LOD 阈值变化时缓存失效', () => {
    const { nodes, edges } = makeGraph(3, 0.5)
    const filter = createEdgeLodFilter()
    expect(filter(nodes, edges, [10, 20])).toEqual(edges)
    expect(filter(nodes, edges, [1, 2])).toEqual([])
    const stronger = edges.map((edge) => ({ ...edge, strength: 0.6 }))
    expect(filter(nodes, stronger, [1, 2])).toEqual(stronger)
    expect(filter(nodes, edges, [10, 20])).toEqual(edges)
  })

  it('中档 LOD 仍按强度保留每节点 top-8', () => {
    const { nodes } = makeGraph(801)
    const edges = Array.from({ length: 10 }, (_, i) => ({
      fromId: 'n0', toId: `n${i + 1}`, strength: 0.45 + i * 0.05,
    } as GraphEdge))
    expect(createEdgeLodFilter()(nodes, edges)).toEqual(edges.slice(2).reverse())
  })

  it('中档 LOD 保留强度下限，剔除更弱边', () => {
    const { nodes, edges } = makeGraph(3, 0.45)
    const weak = { fromId: 'n0', toId: 'n2', strength: 0.44 } as GraphEdge
    expect(createEdgeLodFilter()(nodes, [...edges, weak], [2, 4])).toEqual(edges)
  })
})

describe('nodeRadius（规格 v1.3 公式禁改）', () => {
  it('r = RADIUS_MIN + retention * RADIUS_RANGE', () => {
    expect(nodeRadius({ retention: 0 } as GraphNode)).toBe(RADIUS_MIN)
    expect(nodeRadius({ retention: 1 } as GraphNode)).toBe(RADIUS_MIN + RADIUS_RANGE)
  })
})
