import { describe, it, expect } from 'vitest'
import { mount } from '@vue/test-utils'
import ParamSlider from '@/components/DynamicForm/ParamSlider.vue'
import type { ParamDef } from '@/core/ParameterRegistry'

const sliderDef: ParamDef = {
  key: 'temp', label: '温度', type: 'range', group: 'main',
  min: 0, max: 100, step: 1,
}

it('renders label and value badge', () => {
  const wrapper = mount(ParamSlider, { props: { def: sliderDef, modelValue: 50 } })
  expect(wrapper.find('label').text()).toBe('温度')
  expect(wrapper.text()).toContain('50')
})

it('renders range input with min/max/step', () => {
  const wrapper = mount(ParamSlider, { props: { def: sliderDef, modelValue: 50 } })
  const input = wrapper.find('input[type="range"]')
  expect(input.attributes('min')).toBe('0')
  expect(input.attributes('max')).toBe('100')
  expect(input.attributes('step')).toBe('1')
})

it('shows min/max labels', () => {
  const wrapper = mount(ParamSlider, { props: { def: sliderDef, modelValue: 50 } })
  expect(wrapper.text()).toContain('0')
  expect(wrapper.text()).toContain('100')
})

it('emits update:modelValue on input', () => {
  const wrapper = mount(ParamSlider, { props: { def: sliderDef, modelValue: 0 } })
  wrapper.find('input[type="range"]').setValue(75)
  expect(wrapper.emitted('update:modelValue')?.[0]).toEqual([75])
})

it('integer-step slider shows the bare number: no "x" suffix inferred from step', () => {
  // 原逻辑：step ≥ 1 一律拼 'x' → 音色编号 2 显示成「2x」（那不是倍数）
  const wrapper = mount(ParamSlider, { props: { def: sliderDef, modelValue: 2 } })
  expect(wrapper.find('.val-badge').text()).toBe('2')
})

it('shows the explicit unit when the def declares one', () => {
  const def: ParamDef = { ...sliderDef, step: 0.1, unit: 'x' }
  const wrapper = mount(ParamSlider, { props: { def, modelValue: 1.5 } })
  expect(wrapper.find('.val-badge').text()).toBe('1.5x')
})

it('writes the fill percentage onto the range input (v-range-fill)', () => {
  const wrapper = mount(ParamSlider, { props: { def: sliderDef, modelValue: 25 } })
  expect((wrapper.find('input[type="range"]').element as HTMLInputElement).style.getPropertyValue('--range-pct')).toBe('25%')
})

it('uses defaults when min/max/step not set', () => {
  const def: ParamDef = { key: 'x', label: 'X', type: 'range', group: 'main' }
  const wrapper = mount(ParamSlider, { props: { def, modelValue: 10 } })
  const input = wrapper.find('input')
  expect(input.attributes('min')).toBe('0')
  expect(input.attributes('max')).toBe('100')
  expect(input.attributes('step')).toBe('1')
})
