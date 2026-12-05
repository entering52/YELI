// hub 模型状态覆盖层：loading / error 两态各有独立文案与动作；empty 不渲染任何东西。
// 批 264 删掉空态大卡片（「还没有可用的 Live2D 模型」）后，「无模型」这一事实
// 只由顶部 StatusBar 的文案表达——画布上不再有任何覆盖层与按钮。
// 错误态可重试，idle/ready/empty 不渲染。
import { describe, it, expect } from 'vitest'
import { mount } from '@vue/test-utils'

import ModelStatusOverlay from '@/views/hub/ModelStatusOverlay.vue'

describe('ModelStatusOverlay', () => {
  it.each(['idle', 'ready', 'empty'] as const)('%s 不渲染覆盖层', (state) => {
    const wrapper = mount(ModelStatusOverlay, { props: { state } })
    expect(wrapper.find('.model-overlay').exists()).toBe(false)
  })

  it('empty 不渲染任何东西：无空态卡、无按钮、无文案', () => {
    const wrapper = mount(ModelStatusOverlay, { props: { state: 'empty' } })
    expect(wrapper.find('.model-empty-card').exists()).toBe(false)
    expect(wrapper.findAll('button')).toHaveLength(0)
    expect(wrapper.text()).toBe('')
  })

  // ── 反向牙（这两条改前就是绿的，作用是防止删空态时把 loading/error 一起删掉）──
  it('loading 仍显示加载指示，且不带按钮', () => {
    const wrapper = mount(ModelStatusOverlay, { props: { state: 'loading' } })
    expect(wrapper.text()).toContain('模型加载中')
    expect(wrapper.find('.loading-spinner').exists()).toBe(true)
    expect(wrapper.findAll('button')).toHaveLength(0)
  })

  it('error 仍有且仅有 1 个按钮，「重试」emit retry', async () => {
    const wrapper = mount(ModelStatusOverlay, { props: { state: 'error' } })
    expect(wrapper.text()).toContain('模型加载失败')
    const buttons = wrapper.findAll('button')
    expect(buttons).toHaveLength(1)
    await buttons[0].trigger('click')
    expect(wrapper.emitted('retry')).toHaveLength(1)
  })
})
