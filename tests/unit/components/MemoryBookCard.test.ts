// 记忆册（PRD §7.2）：列表 / 筛选 / 置顶 / 更正 / 删除 / 版本轨迹 / 内嵌被遗忘权。
//
// 走**真的** useConfirm + AppConfirmDialog（不 stub）：删除必须先问，且取消就一条都不动。
// 后端校验失败（过长 / 为空 / 找不到）走返回值的 `status`，不是 reject —— 所以这里既测 status 分支也测 reject 分支。
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { mount, flushPromises, type VueWrapper } from '@vue/test-utils'
import { defineComponent, h, nextTick } from 'vue'
import MemoryBookCard from '@/views/settings/MemoryBookCard.vue'
import AppConfirmDialog from '@/components/AppConfirmDialog.vue'
import CollapseReveal from '@/components/CollapseReveal.vue'
import { useConfirm } from '@/composables/useConfirm'
import { mockInvoke } from '../../mocks/tauri-core'

const entry = (over: Record<string, unknown> = {}) => ({
  id: 'm1',
  content: '用户喜欢喝美式咖啡',
  memoryType: 'semantic',
  isPinned: false,
  inProfile: false,
  isCorrected: false,
  hasHistory: false,
  revision: 1,
  createdAt: 1_764_000_000,
  source: 'extracted',
  importance: 0.5,
  factKind: 'experienced',
  tags: [] as string[],
  expiresAt: null,
  ...over,
})

const page = (items: unknown[], over: Record<string, unknown> = {}) => ({
  items,
  total: items.length,
  pinnedCount: items.filter((i) => (i as { isPinned: boolean }).isPinned).length,
  profileChars: 24,
  profileMaxChars: 1200,
  itemMaxChars: 200,
  ...over,
})

type Handler = (args: Record<string, unknown> | undefined) => unknown
/** 未登记的命令 resolve null；登记了函数的按函数返回；返回 Error 实例/对象且 reject=true 时 reject */
function route(handlers: Record<string, Handler | unknown>) {
  mockInvoke.mockImplementation((cmd: string, args?: Record<string, unknown>) => {
    if (!(cmd in handlers)) return Promise.resolve(null)
    const h = handlers[cmd]
    const v = typeof h === 'function' ? (h as Handler)(args) : h
    return v instanceof Promise ? v : Promise.resolve(v)
  })
}

const calls = (cmd: string) => mockInvoke.mock.calls.filter((c) => c[0] === cmd)
const lastArgs = (cmd: string) => calls(cmd).at(-1)?.[1] as Record<string, any>

const mountBook = (props: Record<string, unknown> = {}) =>
  mount(defineComponent({ render: () => h('div', [h(MemoryBookCard, props), h(AppConfirmDialog)]) }), { attachTo: document.body })

const btn = (w: VueWrapper, text: string) => {
  const b = w.findAll('button').find((x) => x.text() === text)
  if (!b) throw new Error(`找不到按钮「${text}」：${w.findAll('button').map((x) => x.text()).join(' | ')}`)
  return b
}
const dialogBtn = (which: 'ok' | 'cancel') => {
  const el = document.querySelector(`.confirm-btn.${which}`) as HTMLElement | null
  if (!el) throw new Error(`确认框里没有 .confirm-btn.${which}`)
  return el
}

