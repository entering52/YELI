/**
 * 真机 E2E 测试宿主
 *
 * 把「夜璃」以可调试状态拉起来，并给出三路观测通道：
 *   ① 前端 console / 未捕获异常  ← CDP Runtime 域（按窗口 label 分开记）
 *   ② Rust 侧日志                ← 子进程 stderr（tracing 人读层）
 *   ③ 屏幕像素                   ← CDP Page.captureScreenshot（按窗口截图）
 *
 * ⚠️ 必须经 `tauri dev` 启动，不能裸跑 target/debug/yeli.exe：
 *    裸跑时 Tauri 的 cfg(dev) 不成立，窗口会静默停在 about:blank
 *    （Page.getNavigationHistory 只有一条 about:blank，说明导航从未发起）。
 *
 * ⚠️ 窗口 label 只能从页面内取：所有 target 的 URL 都一样，
 *    `window.__TAURI_INTERNALS__.metadata.currentWindow.label` 是唯一可靠来源。
 */
import { spawn } from 'node:child_process'
import { existsSync } from 'node:fs'
import { join } from 'node:path'
import { waitForPort, waitForTarget, listTargets, attach } from './cdp.mjs'

const ROOT = new URL('../../', import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, '$1')
export const CDP_PORT = 9222

const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

async function portAlive(port) {
  const { connect } = await import('node:net')
  const probe = (host) =>
    new Promise((resolve) => {
      const sock = connect({ port, host })
      const done = (v) => {
        sock.destroy()
        resolve(v)
      }
      sock.once('connect', () => done(true))
      sock.once('error', () => done(false))
      sock.setTimeout(600, () => done(false))
    })
  const [v4, v6] = await Promise.all([probe('127.0.0.1'), probe('::1')])
  return v4 || v6
}

function pipeLines(stream, sink) {
  let buf = ''
  stream.setEncoding('utf8')
  stream.on('data', (chunk) => {
    buf += chunk
    const lines = buf.split(/\r?\n/)
    buf = lines.pop() ?? ''
    for (const line of lines) if (line.trim()) sink(line)
  })
}

/** 从页面内读 Tauri 窗口 label */
const LABEL_EXPR = `window.__TAURI_INTERNALS__?.metadata?.currentWindow?.label ?? null`

export class App {
  constructor({ log = () => {}, quiet = false } = {}) {
    this.log = log
    this.quiet = quiet
    /** 统一时间线：{ ts, source: 'fe'|'rust'|'vite', label?, level?, text } */
    this.timeline = []
    this.children = []
    this.owned = false
    this.windows = new Map() // label -> { cdp, target, console, errors, label }
  }

