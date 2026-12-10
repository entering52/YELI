// SpeechBubble（hub / deskpet 共用）：代码块紧凑渲染、关闭按钮、悬停事件、鼠标事件不冒泡到拖拽热区
import { describe, it, expect, vi } from 'vitest'
import { mount } from '@vue/test-utils'
import SpeechBubble from '@/components/SpeechBubble.vue'

const CODE_MSG = '看这里：\n```ts\nconst a = 1\nconst b = 2\n```\n就这样'

describe('SpeechBubble', () => {
  it('代码块原样渲染：首行无缩进空格、末尾无空行', () => {
    const w = mount(SpeechBubble, { props: { visible: true, message: CODE_MSG } })
    const pre = w.find('pre.bubble-code')
    expect(pre.exists()).toBe(true)
    // pre 的 textContent 必须正好是代码内容——模板缩进/换行一旦漏进 pre 就会多出前导空白与尾部空行
    expect(pre.element.textContent).toBe('const a = 1\nconst b = 2')
    // pre 里只有一个 <code> 子节点，没有前后空白文本节点
    expect(pre.element.childNodes).toHaveLength(1)
    expect(pre.element.firstChild?.nodeName).toBe('CODE')
  })

  it('关闭按钮只抛 close，由宿主决定显隐', async () => {
    const w = mount(SpeechBubble, { props: { visible: true, message: 'hi' } })
    await w.find('button.bubble-close').trigger('click')
    expect(w.emitted('close')).toHaveLength(1)
    expect(w.find('.yeli-speech-bubble').exists(), '组件不得自己隐藏').toBe(true)
  })

  it('悬停进出抛 hover(true/false)', async () => {
    const w = mount(SpeechBubble, { props: { visible: true, message: 'hi' } })
    const el = w.find('.yeli-speech-bubble')
    await el.trigger('mouseenter')
    await el.trigger('mouseleave')
    expect(w.emitted('hover')).toEqual([[true], [false]])
  })

  it('气泡内的 mousedown / click 不冒泡到宿主（桌宠模型拖拽热区收不到）', async () => {
    const onHostDown = vi.fn()
    const onHostClick = vi.fn()
    const parent = document.createElement('div')
    parent.addEventListener('mousedown', onHostDown)
    parent.addEventListener('click', onHostClick)
    document.body.appendChild(parent)
    const w = mount(SpeechBubble, { props: { visible: true, message: 'hi' }, attachTo: parent })
    await w.find('.bubble-content').trigger('mousedown')
    await w.find('.bubble-content').trigger('click')
    expect(onHostDown).not.toHaveBeenCalled()
    expect(onHostClick).not.toHaveBeenCalled()
    w.unmount()
    parent.remove()
  })

  it('不可见时不渲染', () => {
    const w = mount(SpeechBubble, { props: { visible: false, message: 'hi' } })
    expect(w.find('.yeli-speech-bubble').exists()).toBe(false)
  })
})
