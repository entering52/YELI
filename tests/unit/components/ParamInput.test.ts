import { describe, it, expect } from 'vitest'
import { mount } from '@vue/test-utils'
import ParamInput from '@/components/DynamicForm/ParamInput.vue'
import type { ParamDef } from '@/core/ParameterRegistry'

const baseDef: ParamDef = {
  key: 'api_url', label: 'API URL', type: 'text', group: 'main',
}

it('renders label and input with value', () => {
  const wrapper = mount(ParamInput, { props: { def: baseDef, modelValue: 'http://example.com' } })
  expect(wrapper.find('label').text()).toBe('API URL')
  expect(wrapper.find('input').element.value).toBe('http://example.com')
})

it('shows description when provided', () => {
  const def = { ...baseDef, description: 'Enter the URL' }
  const wrapper = mount(ParamInput, { props: { def, modelValue: '' } })
  expect(wrapper.text()).toContain('Enter the URL')
})

it('emits update:modelValue on input', () => {
  const wrapper = mount(ParamInput, { props: { def: baseDef, modelValue: '' } })
  wrapper.find('input').setValue('new-value')
  expect(wrapper.emitted('update:modelValue')?.[0]).toEqual(['new-value'])
})

it('does not reuse the description as the placeholder (no duplicated copy)', () => {
  const def = { ...baseDef, description: 'Enter the URL' }
  const wrapper = mount(ParamInput, { props: { def, modelValue: '' } })
  expect(wrapper.find('input').attributes('placeholder')).toBe('')
  // description 只在输入框下方出现一次
  expect(wrapper.text().split('Enter the URL').length - 1).toBe(1)
})

it('uses the explicit placeholder when provided', () => {
  const def = { ...baseDef, description: 'Enter the URL', placeholder: 'http://127.0.0.1:9880' }
  const wrapper = mount(ParamInput, { props: { def, modelValue: '' } })
  expect(wrapper.find('input').attributes('placeholder')).toBe('http://127.0.0.1:9880')
  expect(wrapper.text()).toContain('Enter the URL')
})