describe('记忆册', () => {
  beforeEach(() => {
    mockInvoke.mockReset()
    route({})
  })
  afterEach(() => {
    useConfirm().settle(false)
    document.querySelectorAll('.confirm-overlay').forEach((n) => n.remove())
    vi.useRealTimers()
  })

  it('挂载即取第一页，并显示条数 / 置顶数 / 核心画像字数与每条的标记', async () => {
    route({
      anima_memory_book_list: page([
        entry({ id: 'p', content: '名字：小李', isPinned: true, inProfile: true, isCorrected: true, hasHistory: true, source: 'user' }),
        entry({ id: 'q', content: '住在杭州', isPinned: true, inProfile: false, memoryType: 'episodic' }),
        entry({ id: 'r' }),
      ]),
    })
    const w = mountBook()
    await flushPromises()
    expect(lastArgs('anima_memory_book_list').query).toEqual({
      memoryType: null, pinned: null, keyword: null, sort: 'newest', limit: 30, offset: 0,
    })
    expect(w.get('.book-summary').text()).toBe('记忆册可见 3 条 · 已置顶 2 条 · 核心画像 24/1200 字')
    const items = w.findAll('.book-item')
    expect(items).toHaveLength(3)
    expect(items[0].text()).toContain('核心画像')
    expect(items[0].find('.tag-pin svg').exists()).toBe(true) // 线性图标，不再是原生 Emoji
    expect(items[0].text()).toContain('已更正')
    expect(items[0].text()).toContain('你说的')
    expect(items[0].text()).toContain('版本轨迹')
    expect(items[1].text()).toContain('已置顶 · 未进入画像')
    expect(items[1].text()).toContain('经历')
    expect(items[2].text()).not.toContain('版本轨迹')
    expect(items[2].text()).toContain('对话提取')
    w.unmount()
  })

  it('空库与「筛选后为空」给出不同的话', async () => {
    route({ anima_memory_book_list: page([]) })
    const w = mountBook()
    await flushPromises()
    expect(w.get('.card-empty').text()).toBe('她还没有记住什么')
    await w.findAll('select')[1].setValue('pinned')
    await flushPromises()
    expect(w.get('.card-empty').text()).toBe('没有符合条件的记忆')
    w.unmount()
  })

  it('类型 / 置顶 / 排序筛选都回到第一页重新取；关键词防抖 300ms', async () => {
    vi.useFakeTimers()
    route({ anima_memory_book_list: page([entry()]) })
    const w = mountBook()
    await flushPromises()
    const selects = w.findAll('select')
    await selects[0].setValue('semantic')
    await flushPromises()
    expect(lastArgs('anima_memory_book_list').query).toMatchObject({ memoryType: 'semantic', offset: 0 })
    await selects[1].setValue('pinned')
    await flushPromises()
    expect(lastArgs('anima_memory_book_list').query).toMatchObject({ pinned: true })
    await selects[1].setValue('unpinned')
    await flushPromises()
    expect(lastArgs('anima_memory_book_list').query).toMatchObject({ pinned: false })
    await selects[2].setValue('importance')
    await flushPromises()
    expect(lastArgs('anima_memory_book_list').query).toMatchObject({ sort: 'importance' })

    const before = calls('anima_memory_book_list').length
    await w.get('.book-search').setValue('咖')
    await w.get('.book-search').setValue('咖啡')
    await vi.advanceTimersByTimeAsync(299)
    expect(calls('anima_memory_book_list')).toHaveLength(before)
    await vi.advanceTimersByTimeAsync(1)
    await flushPromises()
    expect(calls('anima_memory_book_list')).toHaveLength(before + 1)
    expect(lastArgs('anima_memory_book_list').query).toMatchObject({ keyword: '咖啡' })
    w.unmount()
  })

  it('加载更多：从已加载条数处继续取', async () => {
    route({
      anima_memory_book_list: (a) =>
        (a?.query as { offset: number }).offset === 0
          ? page([entry({ id: 'a' })], { total: 2 })
          : page([entry({ id: 'b', content: '第二页' })], { total: 2 }),
    })
    const w = mountBook()
    await flushPromises()
    await btn(w, '加载更多（1/2）').trigger('click')
    await flushPromises()
    expect(lastArgs('anima_memory_book_list').query).toMatchObject({ offset: 1, limit: 30 })
    expect(w.findAll('.book-item')).toHaveLength(2)
    expect(w.text()).not.toContain('加载更多')
    w.unmount()
  })

  it('置顶：成功后提示并重取；画像已满时把后端的提示原样给用户；超长则报错', async () => {
    let status = 'ok'
    let pinned = true
    let hint = ''
    route({
      anima_memory_book_list: page([entry()]),
      anima_memory_set_pinned: () => ({ status, pinned, inProfile: pinned && !hint, hint }),
    })
    const w = mountBook()
    await flushPromises()
    const before = calls('anima_memory_book_list').length
    await btn(w, '置顶').trigger('click')
    await flushPromises()
    expect(lastArgs('anima_memory_set_pinned')).toEqual({ id: 'm1', pinned: true })
    expect(w.get('.book-notice').text()).toBe('已加入核心画像：之后每轮对话都会带上这条')
    expect(calls('anima_memory_book_list').length).toBeGreaterThan(before)

    hint = '已置顶，但核心画像已满（1190/1200 字），这条暂时没进入画像。'
    await btn(w, '置顶').trigger('click')
    await flushPromises()
    expect(w.get('.book-notice').text()).toBe(hint)

    status = 'too_long'
    pinned = false
    hint = '核心画像单条上限 200 字（这条 301 字）。请先「更正」为更精简的表述再置顶。'
    await btn(w, '置顶').trigger('click')
    await flushPromises()
    expect(w.get('.card-error').text()).toBe(hint)
    w.unmount()
  })

  it('已置顶的条目：按钮是「取消置顶」，发出的是 pinned=false', async () => {
    route({
      anima_memory_book_list: page([entry({ isPinned: true, inProfile: true })]),
      anima_memory_set_pinned: { status: 'ok', pinned: false, inProfile: false, hint: '' },
    })
    const w = mountBook()
    await flushPromises()
    await btn(w, '取消置顶').trigger('click')
    await flushPromises()
    expect(lastArgs('anima_memory_set_pinned')).toEqual({ id: 'm1', pinned: false })
    expect(w.get('.book-notice').text()).toBe('已移出核心画像')
    w.unmount()
  })

  it('更正：预填原文，保存发 content；unchanged / 空内容 / 后端拒绝各有说法', async () => {
    let res: Record<string, unknown> = { status: 'ok', hint: '' }
    route({ anima_memory_book_list: page([entry()]), anima_memory_correct: () => res })
    const w = mountBook()
    await flushPromises()
    await btn(w, '更正').trigger('click')
    const ta = w.get('textarea')
    expect((ta.element as HTMLTextAreaElement).value).toBe('用户喜欢喝美式咖啡')

    // 空内容：前端直接拦下，不发请求
    await ta.setValue('   ')
    await btn(w, '保存更正').trigger('click')
    await flushPromises()
    expect(w.get('.card-error').text()).toBe('更正内容不能为空')
    expect(calls('anima_memory_correct')).toHaveLength(0)

    // 后端拒绝（status 不是 ok）：显示后端的 hint，编辑框保留
    res = { status: 'too_long', hint: '更正内容过长（上限 2000 字）' }
    await ta.setValue('太长了')
    await btn(w, '保存更正').trigger('click')
    await flushPromises()
    expect(w.get('.card-error').text()).toBe('更正内容过长（上限 2000 字）')
    expect(w.find('textarea').exists()).toBe(true)

    // unchanged
    res = { status: 'unchanged', hint: '内容没有变化' }
    await btn(w, '保存更正').trigger('click')
    await flushPromises()
    expect(w.get('.book-notice').text()).toBe('内容没有变化')
    expect(w.find('textarea').exists()).toBe(false)

    // ok：提示旧版保留在版本轨迹里
    await btn(w, '更正').trigger('click')
    await w.get('textarea').setValue('用户喜欢喝拿铁')
    res = { status: 'ok', hint: '' }
    await btn(w, '保存更正').trigger('click')
    await flushPromises()
    expect(lastArgs('anima_memory_correct')).toEqual({ id: 'm1', content: '用户喜欢喝拿铁' })
    expect(w.get('.book-notice').text()).toContain('已更正：旧版保留在「版本轨迹」里')
    expect(w.find('textarea').exists()).toBe(false)
    w.unmount()
  })

  it('更正已置顶条目时，超过单条上限会提前提醒「保存后取消置顶」', async () => {
    route({ anima_memory_book_list: page([entry({ isPinned: true, inProfile: true })]) })
    const w = mountBook()
    await flushPromises()
    await btn(w, '更正').trigger('click')
    expect(w.find('.book-warn').exists()).toBe(false)
    await w.get('textarea').setValue('长'.repeat(201))
    expect(w.get('.book-warn').text()).toContain('保存后会自动取消置顶')
    w.unmount()
  })

  it('删除：先弹确认；取消不动任何东西；确认后软撤销并提示可恢复', async () => {
    route({ anima_memory_book_list: page([entry()]), anima_memory_forget: { status: 'ok', id: 'm1', content: 'x' } })
    const w = mountBook()
    await flushPromises()
    await btn(w, '删除').trigger('click')
    await flushPromises()
    expect(document.querySelector('.confirm-title')!.textContent).toBe('删除这条记忆')
    expect(document.querySelector('.confirm-message')!.textContent).toContain('用户喜欢喝美式咖啡')
    dialogBtn('cancel').click()
    await flushPromises()
    expect(calls('anima_memory_forget')).toHaveLength(0)

    await btn(w, '删除').trigger('click')
    await flushPromises()
    dialogBtn('ok').click()
    await flushPromises()
    expect(lastArgs('anima_memory_forget')).toEqual({ id: 'm1' })
    expect(w.get('.book-notice').text()).toBe('已删除（可在「已撤销记忆」里恢复）')
    w.unmount()
  })

  it('删除时后端说找不到 / 直接 reject，屏幕上都是人话', async () => {
    route({
      anima_memory_book_list: page([entry()]),
      anima_memory_forget: { status: 'not_found', id: 'm1', content: '' },
    })
    const w = mountBook()
    await flushPromises()
    await btn(w, '删除').trigger('click')
    await flushPromises()
    dialogBtn('ok').click()
    await flushPromises()
    expect(w.get('.card-error').text()).toBe('这条记忆已不存在')

    route({
      anima_memory_book_list: page([entry()]),
      anima_memory_forget: () => Promise.reject({ code: 'ANIMA_ERROR', message: '数据读写异常', retryable: false }),
    })
    await btn(w, '删除').trigger('click')
    await flushPromises()
    dialogBtn('ok').click()
    await flushPromises()
    expect(w.get('.card-error').text()).toBe('数据读写异常')
    w.unmount()
  })

  it('版本轨迹：展开读取版本链，标出当前 / 已取代；再点收起', async () => {
    route({
      anima_memory_book_list: page([entry({ id: 'new', content: '名字：小李', hasHistory: true, isCorrected: true })]),
      anima_memory_history: [
        { id: 'old', content: '名字：小王', revision: 1, isRevoked: true, isLatest: false },
        { id: 'new', content: '名字：小李', revision: 2, isRevoked: false, isLatest: true },
      ],
    })
    const w = mountBook()
    await flushPromises()
    await btn(w, '版本轨迹').trigger('click')
    await flushPromises()
    expect(lastArgs('anima_memory_history')).toEqual({ id: 'new' })
    const rows = w.findAll('.book-history li').map((l) => l.text())
    expect(rows).toEqual(['v1 · 已取代名字：小王', 'v2 · 当前名字：小李'])
    await btn(w, '收起轨迹').trigger('click')
    expect(w.find('.book-history').exists()).toBe(false)
    w.unmount()
  })

  it('列表加载失败时显示后端 message，而不是 [object Object]', async () => {
    route({ anima_memory_book_list: () => Promise.reject({ code: 'ANIMA_ERROR', message: '记忆系统未初始化', retryable: false }) })
    const w = mountBook()
    await flushPromises()
    expect(w.get('.card-error').text()).toBe('记忆系统未初始化')
    w.unmount()
  })

  it('内嵌被遗忘权：默认收起；展开后已撤销列表里「被更正取代的旧版」不给恢复键，普通撤销可恢复并刷新记忆册', async () => {
    route({
      anima_memory_book_list: page([entry()]),
      anima_memory_list_revoked: [
        { id: 'old', content: '名字：小王', revision: 1, isRevoked: true, isLatest: false },
        { id: 'gone', content: '被删除的', revision: 1, isRevoked: true, isLatest: true },
      ],
      anima_memory_restore: null,
    })
    const w = mountBook()
    await flushPromises()
    expect(calls('anima_memory_list_revoked')).toHaveLength(0)
    expect(w.find('.revoked-list').exists()).toBe(false)

    await btn(w, '按条件擦除 / 已撤销记忆').trigger('click')
    await flushPromises()
    const rows = w.findAll('.revoked-item')
    expect(rows).toHaveLength(2)
    expect(rows[0].text()).toContain('旧版 · 已更正')
    expect(rows[0].find('button').exists()).toBe(false)
    expect(rows[1].find('button').text()).toBe('恢复')

    const before = calls('anima_memory_book_list').length
    await rows[1].get('button').trigger('click')
    await flushPromises()
    expect(lastArgs('anima_memory_restore')).toEqual({ id: 'gone' })
    expect(w.findAll('.revoked-item')).toHaveLength(1)
    expect(calls('anima_memory_book_list').length).toBeGreaterThan(before)

    await btn(w, '收起「按条件擦除 / 已撤销记忆」').trigger('click')
    expect(w.find('.revoked-list').exists()).toBe(false)
    w.unmount()
  })
})