  #record(entry) {
    this.timeline.push(entry)
    if (this.quiet) return
    const tag = entry.source === 'rust' ? '[rust]' : entry.source === 'vite' ? '[vite]' : `[fe:${entry.label}]`
    this.log(`  ${tag} ${entry.text}`)
  }

  // ─────────────────────────────── 生命周期 ───────────────────────────────

  /**
   * @param {object} opt
   * @param {boolean} opt.launch  9222 已就绪时是否复用现有实例（默认复用）
   * @param {number}  opt.timeoutMs 等 CDP 就绪的总超时（tauri dev 首次可能编译数分钟）
   */
  async start({ launch = true, timeoutMs = 240000, waitForMount = true } = {}) {
    if (await portAlive(CDP_PORT)) {
      this.log(`复用已在运行的实例（CDP ${CDP_PORT}）`)
      this.owned = false
    } else {
      if (!launch) throw new Error(`CDP ${CDP_PORT} 未就绪，且 launch=false`)
      await this.#launchDev(timeoutMs)
      this.owned = true
    }

    const version = await waitForPort(CDP_PORT, { timeoutMs: 30000 })
    this.browser = version.Browser ?? 'WebView2'

    // 等 hub 出现（hub 是主窗口，其它窗口由它拉起）。页面加载中 label 还读不到，需要轮询
    await waitForTarget(CDP_PORT, (t) => t.type === 'page', { timeoutMs })
    const deadline = Date.now() + timeoutMs
    while (Date.now() < deadline) {
      await this.discover()
      if (this.windows.has('hub')) break
      await sleep(400)
    }
    if (!this.windows.has('hub')) {
      throw new Error(`hub 窗口未出现（等 ${timeoutMs}ms），现有: ${[...this.windows.keys()].join(', ') || '无'}`)
    }

    if (waitForMount) {
      const hub = this.windows.get('hub')
      if (!hub) throw new Error(`没找到 hub 窗口，现有: ${[...this.windows.keys()].join(', ')}`)
      await this.waitFor(
        hub,
        () => hub.cdp.eval(`!!document.querySelector('#app')?.innerHTML && document.body.innerText.length > 20`),
        { timeoutMs: 30000, label: 'hub 挂载' }
      )
    }
    return this
  }

  async #launchDev(timeoutMs) {
    if (!existsSync(join(ROOT, 'node_modules/.bin/tauri.cmd')) && !existsSync(join(ROOT, 'node_modules/@tauri-apps/cli'))) {
      throw new Error('未安装 @tauri-apps/cli，先 npm install')
    }
    this.log('启动 tauri dev（首次会编译，可能数分钟）...')
    const dev = spawn('npm', ['run', 'tauri', 'dev'], {
      cwd: ROOT,
      shell: true,
      env: {
        ...process.env,
        // 只加调试端口。不要加 --no-proxy-server 等，已验证非必需且会污染环境
        WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${CDP_PORT}`,
        RUST_BACKTRACE: '1',
      },
      stdio: ['ignore', 'pipe', 'pipe'],
    })
    this.children.push(dev)
    this.devProc = dev

    // tauri dev 的 stdout 混了 vite / cargo / app 三类输出，按特征分流
    const route = (line) => {
      if (/^\s*(VITE|➜|Compiling|Finished|Building|warning:|error\[)/.test(line) || /cargo|vite/i.test(line)) {
        this.#record({ ts: Date.now(), source: 'vite', text: line })
      } else if (/\d{4}-\d{2}-\d{2}T\d{2}:\d{2}/.test(line) || /INFO|WARN|ERROR/.test(line)) {
        this.#record({ ts: Date.now(), source: 'rust', text: line })
      } else {
        this.#record({ ts: Date.now(), source: 'vite', text: line })
      }
    }
    pipeLines(dev.stdout, route)
    pipeLines(dev.stderr, route)
    dev.on('exit', (code) => this.log(`  [dev] tauri dev 退出 code=${code}`))
  }

  // ─────────────────────────────── 窗口发现 ───────────────────────────────

  /** 连接所有 page target，按页面内 label 建索引。label 读不到的（页面未注入）跳过，下次再来 */
  async discover() {
    const pages = (await listTargets(CDP_PORT)).filter((t) => t.type === 'page')
    for (const t of pages) {
      if ([...this.windows.values()].some((w) => w.target.id === t.id)) continue
      // ctx 在 attach 返回后才存在，但 console 事件可能在 label 解析前就到达 ⇒ 用 let 闭包延迟取
      let ctx
      ctx = await attach(t, {
        log: (line) => this.#record({ ts: Date.now(), source: 'fe', label: ctx?.label ?? '?', text: line }),
      })
      ctx.target = t
      let label = await ctx.cdp.eval(LABEL_EXPR).catch(() => null)
      if (!label && t.url.includes('splash')) label = 'splash'
      if (!label) {
        // 页面还没注入 Tauri 上下文（还在加载），先断开，下一轮重试
        ctx.cdp.close()
        continue
      }
      ctx.label = label
      this.windows.set(label, ctx)
      this.#record({ ts: Date.now(), source: 'fe', label, text: `窗口就绪 :: ${t.url}` })
    }
    return [...this.windows.keys()]
  }

  /** 取某个窗口的上下文（不存在则等待其出现） */
  async window(label, { timeoutMs = 15000 } = {}) {
    if (this.windows.has(label)) return this.windows.get(label)
    const deadline = Date.now() + timeoutMs
    while (Date.now() < deadline) {
      await this.discover()
      if (this.windows.has(label)) return this.windows.get(label)
      await sleep(400)
    }
    throw new Error(`窗口「${label}」未出现，现有: ${[...this.windows.keys()].join(', ')}`)
  }

  // ─────────────────────────────── 断言工具 ───────────────────────────────

  /** 轮询窗口内条件，超时抛错并附 DOM 摘要 */
  async waitFor(win, fn, { timeoutMs = 10000, intervalMs = 200, label = '条件' } = {}) {
    const deadline = Date.now() + timeoutMs
    let lastErr
    while (Date.now() < deadline) {
      try {
        if (await fn()) return true
      } catch (e) {
        lastErr = e
      }
      await sleep(intervalMs)
    }
    const snap = await win.cdp
      .eval(`({
        url: location.href, title: document.title, readyState: document.readyState,
        bodyLen: document.body.innerText.length,
        head: document.body.innerText.replace(/\\s+/g,' ').slice(0, 240),
      })`)
      .catch(() => null)
    throw new Error(`等待「${label}」超时 ${timeoutMs}ms\n窗口=${win.label}\n${JSON.stringify(snap, null, 2)}${lastErr ? `\n最后错误: ${lastErr.message}` : ''}`)
  }

  /** 等窗口文本包含指定片段 */
  async waitForText(win, text, opt = {}) {
    return this.waitFor(win, () => win.cdp.eval(`document.body.innerText.includes(${JSON.stringify(text)})`), {
      label: `文本「${text}」`,
      ...opt,
    })
  }

  /** 汇总所有窗口的 console 错误 */
  get errors() {
    return [...this.windows.values()].flatMap((w) => w.errors.map((e) => ({ ...e, label: w.label })))
  }

  get rustLog() {
    return this.timeline.filter((t) => t.source === 'rust')
  }

  /** 关掉自己拉起的实例（复用别人的不动） */
  async stop() {
    if (!this.owned) {
      for (const w of this.windows.values()) w.cdp.close()
      return
    }
    for (const child of this.children.reverse()) {
      if (child.exitCode != null) continue
      try {
        if (process.platform === 'win32') {
          spawn('taskkill', ['/PID', String(child.pid), '/T', '/F'], { stdio: 'ignore' })
        } else {
          child.kill('SIGTERM')
        }
      } catch {
        /* ignore */
      }
    }
    for (const w of this.windows.values()) w.cdp.close()
    await sleep(1000)
  }
}
