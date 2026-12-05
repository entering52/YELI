/**
 * 场景 03 — 聊天三态模式切换
 * 验：点击切换生效、active 态唯一、aria-pressed 同步（此前 dogfood 报过缺 aria 的缺陷）、
 *     切换后配置持久化，结束时恢复「干活」避免影响后续场景。
 */
import { clickText } from '../cdp.mjs'

const MODES = ['闲聊', '计划', '干活']

const segState = (cdp) =>
  cdp.eval(`[...document.querySelectorAll('.seg-item')].map(el => ({
    text: el.innerText.trim(),
    active: el.classList.contains('active'),
    pressed: el.getAttribute('aria-pressed'),
    title: el.getAttribute('title') || '',
  }))`)

export default {
  name: '03-chat-mode',
  title: '聊天室：闲聊 / 计划 / 干活 三态切换',
  async run(ctx) {
    let chat = ctx.app.windows.get('chat-room')
    if (!chat) {
      const hub = await ctx.window('hub')
      await clickText(hub.cdp, '聊天室', { settleMs: 1500 })
      chat = await ctx.window('chat-room')
    }
    await ctx.app.waitFor(chat, () => chat.cdp.eval(`document.querySelectorAll('.seg-item').length === 3`), {
      timeoutMs: 15000,
      label: '三态按钮出现',
    })

    const before = await segState(chat.cdp)
    ctx.step('三态按钮齐全', before.length === 3, before.map((b) => b.text).join(' / '))
    ctx.step('初始 active 唯一', before.filter((b) => b.active).length === 1, before.find((b) => b.active)?.text ?? '无')
    ctx.step(
      '初始 aria-pressed 同步',
      before.every((b) => String(b.active) === String(b.pressed === 'true')),
      before.map((b) => `${b.text}:${b.pressed}`).join(' ')
    )
    ctx.step('模式有说明 title', before.every((b) => b.title.length > 4))

    // 逐个切换（跳过当前态，避免空点）
    for (const mode of MODES) {
      const cur = (await segState(chat.cdp)).find((b) => b.active)?.text
      if (cur === mode) continue
      await clickText(chat.cdp, mode, { settleMs: 600 })
      const after = await segState(chat.cdp)
      const active = after.find((b) => b.active)?.text
      ctx.step(`切到「${mode}」`, active === mode, `当前 ${active}`)
      ctx.step(`「${mode}」aria-pressed`, after.find((b) => b.text === mode)?.pressed === 'true')
      await ctx.shot(chat, `mode-${MODES.indexOf(mode) + 1}-${mode}`)
    }

    // 恢复到干活（后续场景发消息默认全量工具）
    const cur = (await segState(chat.cdp)).find((b) => b.active)?.text
    if (cur !== '干活') {
      await clickText(chat.cdp, '干活', { settleMs: 600 })
    }
    const final = await segState(chat.cdp)
    ctx.step('恢复「干活」', final.find((b) => b.active)?.text === '干活')
    ctx.step('前端异常', ctx.newErrors.length === 0, `${ctx.newErrors.length} 条`)
  },
}
