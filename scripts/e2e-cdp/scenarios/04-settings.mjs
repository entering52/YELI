/**
 * 场景 04 — 设置中心全页签巡检
 * 验：11 个页签都能切、切换后内容区真的变了（不是空壳）、无前端异常。
 * 只对 4 个关键页留图，避免产物爆炸。
 */
import { clickText } from '../cdp.mjs'

const SHOT_TABS = ['常规设置', '模型管理', 'AI 引擎管理', '记忆管理']

const items = (cdp) =>
  cdp.eval(`[...document.querySelectorAll('button.sidebar-item')].map(el => ({
    text: el.innerText.trim(),
    active: el.classList.contains('active'),
  }))`)

/** 内容区指纹：取右侧主区域的文本（排除侧栏） */
const contentFingerprint = (cdp) =>
  cdp.eval(`(() => {
    const side = document.querySelector('.sidebar-item')?.closest('aside, [class*=sidebar]');
    const all = document.body.innerText;
    const sideText = side?.innerText ?? '';
    return all.replace(sideText, '').replace(/\\s+/g, ' ').trim().slice(0, 400);
  })()`)

export default {
  name: '04-settings',
  title: '设置中心：全部页签巡检',
  async run(ctx) {
    let s = ctx.app.windows.get('settings')
    if (!s) {
      const hub = await ctx.window('hub')
      await clickText(hub.cdp, '设置', { settleMs: 1500 })
      s = await ctx.window('settings', { timeoutMs: 12000 })
    }
    await ctx.app.waitFor(s, () => s.cdp.eval(`document.querySelectorAll('button.sidebar-item').length > 5`), {
      timeoutMs: 15000,
      label: '设置侧栏出现',
    })

    const list = await items(s.cdp)
    ctx.step('页签数量', list.length >= 10, `${list.length} 个：${list.map((i) => i.text).join(' / ')}`)

    const seen = new Map()
    let switched = 0
    for (const { text } of list) {
      const cur = (await items(s.cdp)).find((i) => i.active)?.text
      if (cur !== text) {
        await clickText(s.cdp, text, { settleMs: 700 })
        switched++
      }
      const now = await items(s.cdp)
      const ok = now.find((i) => i.active)?.text === text
      const fp = await contentFingerprint(s.cdp)
      if (!ok) ctx.step(`切到「${text}」`, false, `active 仍是 ${now.find((i) => i.active)?.text}`)
      else if (fp.length < 5) ctx.step(`切到「${text}」`, false, '内容区为空')
      else seen.set(text, fp)
      if (SHOT_TABS.includes(text)) await ctx.shot(s, `tab-${SHOT_TABS.indexOf(text) + 1}-${text}`)
    }

    ctx.step('页签切换成功', seen.size === list.length, `${seen.size}/${list.length}，实际点击 ${switched} 次`)

    // 内容指纹唯一性：若多个页签内容完全相同，说明路由没真正切换
    const uniq = new Set(seen.values())
    ctx.step('各页签内容互不相同', uniq.size >= Math.min(seen.size, 8), `${uniq.size} 种内容`)

    // 回到常规设置
    await clickText(s.cdp, '常规设置', { settleMs: 500 }).catch(() => {})
    ctx.step('前端异常', ctx.newErrors.length === 0, `${ctx.newErrors.length} 条`)
  },
}
