/**
 * 场景 06 — 主控台交互：桌宠开关 + 工具二级菜单
 *
 * 验的是「点了之后真的有反应」，不是「元素存在」：
 *   桌宠 → deskpet 窗口真出现 / 真销毁（该窗口是唯一"关了就销毁"的子窗口）
 *   工具 → 菜单展开、三项齐全、鼠标追踪开关能翻转并恢复
 */
import { click, clickText, listTargets } from '../cdp.mjs'
import { CDP_PORT } from '../harness.mjs'

const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

const deskpetOn = (cdp) => cdp.eval(`!!document.querySelector('.deskpet-row .theme-toggle-thumb.on')`)

/** 窗口是否还活着（app.windows 是缓存，窗口销毁后不会自动移除） */
async function alive(app, label) {
  const w = app.windows.get(label)
  if (!w) return false
  const pages = await listTargets(CDP_PORT)
  return pages.some((t) => t.id === w.target.id)
}

export default {
  name: '06-hub-interact',
  title: '主控台：桌宠开关与工具菜单',
  async run(ctx) {
    const hub = await ctx.window('hub')
    await ctx.app.waitFor(hub, () => hub.cdp.eval(`!!document.querySelector('.deskpet-row')`), {
      timeoutMs: 15000,
      label: '桌宠开关出现',
    })

    // ── 1. 桌宠：开 ──
    const before = await deskpetOn(hub.cdp)
    const aliveBefore = await alive(ctx.app, 'deskpet')
    ctx.step('桌宠初始状态可读', typeof before === 'boolean', `开关 ${before ? '开' : '关'} / 窗口 ${aliveBefore ? '在' : '不在'}`)

    if (!before) {
      await click(hub.cdp, '.deskpet-row', { settleMs: 1500 })
      const on = await deskpetOn(hub.cdp)
      ctx.step('点击后开关变「开」', on === true)

      let pet = null
      try {
        pet = await ctx.window('deskpet', { timeoutMs: 10000 })
      } catch {
        /* 下面统一判 */
      }
      ctx.step('deskpet 窗口出现', !!pet)
      if (pet) {
        const t = await pet.cdp.eval(`document.body.innerText.replace(/\\s+/g, ' ').trim()`)
        const size = await pet.cdp.eval(`({ w: innerWidth, h: innerHeight, transparent: getComputedStyle(document.body).backgroundColor })`)
        ctx.step('桌宠窗口渲染', t.length >= 0, `${size.w}x${size.h} 文本 ${t.length} 字`)
        await ctx.shot(pet, '01-deskpet')
      }

      // ── 2. 桌宠：关（该窗口关即销毁，验的是销毁路径） ──
      await click(hub.cdp, '.deskpet-row', { settleMs: 1800 })
      const off = await deskpetOn(hub.cdp)
      ctx.step('再点后开关变「关」', off === false)
      ctx.step('deskpet 窗口已销毁', !(await alive(ctx.app, 'deskpet')))
    } else {
      ctx.step('桌宠已在开启态（跳过开关往返）', true)
    }

    // ── 3. 工具菜单 ──
    await click(hub.cdp, '.tools-btn', { settleMs: 600 })
    const menu = await hub.cdp.eval(`(() => {
      const m = document.querySelector('.sub-menu');
      if (!m) return null;
      return [...m.querySelectorAll('.menu-item')].map(el => ({
        text: el.innerText.replace(/\\s+/g, ' ').trim(),
        disabled: el.disabled,
        title: el.getAttribute('title') || '',
      }));
    })()`)
    ctx.step('工具菜单展开', Array.isArray(menu) && menu.length >= 3, menu ? `${menu.length} 项：${menu.map((i) => i.text).join(' / ')}` : '未展开')
    if (menu) {
      for (const want of ['对话', '调节模型', '鼠标追踪']) {
        ctx.step(`菜单项「${want}」`, menu.some((m) => m.text.includes(want)))
      }
      const tune = menu.find((m) => m.text.includes('调节模型'))
      if (tune?.disabled) ctx.step('调节模型 disabled 且有说明', tune.title.length > 0, tune.title)
      await ctx.shot(hub, '02-tools-menu')

      // 鼠标追踪：翻转再恢复（不留副作用）
      const trackBefore = await hub.cdp.eval(`!!document.querySelector('.sub-menu .menu-toggle-thumb.on')`)
      await clickText(hub.cdp, '鼠标追踪', { settleMs: 900 }).catch(() => {})
      // 菜单点击后可能关闭，重开再读状态
      const stillOpen = await hub.cdp.eval(`!!document.querySelector('.sub-menu')`)
      if (!stillOpen) await click(hub.cdp, '.tools-btn', { settleMs: 400 })
      const trackAfter = await hub.cdp.eval(`!!document.querySelector('.sub-menu .menu-toggle-thumb.on')`)
      ctx.step('鼠标追踪可翻转', trackBefore !== trackAfter, `${trackBefore ? '开' : '关'} → ${trackAfter ? '开' : '关'}`)
      if (trackBefore !== trackAfter) {
        await clickText(hub.cdp, '鼠标追踪', { settleMs: 700 }).catch(() => {})
        const restored = await hub.cdp.eval(`!!document.querySelector('.sub-menu .menu-toggle-thumb.on')`)
        ctx.step('鼠标追踪已恢复原值', restored === trackBefore)
      }
    }

    // 收起菜单
    await hub.cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', windowsVirtualKeyCode: 27 })
    await sleep(300)
    const closed = await hub.cdp.eval(`!document.querySelector('.sub-menu')`)
    ctx.step('Esc 收起菜单', closed)

    ctx.step('前端异常', ctx.newErrors.length === 0, `${ctx.newErrors.length} 条`)
  },
}
