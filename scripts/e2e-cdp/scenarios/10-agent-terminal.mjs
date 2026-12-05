/**
 * 场景 10 — Agent 空间终端真执行
 *
 * 验的不是「终端面板在」，而是「PTY 链路通」：
 *   点终端 → 聚焦 → 输入 echo 命令 → 回车 → 输出里出现回显标记。
 *
 * xterm 的输入走隐藏 textarea（.xterm-helper-textarea），键盘事件必须走 Input.dispatchKeyEvent，
 * 直接改 value 不会触发 PTY 写入。
 */
import { click, clickText } from '../cdp.mjs'

const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const MARK = 'E2E_PTY_OK_7731'

async function termText(cdp) {
  // xterm 的可见文本在 .xterm-rows（DOM 渲染层）或 accessibility 层，两者取其一
  return cdp.eval(`(() => {
    const rows = document.querySelector('.xterm-rows');
    if (rows) return rows.innerText;
    const acc = document.querySelector('.xterm-accessibility');
    if (acc) return acc.innerText;
    return document.body.innerText;
  })()`)
}

/**
 * 按行读取终端。判「命令真的执行了」必须用整行相等：
 * 命令行是 `echo MARK`，执行结果是独占一行的 `MARK`。
 * ⚠️ 不能数标记出现次数——xterm 会把长命令折行（`echo E2E_P` / `TY_OK_7731`），
 *    折行后命令行里的标记就断了，计数会误判成「没执行」（踩过）。
 */
async function termLines(cdp) {
  return cdp.eval(`(() => {
    const rows = document.querySelector('.xterm-rows');
    if (rows) return [...rows.children].map(d => (d.innerText || '').trim());
    return document.body.innerText.split('\\n').map(s => s.trim());
  })()`)
}

const hasExactLine = (lines, text) => lines.some((l) => l === text)

async function pressEnter(cdp) {
  const base = { key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13, nativeVirtualKeyCode: 13 }
  await cdp.send('Input.dispatchKeyEvent', { type: 'rawKeyDown', ...base })
  await cdp.send('Input.dispatchKeyEvent', { type: 'char', text: '\r', ...base })
  await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', ...base })
}

export default {
  name: '10-agent-terminal',
  title: 'Agent 空间：终端真执行命令',
  async run(ctx) {
    let a = ctx.app.windows.get('agent-space')
    if (!a) {
      const hub = await ctx.window('hub')
      await clickText(hub.cdp, 'Agent 空间', { settleMs: 1500 })
      a = await ctx.window('agent-space', { timeoutMs: 12000 })
    }
    await ctx.app.waitFor(a, () => a.cdp.eval(`document.body.innerText.length > 20`), {
      timeoutMs: 15000,
      label: 'Agent 空间渲染',
    })

    // 进终端页签
    const hasTermTab = await a.cdp.eval(`[...document.querySelectorAll('button')].some(b => b.innerText.trim() === '终端')`)
    ctx.step('存在「终端」页签', hasTermTab)
    if (hasTermTab) await clickText(a.cdp, '终端', { settleMs: 1500 })

    // 等 xterm 出现
    await ctx.app.waitFor(a, () => a.cdp.eval(`!!document.querySelector('.xterm')`), { timeoutMs: 15000, label: 'xterm 挂载' })
    const dims = await a.cdp.eval(`(() => {
      const x = document.querySelector('.xterm');
      const r = x.getBoundingClientRect();
      return { w: Math.round(r.width), h: Math.round(r.height), hasHelper: !!document.querySelector('.xterm-helper-textarea') };
    })()`)
    ctx.step('终端已挂载', dims.w > 50 && dims.h > 20, `${dims.w}x${dims.h}，helper textarea ${dims.hasHelper ? '在' : '缺'}`)

    const before = await termText(a.cdp)
    ctx.step('终端有初始输出', before.length > 10, `${before.length} 字：${before.replace(/\s+/g, ' ').slice(0, 60)}`)

    // 聚焦终端（点屏幕中央偏上，避免点到输出区滚动条）
    await click(a.cdp, '.xterm-screen', { settleMs: 300 }).catch(async () => {
      await click(a.cdp, '.xterm', { settleMs: 300 })
    })
    const focused = await a.cdp.eval(`document.activeElement?.className ?? ''`)
    ctx.step('焦点进入终端输入区', /xterm-helper-textarea/.test(focused), focused.slice(0, 50))

    // 输入命令
    const cmd = `echo ${MARK}`
    await a.cdp.send('Input.insertText', { text: cmd })
    await sleep(300)
    await pressEnter(a.cdp)

    // 等执行结果：标记独占一行
    let got = false
    const t0 = Date.now()
    while (Date.now() - t0 < 12000) {
      await sleep(400)
      if (hasExactLine(await termLines(a.cdp), MARK)) {
        got = true
        break
      }
    }
    const after = await termText(a.cdp)
    const echoSeen = after.includes(MARK)
    ctx.step('命令文本已回显', echoSeen)
    ctx.step('命令被执行（结果独占一行）', got, `耗时 ${((Date.now() - t0) / 1000).toFixed(1)}s`)
    ctx.step('终端输出有增长', after.length > before.length, `${before.length} → ${after.length} 字`)
    await ctx.shot(a, '01-terminal-exec')

    // 再跑一条，确认可连续执行（不是一次性假象）
    await a.cdp.send('Input.insertText', { text: 'echo SECOND_RUN' })
    await sleep(200)
    await pressEnter(a.cdp)
    let second = false
    const t1 = Date.now()
    while (Date.now() - t1 < 10000) {
      await sleep(400)
      if (hasExactLine(await termLines(a.cdp), 'SECOND_RUN')) {
        second = true
        break
      }
    }
    ctx.step('可连续执行第二条命令', second)
    await ctx.shot(a, '02-terminal-second')

    ctx.step('前端异常', ctx.newErrors.length === 0, `${ctx.newErrors.length} 条`)
  },
}
