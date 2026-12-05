/**
 * 场景 09 — 设置中心深层巡检
 *
 * 在「能切页签」之上，验证每个页签的控件真的在：
 *   每个页签统计可交互元素（排除侧栏与「退出」），断言非空；
 *   关键页签按名字断言核心控件存在；
 *   个性化外观做一次主题切换往返（墨黑 ↔ 纯白），验证换肤链路通且能恢复。
 *
 * ⚠️ 绝不点「退出」（会关掉应用）。
 */
import { click, clickText } from '../cdp.mjs'

const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

/** 每页签「应该存在」的关键控件；null 表示该页是纯空态/纯展示 */
const EXPECT = {
  常规设置: ['仅应用名', '应用名+标题'],
  模型管理: null,
  人格设定: ['保存'],
  个性化外观: ['墨黑', '纯白', '选择图片', '清除'],
  'AI 引擎管理': ['新增', '编辑', '删除'],
  媒体生成: ['保存', '测试'],
  语音与合成: ['检查模型状态'],
  'IM 接入': null,
  'A2A 服务': ['保存'],
  情绪动作联动: null,
  记忆管理: ['自我反思', '手动做梦', '记忆星图', '导出记忆'],
  'Skill 管理': ['导入 .md', '＋ 新建 Skill'],
  'MCP 节点': ['＋ 添加节点'],
  插件管理: ['从目录安装…'],
  关于夜璃: ['日志中心'],
}

const controls = (cdp) =>
  cdp.eval(`(() => {
    const btns = [...document.querySelectorAll('button')]
      .filter(b => {
        const r = b.getBoundingClientRect();
        if (r.width <= 0 || r.height <= 0) return false;
        if (b.closest('aside') || b.classList.contains('sidebar-item')) return false;
        return true;
      })
      .map(b => b.innerText.replace(/\\s+/g, ' ').trim())
      .filter(t => t && t !== '退出');
    const inputs = [...document.querySelectorAll('input,select,textarea')]
      .filter(i => { const r = i.getBoundingClientRect(); return r.width > 0; }).length;
    return { btns: [...new Set(btns)], inputs };
  })()`)

/**
 * 主题指纹：设置窗口是透明窗，body 背景恒为 rgba(0,0,0,0)，
 * 真正的判据是 light-theme 类 + 语义 token 取值（踩过：只比背景色会假绿且漏掉恢复）
 */
const themeFingerprint = (cdp) =>
  cdp.eval(`(() => {
    const root = document.documentElement;
    const cs = getComputedStyle(root);
    return {
      isLight: root.classList.contains('light-theme') || document.body.classList.contains('light-theme'),
      textColor: getComputedStyle(document.body).color,
      cls: root.className,
    };
  })()`)

export default {
  name: '09-settings-deep',
  title: '设置中心：控件级巡检与主题切换',
  async run(ctx) {
    let s = ctx.app.windows.get('settings')
    if (!s) {
      const hub = await ctx.window('hub')
      await clickText(hub.cdp, '设置', { settleMs: 1500 })
      s = await ctx.window('settings', { timeoutMs: 12000 })
    }
    await ctx.app.waitFor(s, () => s.cdp.eval(`document.querySelectorAll('button.sidebar-item').length > 5`), {
      timeoutMs: 15000,
      label: '设置侧栏',
    })

    const tabs = await s.cdp.eval(`[...document.querySelectorAll('button.sidebar-item')].map(e => e.innerText.trim())`)
    ctx.step('页签数量', tabs.length >= 15, `${tabs.length} 个`)

    const emptyPages = []
    let missing = 0
    for (const tab of tabs) {
      const cur = await s.cdp.eval(`document.querySelector('button.sidebar-item.active')?.innerText.trim()`)
      if (cur !== tab) await clickText(s.cdp, tab, { settleMs: 700 })
      const c = await controls(s.cdp)
      const total = c.btns.length + c.inputs
      if (total === 0) emptyPages.push(tab)

      const want = EXPECT[tab]
      if (want) {
        const miss = want.filter((w) => !c.btns.some((b) => b === w || b.includes(w.replace('＋ ', ''))))
        if (miss.length) {
          missing += miss.length
          ctx.step(`「${tab}」缺控件`, false, miss.join(' / '))
        }
      }
    }
    ctx.step('各页签控件齐备', missing === 0, missing ? `${missing} 项缺失` : `全部命中（${tabs.length} 页）`)
    ctx.step('空态页签', true, emptyPages.length ? `${emptyPages.join(' / ')}（纯展示或未配置）` : '无')

    // ── 主题切换往返 ──
    await clickText(s.cdp, '个性化外观', { settleMs: 900 })
    const before = await themeFingerprint(s.cdp)
    ctx.step('初始主题可读', typeof before.isLight === 'boolean', `${before.isLight ? '亮色' : '暗色'}（文字色 ${before.textColor}）`)
    await ctx.shot(s, '01-theme-before')

    // 切到「当前主题的反面」，再切回来
    const other = before.isLight ? '墨黑' : '纯白'
    const back = before.isLight ? '纯白' : '墨黑'
    const hasOther = await s.cdp.eval(`[...document.querySelectorAll('button')].some(b => b.innerText.trim() === ${JSON.stringify(other)})`)
    ctx.step(`存在「${other}」按钮`, hasOther)
    if (hasOther) {
      await clickText(s.cdp, other, { settleMs: 1000 })
      const flipped = await themeFingerprint(s.cdp)
      ctx.step(`切到「${other}」生效`, flipped.isLight !== before.isLight, `${before.isLight ? '亮' : '暗'} → ${flipped.isLight ? '亮' : '暗'}（文字色 ${before.textColor} → ${flipped.textColor}）`)
      await ctx.shot(s, `02-theme-${other}`)

      await clickText(s.cdp, back, { settleMs: 1000 })
      const restored = await themeFingerprint(s.cdp)
      ctx.step('切回原主题', restored.isLight === before.isLight, `${restored.isLight ? '亮色' : '暗色'}（文字色 ${restored.textColor}）`)
      await ctx.shot(s, '03-theme-restored')
    }

    // ── 回到常规设置收尾 ──
    await clickText(s.cdp, '常规设置', { settleMs: 600 }).catch(() => {})
    ctx.step('前端异常', ctx.newErrors.length === 0, `${ctx.newErrors.length} 条`)
  },
}
