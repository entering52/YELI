/**
 * 场景 01 — 主控台启动
 * 验：窗口能开、状态卡有真实数据、五个导航入口齐全、无前端异常
 */
import { listClickables } from '../cdp.mjs'

export default {
  name: '01-hub',
  title: '主控台：启动与入口',
  async run(ctx) {
    const hub = await ctx.window('hub')
    await ctx.app.waitFor(
      hub,
      () => hub.cdp.eval(`!!document.querySelector('#app')?.innerHTML && document.body.innerText.length > 20`),
      { timeoutMs: 20000, label: 'hub 挂载' }
    )

    const text = await hub.cdp.eval(`document.body.innerText.replace(/\\s+/g, ' ').trim()`)
    ctx.step('窗口渲染', text.length > 20, `${text.length} 字`)
    ctx.step('状态卡：陪伴天数', /已陪伴\s*\d+\s*日/.test(text), (text.match(/已陪伴\s*\d+\s*日/) || [''])[0])
    ctx.step('状态卡：记忆条数', /记忆\s*\d+\s*条/.test(text), (text.match(/记忆\s*\d+\s*条/) || [''])[0])
    ctx.step('状态卡：亲密度', /亲密度\s*Lv\.\d+/.test(text), (text.match(/亲密度\s*Lv\.\d+/) || [''])[0])

    const clickables = await listClickables(hub.cdp, { limit: 40 })
    const texts = clickables.map((c) => c.text)
    for (const entry of ['桌宠', '工具', '聊天室', 'Agent 空间', '设置']) {
      ctx.step(`导航入口「${entry}」`, texts.includes(entry))
    }

    await ctx.shot(hub, '01-hub')

    // 时钟与本地时间一致性（曾经踩过 UTC 偏差 8 小时的坑）
    const clock = await hub.cdp.eval(`(() => {
      const t = document.body.innerText;
      const m = t.match(/(\\d{1,2}):(\\d{2})/);
      if (!m) return null;
      const now = new Date();
      const shown = parseInt(m[1]) * 60 + parseInt(m[2]);
      const local = now.getHours() * 60 + now.getMinutes();
      return { shown: m[0], local: now.toTimeString().slice(0, 5), diffMin: Math.abs(shown - local) };
    })()`)
    ctx.step('时钟与本地一致（±2min）', clock ? clock.diffMin <= 2 : false, clock ? `${clock.shown} vs 本地 ${clock.local}` : '未找到时钟')

    ctx.step('前端异常', ctx.newErrors.length === 0, `${ctx.newErrors.length} 条`)
  },
}
