/**
 * 极简 CDP (Chrome DevTools Protocol) 客户端
 *
 * 为什么不用 playwright/puppeteer：WebView2 的 CDP 与 Chromium 有细微差异，
 * connectOverCDP 常因协议版本协商失败。这里只用四个域（Runtime / Page / Input / Log），
 * 直接裸 WebSocket，node 22 自带，零依赖。
 */

/** 探测成功后记住可用 host（WebView2 通常 127.0.0.1，个别环境只绑 localhost） */
let RESOLVED_HOST = '127.0.0.1'
export const cdpHost = () => RESOLVED_HOST

/** 轮询等待 CDP HTTP 端点可访问 */
export async function waitForPort(port, { timeoutMs = 30000, intervalMs = 200 } = {}) {
  const deadline = Date.now() + timeoutMs
  while (Date.now() < deadline) {
    for (const host of ['127.0.0.1', 'localhost']) {
      try {
        const res = await fetch(`http://${host}:${port}/json/version`, {
          signal: AbortSignal.timeout(1000),
        })
        if (res.ok) {
          RESOLVED_HOST = host
          return await res.json()
        }
      } catch {
        /* 还没起来 */
      }
    }
    await new Promise((r) => setTimeout(r, intervalMs))
  }
  throw new Error(`CDP 端口 ${port} 在 ${timeoutMs}ms 内未就绪`)
}

/** 列出当前所有可调试 target（每个 Tauri 窗口 = 一个 page target） */
export async function listTargets(port) {
  const res = await fetch(`http://${RESOLVED_HOST}:${port}/json/list`)
  if (!res.ok) throw new Error(`/json/list 返回 ${res.status}`)
  return await res.json()
}

/** 等到出现满足条件的 target */
export async function waitForTarget(port, predicate, { timeoutMs = 40000, intervalMs = 300 } = {}) {
  const deadline = Date.now() + timeoutMs
  let last = []
  while (Date.now() < deadline) {
    last = await listTargets(port)
    const hit = last.find(predicate)
    if (hit) return hit
    await new Promise((r) => setTimeout(r, intervalMs))
  }
  throw new Error(
    `未等到目标 target。当前有 ${last.length} 个：\n` +
      last.map((t) => `  - [${t.type}] ${t.title} :: ${t.url}`).join('\n')
  )
}

export class CDP {
  #ws
  #nextId = 1
  #pending = new Map()
  #listeners = new Map()
  #closed = false

  constructor(ws) {
    this.#ws = ws
    ws.addEventListener('message', (ev) => this.#onMessage(ev))
    ws.addEventListener('close', () => {
      this.#closed = true
      for (const { reject } of this.#pending.values()) reject(new Error('CDP 连接已关闭'))
      this.#pending.clear()
    })
  }

  static async connect(wsUrl, { timeoutMs = 10000 } = {}) {
    const ws = new WebSocket(wsUrl)
    await new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error(`连接 ${wsUrl} 超时`)), timeoutMs)
      ws.addEventListener('open', () => {
        clearTimeout(timer)
        resolve()
      })
      ws.addEventListener('error', (e) => {
        clearTimeout(timer)
        reject(new Error(`连接失败: ${e.message || 'unknown'}`))
      })
    })
    return new CDP(ws)
  }

  #onMessage(ev) {
    let msg
    try {
      msg = JSON.parse(typeof ev.data === 'string' ? ev.data : '')
    } catch {
      return
    }
    if (msg.id != null) {
      const p = this.#pending.get(msg.id)
      if (!p) return
      this.#pending.delete(msg.id)
      if (msg.error) p.reject(new Error(`${p.method}: ${msg.error.message}`))
      else p.resolve(msg.result)
      return
    }
    if (msg.method) {
      for (const fn of this.#listeners.get(msg.method) ?? []) {
        try {
          fn(msg.params)
        } catch (e) {
          console.error('[cdp] listener 异常', e)
        }
      }
      for (const fn of this.#listeners.get('*') ?? []) fn(msg)
    }
  }

  send(method, params = {}, { timeoutMs = 20000 } = {}) {
    if (this.#closed) return Promise.reject(new Error('CDP 连接已关闭'))
    const id = this.#nextId++
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.#pending.delete(id)
        reject(new Error(`${method} 超时 ${timeoutMs}ms`))
      }, timeoutMs)
      this.#pending.set(id, {
        method,
        resolve: (v) => {
          clearTimeout(timer)
          resolve(v)
        },
        reject: (e) => {
          clearTimeout(timer)
          reject(e)
        },
      })
      this.#ws.send(JSON.stringify({ id, method, params }))
    })
  }

  on(method, fn) {
    if (!this.#listeners.has(method)) this.#listeners.set(method, [])
    this.#listeners.get(method).push(fn)
    return this
  }

  /** 在页面上下文求值，返回值直接可用 */
  async eval(expression, { awaitPromise = true, returnByValue = true } = {}) {
    const r = await this.send('Runtime.evaluate', {
      expression,
      awaitPromise,
      returnByValue,
      userGesture: true,
    })
    if (r.exceptionDetails) {
      const d = r.exceptionDetails
      throw new Error(`页面求值异常: ${d.exception?.description || d.text}`)
    }
    return r.result?.value
  }

  close() {
    try {
      this.#ws.close()
    } catch {
      /* ignore */
    }
  }
}

