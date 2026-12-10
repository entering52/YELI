// useClickThroughGate：模型命中 / 气泡悬停任一成立即关闭穿透；变化才打 IPC；卸载时松开气泡那一份
import { describe, it, expect, vi } from 'vitest'
import { defineComponent } from 'vue'
import { mount } from '@vue/test-utils'
import { useClickThroughGate } from '@/composables/useClickThroughGate'

function host(apply: (p: boolean) => Promise<void>) {
  let api!: ReturnType<typeof useClickThroughGate>
  const w = mount(defineComponent({ setup() { api = useClickThroughGate(apply); return () => null } }))
  return { api, w }
}

describe('useClickThroughGate', () => {
  it('悬停气泡关闭穿透；离开且未命中模型才恢复', () => {
    const apply = vi.fn(() => Promise.resolve())
    const { api } = host(apply)
    api.setBubbleHover(true)
    expect(apply).toHaveBeenLastCalledWith(false)
    api.setModelHit(true)
    api.setBubbleHover(false)
    expect(apply, '仍命中模型，不该恢复穿透').toHaveBeenCalledTimes(1)
    api.setModelHit(false)
    expect(apply).toHaveBeenLastCalledWith(true)
  })

  it('同一结果不重复打 IPC', () => {
    const apply = vi.fn(() => Promise.resolve())
    const { api } = host(apply)
    api.setModelHit(false)
    api.setModelHit(false)
    expect(apply).not.toHaveBeenCalled()
    api.setModelHit(true)
    api.setModelHit(true)
    expect(apply).toHaveBeenCalledTimes(1)
  })

  it('卸载时气泡还占着鼠标 ⇒ 恢复穿透', () => {
    const apply = vi.fn(() => Promise.resolve())
    const { api, w } = host(apply)
    api.setBubbleHover(true)
    w.unmount()
    expect(apply).toHaveBeenLastCalledWith(true)
  })

  it('IPC 失败只留痕，不抛', async () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {})
    const { api } = host(() => Promise.reject(new Error('ACL')))
    api.setBubbleHover(true)
    await Promise.resolve()
    await Promise.resolve()
    expect(warn).toHaveBeenCalled()
    warn.mockRestore()
  })
})
