// L6 — 记忆星图纯渲染辅助契约（starMapRender.ts）
// 覆盖：边批量绘制（透明度桶合并 stroke / 视口剔除 / 星座高亮 pass / 跨帧缓存零重建）、
//       LOD 裁剪缓存、节点半径公式（规格 v1.3 禁改）。
import { describe, expect, it, vi } from 'vitest'

import {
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
    strokeStyle: '',
    globalAlpha: 1,
    lineWidth: 1,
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
    nodes.push({ id: `n${i}` } as GraphNode)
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
    const nodes = Array.from({ length: 10 }, (_, i) => ({ id: `n${i}`, isArchived: false }) as GraphNode)
    const edges = [{ fromId: 'n0', toId: 'n1', strength: 0.7 } as GraphEdge]
    const r1 = filter(nodes, edges)
    const r2 = filter(nodes, edges)
    expect(r2).toBe(r1)
  })
})

describe('nodeRadius（规格 v1.3 公式禁改）', () => {
  it('r = RADIUS_MIN + retention * RADIUS_RANGE', () => {
    expect(nodeRadius({ retention: 0 } as GraphNode)).toBe(RADIUS_MIN)
    expect(nodeRadius({ retention: 1 } as GraphNode)).toBe(RADIUS_MIN + RADIUS_RANGE)
  })
})
