// L6 — 记忆配色唯一来源契约（core/memoryColor.ts，2026-09-22 裁决 Q6(f)）
// 覆盖三件事：
//   1. 逐点数值断言：valence ∈ {-1,-0.5,0,0.5,1} × arousal ∈ {0,0.5,1} × retention ∈ {0,0.5,1}
//      的 hue/sat/light/alpha 与文档 §13.6 公式逐位相等（公式禁改）。
//   2. **一致性锚**：星图节点（starMapRender.drawNode 的 fillStyle）与列表 orb（SettingsView
//      memoryOrbStyle）的颜色来源必须是同一个函数——前者用「同入参输出逐位相等」做行为断言，
//      后者用源码扫描断言（SFC 内部函数无法 import，故扫描函数体：必须调用 memoryOrbColor 且
//      不得再出现手抄公式的特征串）。任一 侧重新手抄 → 本文件变红。
//   3. 亮度统一锚：非色盲分支 light 必须是 60（星图原 55、列表原 60，已收敛）——把共享模块改成
//      55 会让第 3 组断言立刻失败（这是本锚存在的唯一理由：防「一致性」被两边同时改成同一个错值）。
//   4. 归档视觉锚（2026-09-23）：归档（潜意识）记忆在列表侧用**虚线**左边框区分，且边框串必须由
//      `memoryOrbBorder` 从同一份 `MemoryOrbColor` 拼出——归档只允许改 line-style，不得引入配色偏差
//      （也不得改 opacity：那是 retention 的「鲜活度」语义）。
import { describe, expect, it } from 'vitest'
import { readFileSync } from 'node:fs'
import { resolve as resolvePath } from 'node:path'

import { memoryOrbColor, memoryOrbBorder } from '../../../src/core/memoryColor'
import { drawNode } from '../../../src/core/starMapRender'
import type { GraphNode } from '../../../src/api/anima'

/// 文档 §13.6 的非色盲色相公式（独立于实现重写一遍，作为「真值」而非回读实现常量）
function expectedHue(v: number): number {
  return v >= 0 ? 30 + (1 - v) * 40 : 220 - (1 + v) * 30
}
/// 色盲分支：双极蓝(210)/橙(30)，强度由亮度承载
function expectedCbHue(v: number): number {
  return v >= 0 ? 210 : 30
}

const VALENCES = [-1, -0.5, 0, 0.5, 1]
const AROUSALS = [0, 0.5, 1]
const RETENTIONS = [0, 0.5, 1]

describe('memoryOrbColor 逐点数值（公式禁改）', () => {
  it('全彩分支：45 个组合的 hue/sat/light/alpha 与 §13.6 公式逐位相等', () => {
    for (const v of VALENCES) {
      for (const arousal of AROUSALS) {
        for (const retention of RETENTIONS) {
          const c = memoryOrbColor({ valence: v, arousal, retention })
          expect(c.hue).toBe(expectedHue(v))
          expect(c.sat).toBe(30 + arousal * 60)
          expect(c.light).toBe(60) // 收敛后的统一亮度（列表侧原值）
          expect(c.alpha).toBe(0.35 + retention * 0.65)
        }
      }
    }
  })

  it('色盲分支：双极色相 + 亮度编码强度，sat/alpha 数值与全彩同口径', () => {
    for (const v of VALENCES) {
      for (const arousal of AROUSALS) {
        for (const retention of RETENTIONS) {
          const c = memoryOrbColor({ valence: v, arousal, retention, colorBlind: true })
          expect(c.hue).toBe(expectedCbHue(v))
          expect(c.sat).toBe(30 + Math.min(1, Math.abs(v)) * 60)
          expect(c.light).toBe(60 + Math.abs(v) * 40)
          expect(c.alpha).toBe(0.35 + retention * 0.65)
        }
      }
    }
  })

  it('关键点显式取值（防公式整体被替换成等价但不同形状的曲线）', () => {
    expect(memoryOrbColor({ valence: 1, arousal: 0, retention: 0 })).toEqual({
      hue: 30, sat: 30, light: 60, alpha: 0.35,
    })
    expect(memoryOrbColor({ valence: 0, arousal: 1, retention: 1 })).toEqual({
      hue: 70, sat: 90, light: 60, alpha: 1,
    })
    expect(memoryOrbColor({ valence: -1, arousal: 0.5, retention: 0.5 })).toEqual({
      hue: 220, sat: 60, light: 60, alpha: 0.675,
    })
    expect(memoryOrbColor({ valence: -0.5, arousal: 0, retention: 1, colorBlind: true })).toEqual({
      hue: 30, sat: 60, light: 80, alpha: 1,
    })
  })
})

/// 捕获 drawNode 写入的**首个** fillStyle —— arousal > 0.4 时后续还有光晕层会再设一次
/// fillStyle（`hsla(..., 0.08 + arousal*0.12)`），故必须取首次赋值而不是末次
function captureFillStyle(n: GraphNode): string {
  const fills: string[] = []
  const ctx = {
    get fillStyle() {
      return fills[0] ?? ''
    },
    set fillStyle(v: string) {
      fills.push(v)
    },
    strokeStyle: '',
    globalAlpha: 1,
    lineWidth: 1,
    globalCompositeOperation: 'source-over',
    beginPath() {},
    arc() {},
    moveTo() {},
    lineTo() {},
    rect() {},
    closePath() {},
    fill() {},
    stroke() {},
    save() {},
    restore() {},
    fillRect() {},
  }
  drawNode(ctx as unknown as CanvasRenderingContext2D, n, 10, 10, {
    colorBlind: false,
    screenScale: 1,
    lod: 0,
  })
  return fills[0] ?? ''
}

