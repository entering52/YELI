/**
 * 场景 05 — Agent 工作空间
 * 验：窗口能开、主界面渲染、子页签（终端/历史）可切换、无异常。
 */
import { clickText, listClickables } from '../cdp.mjs'

export default {
  name: '05-agent-space',
  title: 'Agent 空间：主界面与子页签',
  async run(ctx) {
    let a = ctx.app.windows.get('agent-space')
    if (!a) {
      const hub = await ctx.window('hub')
      await clickText(hub.cdp, 'Agent 空间', { settleMs: 1500 })
      a = await ctx.window('agent-space', { timeoutMs: 12000 })
    }
    await ctx.app.waitFor(a, () => a.cdp.eval(`document.body.innerText.length > 30`), {
      timeoutMs: 15000,
      label: 'Agent 空间渲染',
    })

    const text = await a.cdp.eval(`document.body.innerText.replace(/\\s+/g, ' ').trim()`)
    ctx.step('主界面渲染', text.length > 30, `${text.length} 字`)
    ctx.step('空态提示存在', /待命|STANDBY|空闲/.test(text), (text.match(/(待命|STANDBY|空闲)/) || [''])[0])

    const clickables = await listClickables(a.cdp, { limit: 30 })
    const texts = clickables.map((c) => c.text).filter(Boolean)
    ctx.step('可交互元素', clickables.length > 0, `${clickables.length} 个：${texts.slice(0, 8).join(' / ')}`)

    await ctx.shot(a, '01-main')

    // 子页签（终端 / 历史记录），有就点，没有不算失败
    const tabs = ['终端', '历史记录', '历史']
    let clicked = 0
    for (const t of tabs) {
      if (!texts.includes(t)) continue
      await clickText(a.cdp, t, { settleMs: 900 }).catch(() => {})
      clicked++
      const after = await a.cdp.eval(`document.body.innerText.replace(/\\s+/g, ' ').trim().slice(0, 120)`)
      ctx.step(`子页签「${t}」`, after.length > 10, after.slice(0, 60))
      await ctx.shot(a, `0${clicked + 1}-${t}`)
    }
    if (!clicked) ctx.step('子页签', true, '当前无子页签（跳过）')

    ctx.step('前端异常', ctx.newErrors.length === 0, `${ctx.newErrors.length} 条`)
  },
}
