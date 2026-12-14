// QuickActions：纯展示——高亮只看传入的真实窗口可见状态，不再有「点了亮 2 秒」的假高亮
import { describe, it, expect, vi, afterEach } from 'vitest'
import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { mount } from '@vue/test-utils'
import QuickActions from '@/views/hub/QuickActions.vue'

const SRC = resolve(__dirname, '../../../src/views/hub/QuickActions.vue')
const props = (over: Partial<{ chatOpen: boolean; agentOpen: boolean; settingsOpen: boolean }> = {}) =>
  ({ chatOpen: false, agentOpen: false, settingsOpen: false, ...over })

describe('QuickActions', () => {
  afterEach(() => { vi.useRealTimers() })

  it('高亮与 aria-pressed 只跟随窗口真实可见状态', async () => {
    const w = mount(QuickActions, { props: props({ agentOpen: true }) })
    const btns = w.findAll('button.action-btn')
    expect(btns.map(b => b.classes().includes('active'))).toEqual([false, true, false])
    expect(btns[1].attributes('aria-pressed')).toBe('true')
    await w.setProps(props({ chatOpen: true, settingsOpen: true }))
    expect(btns.map(b => b.classes().includes('active'))).toEqual([true, false, true])
  })

  it('点击只发打开事件，不自己点亮；过 2 秒也不会自己熄灭', async () => {
    vi.useFakeTimers()
    const w = mount(QuickActions, { props: props() })
    const btns = w.findAll('button.action-btn')
    await btns[0].trigger('click')
    await btns[1].trigger('click')
    await btns[2].trigger('click')
    expect(w.emitted('openChatRoom')).toHaveLength(1)
    expect(w.emitted('openAgent')).toHaveLength(1)
    expect(w.emitted('openSettings')).toHaveLength(1)
    expect(btns.some(b => b.classes().includes('active')), '窗口还没真打开就亮了 = 假高亮').toBe(false)

    await w.setProps(props({ chatOpen: true }))
    vi.advanceTimersByTime(5000)
    await w.vm.$nextTick()
    expect(btns[0].classes(), '窗口开着就一直亮，不再被计时器清掉').toContain('active')
  })

  it('源码里没有计时器 / 轮询 / 本地高亮状态', () => {
    const src = readFileSync(SRC, 'utf8')
    for (const gone of ['activeTab', 'highlightTimer', 'setTimeout', 'setInterval']) expect(src, gone).not.toContain(gone)
  })

  it('动效：弹簧曲线、图标独立过渡与按下回弹，且有减少动态降级', () => {
    const css = readFileSync(SRC, 'utf8').replace(/\/\*[\s\S]*?\*\//g, '')
    expect(css).toContain('var(--ease-spring)')
    expect(css).toMatch(/\.action-btn svg \{[^}]*transition:[^}]*transform/)
    expect(css).toMatch(/\.action-btn:active svg \{[^}]*scale\(/)
    expect(css).toMatch(/@media \(prefers-reduced-motion: reduce\)/)
  })
})
