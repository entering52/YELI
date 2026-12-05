import { it, expect } from 'vitest'
import { mount } from '@vue/test-utils'
import ParamAddPanel from '@/components/DynamicForm/ParamAddPanel.vue'
import type { ParamDef } from '@/core/ParameterRegistry'

it('is hidden when missingDefs is empty', () => {
  const wrapper = mount(ParamAddPanel, { props: { missingDefs: [] } })
  expect(wrapper.find('.add-panel').exists()).toBe(false)
})

it('shows trigger button with count', () => {
  const defs: ParamDef[] = [
    { key: 'a', label: 'A', type: 'text', group: 'main' },
  ]
  const wrapper = mount(ParamAddPanel, { props: { missingDefs: defs } })
  expect(wrapper.text()).toContain('添加参数')
  expect(wrapper.text()).toContain('1')
})

it('opens dropdown on trigger click', async () => {
  const defs: ParamDef[] = [
    { key: 'a', label: 'Label A', type: 'text', group: 'main' },
  ]
  const wrapper = mount(ParamAddPanel, { props: { missingDefs: defs } })
  await wrapper.find('button').trigger('click')
  expect(wrapper.text()).toContain('Label A')
})

it('emits add when clicking a missing item', async () => {
  const defs: ParamDef[] = [
    { key: 'my_key', label: 'My Param', type: 'text', group: 'main' },
  ]
  const wrapper = mount(ParamAddPanel, { props: { missingDefs: defs } })
  await wrapper.find('button').trigger('click')
  await wrapper.find('.add-item').trigger('click')
  expect(wrapper.emitted('add')?.[0]).toEqual(['my_key'])
})

it('closes dropdown after adding', async () => {
  const defs: ParamDef[] = [
    { key: 'x', label: 'X', type: 'text', group: 'main' },
  ]
  const wrapper = mount(ParamAddPanel, { props: { missingDefs: defs } })
  await wrapper.find('button').trigger('click')
  await wrapper.find('.add-item').trigger('click')
  expect(wrapper.find('.add-panel-dropdown').exists()).toBe(false)
})
