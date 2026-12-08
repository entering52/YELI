import { describe, it, expect } from 'vitest'
import { mount } from '@vue/test-utils'
import SessionSidebar from '@/views/chat/SessionSidebar.vue'
import type { SessionMeta } from '@/types/session'

const DAY = 86_400_000
const long = Date.now() - 10 * DAY

const sessions: SessionMeta[] = [
  { id: 'today', title: '今天的本地会话', updatedAt: Date.now(), type: 'local' },
  { id: 'old-local', title: '很久以前的本地会话标题很长很长很长', updatedAt: long, type: 'local' },
  { id: 'old-qq', title: 'QQ 会话', updatedAt: long, type: 'im-qq' },
  { id: 'old-wx', title: '微信会话', updatedAt: long, type: 'im-wechat' },
  { id: 'old-owner', title: '统一会话', updatedAt: long, type: 'im-owner' },
  { id: 'today-wx', title: '今天的微信', updatedAt: Date.now(), type: 'im-wechat' },
]

const mountSidebar = () => mount(SessionSidebar, { props: { sessions, activeSessionId: 'today', isOpen: true } })
const item = (w: ReturnType<typeof mountSidebar>, title: string) =>
  w.findAll('.session-item').find(i => i.find('.s-title').text() === title)!

describe('SessionSidebar · 日期并入副标题槽位', () => {
  it('不再有与标题同行的 .s-time；「更早」分组的本地会话日期落在标题下的副标题行', () => {
    const w = mountSidebar()
    expect(w.find('.s-time').exists()).toBe(false)
    const row = item(w, '很久以前的本地会话标题很长很长很长')
    expect(row.find('.s-sub').text()).toMatch(/^\d{1,2}月\d{1,2}日$/)
    // 标题自己独占一行宽度：同一个 .s-body 里只有 标题 + 副标题 两个子节点
    expect(row.find('.s-body').element.children).toHaveLength(2)
  })

  it('IM 会话在「更早」：渠道信息与日期共用同一个副标题（「QQ 消息 · 12月3日」）', () => {
    const w = mountSidebar()
    expect(item(w, 'QQ 会话').find('.s-sub').text()).toMatch(/^QQ 消息 · \d{1,2}月\d{1,2}日$/)
    expect(item(w, '微信会话').find('.s-sub').text()).toMatch(/^微信消息 · \d{1,2}月\d{1,2}日$/)
    expect(item(w, '统一会话').find('.s-sub').text()).toMatch(/^IM 消息 · \d{1,2}月\d{1,2}日$/)
  })

  it('「今天 / 昨天」分组：日期由分组标签承载，本地会话没有副标题，IM 会话只有渠道信息', () => {
    const w = mountSidebar()
    expect(item(w, '今天的本地会话').find('.s-sub').exists()).toBe(false)
    expect(item(w, '今天的微信').find('.s-sub').text()).toBe('微信消息')
  })

  it('搜索仍按渠道副标题匹配（日期不参与搜索）', async () => {
    const w = mountSidebar()
    await w.get('input[type="search"]').setValue('QQ 消息')
    expect(w.findAll('.session-item').map(i => i.find('.s-title').text())).toEqual(['QQ 会话'])
  })
})

describe('SessionSidebar · IM 会话图标', () => {
  it('IM 会话用 256×256 单色线性内联 SVG（跟随 currentColor），不再是彩色 Emoji', () => {
    const w = mountSidebar()
    for (const t of ['QQ 会话', '微信会话', '统一会话', '今天的微信', '今天的本地会话']) {
      const icon = item(w, t).find('.s-icon-wrap .icon-wrap svg')
      expect(icon.exists(), `${t} 没有 SVG 图标`).toBe(true)
      expect(icon.attributes('viewBox')).toBe('0 0 256 256')
    }
    expect(w.html()).not.toMatch(/\u{1F4AC}|\u{1F49A}|\u2709/u)
    expect(w.find('.session-im-icon').exists()).toBe(false)
  })

  it('三种 IM 渠道的图标互不相同', () => {
    const w = mountSidebar()
    const d = (t: string) => item(w, t).find('.s-icon-wrap svg').html()
    expect(new Set([d('QQ 会话'), d('微信会话'), d('统一会话'), d('今天的本地会话')]).size).toBe(4)
  })
})
