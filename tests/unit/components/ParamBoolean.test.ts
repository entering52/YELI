import { it, expect } from 'vitest'
import { mount } from '@vue/test-utils'
import ParamBoolean from '@/components/DynamicForm/ParamBoolean.vue'
import type { ParamDef } from '@/core/ParameterRegistry'

const boolDef: ParamDef = {
  key: 'enabled', label: '启用', type: 'boolean', group: 'main',
}

it('renders label and checkbox', () => {
  const wrapper = mount(ParamBoolean, { props: { def: boolDef, modelValue: true } })
  expect(wrapper.text()).toContain('启用')
  expect(wrapper.find('input[type="checkbox"]').element.checked).toBe(true)
})

it('reflects unchecked state', () => {
  const wrapper = mount(ParamBoolean, { props: { def: boolDef, modelValue: false } })
  expect(wrapper.find('input').element.checked).toBe(false)
})

it('emits update:modelValue on toggle', async () => {
  const wrapper = mount(ParamBoolean, { props: { def: boolDef, modelValue: false } })
  await wrapper.find('input').setValue(true)
  expect(wrapper.emitted('update:modelValue')?.[0]).toEqual([true])
})
