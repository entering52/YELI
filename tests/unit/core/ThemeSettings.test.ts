import { afterEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import { mockOpen } from '../../mocks/tauri-dialog'
import { mockConvertFileSrc } from '../../mocks/tauri-core'
import ThemeSettings from '../../../src/views/settings/ThemeSettings.vue'

const config = vi.hoisted(() => ({ get: vi.fn(), set: vi.fn() }))
const fsMocks = vi.hoisted(() => ({ copyToAppData: vi.fn(), clearHubBackground: vi.fn() }))
vi.mock('../../../src/composables/useRustConfig', () => ({ useRustConfig: () => config }))
vi.mock('../../../src/api/fs', () => fsMocks)
// 与 src/api/rpc.ts 同一契约：只有降级专用码算降级（通用 CONFIG_ERROR 是普通失败）
vi.mock('../../../src/api/rpc', () => ({ isConfigDegradedError: (e: { code?: string }) => e.code === 'CONFIG_UNAVAILABLE' }))

afterEach(() => { vi.restoreAllMocks(); config.get.mockReset(); config.set.mockReset(); fsMocks.copyToAppData.mockReset(); fsMocks.clearHubBackground.mockReset(); mockOpen.mockReset(); mockOpen.mockResolvedValue(null); document.documentElement.className = '' })

describe('ThemeSettings', () => {
  it('offers only dark/light and normalizes a removed saved theme', async () => {
    config.get.mockResolvedValue('candleglass')
    const wrapper = mount(ThemeSettings)
    await wrapper.vm.loadTheme()
    const choices = wrapper.findAll('button.theme-card')
    expect(choices).toHaveLength(2)
    expect(choices[0].attributes('aria-pressed')).toBe('true')
    expect(choices[1].attributes('type')).toBe('button')
    wrapper.unmount()
  })
  it('applies light locally immediately, including when persistence is degraded', async () => {
    config.get.mockResolvedValue(null)
    config.set.mockRejectedValue({ code: 'CONFIG_UNAVAILABLE' })
    const wrapper = mount(ThemeSettings)
    await wrapper.findAll('button.theme-card')[1].trigger('click')
    await flushPromises()
    expect(document.documentElement.classList.contains('light-theme')).toBe(true)
    expect(config.set).toHaveBeenCalledWith('theme', 'light')
    wrapper.unmount()
  })
  it('logs a non-degraded fire-and-forget save failure', async () => {
    const log = vi.spyOn(console, 'error').mockImplementation(() => {})
    config.get.mockResolvedValue(null)
    config.set.mockRejectedValue(new Error('write failed'))
    const wrapper = mount(ThemeSettings)
    await wrapper.findAll('button.theme-card')[1].trigger('click')
    await flushPromises()
    expect(log).toHaveBeenCalledWith('[theme] save failed:', expect.any(Error))
    wrapper.unmount()
  })

  // ── 主界面背景：门禁拒绝不得按"配置降级"处理（2026-09-11 回归）──
  // 真实现场：Rust B1 文件名门禁拒绝删除 → AppError::Config → code CONFIG_ERROR。
  // 曾因前端只按 code 判降级，误点亮"ConfigManager 初始化失败"横幅 + "最近一次保存未生效"副行。
  const mountWithBg = async (imagePath: string) => {
    config.get.mockImplementation(async (key: string) => (key === 'hub.background'
      ? { imagePath, bgColor: '', bgBlur: 0, bgOpacity: 0.15 }
      : null))
    config.set.mockResolvedValue(undefined)
    const wrapper = mount(ThemeSettings)
    await flushPromises()
    return wrapper
  }

  it('清除背景文件被门禁拒绝 → 记录为普通失败，仍清空配置（不按降级吞掉）', async () => {
    const log = vi.spyOn(console, 'error').mockImplementation(() => {})
    const gateReject = { code: 'CONFIG_ERROR', message: '配置错误', retryable: false }
    fsMocks.clearHubBackground.mockRejectedValue(gateReject)
    const wrapper = await mountWithBg('C:/bg/hub_bg.1789130702812.png')
    const clearBtn = wrapper.findAll('button').find(b => b.text() === '清除')
    expect(clearBtn, '有背景时必须渲染清除按钮').toBeTruthy()
    await clearBtn!.trigger('click')
    await flushPromises()
    expect(fsMocks.clearHubBackground).toHaveBeenCalledWith('C:/bg/hub_bg.1789130702812.png')
    expect(log).toHaveBeenCalledWith('清除背景文件失败:', gateReject)
    expect(config.set).toHaveBeenCalledWith('hub.background', expect.objectContaining({ imagePath: '' }))
    wrapper.unmount()
  })

  it('替换背景：删旧文件失败仅记录，切换照常完成', async () => {
    const log = vi.spyOn(console, 'error').mockImplementation(() => {})
    fsMocks.copyToAppData.mockResolvedValue('C:/bg/hub_bg.1789130702813.png')
    fsMocks.clearHubBackground.mockRejectedValue({ code: 'CONFIG_ERROR', message: '配置错误' })
    mockOpen.mockResolvedValue('C:/pics/wall.png')
    const wrapper = await mountWithBg('C:/bg/hub_bg_1789130702812.png')
    await wrapper.findAll('button').find(b => b.text() === '选择图片')!.trigger('click')
    await flushPromises()
    expect(fsMocks.copyToAppData).toHaveBeenCalledWith('C:/pics/wall.png', expect.stringMatching(/^hub_bg\.\d+\.png$/))
    expect(config.set).toHaveBeenCalledWith('hub.background', expect.objectContaining({ imagePath: 'C:/bg/hub_bg.1789130702813.png' }))
    expect(log).toHaveBeenCalledWith('删除旧背景文件失败:', expect.anything())
    wrapper.unmount()
  })

  // ── 已选背景图的预览整合进「背景图片」卡片（2026-12-07）──
  const BG = 'C:\\Users\\me\\AppData\\backgrounds\\hub_bg.1789130702812.png'
  const bgCard = (w: Awaited<ReturnType<typeof mountWithBg>>) =>
    w.findAll('.bg-setting-card').find(c => c.find('.bg-setting-label').text() === '背景图片')!

  it('已选背景图：缩略图 + 文件名在「背景图片」卡片内，不再有独立的纯文字框', async () => {
    mockConvertFileSrc.mockImplementation((p: string) => `asset://localhost/${encodeURIComponent(p)}`)
    const wrapper = await mountWithBg(BG)
    expect(wrapper.find('.image-preview').exists()).toBe(false)
    expect(wrapper.text()).not.toContain('已选择背景图片 — 点击更换')
    const preview = bgCard(wrapper).find('.bg-image-preview')
    expect(preview.exists()).toBe(true)
    // 缩略图 URL 与主界面 HubView 同一个 convertFileSrc(imagePath)
    expect(preview.find('img').attributes('src')).toBe(`asset://localhost/${encodeURIComponent(BG)}`)
    expect(preview.find('.bg-image-name').text()).toBe('hub_bg.1789130702812.png')
    expect(preview.attributes('title')).toContain(BG)
    wrapper.unmount()
  })

  it('没有背景图时不渲染预览', async () => {
    const wrapper = await mountWithBg('')
    expect(wrapper.find('.bg-image-preview').exists()).toBe(false)
    expect(wrapper.find('.image-preview').exists()).toBe(false)
    wrapper.unmount()
  })

  it('点击缩略图 = 更换图片（弹出文件选择）', async () => {
    mockConvertFileSrc.mockImplementation((p: string) => `asset://localhost/${p}`)
    const wrapper = await mountWithBg(BG)
    await bgCard(wrapper).find('.bg-image-preview').trigger('click')
    await flushPromises()
    expect(mockOpen).toHaveBeenCalledTimes(1)
    wrapper.unmount()
  })

  it('缩略图加载失败 → 隐藏破图，仍保留文件名与更换入口', async () => {
    mockConvertFileSrc.mockImplementation((p: string) => `asset://localhost/${p}`)
    const wrapper = await mountWithBg(BG)
    await bgCard(wrapper).find('img').trigger('error')
    expect(bgCard(wrapper).find('img').exists()).toBe(false)
    expect(bgCard(wrapper).find('.bg-image-name').text()).toBe('hub_bg.1789130702812.png')
    wrapper.unmount()
  })

  it('模糊/透明度滑块的填充进度跟随当前值（--range-pct）', async () => {
    const wrapper = await mountWithBg('')
    await flushPromises()
    const sliders = wrapper.findAll('input[type="range"]')
    expect(sliders).toHaveLength(2)
    // bgBlur 0 / 0..30 → 0%；bgOpacity 0.15 / 0.05..1 → (0.15-0.05)/0.95 ≈ 10.5%
    expect((sliders[0].element as HTMLInputElement).style.getPropertyValue('--range-pct')).toBe('0%')
    expect(parseFloat((sliders[1].element as HTMLInputElement).style.getPropertyValue('--range-pct'))).toBeCloseTo(10.526, 1)
    wrapper.unmount()
  })
})
