// 设置中心侧栏搜索：按页签名 / 分组名即时过滤；过滤不切走右侧当前页；Esc / 清空键复位；无匹配温和空态
import { describe, it, expect } from 'vitest'
import { defineComponent, h, ref } from 'vue'
import { mount } from '@vue/test-utils'
import SettingsSidebarNav from '@/views/settings/SettingsSidebarNav.vue'
import { settingsTabs } from '@/views/settings/settingsTabs'

function mountNav(initial = 'ai') {
  const active = ref(initial)
  const Host = defineComponent({
    setup: () => () => h(SettingsSidebarNav, { modelValue: active.value, 'onUpdate:modelValue': (v: string) => { active.value = v } }),
  })
  const w = mount(Host, { attachTo: document.body })
  return { w, active }
}
const labels = (w: ReturnType<typeof mountNav>['w']) => w.findAll('button.sidebar-item').map(b => b.text())

describe('SettingsSidebarNav 搜索', () => {
  it('无关键词时列出全部 15 项，点击切换当前页', async () => {
    const { w, active } = mountNav('general')
    expect(labels(w)).toEqual(settingsTabs.map(t => t.label))
    await w.findAll('button.sidebar-item').find(b => b.text() === '模型管理')!.trigger('click')
    expect(active.value).toBe('models')
    w.unmount()
  })

  it('按页签名过滤（忽略大小写与空格），只留命中所在的分组', async () => {
    const { w } = mountNav()
    await w.find('input.search-input').setValue('ai引擎')
    expect(labels(w)).toEqual(['AI 引擎管理'])
    expect(w.findAll('.sidebar-group-title').map(t => t.text())).toEqual(['引擎与扩展'])
    w.unmount()
  })

  it('分组名命中 ⇒ 整组列出', async () => {
    const { w } = mountNav()
    await w.find('input.search-input').setValue('连接')
    expect(labels(w)).toEqual(['IM 接入', 'A2A 服务', '关于夜璃'])
    w.unmount()
  })

  it('过滤掉当前页也不切走或清空它（保住右侧未保存的编辑态）', async () => {
    const { w, active } = mountNav('persona')
    await w.find('input.search-input').setValue('插件')
    expect(labels(w)).toEqual(['插件管理'])
    expect(active.value).toBe('persona')
    await w.find('input.search-input').setValue('')
    expect(w.find('button.sidebar-item.active').text()).toBe('人格设定')
    w.unmount()
  })

  it('Esc 复位搜索（输入法合成态的 Esc 不算）；清空键同样复位', async () => {
    const { w } = mountNav()
    const input = w.find('input.search-input')
    await input.setValue('语音')
    await input.trigger('keydown', { key: 'Escape', isComposing: true })
    expect((input.element as HTMLInputElement).value).toBe('语音')
    await input.trigger('keydown', { key: 'Escape' })
    expect((input.element as HTMLInputElement).value).toBe('')
    expect(labels(w)).toHaveLength(15)

    await input.setValue('语音')
    await w.find('button.search-clear').trigger('click')
    expect((input.element as HTMLInputElement).value).toBe('')
    expect(w.find('button.search-clear').exists(), '没有输入时不显示清空键').toBe(false)
    w.unmount()
  })

  it('无匹配 ⇒ 温和空态 + 清空入口，点了恢复全部', async () => {
    const { w, active } = mountNav('theme')
    await w.find('input.search-input').setValue('不存在的设置')
    expect(labels(w)).toEqual([])
    expect(w.find('.sidebar-empty').text()).toContain('没有找到「不存在的设置」')
    await w.find('button.sidebar-empty-clear').trigger('click')
    expect(labels(w)).toHaveLength(15)
    expect(active.value).toBe('theme')
    w.unmount()
  })
})
