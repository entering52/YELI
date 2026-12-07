// PersonaSettings：创造力温度「未设置」态的滑块视觉 + 保存成功的短暂确认反馈。
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount, type VueWrapper } from '@vue/test-utils'

const config = vi.hoisted(() => ({ get: vi.fn(), set: vi.fn() }))
vi.mock('@/composables/useRustConfig', () => ({ useRustConfig: () => config }))
vi.mock('@/api/rpc', () => ({ isConfigDegradedError: (e: { code?: string }) => e?.code === 'CONFIG_UNAVAILABLE' }))

import PersonaSettings from '@/views/settings/PersonaSettings.vue'

let wrapper: VueWrapper | null = null
async function mountLoaded(saved: { temperature: number | null; prompt: string } | null) {
  config.get.mockResolvedValue(saved)
  wrapper = mount(PersonaSettings)
  await (wrapper.vm as unknown as { loadPersona: () => Promise<void> }).loadPersona()
  await flushPromises()
  return wrapper
}
const slider = (w: VueWrapper) => w.find('input[type="range"]')
const pct = (w: VueWrapper) => (slider(w).element as HTMLInputElement).style.getPropertyValue('--range-pct')

beforeEach(() => {
  config.get.mockReset()
  config.set.mockReset().mockResolvedValue(undefined)
})
afterEach(() => {
  wrapper?.unmount()
  wrapper = null
})

describe('PersonaSettings · 创造力温度滑块', () => {
  it('temperature === null（未设置）：滑块带 .is-unset（轨道置灰/拇指弱化），徽标显示「未设置」', async () => {
    const w = await mountLoaded({ temperature: null, prompt: 'p' })
    expect(slider(w).classes()).toContain('theme-slider')
    expect(slider(w).classes()).toContain('is-unset')
    expect(w.find('.val-badge').text()).toBe('未设置')
  })

  it('未设置时拇指停在中位仅作锚点（不写值）：进度是 50%，但 .is-unset 让该进度的填充与轨道同色', async () => {
    const w = await mountLoaded({ temperature: null, prompt: 'p' })
    expect(pct(w)).toBe('50%')
    expect(config.set).not.toHaveBeenCalled()
  })

  it('已有真实值：不带 .is-unset，进度反映该值（0.5 / 0..2 = 25%）', async () => {
    const w = await mountLoaded({ temperature: 0.5, prompt: 'p' })
    expect(slider(w).classes()).not.toContain('is-unset')
    expect(pct(w)).toBe('25%')
    expect(w.find('.val-badge').text()).toBe('0.5')
  })

  it('拖动后成为真实值：.is-unset 摘掉（填充色随之平滑过渡到强调色），进度跟手', async () => {
    const w = await mountLoaded({ temperature: null, prompt: 'p' })
    const input = slider(w)
    ;(input.element as HTMLInputElement).value = '1.5'
    await input.trigger('input')
    expect(input.classes()).not.toContain('is-unset')
    expect(pct(w)).toBe('75%')
    expect(w.find('.val-badge').text()).toBe('1.5')
  })

  it('点「清除（不指定）」回到未设置：重新置灰，进度回到中位锚点', async () => {
    const w = await mountLoaded({ temperature: 1.2, prompt: 'p' })
    await w.find('.range-clear').trigger('click')
    expect(slider(w).classes()).toContain('is-unset')
    expect(pct(w)).toBe('50%')
  })
})

describe('PersonaSettings · 保存的确认反馈', () => {
  it('保存成功：按钮带 .is-confirmed 且文案变「已保存」', async () => {
    const w = await mountLoaded({ temperature: null, prompt: 'p' })
    const btn = w.find('.sph-actions .primary-btn')
    expect(btn.text()).toBe('保存')
    await btn.trigger('click')
    await flushPromises()
    expect(config.set).toHaveBeenCalledWith('persona', expect.objectContaining({ temperature: null }))
    expect(btn.classes()).toContain('is-confirmed')
    expect(btn.text()).toBe('已保存')
    expect(w.emitted('saved')).toHaveLength(1)
  })

  it('配置降级（CONFIG_UNAVAILABLE）：不确认、不 emit，绝不虚报保存成功', async () => {
    config.set.mockRejectedValue({ code: 'CONFIG_UNAVAILABLE' })
    const w = await mountLoaded({ temperature: null, prompt: 'p' })
    const btn = w.find('.sph-actions .primary-btn')
    await btn.trigger('click')
    await flushPromises()
    expect(btn.classes()).not.toContain('is-confirmed')
    expect(btn.text()).toBe('保存')
    expect(w.emitted('saved')).toBeUndefined()
  })

  it('页头统一：标题与保存按钮在 SettingsPageHeader 里', async () => {
    const w = await mountLoaded(null)
    expect(w.find('header.settings-page-header h2').text()).toBe('人格设定')
    expect(w.find('header.settings-page-header .sph-actions .primary-btn').exists()).toBe(true)
  })
})
