// L6 performance harness: actual layout Worker + Canvas render helper, deterministic local data.
// Run: node tests/performance/starmap.bench.mjs [--source-root=<baseline checkout>]
// ⚠️ 渲染模块必须原生 import 测量——node:vm 跨 context 对象访问慢 ~9x，
//    vm 内跑渲染代码 vs bench 文件内联 loop 会得到假 7-28ms 的"回归"（2026-09-07 实测坑）。
//    Worker 仍在 vm 里跑（需要注入 self/performance mock；基线与当前两侧同为 vm → 相对公平）。
import { readFileSync, writeFileSync, mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { pathToFileURL } from 'node:url'
import { resolve } from 'node:path'
import vm from 'node:vm'
import { performance } from 'node:perf_hooks'
import ts from 'typescript'

const root = process.argv.find(v => v.startsWith('--source-root='))?.slice(14) ?? process.cwd()
const compile = (path, mod = ts.ModuleKind.CommonJS) => ts.transpileModule(readFileSync(resolve(root, path), 'utf8'), {
  compilerOptions: { target: ts.ScriptTarget.ES2022, module: mod },
}).outputText
const workerCode = compile('src/workers/starmap-layout.ts')
// 渲染模块：编译成 ESM 落临时文件原生 import（vm 会引入 ~9x 跨 context 开销）
const tmpDir = mkdtempSync(resolve(tmpdir(), 'sm-bench-'))
const renderFile = resolve(tmpDir, 'starMapRender.mjs')
writeFileSync(renderFile, compile('src/core/starMapRender.ts', ts.ModuleKind.ESNext))
const render = await import(pathToFileURL(renderFile))
process.on('exit', () => { try { rmSync(tmpDir, { recursive: true, force: true }) } catch {} })
const median = values => [...values].sort((a, b) => a - b)[Math.floor(values.length / 2)]

function workerSample(count) {
  let clock = 0
  let timer
  let firstPositions = null
  let settledAtTick = null
  let seed = 42
  const math = Object.create(Math)
  math.random = () => ((seed = (seed * 1664525 + 1013904223) >>> 0) / 4294967296)
  const context = vm.createContext({ exports: {}, Float32Array, Float64Array, Int32Array, Math: math, performance: { now: () => clock },
    self: { postMessage(msg) { if (msg.type === 'positions' && firstPositions === null) firstPositions = clock; if (msg.type === 'settled' && settledAtTick === null) settledAtTick = clock / 50 } },
    setTimeout(fn) { timer = fn; return 1 }, clearTimeout() { timer = null },
  })
  vm.runInContext(workerCode, context)
  const send = data => context.self.onmessage({ data })
  send({ type: 'init', width: 1200, height: 800 })
  const start = performance.now()
  send({ type: 'set-graph', generation: 1, nodes: Array.from({ length: count }, (_, i) => ({ id: `n${i}`, createdAt: count - i })), k: 40, temperatureDecay: .95, iterationsPerFrame: 1 })
  const initMs = performance.now() - start
  const times = []
  for (let i = 0; i < 200 && timer; i++) {
    const fn = timer; timer = null; clock += 50
    const t = performance.now(); fn(); if (i < 30) times.push(performance.now() - t)
  }
  return { initMs, stepMs: median(times), firstPositions, settledAtTick }
}

function edgeSample(count) {
  const exports = render
  const nodes = Array.from({ length: count }, (_, i) => ({ id: `n${i}`, isArchived: false }))
  const pos = Float32Array.from({ length: count * 2 }, (_, i) => (i * 31) % 800)
  const edges = nodes.flatMap((n, i) => Array.from({ length: 6 }, (_, j) => ({ fromId: n.id, toId: nodes[(i + j + 1) % count].id, strength: .6 + j * .07 })))
  const index = new Map(nodes.map((n, i) => [n.id, i]))
  let strokes = 0
  const ctx = { beginPath() {}, moveTo() {}, lineTo() {}, stroke() { strokes++ } }
  const filtered = exports.createEdgeLodFilter()(nodes, edges)
  const draw = () => {
    if (exports.drawEdges) {
      exports.drawEdges(ctx, filtered, index, pos, { scale: 1, offsetX: 0, offsetY: 0, width: 1200, height: 800, edgeColor: '#888', highlightColor: '#fff', highlighted: new Set(), highlightAlpha: 1 })
    } else {
      for (const e of filtered) {
        const a = index.get(e.fromId), b = index.get(e.toId)
        ctx.strokeStyle = '#888'; ctx.globalAlpha = .25 + e.strength * .75; ctx.lineWidth = 1
        ctx.beginPath(); ctx.moveTo(pos[a * 2], pos[a * 2 + 1]); ctx.lineTo(pos[b * 2], pos[b * 2 + 1]); ctx.stroke()
      }
    }
  }
  draw(); const calls = strokes
  const times = []
  for (let i = 0; i < 50; i++) { const t = performance.now(); draw(); times.push(performance.now() - t) }
  return { edges: filtered.length, strokeCalls: calls, edgeSubmitMs: median(times) }
}

console.log(JSON.stringify({ node: process.version, viewport: '1200x800 CSS px', seed: 42, workerTicks: 30, workerRuns: 5, note: 'Worker CPU and Canvas command submission only; not GPU raster time or IPC latency. settledAtTick=layout convergence (50ms ticks, null=not settled within 200).', results: [300, 500, 1000, 1500, 3000].map(count => {
  const runs = Array.from({ length: 5 }, () => workerSample(count))
  return { nodes: count, initMs: +median(runs.map(r => r.initMs)).toFixed(3), workerStepMs: +median(runs.map(r => r.stepMs)).toFixed(3), firstPositionDelayMs: median(runs.map(r => r.firstPositions)), settledAtTick: median(runs.map(r => r.settledAtTick ?? Infinity)), ...edgeSample(count) }
}) }, null, 2))
