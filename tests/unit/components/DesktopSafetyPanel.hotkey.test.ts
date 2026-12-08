import { afterEach, describe, expect, it } from 'vitest'
import { mount, type VueWrapper } from '@vue/test-utils'
import DesktopSafetyPanel from '@/components/DesktopSafetyPanel.vue'
import type { DesktopSafetyStatus } from '@/api/goal'

const ok: DesktopSafetyStatus = { available: true, enabled: false, reason: null, targets: [] }
let wrapper: VueWrapper | null = null
function mountPanel(current: DesktopSafetyStatus | null, over: Record<string, unknown> = {}) {
  wrapper = mount(DesktopSafetyPanel, {
    attachTo: document.body,
    props: {
      desktopSafety: current, desktopSafetyCurrent: current, desktopSafetyLoading: false, desktopSafetyError: null,
      desktopSafetyListenerErrors: [], desktopSafetyListenersPending: 0, desktopEmergencyReceived: false,
      cancellingGoalIds: new Set<string>(), ...over,
    },
  })
  return wrapper
}
afterEach(() => { wrapper?.unmount(); wrapper = null })

describe('DesktopSafetyPanel · 免责说明收进提示图标', () => {
  it('静态免责说明不再占正文：只在提示气泡里，标题旁有一个带说明的 ⓘ 按钮', () => {
    const w = mountPanel(ok)
    expect(w.findAll('.desktop-safety-note').map(n => n.text())).toEqual(['无登记任务'])
    const tip = w.get('.desktop-safety-tip')
    expect(tip.attributes('role')).toBe('tooltip')
    expect(tip.text()).toContain('默认关闭；此处仅展示状态')
    expect(tip.text()).toContain('取消或急停均需等待安全检查点')
    const info = w.get('.desktop-safety-info')
    expect(info.attributes('aria-label')).toBe('电脑操作说明')
    expect(info.attributes('aria-describedby')).toBe(tip.attributes('id'))
  })

  it('点击图标钉住气泡（aria-expanded + .open），再点或 Esc 收起', async () => {
    const w = mountPanel(ok)
    const info = w.get('.desktop-safety-info')
    expect(info.attributes('aria-expanded')).toBe('false')
    await info.trigger('click')
    expect(info.attributes('aria-expanded')).toBe('true')
    expect(w.get('.desktop-safety-help').classes()).toContain('open')
    await info.trigger('click')
    expect(w.get('.desktop-safety-help').classes()).not.toContain('open')

    await info.trigger('click')
    await w.get('.desktop-safety-help').trigger('keydown', { key: 'Escape' })
    expect(info.attributes('aria-expanded')).toBe('false')
  })

  it('标题行里说明按钮不抢「刷新状态」：刷新按钮有自己的类名且仍在行尾', () => {
    const w = mountPanel(ok)
    const kids = [...w.get('.desktop-safety-head').element.children].map(el => el.className.split(' ')[0])
    expect(kids).toEqual(['', 'desktop-safety-help', 'desktop-safety-switch', 'desktop-safety-button'])
    expect(w.get('.desktop-safety-refresh').text()).toBe('刷新状态')
  })
})

describe('DesktopSafetyPanel · 急停热键胶囊', () => {
  it('三态着色：可用 = ok / 已确认不可用 = bad / 未查到 = unknown（未知不能报喜）', () => {
    expect(mountPanel(ok).get('.desktop-safety-hotkey').classes()).toContain('tone-ok')
    wrapper?.unmount()
    expect(mountPanel({ ...ok, available: false, reason: '被占用' }).get('.desktop-safety-hotkey').classes()).toContain('tone-bad')
    wrapper?.unmount()
    expect(mountPanel(null).get('.desktop-safety-hotkey').classes()).toContain('tone-unknown')
  })

  it('键帽 kbd 与说明文案分开：kbd 只放 Ctrl+Alt+F12，文案原样保留', () => {
    const w = mountPanel(ok)
    expect(w.get('.desktop-safety-hotkey kbd').text()).toBe('Ctrl+Alt+F12')
    expect(w.get('.desktop-safety-hotkey-msg').text()).toBe('急停热键可用（已注册）')
  })

  it('胶囊在整块面板的第一屏：位于标题行之后、登记目标列表之前', () => {
    const w = mountPanel({ ...ok, targets: [{ goalId: 'g', app: 'a.exe' }] })
    const order = [...w.element.querySelectorAll('.desktop-safety-head, .desktop-safety-hotkey, .desktop-safety-targets')].map(el => el.className.split(' ')[0])
    expect(order).toEqual(['desktop-safety-head', 'desktop-safety-hotkey', 'desktop-safety-targets'])
  })
})