function nodeOf(partial: Partial<GraphNode>): GraphNode {
  return { id: 'n', valence: 0, arousal: 0, retention: 0.5, degree: 0, memoryType: 'Episodic', ...partial } as GraphNode
}

describe('一致性锚：星图节点与列表 orb 同源', () => {
  it('starMapRender.drawNode 的填充色 == memoryOrbColor 的输出（同入参逐位相等）', () => {
    for (const v of VALENCES) {
      for (const arousal of AROUSALS) {
        for (const retention of RETENTIONS) {
          const n = nodeOf({ valence: v, arousal, retention })
          const c = memoryOrbColor({ valence: v, arousal, retention })
          expect(captureFillStyle(n)).toBe(`hsla(${c.hue}, ${c.sat}%, ${c.light}%, ${c.alpha})`)
        }
      }
    }
  })

  it('星图侧与列表侧都必须 import 同一个模块（同一函数身份）', () => {
    const render = readSource('src/core/starMapRender.ts')
    const view = readSource('src/views/SettingsView.vue')
    expect(render).toContain("from '@/core/memoryColor'")
    expect(view).toContain("from '@/core/memoryColor'")
    // 星图侧不得再持有配色常量（hue/sat/alpha 已全部移交共享模块）
    expect(render).not.toMatch(/const (HUE_POS_BASE|HUE_NEG_BASE|SAT_BASE|ALPHA_MIN)\s*=/)
  })

  it('SettingsView::memoryOrbStyle 调用 memoryOrbColor，且不再手抄公式', () => {
    const body = extractFunctionBody(readSource('src/views/SettingsView.vue'), 'function memoryOrbStyle')
    // 切法自检（项目纪律：扫描器坏了必须显性失败，不能静默通过）
    expect(body.length).toBeGreaterThan(80)
    expect(body).toContain('borderLeft')
    expect(body).toContain('memoryOrbColor(')
    // 2026-09-23：归档视觉区分引入后，边框串也必须走共享模块——
    // 防有人改回手写 `4px solid hsl(...)`（那样归档虚线就绕过了配色唯一来源）
    expect(body).toContain('memoryOrbBorder(')
    expect(body).not.toContain('4px solid')
    expect(body).not.toContain('4px dashed')
    // 手抄公式特征串（旧实现逐字复制的那几段）
    expect(body).not.toContain('30 + (1 -')
    expect(body).not.toContain('220 - (1 +')
    expect(body).not.toContain('* 60')
    expect(body).not.toContain('0.65')
  })
})

describe('memoryOrbBorder：归档用虚线（形状维度承载归档语义）', () => {
  const c = memoryOrbColor({ valence: 0.5, arousal: 0.4, retention: 0.6 })

  it('活跃 → 实线；归档 → 虚线', () => {
    expect(memoryOrbBorder(c, false)).toBe(`4px solid hsl(${c.hue}, ${c.sat}%, ${c.light}%)`)
    expect(memoryOrbBorder(c, true)).toBe(`4px dashed hsl(${c.hue}, ${c.sat}%, ${c.light}%)`)
  })

  it('归档只改 line-style，不碰 hue/sat/light（配色公式禁改）', () => {
    const active = memoryOrbBorder(c, false)
    const archived = memoryOrbBorder(c, true)
    // 抹掉 line-style 后两串必须逐字相同 —— 证明归档不引入任何配色偏差
    expect(active.replace('solid', '')).toBe(archived.replace('dashed', ''))
    expect(active).toContain(`hsl(${c.hue}, ${c.sat}%, ${c.light}%)`)
  })

  it('边框串必须由传入的 MemoryOrbColor 拼出（防调用侧另算颜色）', () => {
    const other = memoryOrbColor({ valence: -0.8, arousal: 1, retention: 0.2 })
    expect(memoryOrbBorder(other, false)).toContain(
      `hsl(${other.hue}, ${other.sat}%, ${other.light}%)`,
    )
    expect(memoryOrbBorder(other, false)).not.toContain(`hsl(${c.hue},`)
  })
})

/// 按平衡括号取函数体（不用 split 切割——项目因此假绿过一次）
function extractFunctionBody(source: string, signature: string): string {
  const start = source.indexOf(signature)
  if (start < 0) return ''
  const open = source.indexOf('{', start)
  if (open < 0) return ''
  let depth = 0
  for (let i = open; i < source.length; i++) {
    const ch = source[i]
    if (ch === '{') depth++
    else if (ch === '}') {
      depth--
      if (depth === 0) return source.slice(open + 1, i)
    }
  }
  return ''
}

function readSource(relPath: string): string {
  return readFileSync(resolvePath(relPath), 'utf8')
}
