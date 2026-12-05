/**
 * 场景跑批入口
 *
 *   node scripts/e2e-cdp/run-all.mjs              复用已运行实例（先手动 npm run tauri dev）
 *   node scripts/e2e-cdp/run-all.mjs --launch     自己拉起（首次会编译）
 *   node scripts/e2e-cdp/run-all.mjs chat-send    只跑指定场景（可多个）
 *
 * 产物：tests/e2e-cdp/artifacts/<时间戳>/
 *   ├─ summary.md        人读汇总（含每步结论 + 截图清单）
 *   ├─ summary.json      机读汇总
 *   └─ <场景名>/*.png    证据截图
 */
import { join } from 'node:path'
import { mkdir, writeFile, readdir } from 'node:fs/promises'
import { pathToFileURL } from 'node:url'
import { App } from './harness.mjs'
import { screenshot } from './cdp.mjs'

const ROOT = new URL('../../', import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, '$1')
const SCENARIO_DIR = join(ROOT, 'scripts/e2e-cdp/scenarios')
const stamp = new Date().toISOString().replace(/[:.]/g, '-').slice(0, 19)
const OUT = join(ROOT, 'tests/e2e-cdp/artifacts', stamp)

const args = process.argv.slice(2)
const shouldLaunch = args.includes('--launch')
const only = args.filter((a) => !a.startsWith('--'))

function makeCtx(app, sc, outDir) {
  const steps = []
  const shots = []
  const errBase = app.errors.length
  return {
    app,
    outDir,
    get hub() {
      return app.windows.get('hub')
    },
    async window(label, opt) {
      await app.discover()
      return app.window(label, opt)
    },
    async refresh() {
      return app.discover()
    },
    /** 记一步结论 */
    step(name, ok, detail = '') {
      steps.push({ name, ok, detail })
      console.log(`    ${ok ? '✓' : '✗'} ${name}${detail ? ` — ${detail}` : ''}`)
      return ok
    },
    /** 截图（自动落到场景目录） */
    async shot(win, name) {
      const p = join(outDir, `${name}.png`)
      await screenshot(win.cdp, p)
      shots.push(`${name}.png`)
      return p
    },
    /** 等文本出现 */
    async waitText(win, text, opt) {
      return app.waitForText(win, text, opt)
    },
    /** 本场景新增的 console 错误（不含之前场景遗留） */
    get newErrors() {
      return app.errors.slice(errBase)
    },
    result: { name: sc.name, title: sc.title, steps, shots, error: null, durationMs: 0 },
  }
}

async function main() {
  await mkdir(OUT, { recursive: true })
  const app = new App({ log: (l) => console.log(l) })
  const results = []
  const t0 = Date.now()

  try {
    await app.start({ launch: shouldLaunch })
    console.log(`\nWebView2: ${app.browser}`)
    console.log(`窗口: ${[...app.windows.keys()].join(', ')}\n`)

    let files = (await readdir(SCENARIO_DIR)).filter((f) => f.endsWith('.mjs')).sort()
    if (only.length) files = files.filter((f) => only.some((o) => f.includes(o)))
    if (!files.length) throw new Error(`没有匹配的场景（${SCENARIO_DIR}）`)

    for (const file of files) {
      const mod = await import(pathToFileURL(join(SCENARIO_DIR, file)).href)
      const sc = mod.default
      console.log(`\n━━━ ${sc.name} — ${sc.title} ━━━`)
      const outDir = join(OUT, sc.name)
      await mkdir(outDir, { recursive: true })
      const ctx = makeCtx(app, sc, outDir)
      const start = Date.now()
      try {
        await sc.run(ctx)
        ctx.result.error = null
      } catch (e) {
        ctx.result.error = e.message
        ctx.step('场景执行', false, e.message.split('\n')[0])
        // 失败也留证据
        const hub = app.windows.get('hub')
        if (hub) await screenshot(hub.cdp, join(outDir, '99-failure.png')).catch(() => {})
        console.error(`    [FATAL] ${e.message}`)
      }
      ctx.result.durationMs = Date.now() - start
      ctx.result.consoleErrors = ctx.newErrors
      results.push(ctx.result)
    }
  } finally {
    await app.stop()
  }

  // ── 汇总 ──
  const totalMs = Date.now() - t0
  const failed = results.filter((r) => r.error || r.steps.some((s) => !s.ok))
  const allErrors = results.flatMap((r) => r.consoleErrors ?? [])

  const md = []
  md.push(`# E2E 真机测试报告`)
  md.push('')
  md.push(`- 时间：${new Date().toLocaleString('zh-CN')}`)
  md.push(`- WebView2：${app.browser ?? 'unknown'}`)
  md.push(`- 场景：${results.length} 个，失败 ${failed.length} 个`)
  md.push(`- 耗时：${(totalMs / 1000).toFixed(1)}s`)
  md.push(`- 前端异常：${allErrors.length}`)
  md.push('')
  md.push('## 结果')
  md.push('')
  md.push('| 场景 | 结论 | 步骤 | 耗时 |')
  md.push('|---|---|---|---|')
  for (const r of results) {
    const ok = !r.error && r.steps.every((s) => s.ok)
    md.push(`| ${r.title} | ${ok ? '✅ 通过' : '❌ 失败'} | ${r.steps.filter((s) => s.ok).length}/${r.steps.length} | ${(r.durationMs / 1000).toFixed(1)}s |`)
  }
  md.push('')
  for (const r of results) {
    md.push(`### ${r.title}`)
    if (r.error) md.push(`> ❌ ${r.error.split('\n')[0]}`)
    md.push('')
    for (const s of r.steps) md.push(`- ${s.ok ? '✅' : '❌'} ${s.name}${s.detail ? ` — ${s.detail}` : ''}`)
    if (r.shots.length) md.push(`- 截图：${r.shots.join('、')}`)
    if (r.consoleErrors?.length) {
      md.push(`- ⚠️ 前端异常 ${r.consoleErrors.length} 条：`)
      for (const e of r.consoleErrors.slice(0, 5)) md.push(`  - \`${String(e.text).slice(0, 200)}\``)
    }
    md.push('')
  }

  await writeFile(join(OUT, 'summary.md'), md.join('\n'), 'utf8')
  await writeFile(join(OUT, 'summary.json'), JSON.stringify({ stamp, totalMs, results, consoleErrors: allErrors }, null, 2), 'utf8')

  console.log(`\n━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━`)
  console.log(`场景 ${results.length} 个 / 失败 ${failed.length} 个 / 前端异常 ${allErrors.length} 条`)
  console.log(`耗时 ${(totalMs / 1000).toFixed(1)}s`)
  console.log(`产物 ${OUT}`)
  if (failed.length) process.exitCode = 1
}

main().catch((e) => {
  console.error(`[FATAL] ${e.message}`)
  process.exitCode = 1
})
