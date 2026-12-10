// ToolBubble：成功工具的多行 / 超长输出也能展开；文案按状态区分；只有失败态用错误色
import { describe, it, expect } from 'vitest'
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { mount } from '@vue/test-utils'
import ToolBubble from '@/views/chat/ToolBubble.vue'
import type { ToolEntry } from '@/core/chatFlow'

const tool = (over: Partial<ToolEntry>): ToolEntry =>
  ({ id: 't1', name: 'read_file', status: 'succeeded', detail: '', argsBrief: '', ...over }) as ToolEntry

async function mountExpanded(tools: ToolEntry[]) {
  const w = mount(ToolBubble, { props: { tools } })
  await w.find('button.tg-head').trigger('click')
  return w
}

describe('ToolBubble 详情展开', () => {
  it('成功 + 多行输出：「查看输出」⇄「收起输出」，内容完整，不带错误类', async () => {
    const w = await mountExpanded([tool({ detail: 'line 1\nline 2\nline 3' })])
    const btn = w.find('button.tl-detail-toggle')
    expect(btn.text()).toBe('查看输出')
    expect(w.find('.tl-detail').classes()).toContain('is-ok')
    expect(w.find('.tl-detail').classes()).not.toContain('is-error')
    await btn.trigger('click')
    expect(btn.text()).toBe('收起输出')
    expect(btn.attributes('aria-expanded')).toBe('true')
    expect(w.find('.tl-detail pre.code-block').text()).toBe('line 1\nline 2\nline 3')
    await btn.trigger('click')
    expect(btn.text()).toBe('查看输出')
  })

  it('成功 + 单行但超长：同样可展开', async () => {
    const w = await mountExpanded([tool({ detail: 'x'.repeat(61) })])
    expect(w.find('button.tl-detail-toggle').exists()).toBe(true)
  })

  it('成功 + 短单行：摘要已装下，不给展开入口', async () => {
    const w = await mountExpanded([tool({ detail: 'ok' })])
    expect(w.find('button.tl-detail-toggle').exists()).toBe(false)
  })

  it('失败：文案保持「查看错误详情」，带错误类（错误色只作用于失败态）', async () => {
    const w = await mountExpanded([tool({ status: 'failed', detail: 'ENOENT' })])
    const btn = w.find('button.tl-detail-toggle')
    expect(btn.text()).toBe('查看错误详情')
    expect(w.find('.tl-detail').classes()).toContain('is-error')
    await btn.trigger('click')
    expect(btn.text()).toBe('收起错误详情')
  })

  it('样式：默认代码块用常规文本 token，仅 .is-error 下改用 --clr-error', () => {
    const src = readFileSync(resolve(__dirname, '../../../src/views/chat/ToolBubble.vue'), 'utf8')
    const base = src.match(/\n\.code-block \{[^}]*\}/)?.[0] ?? ''
    expect(base).toContain('color: var(--text-primary)')
    expect(base).not.toContain('--clr-error')
    expect(src).toMatch(/\.tl-detail\.is-error \.code-block \{ color: var\(--clr-error\); \}/)
  })
})
