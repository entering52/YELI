// 记忆管理页（2026-12-08 UI 优化 Step 2）：3 个子 Tab 的结构与行为。
//   · 记忆册 / 心境与星图 / 引擎与数据 三个子视图都用 v-show 保活——切走再切回，检索输入等状态不丢；
//   · 「危险操作区」独立、两枚清除按钮都是描边危险按钮（禁止实心粉底），导出不在危险区里；
//   · 统计口径：活跃记忆总数在「心境与星图」里说明、并作为 activeCount 传给记忆册；
//   · 页面里不再有原生彩色 Emoji（Windows 缺字方块），图标一律是内联线性 SVG。
// 清除 / 嵌入引擎的行为各有专门的用例（MemorySettings.clearAll / MemorySettings.embedding），这里只钉页面结构。
import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest'
import { mount, flushPromises, type VueWrapper } from '@vue/test-utils'
import MemorySettings from '@/views/settings/MemorySettings.vue'
import MemoryBookCard from '@/views/settings/MemoryBookCard.vue'
import { mockInvoke } from '../../mocks/tauri-core'

vi.mock('@/composables/useConfirm', () => ({
  useConfirm: () => ({ confirm: vi.fn(), notify: vi.fn() }),
}))

const STATS = { active_count: 12, dream_insights: 2, avg_retention: 0.5, mood: { valence: 0, arousal: 0, description: '宁静' } }
const EMOJI = /\p{Extended_Pictographic}/u

let w: VueWrapper

const tab = (label: string) => {
  const b = w.findAll('[role="tab"]').find((x) => x.text() === label)
  if (!b) throw new Error(`找不到子 Tab「${label}」`)
  return b
}
const panel = (id: 'book' | 'mood' | 'data') => w.get(`#mem-panel-${id}`)
const hidden = (id: 'book' | 'mood' | 'data') => (panel(id).attributes('style') ?? '').includes('display: none')

