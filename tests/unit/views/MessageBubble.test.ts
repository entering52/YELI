// MessageBubble 渲染输出验证：文本段气泡的内容解析器（parsedParts）——
// 纯文本 / 代码高亮 / 图片 / 视频 / GOAL_PROPOSAL 卡片 / IM 标记 / 复制按钮输出。
// raw 流式与固化同一 Markdown 管线（含未闭合代码围栏实时呈现）。
import { describe, it, expect } from 'vitest'
import { mount } from '@vue/test-utils'
import MessageBubble from '@/views/chat/MessageBubble.vue'

const mountBubble = (message: Record<string, unknown>, extra: Record<string, unknown> = {}) =>
  mount(MessageBubble, {
    props: { message: { role: 'assistant', content: '', ...message }, copiedId: null, msgIndex: 0, ...extra },
  })

describe('MessageBubble 渲染输出', () => {
  it('assistant 纯文本 → md-part Markdown 输出 + 时间 meta', () => {
    const w = mountBubble({ content: '你好，主人！' })
    expect(w.find('.md-part').text()).toBe('你好，主人！')
    expect(w.find('.bubble-meta').exists()).toBe(true)
  })

  it('用户消息 → text-part 纯文本（不走 Markdown）', () => {
    const w = mountBubble({ role: 'user', content: '你好 **不渲染**' })
    expect(w.find('.text-part').text()).toBe('你好 **不渲染**')
    expect(w.find('.md-part').exists()).toBe(false)
  })

  it('Markdown 表格/加粗 → GFM 渲染（table/strong 输出）', () => {
    const w = mountBubble({ content: '| 项目 | 状态 |\n|------|------|\n| **心境** | 平静 |' })
    expect(w.find('.md-part table').exists()).toBe(true)
    expect(w.find('.md-part strong').text()).toBe('心境')
    // 表格原文竖线不再以纯文本输出
    expect(w.find('.md-part').text()).not.toContain('|------|')
  })

  it('raw 流式模式 → Markdown 实时渲染（同固化管线），无时间/复制 meta', () => {
    const w = mountBubble({ content: '流式 **加粗**' }, { raw: true })
    expect(w.find('.md-part').exists()).toBe(true)
    expect(w.find('.md-part strong').text()).toBe('加粗')
    expect(w.find('.text-part').exists()).toBe(false)
    expect(w.find('.bubble-meta').exists()).toBe(false)
  })

  it('raw 流式未闭合代码围栏 → 实时代码块呈现（语言头 + 已到内容）', () => {
    const w = mountBubble({ content: '写代码中\n```rust\nfn main() {' }, { raw: true })
    expect(w.find('.code-block-wrapper').exists()).toBe(true)
    expect(w.find('.code-lang').text()).toBe('rust')
    expect(w.find('.code-content code.hljs').exists()).toBe(true)
    expect(w.find('.code-content').text()).toContain('fn main')
    // 围栏前的文本段照常 Markdown 渲染
    expect(w.find('.md-part').text()).toContain('写代码中')
    expect(w.find('.bubble-meta').exists()).toBe(false)
  })

  it('代码块 → 代码容器 + 语言标签 + 高亮内容输出', () => {
    const w = mountBubble({ content: '看这个\n```js\nconst a = 1;\n```\n结束' })
    expect(w.find('.code-block-wrapper').exists()).toBe(true)
    expect(w.find('.code-lang').text()).toBe('js')
    const codeText = w.find('.code-content').text()
    expect(codeText).toContain('const')
    // 代码块前后的文本段保留
    expect(w.text()).toContain('看这个')
    expect(w.text()).toContain('结束')
  })

  it('图片语法 → img 输出（可点击预览）', () => {
    const w = mountBubble({ content: '看：![截图](https://example.com/a.png)' })
    const img = w.find('img.chat-media-img')
    expect(img.exists()).toBe(true)
    expect(img.attributes('src')).toBe('https://example.com/a.png')
  })

  it('视频语法 → video 输出', () => {
    const w = mountBubble({ content: '[video](https://example.com/v.mp4)' })
    const video = w.find('video.chat-media-video')
    expect(video.exists()).toBe(true)
    expect(video.attributes('src')).toBe('https://example.com/v.mp4')
  })

  it('GOAL_PROPOSAL → 标记原文剥离 + 提案卡片输出', () => {
    const w = mountBubble({
      content: '我建议如下\n[GOAL_PROPOSAL]{"goal":"写一个脚本"}[/GOAL_PROPOSAL]\n你觉得呢',
    })
    expect(w.find('.goal-proposal-card').exists()).toBe(true)
    expect(w.find('.goal-proposal-goal').text()).toBe('写一个脚本')
    // 气泡文本不含标记原文
    const bubbleText = w.find('.message-bubble').text()
    expect(bubbleText).not.toContain('[GOAL_PROPOSAL]')
    expect(bubbleText).toContain('我建议如下')
  })

  it('格式错误的 GOAL_PROPOSAL → 视为普通文本（不渲染卡片）', () => {
    const w = mountBubble({ content: '[GOAL_PROPOSAL]{bad json}[/GOAL_PROPOSAL]' })
    expect(w.find('.goal-proposal-card').exists()).toBe(false)
  })

  it('IM 来源消息 → IM 标记输出', () => {
    const w = mountBubble({ content: '来自 QQ 的消息', source: 'im' })
    expect(w.find('.source-tag').text()).toBe('IM')
  })

  it('assistant/user → 均有复制按钮（原型：用户消息 hover 也显示时间+复制）', () => {
    const a = mountBubble({ role: 'assistant', content: 'x' })
    expect(a.find('.copy-btn').exists()).toBe(true)
    const u = mountBubble({ role: 'user', content: 'x' })
    expect(u.find('.copy-btn').exists()).toBe(true)
  })

  it('复制按钮 → emit copy（全文）', async () => {
    const w = mountBubble({ role: 'assistant', content: '完整文本' })
    await w.find('.copy-btn').trigger('click')
    expect(w.emitted('copy')?.[0]).toEqual(['完整文本', 'full_0'])
  })
})
