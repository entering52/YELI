import { describe, it, expect } from 'vitest'
import { mount } from '@vue/test-utils'
import SettingsPageHeader from '@/components/SettingsPageHeader.vue'

describe('SettingsPageHeader', () => {
  it('渲染标题（h2）与副标题', () => {
    const w = mount(SettingsPageHeader, { props: { title: '语音与合成', desc: '管理多个 TTS 语音配置' } })
    expect(w.find('h2.sph-title').text()).toBe('语音与合成')
    expect(w.find('p.sph-desc').text()).toBe('管理多个 TTS 语音配置')
  })

  it('没有 desc 时不渲染副标题段落（不留空行）', () => {
    const w = mount(SettingsPageHeader, { props: { title: '个性化外观' } })
    expect(w.find('.sph-desc').exists()).toBe(false)
  })

  it('#actions 插槽渲染在右侧操作区；不传插槽就没有操作区容器', () => {
    const bare = mount(SettingsPageHeader, { props: { title: 'A' } })
    expect(bare.find('.sph-actions').exists()).toBe(false)

    const withActions = mount(SettingsPageHeader, {
      props: { title: 'A' },
      slots: { actions: '<button class="act">保存</button>' },
    })
    expect(withActions.find('.sph-actions .act').text()).toBe('保存')
    // 操作区在文字列之后（右侧）
    const kids = Array.from(withActions.element.children).map(el => el.className)
    expect(kids).toEqual(['sph-text', 'sph-actions'])
  })

  it('根元素是 <header>（语义地标）', () => {
    const w = mount(SettingsPageHeader, { props: { title: 'A' } })
    expect(w.element.tagName).toBe('HEADER')
  })
})
