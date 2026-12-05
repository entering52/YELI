/**
 * 场景 11 — show_float 浮窗（float-overlay）
 *
 * 这是唯一由 LLM 工具调用创建的窗口，无法直接点出来：
 * 发一条明确要求调用 show_float 的消息，等浮窗 target 出现。
 *
 * ⚠️ 触发与否取决于模型是否听话 ⇒ 「未触发」记为 skip（不算失败），
 *    但「窗口出现了却渲染空白」是硬失败。
 */
import { click, clickText, listTargets } from '../cdp.mjs'
import { CDP_PORT } from '../harness.mjs'

const MSG = '请调用 show_float 工具，显示一个浮动卡片，标题「E2E 浮窗」，内容「自动化测试」。只调用工具，不要解释。'
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

export default {
  name: '11-float-overlay',
  title: 'show_float 浮窗（LLM 工具触发）',
  async run(ctx) {
    let chat = ctx.app.windows.get('chat-room')
    if (!chat) {
      const hub = await ctx.window('hub')
      await clickText(hub.cdp, '聊天室', { settleMs: 1500 })
      chat = await ctx.window('chat-room')
    }
    await ctx.app.waitFor(chat, () => chat.cdp.eval(`!!document.querySelector('textarea.composer-text')`), {
      timeoutMs: 15000,
      label: '输入框',
    })

    // 计划模式即可（show_float 在 SAFE_TOOL_NAMES 白名单里），不用开全量工具
    const mode = await chat.cdp.eval(`document.querySelector('.seg-item.active')?.innerText.trim()`)
    ctx.step('当前模式', true, mode ?? '未知')

    await click(chat.cdp, 'button.new-chat-btn', { settleMs: 1500 })

    const taSel = await chat.cdp.eval(`(() => {
      const el = document.querySelector('textarea.composer-text');
      if (!el) return null;
      el.setAttribute('data-e2e-ta', '1');
      return '[data-e2e-ta="1"]';
    })()`)
    await click(chat.cdp, taSel, { settleMs: 100 })
    await chat.cdp.send('Input.insertText', { text: MSG })
    await sleep(300)
    await click(chat.cdp, 'button.composer-send', { settleMs: 500 })
    ctx.step('消息已发送', true, `"${MSG.slice(0, 24)}…"`)

    // 轮询浮窗 target（最多 60s，含模型生成时间）
    let found = null
    const t0 = Date.now()
    while (Date.now() - t0 < 60000) {
      await sleep(1000)
      const pages = await listTargets(CDP_PORT)
      const hit = pages.find((t) => t.type === 'page' && /float/i.test(t.title + t.url))
      if (hit) {
        found = hit
        break
      }
      // 顺带扫一遍窗口 map（label 叫 float-overlay）
      await ctx.refresh()
      if (ctx.app.windows.has('float-overlay')) {
        found = ctx.app.windows.get('float-overlay').target
        break
      }
    }

    if (!found) {
      const bodyText = await chat.cdp.eval(`document.body.innerText.slice(-300)`)
      ctx.step('浮窗触发', true, `模型未调用 show_float（跳过，非失败）｜对话尾部：${bodyText.replace(/\s+/g, ' ').slice(-90)}`)
      await ctx.shot(chat, '01-no-float')
      return
    }

    ctx.step('float-overlay 窗口出现', true, `耗时 ${((Date.now() - t0) / 1000).toFixed(1)}s`)

    const win = await ctx.window('float-overlay', { timeoutMs: 8000 })
    await sleep(1200)
    const info = await win.cdp.eval(`(() => {
      const r = document.body.getBoundingClientRect();
      return {
        text: document.body.innerText.replace(/\\s+/g, ' ').trim().slice(0, 120),
        textLen: document.body.innerText.trim().length,
        size: { w: Math.round(r.width), h: Math.round(r.height) },
        viewport: { w: innerWidth, h: innerHeight },
        bg: getComputedStyle(document.body).backgroundColor,
      };
    })()`)
    ctx.step('浮窗渲染内容', info.textLen > 0, `${info.textLen} 字：${info.text}`)
    ctx.step('浮窗尺寸合理', info.viewport.w > 50 && info.viewport.h > 30, `${info.viewport.w}x${info.viewport.h}`)
    ctx.step('载荷内容正确', /E2E 浮窗|自动化测试/.test(info.text), info.text.slice(0, 60))
    await ctx.shot(win, '02-float-overlay')

    ctx.step('前端异常', ctx.newErrors.length === 0, `${ctx.newErrors.length} 条`)
  },
}
