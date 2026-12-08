import { describe, it, expect } from 'vitest'
import { mount } from '@vue/test-utils'
import HudToggle from '@/views/hub/HudToggle.vue'

describe('HudToggle · 纯净模式开关', () => {
  it('HUD 显示时：睁眼图标（无斜线）、aria-pressed=false、提示「隐去」', () => {
    const w = mount(HudToggle, { props: { pure: false } })
    expect(w.attributes('aria-pressed')).toBe('false')
    expect(w.attributes('title')).toContain('隐去')
    expect(w.find('svg line').exists()).toBe(false)
    expect(w.classes()).not.toContain('on')
  })

  it('纯净态：闭眼斜线、aria-pressed=true、提示「显示」，仍是可点的恢复入口', async () => {
    const w = mount(HudToggle, { props: { pure: true } })
    expect(w.attributes('aria-pressed')).toBe('true')
    expect(w.attributes('title')).toContain('显示')
    expect(w.find('svg line').exists()).toBe(true)
    expect(w.classes()).toContain('on')
    await w.trigger('click')
    expect(w.emitted('toggle')).toHaveLength(1)
  })

  it('读屏名称固定（状态由 aria-pressed 表达，不随状态改名）', () => {
    const a = mount(HudToggle, { props: { pure: false } })
    const b = mount(HudToggle, { props: { pure: true } })
    expect(a.attributes('aria-label')).toBe('纯净模式')
    expect(b.attributes('aria-label')).toBe('纯净模式')
  })
})
