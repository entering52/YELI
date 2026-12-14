// useClickThroughGate：模型命中 / 气泡悬停任一成立即关闭穿透；重开穿透带 200ms 滞回；
// Rust 自行恢复（光标进入窗口）后的状态对齐；变化才打 IPC；卸载时松开气泡那一份
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'
import { defineComponent } from 'vue'
import { mount } from '@vue/test-utils'
import { useClickThroughGate, CLICK_THROUGH_REENABLE_MS } from '@/composables/useClickThroughGate'

function host(apply: (p: boolean) => Promise<void>) {
  let api!: ReturnType<typeof useClickThroughGate>
  const w = mount(defineComponent({ setup() { api = useClickThroughGate(apply); return () => null } }))
  return { api, w }
}

describe('useClickThroughGate', () => {
  beforeEach(() => { vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] }) })
  afterEach(() => { vi.useRealTimers() })

  it('悬停气泡立即关闭穿透；离开且未命中模型，稳定 200ms 后才恢复', () => {
    const apply = vi.fn(() => Promise.resolve())
    const { api } = host(apply)
    api.setBubbleHover(true)
    expect(apply).toHaveBeenLastCalledWith(false)
    api.setModelHit(true)
    api.setBubbleHover(false)
    expect(apply, '仍命中模型，不该恢复穿透').toHaveBeenCalledTimes(1)
    api.setModelHit(false)
    expect(apply, '刚离开就锁回穿透会在边角来回抖').toHaveBeenCalledTimes(1)
    vi.advanceTimersByTime(CLICK_THROUGH_REENABLE_MS - 1)
    expect(apply).toHaveBeenCalledTimes(1)
    vi.advanceTimersByTime(1)
    expect(apply).toHaveBeenLastCalledWith(true)
    expect(apply).toHaveBeenCalledTimes(2)
  })

  it('滞回期内再次命中 ⇒ 作废重开，不发生 true/false 抖动', () => {
    const apply = vi.fn(() => Promise.resolve())
    const { api } = host(apply)
    api.setModelHit(true)
    api.setModelHit(false)
    vi.advanceTimersByTime(120)
    api.setModelHit(true)
    vi.advanceTimersByTime(CLICK_THROUGH_REENABLE_MS * 2)
    expect(apply.mock.calls).toEqual([[false]])
  })

  it('持续 mousemove 未命中不重置计时器（否则一直移动就永远不恢复穿透）', () => {
    const apply = vi.fn(() => Promise.resolve())
    const { api } = host(apply)
    api.setModelHit(true)
    api.setModelHit(false)
    for (let i = 0; i < 4; i++) { vi.advanceTimersByTime(50); api.setModelHit(false) }
    expect(apply).toHaveBeenLastCalledWith(true)
  })

  it('同一结果不重复打 IPC', () => {
    const apply = vi.fn(() => Promise.resolve())
    const { api } = host(apply)
    api.setModelHit(false)
    api.setModelHit(false)
    vi.advanceTimersByTime(CLICK_THROUGH_REENABLE_MS)
    expect(apply).not.toHaveBeenCalled()
    api.setModelHit(true)
    api.setModelHit(true)
    expect(apply).toHaveBeenCalledTimes(1)
  })

  it('Rust 已恢复接收鼠标（syncFromBackend(false)）：只对齐状态、不回调 IPC；指针落到模型上后不重复关', () => {
    const apply = vi.fn(() => Promise.resolve())
    const { api } = host(apply)
    api.setModelHit(true)
    api.setModelHit(false)
    vi.advanceTimersByTime(CLICK_THROUGH_REENABLE_MS)
    expect(apply.mock.calls).toEqual([[false], [true]])

    api.syncFromBackend(false)
    api.setModelHit(true)
    expect(apply.mock.calls, '前后端状态错位：Rust 已经关了穿透，前端又发了一次').toEqual([[false], [true]])
  })

  it('Rust 恢复后指针停在透明区 ⇒ 200ms 后重新开穿透（applied 已对齐为 false）', () => {
    const apply = vi.fn(() => Promise.resolve())
    const { api } = host(apply)
    api.setModelHit(true)
    api.setModelHit(false)
    vi.advanceTimersByTime(CLICK_THROUGH_REENABLE_MS)
    apply.mockClear()

    api.syncFromBackend(false)
    api.setModelHit(false)
    vi.advanceTimersByTime(CLICK_THROUGH_REENABLE_MS)
    expect(apply.mock.calls).toEqual([[true]])
  })

  it('卸载时气泡还占着鼠标 ⇒ 立即恢复穿透，并清掉在途计时器', () => {
    const apply = vi.fn(() => Promise.resolve())
    const { api, w } = host(apply)
    api.setBubbleHover(true)
    w.unmount()
    expect(apply).toHaveBeenLastCalledWith(true)
    vi.advanceTimersByTime(CLICK_THROUGH_REENABLE_MS)
    expect(apply).toHaveBeenCalledTimes(2)
  })

  it('IPC 失败只留痕，不抛', async () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => undefined)
    const { api } = host(() => Promise.reject(new Error('ACL')))
    api.setBubbleHover(true)
    await Promise.resolve()
    await Promise.resolve()
    expect(warn).toHaveBeenCalled()
    warn.mockRestore()
  })
})
