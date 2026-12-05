import { afterEach, describe, expect, it } from 'vitest'
import { mount, type VueWrapper } from '@vue/test-utils'
import DesktopSafetyPanel from '@/components/DesktopSafetyPanel.vue'
import type { DesktopSafetyStatus } from '@/api/goal'
import { mockInvoke } from '../../mocks/tauri-core'
import { mockListen } from '../../mocks/tauri-event'

const status: DesktopSafetyStatus = {
  available: true, enabled: true, reason: null,
  targets: [{ goalId: 'g-1', app: 'notepad.exe' }, { goalId: 'g-2', app: '  ' }],
}
let wrapper: VueWrapper | null = null
function mountPanel() {
  wrapper = mount(DesktopSafetyPanel, { props: {
    desktopSafety: status,
    desktopSafetyCurrent: status,
    desktopSafetyLoading: false,
    desktopSafetyError: null,
    desktopSafetyListenerErrors: [],
    desktopSafetyListenersPending: 0,
    desktopEmergencyReceived: false,
    cancellingGoalIds: new Set<string>(),
  } })
  return wrapper
}
afterEach(() => { wrapper?.unmount(); wrapper = null })

describe('DesktopSafetyPanel：纯 props/emits 展示', () => {
  it('只展示快照；刷新和逐目标取消发事件，无 IPC、订阅、授权开关或本地停止状态', async () => {
    const panel = mountPanel()
    expect(panel.get('.desktop-safety-switch').text()).toBe('已开启')
    expect(panel.findAll('li > span').map(el => el.text())).toEqual(['notepad.exe', '按窗口匹配'])
    expect(panel.findAll('input, select, [role="switch"]')).toHaveLength(0)
    await panel.get('.desktop-safety-head button').trigger('click')
    await panel.findAll('button.danger')[1].trigger('click')
    expect(panel.emitted('refresh')).toEqual([[]])
    expect(panel.emitted('cancel')).toEqual([['g-2']])
    expect(panel.findAll('li')).toHaveLength(2)
    expect(panel.text()).not.toMatch(/已停止|已取消/)
    expect(mockInvoke).not.toHaveBeenCalled()
    expect(mockListen).not.toHaveBeenCalled()
  })

  it('更新取消集合只禁用对应目标，不禁用其他取消入口或手动重查', async () => {
    const panel = mountPanel()
    await panel.setProps({ cancellingGoalIds: new Set(['g-1']), desktopSafetyLoading: true, desktopSafetyCurrent: null })
    const [first, second] = panel.findAll('button.danger')
    expect(first.attributes('disabled')).toBeDefined()
    expect(first.attributes('aria-busy')).toBe('true')
    expect(first.text()).toBe('取消请求中…')
    await first.trigger('click')
    expect(panel.emitted('cancel')).toBeUndefined()
    expect(second.attributes('disabled')).toBeUndefined()
    await second.trigger('click')
    await panel.get('.desktop-safety-head button').trigger('click')
    expect(panel.emitted('cancel')).toEqual([['g-2']])
    expect(panel.emitted('refresh')).toEqual([[]])
    expect(panel.text()).toContain('上次查询的登记记录')
    expect(panel.text()).toContain('状态未知')
  })

  it('查询错误/监听未就绪/监听失败均可见，旧列表仍可取消，急停仅承诺收到请求', async () => {
    const panel = mountPanel()
    await panel.setProps({
      desktopSafetyCurrent: null,
      desktopSafetyError: '查询失败：后端断开',
      desktopSafetyListenerErrors: ['急停请求监听失败：事件权限被拒'],
      desktopSafetyListenersPending: 1,
      desktopEmergencyReceived: true,
    })
    expect(panel.findAll('[role="alert"]').map(el => el.text())).toEqual([
      '查询失败：后端断开', '急停请求监听失败：事件权限被拒',
    ])
    expect(panel.text()).toContain('安全事件监听尚未就绪')
    expect(panel.text()).toContain('急停可用性未知，请勿依赖快捷键')
    expect(panel.text()).not.toContain('急停热键可用')
    expect(panel.get('[role="status"]').text()).toBe('已收到急停请求，等待执行器在安全检查点停止')
    expect(panel.text()).not.toMatch(/已停止|已取消|无登记任务/)
    await panel.get('button.danger').trigger('click')
    expect(panel.emitted('cancel')).toEqual([['g-1']])
  })
})