/** 打开一个 target 并开启采集域，返回 { cdp, console, errors } */
export async function attach(target, { log = () => {} } = {}) {
  const cdp = await CDP.connect(target.webSocketDebuggerUrl)
  const consoleLines = []
  const errors = []
  const netFailures = []

  await cdp.send('Runtime.enable')
  await cdp.send('Page.enable')
  await cdp.send('Log.enable').catch(() => {})

  cdp.on('Runtime.consoleAPICalled', (p) => {
    const text = (p.args ?? [])
      .map((a) => {
        if (a.value !== undefined) return typeof a.value === 'string' ? a.value : JSON.stringify(a.value)
        return a.description ?? a.type ?? '?'
      })
      .join(' ')
    const line = { level: p.type, text, ts: p.timestamp }
    consoleLines.push(line)
    log(`[${p.type}] ${text}`)
  })

  cdp.on('Runtime.exceptionThrown', (p) => {
    const d = p.exceptionDetails
    const line = {
      level: 'exception',
      text: d.exception?.description || d.text,
      url: d.url,
      line: d.lineNumber,
      ts: p.timestamp,
    }
    errors.push(line)
    log(`[exception] ${line.text}`)
  })

  cdp.on('Log.entryAdded', (p) => {
    const e = p.entry
    if (e.level === 'error') {
      errors.push({ level: 'log-error', text: e.text, url: e.url, ts: e.timestamp })
    }
    if (e.source === 'network' && e.level === 'error') {
      netFailures.push({ text: e.text, url: e.url })
    }
  })

  return { cdp, console: consoleLines, errors, netFailures }
}

/** 截当前 viewport（CDP 坐标 = CSS 像素，不受 DPI 缩放影响） */
export async function screenshot(cdp, filePath, { fullPage = false } = {}) {
  const { writeFile, mkdir } = await import('node:fs/promises')
  const { dirname } = await import('node:path')
  await mkdir(dirname(filePath), { recursive: true })
  const r = await cdp.send('Page.captureScreenshot', {
    format: 'png',
    captureBeyondViewport: fullPage,
  })
  await writeFile(filePath, Buffer.from(r.data, 'base64'))
  return filePath
}

/** 按 CSS 选择器取元素几何信息 */
export async function rectOf(cdp, selector) {
  return cdp.eval(`(() => {
    const el = document.querySelector(${JSON.stringify(selector)});
    if (!el) return null;
    const r = el.getBoundingClientRect();
    return {
      x: r.x, y: r.y, w: r.width, h: r.height,
      cx: r.x + r.width / 2, cy: r.y + r.height / 2,
      text: (el.innerText || el.value || el.getAttribute('aria-label') || '').slice(0, 60),
      visible: r.width > 0 && r.height > 0 && getComputedStyle(el).visibility !== 'hidden',
    };
  })()`)
}

/**
 * 真实鼠标点击：先取坐标，再派发 mouseMoved/Pressed/Released。
 * 走浏览器事件管线（而非 el.click()），所以能触发 hover 态、mousedown 监听、Vue 事件委托。
 * 元素在视口外时先 scrollIntoView —— 否则派发的坐标落在视口外，点击静默无效（踩过）。
 */
