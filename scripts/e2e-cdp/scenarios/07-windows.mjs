/**
 * 场景 07 — 四个非主流程窗口
 *   deskpet      hub 开关打开，轻量透明窗，关即销毁
 *   console-room 设置 → 关于夜璃 → 「日志中心」
 *   anima-starmap 设置 → 记忆管理 → 数据管理 → 「记忆星图」（受 anima.starmap.enabled 控制显隐）
 *
 * 重点查一件事：桌宠窗口截图全白是「真没渲染」还是「CDP 截不到 WebGL」。
 */
import { click, clickText } from '../cdp.mjs'

const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

async function openSettings(ctx) {
  const s = ctx.app.windows.get('settings')
  if (s) return s
  const hub = await ctx.window('hub')
  await clickText(hub.cdp, '设置', { settleMs: 1500 })
  return ctx.window('settings', { timeoutMs: 12000 })
}

export default {
  name: '07-windows',
  title: '特殊窗口：桌宠 / 日志中心 / 记忆星图',
  async run(ctx) {
    // ─────────── A. 桌宠：查渲染真相 ───────────
    const hub = await ctx.window('hub')
    const on = await hub.cdp.eval(`!!document.querySelector('.deskpet-row .theme-toggle-thumb.on')`)
    if (!on) await click(hub.cdp, '.deskpet-row', { settleMs: 2000 })

    let pet = null
    try {
      pet = await ctx.window('deskpet', { timeoutMs: 10000 })
    } catch {
      /* 下面判 */
    }
    ctx.step('deskpet 窗口存在', !!pet)

    if (pet) {
      await sleep(1200) // 等 Live2D 首帧
      const dom = await pet.cdp.eval(`(() => {
        const cs = getComputedStyle(document.body);
        return {
          canvases: [...document.querySelectorAll('canvas')].map(c => ({ w: c.width, h: c.height, cls: (c.className||'').toString().slice(0,30) })),
          htmlLen: document.documentElement.outerHTML.length,
          bodyBg: cs.backgroundColor,
          bodyOpacity: cs.opacity,
          text: document.body.innerText.trim().slice(0, 80),
          imgs: document.querySelectorAll('img').length,
          svgs: document.querySelectorAll('svg').length,
          hasPixi: typeof window.PIXI !== 'undefined',
          viewport: { w: innerWidth, h: innerHeight, dpr: devicePixelRatio },
        };
      })()`)
      ctx.step('有 canvas 渲染面', dom.canvases.length > 0, JSON.stringify(dom.canvases))
      ctx.step(
        'canvas 尺寸有效',
        dom.canvases.every((c) => c.w > 10 && c.h > 10),
        dom.canvases.map((c) => `${c.w}x${c.h}`).join(', ')
      )
      ctx.step('DOM 已挂载', dom.htmlLen > 200, `html ${dom.htmlLen} 字 / body 背景 ${dom.bodyBg}`)
      ctx.step('视口尺寸', dom.viewport.w > 100, `${dom.viewport.w}x${dom.viewport.h} @${dom.viewport.dpr}x`)
      await ctx.shot(pet, '01-deskpet')

      // 用 canvas 自身的 toDataURL 取像素，绕开 CDP 截图对 WebGL 的限制
      const canvasPixel = await pet.cdp.eval(`(() => {
        const c = document.querySelector('canvas');
        if (!c) return { ok: false, why: 'no canvas' };
        try {
          const url = c.toDataURL('image/png');
          return { ok: true, len: url.length, head: url.slice(0, 30) };
        } catch (e) { return { ok: false, why: String(e).slice(0, 120) }; }
      })()`)
      ctx.step('canvas 可导出像素', canvasPixel.ok, canvasPixel.ok ? `${Math.round(canvasPixel.len / 1024)}KB` : canvasPixel.why)
    }

    // 关掉桌宠，避免挡住后续操作
    const stillOn = await hub.cdp.eval(`!!document.querySelector('.deskpet-row .theme-toggle-thumb.on')`)
    if (stillOn) {
      await click(hub.cdp, '.deskpet-row', { settleMs: 1500 })
      ctx.step('桌宠已关闭', !(await hub.cdp.eval(`!!document.querySelector('.deskpet-row .theme-toggle-thumb.on')`)))
    }

    // ─────────── B. 日志中心（console-room） ───────────
    const s = await openSettings(ctx)
    await ctx.app.waitFor(s, () => s.cdp.eval(`document.querySelectorAll('button.sidebar-item').length > 5`), {
      timeoutMs: 15000,
      label: '设置侧栏',
    })
    await clickText(s.cdp, '关于夜璃', { settleMs: 900 })
    const hasConsoleBtn = await s.cdp.eval(`[...document.querySelectorAll('button')].some(b => b.innerText.includes('日志中心'))`)
    ctx.step('关于页有「日志中心」按钮', hasConsoleBtn)
    if (hasConsoleBtn) {
      await clickText(s.cdp, '日志中心', { settleMs: 2000 })
      let con = null
      try {
        con = await ctx.window('console-room', { timeoutMs: 12000 })
      } catch {
        /* 判 */
      }
      ctx.step('console-room 窗口出现', !!con)
      if (con) {
        await sleep(1200)
        const info = await con.cdp.eval(`(() => ({
          textLen: document.body.innerText.length,
          head: document.body.innerText.replace(/\\s+/g,' ').slice(0, 160),
          rows: document.querySelectorAll('[class*=log],[class*=row],[class*=line]').length,
          canvases: document.querySelectorAll('canvas').length,
        }))()`)
        ctx.step('日志中心有内容', info.textLen > 20, `${info.textLen} 字，${info.rows} 个行元素`)
        ctx.step('日志中心首屏', true, info.head.slice(0, 80))
        await ctx.shot(con, '02-console-room')
      }
    }

    // ─────────── C. 记忆星图（anima-starmap） ───────────
    await clickText(s.cdp, '记忆管理', { settleMs: 1200 })
    const starmapBtn = await s.cdp.eval(`(() => {
      const b = [...document.querySelectorAll('button')].find(x => x.innerText.trim() === '记忆星图');
      return b ? { exists: true, disabled: b.disabled } : { exists: false };
    })()`)
    ctx.step('记忆管理页有「记忆星图」按钮', starmapBtn.exists, starmapBtn.exists ? '' : '可能被 anima.starmap.enabled=false 隐藏')
    if (starmapBtn.exists) {
      await clickText(s.cdp, '记忆星图', { settleMs: 2500 })
      let star = null
      try {
        star = await ctx.window('anima-starmap', { timeoutMs: 15000 })
      } catch {
        /* 判 */
      }
      ctx.step('anima-starmap 窗口出现', !!star)
      if (star) {
        await sleep(1500)
        const info = await star.cdp.eval(`(() => ({
          canvases: [...document.querySelectorAll('canvas')].map(c => ({ w: c.width, h: c.height })),
          textLen: document.body.innerText.length,
          head: document.body.innerText.replace(/\\s+/g,' ').slice(0, 140),
          nodes: document.querySelectorAll('[class*=node],[class*=orb]').length,
          viewport: { w: innerWidth, h: innerHeight },
        }))()`)
        ctx.step('星图有画布', info.canvases.length > 0, JSON.stringify(info.canvases))
        ctx.step('星图渲染内容', info.textLen > 0 || info.nodes > 0, `${info.textLen} 字 / ${info.nodes} 个节点元素`)
        if (info.head) ctx.step('星图首屏文本', true, info.head.slice(0, 70))
        await ctx.shot(star, '03-starmap')
      }
    }

    ctx.step('前端异常', ctx.newErrors.length === 0, `${ctx.newErrors.length} 条`)
  },
}
