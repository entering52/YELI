/**
 * 场景 08 — 聊天室高级交互
 *
 * 覆盖会话侧栏（搜索 / 切换 / 分叉 / 删除）、消息区（思考过程 / 工具详情 / 复制）、
 * 顶栏（清空记忆 / 收起侧栏）。
 *
 * ⚠️ 危险操作（删除会话、清空记忆）只走到「确认框弹出」然后取消，绝不点确定。
 */
import { click, clickText, hover } from '../cdp.mjs'

const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const q = (cdp, expr) => cdp.eval(expr)

const sessionCount = (cdp) => q(cdp, `document.querySelectorAll('.session-item').length`)
// 用索引判断选中态：会话标题可能重名（E2E 反复跑会留下同名会话），只比文本会误判
const activeInfo = (cdp) => q(cdp, `(() => {
  const items = [...document.querySelectorAll('.session-item')];
  const i = items.findIndex(x => x.classList.contains('active'));
  return i < 0 ? null : { index: i, text: items[i].innerText.replace(/\\s+/g,' ').trim().slice(0,30) };
})()`)

async function clearSearch(cdp) {
  await cdp.eval(`(() => {
    const el = document.querySelector('.session-search input');
    if (!el) return;
    el.value = '';
    el.dispatchEvent(new Event('input', { bubbles: true }));
  })()`)
  await sleep(400)
}

/** 等确认框出现 */
async function waitConfirm(cdp, timeoutMs = 4000) {
  const t0 = Date.now()
  while (Date.now() - t0 < timeoutMs) {
    const c = await cdp.eval(`(() => {
      const card = document.querySelector('.confirm-card');
      if (!card) return null;
      return {
        title: card.querySelector('.confirm-title')?.innerText.trim() ?? '',
        message: card.querySelector('.confirm-message')?.innerText.replace(/\\s+/g,' ').trim().slice(0, 80) ?? '',
        buttons: [...card.querySelectorAll('.confirm-btn')].map(b => b.innerText.trim()),
      };
    })()`)
    if (c) return c
    await sleep(200)
  }
  return null
}

async function cancelConfirm(cdp) {
  const ok = await cdp.eval(`(() => {
    const b = document.querySelector('.confirm-btn.cancel');
    if (!b) return false;
    b.setAttribute('data-e2e-cancel','1');
    return true;
  })()`)
  if (ok) await click(cdp, '[data-e2e-cancel="1"]', { settleMs: 500 })
  return q(cdp, `!document.querySelector('.confirm-card')`)
}

