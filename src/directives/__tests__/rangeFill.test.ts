import { describe, it, expect } from 'vitest'
import { mount } from '@vue/test-utils'
import { defineComponent, h, ref, withDirectives, nextTick } from 'vue'
import { vRangeFill, syncRangeFill } from '../rangeFill'

function rangeEl(attrs: { min?: string; max?: string; value?: string }): HTMLInputElement {
  const el = document.createElement('input')
  el.type = 'range'
  if (attrs.min !== undefined) el.min = attrs.min
  if (attrs.max !== undefined) el.max = attrs.max
  if (attrs.value !== undefined) el.value = attrs.value
  return el
}
const pct = (el: HTMLInputElement) => el.style.getPropertyValue('--range-pct')

describe('syncRangeFill', () => {
  it('按 (value-min)/(max-min) 写入百分比', () => {
    const el = rangeEl({ min: '0', max: '2', value: '1' })
    syncRangeFill(el)
    expect(pct(el)).toBe('50%')
  })

  it('min/max 缺省时按原生默认 0–100', () => {
    const el = rangeEl({ value: '30' })
    syncRangeFill(el)
    expect(pct(el)).toBe('30%')
  })

  it('支持非零 min 与小数步长', () => {
    const el = rangeEl({ min: '0.05', max: '1', value: '0.525' })
    el.step = '0.05'
    // jsdom 会按 step 把 value 吸附到合法值；只断言落在 (0,100) 区间且写进去了
    syncRangeFill(el)
    const n = parseFloat(pct(el))
    expect(n).toBeGreaterThan(0)
    expect(n).toBeLessThan(100)
  })

  it('跨度为 0 或非法时归 0%，不写 NaN', () => {
    const el = rangeEl({ min: '5', max: '5', value: '5' })
    syncRangeFill(el)
    expect(pct(el)).toBe('0%')
  })
})

describe('v-range-fill', () => {
  function mountWith(initial: number) {
    const value = ref(initial)
    const Comp = defineComponent({
      setup() {
        return () =>
          withDirectives(
            h('input', {
              type: 'range',
              min: 0,
              max: 10,
              value: value.value,
            }),
            [[vRangeFill]],
          )
      },
    })
    const wrapper = mount(Comp, { attachTo: document.body })
    return { wrapper, value, el: wrapper.element as HTMLInputElement }
  }

  it('挂载后写入初值', async () => {
    const { el, wrapper } = mountWith(5)
    await nextTick()
    expect(pct(el)).toBe('50%')
    wrapper.unmount()
  })

  it('程序改值（组件更新）后同步', async () => {
    const { el, value, wrapper } = mountWith(2)
    await nextTick()
    expect(pct(el)).toBe('20%')
    value.value = 8
    await nextTick()
    expect(pct(el)).toBe('80%')
    wrapper.unmount()
  })

  it('用户拖动（input 事件）后同步；卸载后不再响应', async () => {
    const { el, wrapper } = mountWith(0)
    await nextTick()
    el.value = '10'
    el.dispatchEvent(new Event('input'))
    expect(pct(el)).toBe('100%')

    wrapper.unmount()
    el.value = '0'
    el.dispatchEvent(new Event('input'))
    expect(pct(el)).toBe('100%') // 监听已移除：保持卸载前的值
  })
})
