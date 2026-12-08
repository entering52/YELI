// SettingsLineIcon：设置中心线性图标（2026-12-08 UI 优化 Step 2，任务 4）。
// 规范与 settingsTabs.ts 一致：256×256 画布、单色线性（stroke=currentColor）、stroke-width=16、圆角端点；内联 <svg>，不走 v-html。
import { describe, it, expect } from 'vitest'
import { mount } from '@vue/test-utils'
import SettingsLineIcon, { type SettingsLineIconName } from '@/components/SettingsLineIcon.vue'

const NAMES: SettingsLineIconName[] = ['moon', 'chart', 'search', 'sparkle', 'trash', 'book', 'mirror', 'bookmark', 'scale', 'nodes', 'warning']

describe('SettingsLineIcon', () => {
  it.each(NAMES)('%s：线性规范 + 至少一个图形元素', (name) => {
    const w = mount(SettingsLineIcon, { props: { name } })
    const svg = w.get('svg')
    expect(svg.attributes('viewBox')).toBe('0 0 256 256')
    expect(svg.attributes('fill')).toBe('none')
    expect(svg.attributes('stroke')).toBe('currentColor')
    expect(svg.attributes('stroke-width')).toBe('16')
    expect(svg.attributes('stroke-linecap')).toBe('round')
    expect(svg.attributes('stroke-linejoin')).toBe('round')
    expect(svg.attributes('aria-hidden')).toBe('true')
    expect(svg.findAll('path, circle, line, rect, ellipse').length).toBeGreaterThan(0)
    // 不带任何写死的颜色
    expect(svg.html()).not.toMatch(/#[0-9a-fA-F]{3,8}\b|rgba?\(/)
  })

  it('默认 14px，可用 size 改；不同图标的图形互不相同', () => {
    expect(mount(SettingsLineIcon, { props: { name: 'moon' } }).get('svg').attributes('width')).toBe('14')
    expect(mount(SettingsLineIcon, { props: { name: 'moon', size: 11 } }).get('svg').attributes('height')).toBe('11')
    const shapes = new Set(NAMES.map((n) => mount(SettingsLineIcon, { props: { name: n } }).get('svg').html()))
    expect(shapes.size).toBe(NAMES.length)
  })
})