export default {
  name: '08-chat-advanced',
  title: '聊天室：会话侧栏与消息区交互',
  async run(ctx) {
    let chat = ctx.app.windows.get('chat-room')
    if (!chat) {
      const hub = await ctx.window('hub')
      await clickText(hub.cdp, '聊天室', { settleMs: 1500 })
      chat = await ctx.window('chat-room')
    }
    await ctx.app.waitFor(chat, () => chat.cdp.eval(`!!document.querySelector('.session-item') || !!document.querySelector('textarea.composer-text')`), {
      timeoutMs: 15000,
      label: '聊天室就绪',
    })

    const n0 = await sessionCount(chat.cdp)
    ctx.step('会话列表非空', n0 > 0, `${n0} 个会话`)
    if (n0 === 0) {
      ctx.step('跳过后续交互（无会话）', true)
      return
    }

    // ── 1. 搜索会话 ──
    const firstTitle = await q(chat.cdp, `document.querySelector('.session-item')?.innerText.replace(/\\s+/g,' ').trim().slice(0,12) ?? ''`)
    const keyword = firstTitle.slice(0, 2)
    if (keyword) {
      await click(chat.cdp, '.session-search input', { settleMs: 200 })
      await chat.cdp.send('Input.insertText', { text: keyword })
      await sleep(700)
      const nFiltered = await sessionCount(chat.cdp)
      ctx.step('搜索能过滤会话', nFiltered > 0 && nFiltered <= n0, `关键词「${keyword}」：${n0} → ${nFiltered}`)
      await ctx.shot(chat, '01-search')
      await clearSearch(chat.cdp)
      const nBack = await sessionCount(chat.cdp)
      ctx.step('清空搜索恢复列表', nBack === n0, `${nFiltered} → ${nBack}`)
    }

    // ── 2. 切换会话（挑第一个「非当前选中」的，避免点回原会话） ──
    if (n0 >= 2) {
      const beforeActive = await activeInfo(chat.cdp)
      const beforeText = await q(chat.cdp, `document.querySelector('.main-content')?.innerText.slice(0,200) ?? ''`)
      const picked = await q(chat.cdp, `(() => {
        const items = [...document.querySelectorAll('.session-item')];
        const el = items.find(x => !x.classList.contains('active'));
        if (!el) return null;
        el.setAttribute('data-e2e-sw', '1');
        return el.getAttribute('aria-label');
      })()`)
      ctx.step('找到可切换的目标会话', !!picked, picked ?? '无')
      if (picked) {
        await click(chat.cdp, '[data-e2e-sw="1"]', { settleMs: 1400 })
        const afterActive = await activeInfo(chat.cdp)
        const afterText = await q(chat.cdp, `document.querySelector('.main-content')?.innerText.slice(0,200) ?? ''`)
        ctx.step('切换会话改变选中态', afterActive?.index !== beforeActive?.index, `索引 ${beforeActive?.index} → ${afterActive?.index}（${afterActive?.text}）`)
        ctx.step('切换会话刷新消息区', afterText !== beforeText, `正文 ${beforeText.length} → ${afterText.length} 字`)
        await ctx.shot(chat, '02-switched')
      }
    }

    // ── 3. 删除会话：只验确认框，取消 ──
    await hover(chat.cdp, '.session-item', { settleMs: 400 })
    const delVisible = await q(chat.cdp, `(() => {
      const b = document.querySelector('.session-item .s-del-btn');
      if (!b) return false;
      const st = getComputedStyle(b);
      return st.opacity !== '0' && st.display !== 'none';
    })()`)
    ctx.step('hover 后删除按钮可见', delVisible)
    if (delVisible) {
      await click(chat.cdp, '.session-item .s-del-btn', { settleMs: 600 })
      const box = await waitConfirm(chat.cdp)
      ctx.step('删除弹出确认框', !!box, box ? `${box.title}｜${box.message}` : '未弹出')
      if (box) {
        await ctx.shot(chat, '03-delete-confirm')
        ctx.step('取消后确认框关闭', await cancelConfirm(chat.cdp))
        ctx.step('取消后会话数未变', (await sessionCount(chat.cdp)) === n0, `${n0} 个`)
      }
    }

    // ── 4. 分叉对话 ──
    await hover(chat.cdp, '.session-item', { settleMs: 300 })
    const forkVisible = await q(chat.cdp, `!!document.querySelector('.session-item .s-fork-btn')`)
    if (forkVisible) {
      await click(chat.cdp, '.session-item .s-fork-btn', { settleMs: 800 })
      const box = await waitConfirm(chat.cdp)
      if (box) {
        ctx.step('分叉弹出确认框', true, `${box.title}｜${box.message}`)
        ctx.step('取消分叉', await cancelConfirm(chat.cdp))
      } else {
        ctx.step('分叉直接执行（无确认框）', true)
        await sleep(1200)
        const n1 = await sessionCount(chat.cdp)
        ctx.step('分叉后会话数 +1', n1 === n0 + 1, `${n0} → ${n1}`)
        await ctx.shot(chat, '04-forked')
      }
    }

    // ── 5. 消息区：思考过程 / 工具详情 ──
    const rb = await q(chat.cdp, `(() => {
      const b = document.querySelector('.rb-toggle');
      if (!b) return null;
      return { text: b.innerText.trim(), expanded: b.getAttribute('aria-expanded') };
    })()`)
    if (rb) {
      const before = await q(chat.cdp, `document.body.innerText.length`)
      await click(chat.cdp, '.rb-toggle', { settleMs: 700 })
      const after = await q(chat.cdp, `document.body.innerText.length`)
      const expanded = await q(chat.cdp, `document.querySelector('.rb-toggle')?.getAttribute('aria-expanded')`)
      ctx.step('思考过程可展开', after !== before || expanded === 'true', `${before} → ${after} 字`)
      await ctx.shot(chat, '05-thinking')
      await click(chat.cdp, '.rb-toggle', { settleMs: 500 }).catch(() => {})
    } else {
      ctx.step('思考过程按钮', true, '当前会话无思考块（跳过）')
    }

    const tg = await q(chat.cdp, `(() => {
      const h = document.querySelector('.tg-head');
      return h ? h.innerText.replace(/\\s+/g,' ').trim().slice(0,50) : null;
    })()`)
    if (tg) {
      const before = await q(chat.cdp, `document.body.innerText.length`)
      await click(chat.cdp, '.tg-head', { settleMs: 700 })
      const after = await q(chat.cdp, `document.body.innerText.length`)
      ctx.step('工具详情可展开', after !== before, `「${tg}」${before} → ${after} 字`)
      await ctx.shot(chat, '06-tool-detail')
      await click(chat.cdp, '.tg-head', { settleMs: 400 }).catch(() => {})
    } else {
      ctx.step('工具详情', true, '当前会话无工具块（跳过）')
    }

    // ── 6. 清空记忆：只验确认框 ──
    const dangerBtn = await q(chat.cdp, `!!document.querySelector('.icon-btn.danger')`)
    if (dangerBtn) {
      await click(chat.cdp, '.icon-btn.danger', { settleMs: 600 })
      const box = await waitConfirm(chat.cdp)
      ctx.step('清空记忆弹出确认框', !!box, box ? `${box.title}｜${box.message}` : '未弹出')
      if (box) ctx.step('取消清空记忆', await cancelConfirm(chat.cdp))
    }

    // ── 7. 收起 / 展开会话列表（判据是 aside.sidebar 的 is-open 类，不是宽度：
    //       收起用的是 margin-left 负值 + opacity:0，子元素 rect 宽度不变） ──
    const sidebarOpen = () => q(chat.cdp, `document.querySelector('aside.sidebar')?.classList.contains('is-open') ?? null`)
    const open0 = await sidebarOpen()
    ctx.step('会话侧栏当前展开', open0 === true)
    const collapseBtn = await q(chat.cdp, `(() => {
      const b = [...document.querySelectorAll('.icon-btn')].find(x => (x.getAttribute('title')||'').includes('会话列表'));
      if (!b) return false;
      b.setAttribute('data-e2e-collapse','1');
      return true;
    })()`)
    if (collapseBtn && open0 !== null) {
      await click(chat.cdp, '[data-e2e-collapse="1"]', { settleMs: 900 })
      const open1 = await sidebarOpen()
      ctx.step('收起会话列表生效', open1 === false, `is-open ${open0} → ${open1}`)
      await ctx.shot(chat, '07-sidebar-collapsed')
      await click(chat.cdp, '[data-e2e-collapse="1"]', { settleMs: 900 })
      const open2 = await sidebarOpen()
      ctx.step('恢复会话列表', open2 === true, `is-open ${open2}`)
    }

    ctx.step('前端异常', ctx.newErrors.length === 0, `${ctx.newErrors.length} 条`)
  },
}
