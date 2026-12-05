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

it('uses defaults when min/max/step not set', () => {
  const def: ParamDef = { key: 'x', label: 'X', type: 'range', group: 'main' }
  const wrapper = mount(ParamSlider, { props: { def, modelValue: 10 } })
  const input = wrapper.find('input')
  expect(input.attributes('min')).toBe('0')
  expect(input.attributes('max')).toBe('100')
  expect(input.attributes('step')).toBe('1')
})