export async function click(cdp, selector, { settleMs = 300 } = {}) {
  let r = await rectOf(cdp, selector)
  if (!r) throw new Error(`找不到元素: ${selector}`)
  if (!r.visible) throw new Error(`元素不可见（尺寸为 0）: ${selector}`)

  const vp = await cdp.eval(`({ w: innerWidth, h: innerHeight })`)
  const outside = r.cx < 0 || r.cy < 0 || r.cx > vp.w || r.cy > vp.h
  if (outside) {
    await cdp.eval(`document.querySelector(${JSON.stringify(selector)})?.scrollIntoView({ block: 'center', inline: 'nearest' })`)
    await new Promise((res) => setTimeout(res, 250))
    r = await rectOf(cdp, selector)
    if (!r) throw new Error(`滚动后仍找不到元素: ${selector}`)
  }

  const base = { x: r.cx, y: r.cy, button: 'left', clickCount: 1 }
  await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: r.cx, y: r.cy })
  await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', ...base })
  await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', ...base })
  if (settleMs) await new Promise((res) => setTimeout(res, settleMs))
  return r
}

/** 输入文本：先聚焦元素，再逐字符派发（Vue v-model 依赖 input 事件） */
export async function type(cdp, selector, text, { settleMs = 200 } = {}) {
  const r = await rectOf(cdp, selector)
  if (!r) throw new Error(`找不到元素: ${selector}`)
  await click(cdp, selector, { settleMs: 80 })
  for (const ch of text) {
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', text: ch, key: ch })
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: ch })
  }
  if (settleMs) await new Promise((res) => setTimeout(res, settleMs))
  return r
}

/** 悬停（很多按钮只在 hover 时 display，直接点会"找不到元素"） */
export async function hover(cdp, selector, { settleMs = 350 } = {}) {
  const r = await rectOf(cdp, selector)
  if (!r) throw new Error(`找不到元素: ${selector}`)
  await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: r.cx, y: r.cy })
  if (settleMs) await new Promise((res) => setTimeout(res, settleMs))
  return r
}

/** 按可见文本点击（取「最深的精确匹配」元素，避免点到包裹层）。 */
export async function clickText(cdp, text, { settleMs = 400 } = {}) {
  const sel = await cdp.eval(`(() => {
    document.querySelectorAll('[data-e2e-hit]').forEach(e => e.removeAttribute('data-e2e-hit'));
    const wanted = ${JSON.stringify(text)};
    const all = [...document.querySelectorAll('button,[role=button],a,li,div,span,p')];
    const hits = all.filter(el => {
      const t = (el.innerText || '').replace(/\\s+/g, ' ').trim();
      if (t !== wanted) return false;
      const r = el.getBoundingClientRect();
      if (r.width <= 0 || r.height <= 0) return false;
      const st = getComputedStyle(el);
      return st.visibility !== 'hidden' && st.display !== 'none';
    });
    // 只保留最深的（没有更深的匹配元素包含在它里面）
    const deepest = hits.filter(el => !hits.some(o => o !== el && el.contains(o)));
    const el = deepest[0] || hits[0];
    if (!el) return null;
    el.setAttribute('data-e2e-hit', '1');
    return '[data-e2e-hit="1"]';
  })()`)
  if (!sel) throw new Error(`页面上找不到文本为「${text}」的可点元素`)
  return click(cdp, sel, { settleMs })
}

/** 页面上所有可见的可点元素（用于 UI 巡检/生成点击清单） */
export async function listClickables(cdp, { limit = 60 } = {}) {
  return cdp.eval(`(() => {
    const seen = new Set();
    return [...document.querySelectorAll('button,[role=button],a,input,textarea,[class*=btn],[class*=nav]')]
      .map(el => {
        const r = el.getBoundingClientRect();
        const text = (el.innerText || el.value || el.getAttribute('aria-label') || el.getAttribute('title') || '').replace(/\\s+/g,' ').trim();
        return { tag: el.tagName.toLowerCase(), text, cls: (el.className||'').toString().slice(0,60), w: Math.round(r.width), h: Math.round(r.height), x: Math.round(r.x), y: Math.round(r.y) };
      })
      .filter(o => o.w > 0 && o.h > 0 && (o.text || o.tag === 'input'))
      .filter(o => { const k = o.tag + '|' + o.text + '|' + o.x + ',' + o.y; if (seen.has(k)) return false; seen.add(k); return true; })
      .slice(0, ${limit});
  })()`)
}
