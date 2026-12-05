import { it, expect, vi } from 'vitest'
import { mount } from '@vue/test-utils'
import DynamicForm from '@/components/DynamicForm/index.vue'
import type { ParamDef } from '@/core/ParameterRegistry'

const textDef: ParamDef = { key: 'url', label: 'URL', type: 'text', group: 'main' }
const sliderDef: ParamDef = { key: 'temp', label: '温度', type: 'range', group: 'main', min: 0, max: 100 }
const selectDef: ParamDef = { key: 'model', label: '模型', type: 'select', group: 'main', options: [{ label: 'A', value: 'a' }] }
const boolDef: ParamDef = { key: 'flag', label: '标志', type: 'boolean', group: 'main' }

const alwaysDef: ParamDef = { key: 'always_key', label: 'Always', type: 'text', group: 'main', always: true }
const dependsDef: ParamDef = { key: 'dep_key', label: 'Dep', type: 'text', group: 'main', dependsOn: (data) => !!data.enable_dep }
const skipDef: ParamDef = { key: 'name', label: 'Name', type: 'text', group: 'main' }

it('renders visible defs only', () => {
  const defs = [textDef, sliderDef, selectDef, boolDef]
  const data = { url: 'http://x', temp: 50, model: 'a', flag: true }
  const wrapper = mount(DynamicForm, { props: { defs, data } })
  expect(wrapper.text()).toContain('URL')
  expect(wrapper.text()).toContain('温度')
  expect(wrapper.text()).toContain('模型')
  expect(wrapper.text()).toContain('标志')
})

it('hides defs without data entry', () => {
  const defs = [textDef, sliderDef]
  const data = { temp: 50 }
  const wrapper = mount(DynamicForm, { props: { defs, data } })
  expect(wrapper.text()).not.toContain('URL')
  expect(wrapper.text()).toContain('温度')
})

it('always shows always defs regardless of data', () => {
  const defs = [alwaysDef]
  const wrapper = mount(DynamicForm, { props: { defs, data: {} } })
  expect(wrapper.text()).toContain('Always')
})

it('always def 缺 defaultValue 且 data 为空：不得把 undefined 传给控件', () => {
  // 首帧 data 还没异步加载完，always 项照样渲染；text 控件的 modelValue 是非可选 String
  // ⇒ 传 undefined 会刷 "Invalid prop: type check failed for prop modelValue"（2026-10-22 真机）。
  const warn = vi.spyOn(console, 'warn').mockImplementation(() => {})
  try {
    mount(DynamicForm, { props: { defs: [alwaysDef], data: {} } })
    const messages = warn.mock.calls.map((args) => args.join(' ')).join('\n')
    expect(messages).not.toContain('Invalid prop')
  } finally {
    warn.mockRestore()
  }
})

it('shows dependsOn defs only when condition met', () => {
  const defs = [dependsDef]
  const wrapper = mount(DynamicForm, { props: { defs, data: { enable_dep: true } } })
  expect(wrapper.text()).toContain('Dep')
})

it('hides dependsOn defs when condition not met', () => {
  const defs = [dependsDef]
  const wrapper = mount(DynamicForm, { props: { defs, data: {} } })
  expect(wrapper.text()).not.toContain('Dep')
})

it('shows remove button only for removable defs', () => {
  const defs = [textDef, alwaysDef, dependsDef]
  const data = { url: 'x', enable_dep: true, dep_key: 'y' }
  const wrapper = mount(DynamicForm, { props: { defs, data } })
  const btns = wrapper.findAll('button.remove-btn')
  expect(btns.length).toBe(1)
})

it('emits remove on remove button click', async () => {
  const defs = [textDef]
  const data = { url: 'x' }
  const wrapper = mount(DynamicForm, { props: { defs, data } })
  await wrapper.find('button.remove-btn').trigger('click')
  expect(wrapper.emitted('remove')?.[0]).toEqual(['url'])
})

it('emits update when child widget changes', async () => {
  const defs = [textDef]
  const data = { url: 'old' }
  const wrapper = mount(DynamicForm, { props: { defs, data } })
  const input = wrapper.find('input')
  await input.setValue('new')
  expect(wrapper.emitted('update')?.[0]).toEqual(['url', 'new'])
})

it('renders ParamAddPanel when defs are missing', () => {
  const defs = [textDef]
  const data = {}
  const wrapper = mount(DynamicForm, { props: { defs, data } })
  expect(wrapper.text()).toContain('添加参数')
})

it('handleAdd emits update with defaultValue', async () => {
  const defs = [{ ...textDef, defaultValue: 'default-val' }]
  const data = {}
  const wrapper = mount(DynamicForm, { props: { defs, data } })
  await wrapper.find('button').trigger('click')
  await wrapper.find('.add-item').trigger('click')
  expect(wrapper.emitted('update')?.[0]).toEqual(['url', 'default-val'])
})
