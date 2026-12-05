// Tauri 事件订阅竞态安全封装（2026-09-16，X-1 迁移）—— 本文件为共享收口点的首个测试
// 覆盖：① useTauriEvents 正常卸载释放全部监听器；② 卸载先于 listen resolve（竞态）
// 时迟到的监听器立即释放，不泄漏（R47）；③ createUnlistenRegistry 的 dispose 幂等、
// dispose 后到达的登记立即释放、注册失败走 warn 不抛出。
import { describe, it, expect, beforeEach, vi } from 'vitest'
import { defineComponent } from 'vue'
import { mount, flushPromises } from '@vue/test-utils'
import { mockListen } from '../../mocks/tauri-event'
import { createUnlistenRegistry, useTauriEvents } from '@/composables/useTauriEvents'

type Unlisten = () => void

/** 宿主组件：setup 期调用 useTauriEvents 注册若干订阅，模板为空 */
function hostWith(register: () => Array<Promise<Unlisten> | Unlisten>) {
  return defineComponent({
    setup() {
      useTauriEvents(register)
      return () => null
    },
  })
}

describe('useTauriEvents', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    mockListen.mockImplementation(() => vi.fn())
  })

  it('卸载时释放全部已注册监听器（存活期间不释放）', async () => {
    const unlistens = [vi.fn(), vi.fn()]
    let i = 0
    mockListen.mockImplementation(() => Promise.resolve(unlistens[i++]))

    const wrapper = mount(hostWith(() => [
      mockListen('a', () => {}),
      mockListen('b', () => {}),
    ]))
    await flushPromises()
    expect(unlistens.every(fn => fn.mock.calls.length === 0)).toBe(true)

    wrapper.unmount()
    expect(unlistens[0]).toHaveBeenCalledTimes(1)
    expect(unlistens[1]).toHaveBeenCalledTimes(1)
  })

  it('竞态：卸载先于 listen resolve → 迟到的 unlisten 立即执行，不泄漏', async () => {
    const unlistens = [vi.fn(), vi.fn()]
    const resolvers: Array<(fn: Unlisten) => void> = []
    mockListen.mockImplementation(
      () => new Promise<Unlisten>(resolve => { resolvers.push(resolve) }),
    )

    const wrapper = mount(hostWith(() => [
      mockListen('a', () => {}),
      mockListen('b', () => {}),
    ]))
    await flushPromises()

    // 两个 listen 均未 resolve 时卸载（旧写法此处空跑，随后 resolve 的监听器永久泄漏）
    wrapper.unmount()
    resolvers.forEach((resolve, idx) => resolve(unlistens[idx]))
    await flushPromises()

    expect(unlistens[0]).toHaveBeenCalledTimes(1)
    expect(unlistens[1]).toHaveBeenCalledTimes(1)
  })

  it('注册失败的订阅走 warn，不中断挂载', async () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {})
    mockListen.mockImplementation(() => Promise.reject(new Error('ACL 拒绝')))

    const wrapper = mount(hostWith(() => [mockListen('a', () => {})]))
    await flushPromises()

    expect(warn).toHaveBeenCalled()
    wrapper.unmount()
    warn.mockRestore()
  })
})

describe('createUnlistenRegistry', () => {
  it('dispose 释放已登记项且幂等；dispose 后到达的登记立即释放', async () => {
    const first = vi.fn()
    const late = vi.fn()
    const registry = createUnlistenRegistry()
    let resolveLate: (fn: Unlisten) => void = () => {}

    registry.track(Promise.resolve(first))
    registry.track(new Promise<Unlisten>(resolve => { resolveLate = resolve }))
    await flushPromises()
    expect(first).not.toHaveBeenCalled()

    registry.dispose()
    expect(first).toHaveBeenCalledTimes(1)
    registry.dispose() // 幂等：不重复调用、不抛错
    expect(first).toHaveBeenCalledTimes(1)

    // 迟到的登记（dispose 后才 resolve）→ 立即释放，不泄漏
    resolveLate(late)
    await flushPromises()
    expect(late).toHaveBeenCalledTimes(1)
  })

  it('接受已 resolve 的 unlisten 函数（测试桩同步返回的场景）', async () => {
    const unlisten = vi.fn()
    const registry = createUnlistenRegistry()
    registry.track(unlisten)
    await flushPromises()
    expect(unlisten).not.toHaveBeenCalled()

    registry.dispose()
    expect(unlisten).toHaveBeenCalledTimes(1)
  })
})
