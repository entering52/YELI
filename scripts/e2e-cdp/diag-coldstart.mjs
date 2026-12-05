/**
 * 冷启动空数据期诊断
 *
 * 现象：冷启动后首屏显示「已陪伴 0 日 / 记忆 0 条 / 亲密度 Lv.1」，背景图也不加载，
 *       数十秒后才填入真实值。
 *
 * 做法：从 spawn 那一刻开始计时，每 400ms 采样一次首屏，
 *       同时读 DEV 构建埋的 performance.measure（initDB / loadData 等），
 *       把「空白期」定位到具体阶段。
 *
 * 用法：node scripts/e2e-cdp/diag-coldstart.mjs
 */
import { spawn } from 'node:child_process'
import { join } from 'node:path'
import { writeFile, mkdir } from 'node:fs/promises'
import { waitForPort, waitForTarget, attach } from './cdp.mjs'

const ROOT = new URL('../../', import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, '$1')
const OUT = join(ROOT, 'tests/e2e-cdp/artifacts/coldstart')
const PORT = 9223 // 换端口，避免撞上手工起的实例
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

const timeline = []
const mark = (label, extra = {}) => {
  const row = { t: Date.now() - T0, label, ...extra }
  timeline.push(row)
  console.log(`  +${String(row.t).padStart(6)}ms  ${label}${extra.detail ? `  ${extra.detail}` : ''}`)
}

const T0 = Date.now()

async function main() {
  await mkdir(OUT, { recursive: true })
  const prod = process.argv.includes('--prod')
  console.log(`冷启动诊断（${prod ? '生产构建 exe，不依赖 vite' : 'spawn tauri dev'}）...\n`)

  const dev = prod
    ? spawn(join(ROOT, 'src-tauri/target/debug/yeli.exe'), [], {
        cwd: ROOT,
        env: { ...process.env, WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${PORT}` },
        stdio: ['ignore', 'pipe', 'pipe'],
      })
    : spawn('npm', ['run', 'tauri', 'dev'], {
        cwd: ROOT,
        shell: true,
        env: {
          ...process.env,
          WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${PORT}`,
        },
        stdio: ['ignore', 'pipe', 'pipe'],
      })
  let devLog = ''
  const collect = (b) => {
    devLog += b.toString()
  }
  dev.stdout.on('data', collect)
  dev.stderr.on('data', collect)

  try {
    await waitForPort(PORT, { timeoutMs: 300000 })
    mark('CDP 端口就绪')

    // 不能取第一个 page target：WebView2 会先给一个 about:blank 的临时 target，
    // 真正的 hub 要等它导航到 devUrl 才算数（踩过：连错 target 会一直读到空页面）
    const target = await waitForTarget(
      PORT,
      (t) =>
        t.type === 'page' &&
        // dev 走 devUrl，生产构建走自定义协议 tauri.localhost —— 两种都要认
        /tauri\.localhost|localhost:1420/.test(t.url) &&
        !t.url.includes('splash'),
      { timeoutMs: 90000 }
    )
    mark('hub target 就绪', { detail: target.url })

    const ctx = await attach(target, { log: () => {} })
    const cdp = ctx.cdp

    // 采样首屏，直到状态卡填入真实值或超时
    let firstApp = null
    let firstDays = null
    let firstBg = null
    const samples = []
    const deadline = Date.now() + 120000
    while (Date.now() < deadline) {
      const s = await cdp
        .eval(`(() => {
          const t = document.body?.innerText || '';
          const days = (t.match(/已陪伴\\s*(\\d+)\\s*日/) || [])[1] ?? null;
          const mem = (t.match(/记忆\\s*(\\d+)\\s*条/) || [])[1] ?? null;
          const appLen = document.querySelector('#app')?.innerHTML.length ?? 0;
          // 背景层：找带 background-image 的最大元素
          let bgLen = 0, bgUrl = '';
          for (const el of document.querySelectorAll('div,img')) {
            const st = getComputedStyle(el);
            const bi = st.backgroundImage;
            if (bi && bi !== 'none' && bi.includes('url')) {
              const r = el.getBoundingClientRect();
              if (r.width * r.height > bgLen) { bgLen = r.width * r.height; bgUrl = bi.slice(0, 80); }
            }
            if (el.tagName === 'IMG' && el.naturalWidth > 0) {
              const r = el.getBoundingClientRect();
              if (r.width * r.height > bgLen) { bgLen = r.width * r.height; bgUrl = el.src.slice(0, 80); }
            }
          }
          return { appLen, days, mem, bgUrl, bodyLen: t.length, ready: document.readyState };
        })()`)
        .catch(() => null)

      if (s) {
        samples.push({ t: Date.now() - T0, ...s })
        if (!firstApp && s.appLen > 0) { firstApp = Date.now() - T0; mark('#app 已挂载', { detail: `${s.appLen} 字` }) }
        if (!firstDays && s.days && s.days !== '0') { firstDays = Date.now() - T0; mark('状态卡首次出现非零天数', { detail: `${s.days} 日` }) }
        if (!firstBg && s.bgUrl) { firstBg = Date.now() - T0; mark('背景图首次加载', { detail: s.bgUrl }) }
        if (firstDays && firstBg) break
      }
      await sleep(400)
    }

    // 读 DEV 埋点
    const measures = await cdp
      .eval(`performance.getEntriesByType('measure').map(m => ({ name: m.name, ms: Math.round(m.duration) }))`)
      .catch(() => [])

    const nav = await cdp
      .eval(`(() => { const n = performance.getEntriesByType('navigation')[0]; return n ? { domContentLoaded: Math.round(n.domContentLoadedEventEnd), load: Math.round(n.loadEventEnd) } : null; })()`)
      .catch(() => null)

    console.log('\n── performance.measure ──')
    if (measures.length) measures.forEach((m) => console.log(`  ${m.name}: ${m.ms}ms`))
    else console.log('  （无埋点，可能不是 DEV 构建）')
    if (nav) console.log(`  navigation: DOMContentLoaded ${nav.domContentLoaded}ms / load ${nav.load}ms`)

    console.log('\n── 结论 ──')
    console.log(`  #app 挂载：${firstApp ?? '未'} ms`)
    console.log(`  状态卡非零：${firstDays ?? '超时未出现'} ms`)
    console.log(`  背景图加载：${firstBg ?? '超时未出现'} ms`)
    if (firstDays && firstApp) console.log(`  ⇒ 空白期（挂载→有数据）≈ ${((firstDays - firstApp) / 1000).toFixed(1)}s`)

    await writeFile(
      join(OUT, 'coldstart.json'),
      JSON.stringify({ t0: T0, firstApp, firstDays, firstBg, measures, nav, timeline, samples: samples.slice(0, 200) }, null, 2),
      'utf8'
    )
    await writeFile(join(OUT, 'dev.log'), devLog, 'utf8')
    console.log(`\n产物：${OUT}`)
  } finally {
    spawn('taskkill', ['/PID', String(dev.pid), '/T', '/F'], { stdio: 'ignore' })
    await sleep(800)
  }
}

main().catch((e) => {
  console.error(`[FATAL] ${e.message}`)
  process.exitCode = 1
})