// 2026-12-08 UI 优化 Step 2：核心画像容量条 / 统计口径说明 / 超长记忆折叠
describe('记忆册 · 容量条 / 统计口径 / 超长折叠', () => {
  beforeEach(() => {
    mockInvoke.mockReset()
    route({})
  })
  afterEach(() => {
    useConfirm().settle(false)
    document.querySelectorAll('.confirm-overlay').forEach((n) => n.remove())
    vi.restoreAllMocks()
  })

  it('核心画像容量条：用 transform 缩放表达比例，接近上限换危险色类', async () => {
    route({ anima_memory_book_list: page([entry()], { profileChars: 300, profileMaxChars: 1200 }) })
    const w = mountBook()
    await flushPromises()
    const meter = w.get('[role="meter"]')
    expect(meter.attributes('aria-valuenow')).toBe('300')
    expect(meter.attributes('aria-valuemax')).toBe('1200')
    expect(w.get('.profile-meter-fill').attributes('style')).toContain('scaleX(0.25)')
    expect(meter.classes()).not.toContain('is-full')
    w.unmount()

    route({ anima_memory_book_list: page([entry()], { profileChars: 1150, profileMaxChars: 1200 }) })
    const full = mountBook()
    await flushPromises()
    expect(full.get('[role="meter"]').classes()).toContain('is-full')
    full.unmount()
  })

  it('传入活跃记忆总数时标明两种统计口径的差异；不传则不显示', async () => {
    route({ anima_memory_book_list: page([entry(), entry({ id: 'm2' })]) })
    const w = mountBook({ activeCount: 12 })
    await flushPromises()
    const note = w.get('.book-caliber').text()
    expect(note).toContain('活跃记忆')
    expect(note).toContain('共 12 条')
    expect(note).toContain('记忆册只列当前有效')
    expect(w.get('.book-summary').text()).toContain('记忆册可见 2 条')
    w.unmount()

    const bare = mountBook()
    await flushPromises()
    expect(bare.find('.book-caliber').exists()).toBe(false)
    bare.unmount()
  })

  it('筛选生效时摘要标注「当前筛选」（可见条数随筛选变化）', async () => {
    route({ anima_memory_book_list: page([entry()]) })
    const w = mountBook()
    await flushPromises()
    expect(w.get('.book-summary').text()).not.toContain('当前筛选')
    await w.get('select[aria-label="按置顶筛选"]').setValue('pinned')
    await flushPromises()
    expect(w.get('.book-summary').text()).toContain('（当前筛选）')
    w.unmount()
  })

  describe('超长记忆默认折叠（jsdom 没有布局，用 scrollHeight / clientHeight 的桩模拟「被截断」）', () => {
    const LONG = '很长的一条记忆。'.repeat(40)

    function fakeLayout() {
      // 文字超过 100 个字符的段落视为被 4 行截断（内容高 200 > 可见高 80），短段落不截断
      vi.spyOn(Element.prototype, 'clientHeight', 'get').mockReturnValue(80)
      vi.spyOn(Element.prototype, 'scrollHeight', 'get').mockImplementation(function (this: Element) {
        return (this.textContent ?? '').length > 100 ? 200 : 80
      })
    }
    /** 让 getBoundingClientRect / getComputedStyle 像真布局：有内联 height 就用它，否则折叠态 80、展开态 200 */
    function fakeBox() {
      vi.spyOn(Element.prototype, 'getBoundingClientRect').mockImplementation(function (this: Element) {
        const el = this as HTMLElement
        const inline = parseFloat(el.style.height)
        const h = Number.isFinite(inline) ? inline : el.classList.contains('book-clamp') ? 80 : 200
        return { height: h, width: 300, top: 0, left: 0, right: 300, bottom: h, x: 0, y: 0, toJSON: () => ({}) } as DOMRect
      })
      vi.spyOn(window, 'getComputedStyle').mockReturnValue({ lineHeight: '20px', transitionDuration: '0.3s' } as CSSStyleDeclaration)
    }
    const setReducedMotion = (on: boolean) =>
      Object.defineProperty(window, 'matchMedia', { configurable: true, value: () => ({ matches: on }) })
    const settle = async () => { await flushPromises(); await nextTick(); await flushPromises() }
    const transitionEnd = (el: Element) =>
      el.dispatchEvent(Object.assign(new Event('transitionend'), { propertyName: 'height' }))
    const firstItem = (w: VueWrapper) => w.findAll('.book-item')[0]
    const para = (w: VueWrapper) => firstItem(w).get('#book-full-long')
    const toggleBtn = (w: VueWrapper) => firstItem(w).get('button[aria-expanded]')

    afterEach(() => {
      Reflect.deleteProperty(window, 'matchMedia')
      vi.useRealTimers()
    })

    async function mountLong() {
      route({ anima_memory_book_list: page([entry({ id: 'long', content: LONG }), entry({ id: 'short', content: '短' })]) })
      const w = mountBook()
      await settle()
      return w
    }

    it('只有实测被截断的条目才有「展开全文」；点击切换 aria-expanded / 文案，再点收起（段落始终是同一个节点）', async () => {
      fakeLayout()
      const w = await mountLong()
      const items = w.findAll('.book-item')
      expect(items[1].text()).not.toContain('展开全文')
      expect(items[1].find('.book-clamp').exists()).toBe(true)

      const toggle = toggleBtn(w)
      expect(toggle.text()).toBe('展开全文')
      expect(toggle.attributes('aria-expanded')).toBe('false')
      expect(toggle.attributes('aria-controls')).toBe('book-full-long')
      expect(para(w).classes()).toContain('book-clamp')
      const node = para(w).element

      await toggle.trigger('click') // jsdom 无布局 → 直接跳到终态
      await settle()
      expect(toggleBtn(w).text()).toBe('收起')
      expect(toggleBtn(w).attributes('aria-expanded')).toBe('true')
      expect(para(w).text()).toBe(LONG)
      expect(para(w).classes()).not.toContain('book-clamp')
      expect(para(w).element).toBe(node)

      await toggleBtn(w).trigger('click')
      await settle()
      expect(toggleBtn(w).text()).toBe('展开全文')
      expect(toggleBtn(w).attributes('aria-expanded')).toBe('false')
      expect(para(w).classes()).toContain('book-clamp')
      expect(para(w).element).toBe(node)
      w.unmount()
    })

    it('不再同时挂载两个互斥的 CollapseReveal：一条记忆只有一个正文段落，切换前后都不出现折叠容器', async () => {
      fakeLayout()
      const w = await mountLong()
      expect(firstItem(w).findAllComponents(CollapseReveal)).toHaveLength(0)
      expect(firstItem(w).findAll('.book-content')).toHaveLength(1)
      await toggleBtn(w).trigger('click')
      await settle()
      expect(firstItem(w).findAllComponents(CollapseReveal)).toHaveLength(0)
      expect(firstItem(w).findAll('.book-content')).toHaveLength(1)
      expect(firstItem(w).findAll('.cr-clip, .collapse-reveal')).toHaveLength(0)
      w.unmount()
    })

    it('展开：高度先钉在 4 行 → 摘 .book-clamp → 单向过渡到完整高度；transitionend 后清掉内联高度与动画类', async () => {
      fakeLayout(); fakeBox()
      const w = await mountLong()
      const p = para(w).element as HTMLElement

      await toggleBtn(w).trigger('click')
      await settle()
      expect(p.classList.contains('book-clamp')).toBe(false)
      expect(p.classList.contains('is-animating')).toBe(true)
      expect(p.style.height).toBe('200px') // 终值；起始 80px 已在同一帧里钉过
      expect(toggleBtn(w).attributes('aria-expanded')).toBe('true')

      transitionEnd(p)
      await settle()
      expect(p.style.height).toBe('')
      expect(p.classList.contains('is-animating')).toBe(false)
      expect(p.classList.contains('book-clamp')).toBe(false)
      w.unmount()
    })

    it('收起：先从完整高度过渡到 4 行高度，过渡期间 .book-clamp 不挂（不闪烁）；结束后才挂回，同样有计时器兜底', async () => {
      fakeLayout(); fakeBox()
      const w = await mountLong()
      const p = para(w).element as HTMLElement
      await toggleBtn(w).trigger('click')
      await settle()
      transitionEnd(p)
      await settle()

      vi.useFakeTimers()
      await toggleBtn(w).trigger('click')
      await nextTick(); await nextTick()
      expect(toggleBtn(w).attributes('aria-expanded')).toBe('false')
      expect(p.style.height).toBe('80px') // lineHeight 20 × 4 行
      expect(p.classList.contains('book-clamp')).toBe(false) // 过渡中不提前挂回，避免文本被硬裁切
      expect(p.classList.contains('is-animating')).toBe(true)

      await vi.advanceTimersByTimeAsync(380 + 10) // transitionend 没来时由计时器收尾
      expect(p.classList.contains('book-clamp')).toBe(true)
      expect(p.style.height).toBe('')
      expect(p.classList.contains('is-animating')).toBe(false)
      w.unmount()
    })

    it('展开过渡中途再点「收起」：从当前高度原地换向，段落节点不重建', async () => {
      fakeLayout(); fakeBox()
      const w = await mountLong()
      const p = para(w).element as HTMLElement
      await toggleBtn(w).trigger('click')
      await settle()
      expect(p.style.height).toBe('200px')

      await toggleBtn(w).trigger('click') // 还没 transitionend 就反向
      await settle()
      expect(toggleBtn(w).attributes('aria-expanded')).toBe('false')
      expect(p.style.height).toBe('80px')
      expect(para(w).element).toBe(p)
      w.unmount()
    })

    it('prefers-reduced-motion：直接跳到终态，不钉高度、不挂动画类', async () => {
      fakeLayout(); fakeBox(); setReducedMotion(true)
      const w = await mountLong()
      const p = para(w).element as HTMLElement
      await toggleBtn(w).trigger('click')
      await settle()
      expect(p.style.height).toBe('')
      expect(p.classList.contains('is-animating')).toBe(false)
      expect(p.classList.contains('book-clamp')).toBe(false)
      expect(toggleBtn(w).attributes('aria-expanded')).toBe('true')
      w.unmount()
    })

    it('折叠行数写在样式里且为 4 行；过渡只在 .is-animating 上、用 Token 时长，且不再依赖 CollapseReveal', () => {
      const src = readFileSync(resolve(process.cwd(), 'src/views/settings/MemoryBookCard.vue'), 'utf8')
      expect(src).toMatch(/\.book-clamp\s*\{[^}]*-webkit-line-clamp:\s*4;/)
      expect(src).toMatch(/const CLAMP_LINES = 4\b/)
      expect(src).not.toMatch(/import CollapseReveal/)
      expect(src).not.toMatch(/<CollapseReveal/)
      const anim = /\.book-content\.is-animating\s*\{([^}]*)\}/.exec(src)![1]
      expect(anim).toMatch(/transition:\s*height var\(--duration-normal\) var\(--ease-out\)/)
      expect(anim).toMatch(/overflow:\s*hidden/)
      expect(src.match(/transition:[^;]*\b(max-height|height)\b/g)).toHaveLength(1) // 全组件只有这一处布局类过渡
      expect(src).not.toMatch(/transition:\s*all/)
    })
  })
})
