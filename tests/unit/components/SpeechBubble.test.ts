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

  it('根节点不再拦 mousedown（气泡盖在角色头顶，拦掉就拖不动窗口）；click 仍不冒泡', async () => {
    const onHostDown = vi.fn()
    const onHostClick = vi.fn()
    const parent = document.createElement('div')
    parent.addEventListener('mousedown', onHostDown)
    parent.addEventListener('click', onHostClick)
    document.body.appendChild(parent)
    const w = mount(SpeechBubble, { props: { visible: true, message: 'hi' }, attachTo: parent })
    await w.find('.bubble-content').trigger('mousedown')
    await w.find('.bubble-content').trigger('click')
    expect(onHostDown).toHaveBeenCalledTimes(1)
    expect(onHostClick).not.toHaveBeenCalled()
    w.unmount()
    parent.remove()
  })

  describe('draggable：哪里按下会抛 press（宿主据此走 ≥5px 阈值拖窗）', () => {
    const mountDrag = (props: Record<string, unknown> = {}) =>
      mount(SpeechBubble, { props: { visible: true, message: CODE_MSG, draggable: true, ...props }, attachTo: document.body })

    it('文字区左键按下 → press；右键不抛；带抓手光标类', async () => {
      const w = mountDrag()
      expect(w.find('.yeli-speech-bubble').classes()).toContain('is-draggable')
      await w.find('.bubble-text').trigger('mousedown', { button: 0 })
      await w.find('.bubble-text').trigger('mousedown', { button: 2 })
      expect(w.emitted('press')).toHaveLength(1)
      w.unmount()
    })

    it('关闭按钮与代码块上按下不抛 press，也不冒泡到宿主（代码块留给选中复制）', async () => {
      const onHostDown = vi.fn()
      document.body.addEventListener('mousedown', onHostDown)
      const w = mountDrag()
      await w.find('.bubble-close').trigger('mousedown', { button: 0 })
      await w.find('.bubble-code').trigger('mousedown', { button: 0 })
      await w.find('.bubble-code code').trigger('mousedown', { button: 0 })
      expect(w.emitted('press')).toBeUndefined()
      expect(onHostDown).not.toHaveBeenCalled()
      document.body.removeEventListener('mousedown', onHostDown)
      w.unmount()
    })

    it('按在内容区纵向滚动条上不抛 press；内容区留白处按下照常抛', async () => {
      const w = mountDrag()
      const el = w.find('.bubble-content').element as HTMLElement
      Object.defineProperty(el, 'scrollHeight', { value: 500, configurable: true })
      Object.defineProperty(el, 'clientHeight', { value: 200, configurable: true })
      Object.defineProperty(el, 'clientWidth', { value: 300, configurable: true })
      el.getBoundingClientRect = () => ({ left: 10, top: 0, right: 316, bottom: 200, width: 306, height: 200, x: 10, y: 0, toJSON: () => ({}) })
      el.dispatchEvent(new MouseEvent('mousedown', { button: 0, clientX: 312, clientY: 50, bubbles: true }))
      expect(w.emitted('press'), '滚动条上按下不该开始拖窗').toBeUndefined()
      el.dispatchEvent(new MouseEvent('mousedown', { button: 0, clientX: 100, clientY: 50, bubbles: true }))
      expect(w.emitted('press')).toHaveLength(1)
      w.unmount()
    })

    it('非 draggable（hub）：不抛 press，也没有抓手光标', async () => {
      const w = mountDrag({ draggable: false })
      await w.find('.bubble-text').trigger('mousedown', { button: 0 })
      expect(w.emitted('press')).toBeUndefined()
      expect(w.find('.yeli-speech-bubble').classes()).not.toContain('is-draggable')
      w.unmount()
    })
  })

  it('不可见时不渲染', () => {
    const w = mount(SpeechBubble, { props: { visible: false, message: 'hi' } })
    expect(w.find('.yeli-speech-bubble').exists()).toBe(false)
  })
})
