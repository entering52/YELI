/**
 * 探针：一次验证四件事
 *   ① 真机拉起（tauri dev，非 mock）  ② CDP 截图  ③ 真实鼠标点击  ④ console + Rust 日志双路采集
 *
 * 用法:
 *   node scripts/e2e-cdp/probe.mjs            复用已运行实例（推荐，先手动 npm run tauri dev）
 *   node scripts/e2e-cdp/probe.mjs --launch   自己拉起
 */
import { join } from 'node:path'
import { mkdir, writeFile } from 'node:fs/promises'
import { App } from './harness.mjs'
import { screenshot, clickText, listClickables, rectOf } from './cdp.mjs'

const ROOT = new URL('../../', import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, '$1')
const stamp = new Date().toISOString().replace(/[:.]/g, '-').slice(0, 19)
const OUT = join(ROOT, 'tests/e2e-cdp/artifacts', stamp)
const shouldLaunch = process.argv.includes('--launch')

const app = new App({ log: (l) => console.log(l) })
const steps = []
const step = (name, ok, detail = '') => {
  steps.push({ name, ok, detail })
  console.log(`  ${ok ? '✓' : '✗'} ${name}${detail ? ` — ${detail}` : ''}`)
}

try {
  await mkdir(OUT, { recursive: true })

  console.log(`\n=== 启动 ===`)
  await app.start({ launch: shouldLaunch })
  console.log(`  WebView2: ${app.browser}`)

  const labels = [...app.windows.keys()]
  console.log(`  窗口: ${labels.join(', ')}`)
  step('连接真机 + 识别窗口', labels.includes('hub'), `${labels.length} 个窗口`)

  // ── 1. hub 截图 + 清点 ──
  console.log(`\n=== 1. hub 窗口 ===`)
  const hub = await app.window('hub')
  await screenshot(hub.cdp, join(OUT, '01-hub.png'))
  const hubText = await hub.cdp.eval(`document.body.innerText.replace(/\\s+/g,' ').slice(0,200)`)
  const hubClickables = await listClickables(hub.cdp, { limit: 30 })
  console.log(`  文本: ${hubText}`)
  console.log(`  可点元素 ${hubClickables.length} 个:`)
  hubClickables.forEach((c, i) => console.log(`    [${i}] ${c.tag} "${c.text}" ${c.w}x${c.h}`))
  step('hub 截图', true, '01-hub.png')

  // ── 2. 真实点击导航 ──
  console.log(`\n=== 2. 点击「聊天室」===`)
  let chat = app.windows.get('chat-room')
  if (!chat) {
    await clickText(hub.cdp, '聊天室', { settleMs: 1200 })
    chat = await app.window('chat-room', { timeoutMs: 8000 })
  }
  await screenshot(chat.cdp, join(OUT, '02-chat-room.png'))
  const chatText = await chat.cdp.eval(`document.body.innerText.replace(/\\s+/g,' ').slice(0,200)`)
  console.log(`  chat-room 文本: ${chatText}`)
  step('真实鼠标点击 → 打开聊天室窗口', chatText.length > 10, '02-chat-room.png')

  // ── 3. 输入（不发送，避免触发真实 LLM 计费） ──
  console.log(`\n=== 3. 模拟输入 ===`)
  const inputs = await chat.cdp.eval(`(() => {
    return [...document.querySelectorAll('textarea,input[type=text],[contenteditable=true]')]
      .map(el => { const r = el.getBoundingClientRect();
        return { tag: el.tagName.toLowerCase(), ph: el.placeholder || '', w: Math.round(r.width), h: Math.round(r.height) };
      }).filter(o => o.w > 0 && o.h > 0);
  })()`)
  console.log(`  可见输入框: ${JSON.stringify(inputs)}`)
  let typedOk = false
  if (inputs.length) {
    const sel = await chat.cdp.eval(`(() => {
      const el = [...document.querySelectorAll('textarea,input[type=text],[contenteditable=true]')]
        .find(e => { const r = e.getBoundingClientRect(); return r.width > 0 && r.height > 0; });
      if (!el) return null;
      el.setAttribute('data-e2e-input', '1');
      return '[data-e2e-input="1"]';
    })()`)
    if (sel) {
      await rectOf(chat.cdp, sel)
      await chat.cdp.send('Input.insertText', { text: 'E2E 探针输入' }).catch(() => {})
      // insertText 需要焦点：先点一下
      const r = await rectOf(chat.cdp, sel)
      await chat.cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: r.cx, y: r.cy, button: 'left', clickCount: 1 })
      await chat.cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: r.cx, y: r.cy, button: 'left', clickCount: 1 })
      await chat.cdp.send('Input.insertText', { text: 'E2E 探针输入' })
      await new Promise((r) => setTimeout(r, 400))
      const val = await chat.cdp.eval(`(() => {
        const el = document.querySelector('[data-e2e-input="1"]');
        return (el.value ?? el.innerText ?? '').slice(0, 40);
      })()`)
      console.log(`  输入框当前值: "${val}"`)
      typedOk = val.includes('E2E')
      // 清空，别留脏数据
      await chat.cdp.eval(`(() => {
        const el = document.querySelector('[data-e2e-input="1"]');
        if (!el) return;
        if ('value' in el && el.tagName !== 'DIV') { el.value = ''; el.dispatchEvent(new Event('input', { bubbles: true })); }
        else { el.innerText = ''; el.dispatchEvent(new Event('input', { bubbles: true })); }
      })()`)
    }
  }
  await screenshot(chat.cdp, join(OUT, '03-chat-input.png'))
  step('模拟输入文本', typedOk, '03-chat-input.png')

  // ── 4. 观测通道 ──
  console.log(`\n=== 4. 观测通道 ===`)
  const feLines = app.timeline.filter((t) => t.source === 'fe')
  const errs = app.errors
  console.log(`  前端 console: ${feLines.length} 行`)
  feLines.slice(0, 15).forEach((l) => console.log(`    [${l.label}] ${l.text.slice(0, 150)}`))
  console.log(`  前端异常: ${errs.length}`)
  errs.slice(0, 10).forEach((e) => console.log(`    [${e.label}] ${String(e.text).slice(0, 200)}`))
  console.log(`  Rust 日志: ${app.rustLog.length} 行`)
  app.rustLog.slice(0, 12).forEach((l) => console.log(`    ${l.text.slice(0, 170)}`))
  step('console 采集', feLines.length > 0, `${feLines.length} 行`)
  step('Rust 日志采集', app.rustLog.length > 0, `${app.rustLog.length} 行`)

  // ── 报告 ──
  const report = {
    stamp,
    browser: app.browser,
    windows: [...app.windows.keys()],
    steps,
    hub: { text: hubText, clickables: hubClickables },
    chatRoom: { text: chatText, inputs },
    console: feLines,
    errors: errs,
    rustLog: app.rustLog,
    screenshots: ['01-hub.png', '02-chat-room.png', '03-chat-input.png'],
  }
  await writeFile(join(OUT, 'report.json'), JSON.stringify(report, null, 2), 'utf8')

  const failed = steps.filter((s) => !s.ok)
  console.log(`\n=== ${failed.length ? `FAILED (${failed.length})` : '全部通过'} ===`)
  console.log(`产物: ${OUT}`)
  if (failed.length) process.exitCode = 1
} catch (e) {
  console.error(`\n[FATAL] ${e.message}`)
  if (app.windows.size) {
    const hub = app.windows.get('hub')
    if (hub) await screenshot(hub.cdp, join(OUT, '99-fatal.png')).catch(() => {})
    console.error(`失败截图: 99-fatal.png`)
  }
  process.exitCode = 1
} finally {
  await app.stop()
}