describe('记忆管理页 · 3 个子 Tab', () => {
  beforeEach(async () => {
    mockInvoke.mockReset()
    mockInvoke.mockImplementation((cmd: string, args?: { cmd?: { type: string } }) => {
      if (cmd === 'anima_stats') return Promise.resolve(STATS)
      if (cmd === 'anima_get_mood') return Promise.resolve({ valence: 0.25, arousal: 0.5, description: '平和' })
      if (cmd === 'anima_recall') return Promise.resolve([])
      if (cmd === 'rpc_handler' && args?.cmd?.type === 'configGetBatch') return Promise.resolve({})
      return Promise.resolve(null)
    })
    // shallow 桩掉记忆册 / 嵌入引擎等子组件；线性图标要渲染真的（下面的 Emoji / SVG 规范断言读它）
    w = mount(MemorySettings, { shallow: true, attachTo: document.body, global: { stubs: { SettingsLineIcon: false } } })
    await flushPromises()
  })
  afterEach(() => {
    w.unmount()
    vi.restoreAllMocks()
  })

  it('顶部是轻量分段 Tab：记忆册 / 心境与星图 / 引擎与数据，默认选中「记忆册」', () => {
    const tabs = w.findAll('[role="tab"]')
    expect(tabs.map((t) => t.text())).toEqual(['记忆册', '心境与星图', '引擎与数据'])
    expect(w.get('[role="tablist"]').classes()).toContain('seg-group')
    expect(tabs.every((t) => t.classes().includes('seg-btn'))).toBe(true)
    expect(tabs[0].attributes('aria-selected')).toBe('true')
    expect(tabs[0].classes()).toContain('active')
    expect(tabs[1].attributes('aria-selected')).toBe('false')
    expect(hidden('book')).toBe(false)
    expect(hidden('mood')).toBe(true)
    expect(hidden('data')).toBe(true)
  })

  it('页头与子 Tab 栏在固定顶部区 .memory-head（非 sticky，在滚动区外），三个子视图是它的兄弟滚动面板：长子视图滚动时头部不动、不遮挡', () => {
    const page = w.get('.memory-page').element
    const head = w.get('.memory-head')
    expect(head.find('[role="tablist"]').exists()).toBe(true)
    expect(head.html()).toContain('记忆管理') // shallow 下页头是桩，标题在 title 属性里
    for (const id of ['book', 'mood', 'data'] as const) {
      expect(head.find(`#mem-panel-${id}`).exists()).toBe(false)
      expect(panel(id).element.parentElement).toBe(page)
    }
    expect(page.firstElementChild).toBe(head.element) // 头部在所有子视图之前
    // 三个面板都保活（v-show，不销毁）且都是 .memory-panel（滚动容器类），头部自己不滚动
    for (const id of ['book', 'mood', 'data'] as const) expect(panel(id).classes()).toContain('memory-panel')
    expect(head.classes()).not.toContain('memory-panel')
  })

  it('每个 Tab 都对应一个带 aria 关联的 tabpanel', () => {
    for (const id of ['book', 'mood', 'data'] as const) {
      expect(w.get(`#mem-tab-${id}`).attributes('aria-controls')).toBe(`mem-panel-${id}`)
      expect(panel(id).attributes('role')).toBe('tabpanel')
      expect(panel(id).attributes('aria-labelledby')).toBe(`mem-tab-${id}`)
    }
  })

  it('点击切换子 Tab：只显示选中的那一个；三个子视图都保活（v-show，不销毁）', async () => {
    await tab('心境与星图').trigger('click')
    expect(tab('心境与星图').attributes('aria-selected')).toBe('true')
    expect(hidden('book')).toBe(true)
    expect(hidden('mood')).toBe(false)
    await tab('引擎与数据').trigger('click')
    expect(hidden('mood')).toBe(true)
    expect(hidden('data')).toBe(false)
    // 三个面板都还在 DOM 里
    expect(w.findAll('[role="tabpanel"]')).toHaveLength(3)
  })

  it('切走再切回，「让夜璃回忆」输入框里的内容还在', async () => {
    const input = w.get('input[aria-label="让夜璃回忆的关键词"]')
    await input.setValue('咖啡')
    await tab('引擎与数据').trigger('click')
    await tab('记忆册').trigger('click')
    expect((w.get('input[aria-label="让夜璃回忆的关键词"]').element as HTMLInputElement).value).toBe('咖啡')
  })

  it('方向键 / Home / End 在子 Tab 间移动选中', async () => {
    const list = w.get('[role="tablist"]')
    await list.trigger('keydown', { key: 'ArrowRight' })
    expect(tab('心境与星图').attributes('aria-selected')).toBe('true')
    await list.trigger('keydown', { key: 'End' })
    expect(tab('引擎与数据').attributes('aria-selected')).toBe('true')
    await list.trigger('keydown', { key: 'ArrowRight' }) // 末尾回绕
    expect(tab('记忆册').attributes('aria-selected')).toBe('true')
    await list.trigger('keydown', { key: 'ArrowLeft' }) // 开头回绕
    expect(tab('引擎与数据').attributes('aria-selected')).toBe('true')
    await list.trigger('keydown', { key: 'Home' })
    expect(tab('记忆册').attributes('aria-selected')).toBe('true')
  })

  it('「记忆册」子视图：回忆输入框 + 记忆册，并把活跃记忆总数传给记忆册做口径对照', () => {
    expect(panel('book').find('input[aria-label="让夜璃回忆的关键词"]').exists()).toBe(true)
    const book = panel('book').findComponent(MemoryBookCard)
    expect(book.exists()).toBe(true)
    expect(book.props('activeCount')).toBe(12)
  })

  it('「心境与星图」子视图：心境卡 + 统计概览 + 统计口径说明 + 自我反思', () => {
    const p = panel('mood')
    expect(p.get('.mood-label').text()).toBe('平和')
    expect(p.get('.mood-meta').text()).toContain('效价 0.25')
    expect(p.findAll('.stat-tile').map((t) => t.get('.stat-value').text())).toEqual(['12', '2', '50%'])
    expect(p.get('.stat-note').text()).toContain('「活跃记忆」统计记忆库里所有未撤销的记录')
    expect(p.get('.stat-note').text()).toContain('「记忆册」只列当前有效的记忆')
    expect(p.text()).toContain('自我反思')
    expect(p.text()).toContain('暂无操作记录。')
  })

  it('「引擎与数据」子视图：嵌入引擎 + 导出 + 独立的危险操作区', () => {
    const p = panel('data')
    expect(p.findComponent({ name: 'EmbeddingSettings' }).exists()).toBe(true)
    expect(p.text()).toContain('导出记忆')
    expect(p.find('.danger-zone').exists()).toBe(true)
  })

  it('危险操作区：「清除全部记忆」「清除全部数据」都是描边危险按钮，没有实心底；导出不在危险区里', () => {
    const zone = w.get('.danger-zone')
    const buttons = zone.findAll('button')
    expect(buttons.map((b) => b.text())).toEqual(['清除全部记忆', '清除全部数据'])
    for (const b of buttons) {
      expect(b.classes()).toEqual(expect.arrayContaining(['primary-btn', 'danger', 'outline']))
    }
    // 整页不得再有「实心危险」按钮：danger 必须伴随 outline
    const solid = w.findAll('button.danger').filter((b) => !b.classes().includes('outline'))
    expect(solid).toHaveLength(0)
    expect(zone.text()).not.toContain('导出记忆')
    expect(zone.attributes('role')).toBe('group')
    expect(zone.attributes('aria-labelledby')).toBe('mem-danger-title')
  })

  it('整页没有原生彩色 Emoji；图标是内联线性 SVG（currentColor、stroke-width=16）', () => {
    expect(w.text()).not.toMatch(EMOJI)
    expect(w.html()).not.toMatch(EMOJI)
    const icons = w.findAll('svg.sli')
    expect(icons.length).toBeGreaterThan(5)
    for (const svg of icons) {
      expect(svg.attributes('viewBox')).toBe('0 0 256 256')
      expect(svg.attributes('stroke')).toBe('currentColor')
      expect(svg.attributes('stroke-width')).toBe('16')
      expect(svg.attributes('aria-hidden')).toBe('true')
    }
  })
})
