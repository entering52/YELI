/**
 * 场景 02 — 聊天室发真消息（会真实调用 LLM，产生费用与会话记录）
 *
 * 隔离手段：先「新建对话」，把测试消息关在新会话里，不污染既有会话。
 * 完成判据：消息区文本连续多轮不变，且气泡数 >= 2（用户 + 助手）。
 */
import { click, clickText } from '../cdp.mjs'

const MSG = 'E2E 自检：请只回复「收到」两个字，不要调用任何工具。'
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

async function openChat(ctx) {
  let chat = ctx.app.windows.get('chat-room')
  if (chat) return chat
  const hub = await ctx.window('hub')
  await clickText(hub.cdp, '聊天室', { settleMs: 1500 })
  return ctx.window('chat-room', { timeoutMs: 12000 })
}

/** 消息行计数：.message-row 带 .user / .assistant 修饰类（气泡内部还有 3 层 bubble 元素，不能用它计数） */
const rows = (cdp, kind = '') => cdp.eval(`document.querySelectorAll('.message-row${kind ? '.' + kind : ''}').length`)

/** 等消息区文本稳定：连续 stableRounds 轮完全一致即认为生成结束 */
async function waitStable(cdp, { intervalMs = 1200, stableRounds = 4, timeoutMs = 180000 } = {}) {
  let last = null
  let same = 0
  const t0 = Date.now()
  while (Date.now() - t0 < timeoutMs) {
    await sleep(intervalMs)
    const t = await cdp.eval(`document.body.innerText`)
    if (t === last) {
      same++
      if (same >= stableRounds) return { text: t, elapsed: Date.now() - t0 }
    } else {
      same = 0
      last = t
    }
  }
  throw new Error(`回复 ${timeoutMs}ms 内未稳定（可能仍在生成或卡死）`)
}

export default {
  name: '02-chat-send',
  title: '聊天室：新建对话 → 发真消息 → 等 LLM 回复',
  async run(ctx) {
    const chat = await openChat(ctx)
    await ctx.app.waitFor(chat, () => chat.cdp.eval(`!!document.querySelector('textarea.composer-text')`), {
      timeoutMs: 15000,
      label: '输入框出现',
    })

    // 1. 新建对话隔离
    await click(chat.cdp, 'button.new-chat-btn', { settleMs: 1500 })
    const n0 = await rows(chat.cdp)
    ctx.step('新建对话（消息区清空）', n0 === 0, `${n0} 条消息`)

    // 2. 输入
    const taSel = await chat.cdp.eval(`(() => {
      const el = document.querySelector('textarea.composer-text');
      if (!el) return null;
      el.setAttribute('data-e2e-ta', '1');
      return '[data-e2e-ta="1"]';
    })()`)
    if (!taSel) throw new Error('找不到输入框 textarea.composer-text')
    await click(chat.cdp, taSel, { settleMs: 100 })
    await chat.cdp.send('Input.insertText', { text: MSG })
    await sleep(400)
    const val = await chat.cdp.eval(`document.querySelector('[data-e2e-ta]').value`)
    ctx.step('输入消息文本', val === MSG, `"${String(val).slice(0, 24)}"`)

    // 3. 发送按钮由 disabled 变 enabled（校验 Vue 响应式真的接上了）
    const enabled = await chat.cdp.eval(`!document.querySelector('button.composer-send')?.disabled`)
    ctx.step('发送按钮启用（输入触发响应式）', enabled)
    if (!enabled) throw new Error('输入后发送按钮仍 disabled，v-model 未接通')

    // 4. 发送
    const t0 = Date.now()
    await click(chat.cdp, 'button.composer-send', { settleMs: 400 })
    await ctx.shot(chat, '01-sending')
    const inputCleared = await chat.cdp.eval(`document.querySelector('textarea.composer-text')?.value === ''`)
    ctx.step('发送后输入框清空', inputCleared)

    // 5. 用户气泡落位
    await ctx.app.waitFor(chat, async () => (await rows(chat.cdp, 'user')) >= 1, { timeoutMs: 20000, label: '用户消息上屏' })
    const tEcho = Date.now() - t0
    const hasUserMsg = await chat.cdp.eval(`document.body.innerText.includes('E2E 自检')`)
    ctx.step('用户消息上屏', hasUserMsg, `${(tEcho / 1000).toFixed(1)}s`)

    // 6. 等回复稳定
    const { text, elapsed } = await waitStable(chat.cdp)
    const tDone = Date.now() - t0
    const nUser = await rows(chat.cdp, 'user')
    const nAssistant = await rows(chat.cdp, 'assistant')
    ctx.step('消息条数', nUser === 1 && nAssistant >= 1, `用户 ${nUser} / 助手 ${nAssistant}，总耗时 ${(tDone / 1000).toFixed(3)}s`)

    // 7. 回复内容合理性（只做否定式检查，不断言具体措辞）
    const badWords = ['未配置', '请求失败', '网络错误', 'API key', '余额不足', '无法连接']
    const hitBad = badWords.filter((w) => text.includes(w))
    ctx.step('回复无错误提示', hitBad.length === 0, hitBad.length ? `命中：${hitBad.join('/')}` : '')
    ctx.step('回复非空', text.length > 0)

    await ctx.shot(chat, '02-reply')

    ctx.step('前端异常', ctx.newErrors.length === 0, `${ctx.newErrors.length} 条`)
    console.log(`    （首字 ${(tEcho / 1000).toFixed(1)}s / 完成 ${(tDone / 1000).toFixed(1)}s / 稳定判定 +${(elapsed / 1000).toFixed(1)}s）`)
  },
}
