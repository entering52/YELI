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
