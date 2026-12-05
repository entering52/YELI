import { it, expect } from 'vitest'
import { mount } from '@vue/test-utils'
import ParamSelect from '@/components/DynamicForm/ParamSelect.vue'
import type { ParamDef } from '@/core/ParameterRegistry'

const selectDef: ParamDef = {
  key: 'model', label: '模型', type: 'select', group: 'main',
  options: [
    { label: 'GPT-4', value: 'gpt4' },
    { label: 'GPT-3.5', value: 'gpt35' },
  ],
}

it('renders label and select with options', () => {
  const wrapper = mount(ParamSelect, { props: { def: selectDef, modelValue: 'gpt4' } })
  expect(wrapper.find('label').text()).toBe('模型')
  const options = wrapper.findAll('option')
  expect(options.length).toBe(2)
  expect(options[0].text()).toBe('GPT-4')
  expect(options[1].text()).toBe('GPT-3.5')
})

it('selects the current value', () => {
  const wrapper = mount(ParamSelect, { props: { def: selectDef, modelValue: 'gpt35' } })
  expect((wrapper.find('select').element as HTMLSelectElement).value).toBe('gpt35')
})

it('emits update:modelValue on change', async () => {
  const wrapper = mount(ParamSelect, { props: { def: selectDef, modelValue: 'gpt4' } })
  await wrapper.find('select').setValue('gpt35')
  expect(wrapper.emitted('update:modelValue')?.[0]).toEqual(['gpt35'])
})
