import { describe, it, expect, vi, afterEach } from 'vitest'

/** mock 窗口的结构面：测试只用到这几个成员，其余（setShadow/show/…）不必进类型。 */
type FakeDeskPetWindow = {
  label: string
  listeners: Map<string, Array<(event: { payload?: unknown }) => void>>
  setPosition: ReturnType<typeof vi.fn>
  fire: (event: string, payload?: unknown) => void
}

// ── 模块 mock：WebviewWindow 的 created 事件可控，隔离真实 Tauri 窗口 ──
const h = vi.hoisted(() => ({
  instances: [] as FakeDeskPetWindow[],
  getMock: vi.fn(),
  setMock: vi.fn(),
  byLabel: null as null | (() => unknown),
}))

vi.mock('@tauri-apps/api/webviewWindow', () => {
  class FakeWebviewWindow {
    static async getByLabel() {
      return h.byLabel ? h.byLabel() : null
    }
    label: string
    listeners = new Map<string, Array<(event: { payload?: unknown }) => void>>()
    setPosition = vi.fn(async () => {})
    setShadow = vi.fn(async () => {})
    close = vi.fn(async () => {})
    unminimize = vi.fn(async () => {})
    show = vi.fn(async () => {})
    setFocus = vi.fn(async () => {})
    constructor(label: string) {
      this.label = label
      h.instances.push(this)
    }
    once(event: string, cb: (event: { payload?: unknown }) => void) {
      const list = this.listeners.get(event) ?? []
      list.push(cb)
      this.listeners.set(event, list)
      return Promise.resolve(() => {})
    }
    readonly fire = (event: string, payload?: unknown) => {
      for (const cb of this.listeners.get(event) ?? []) cb({ payload })
    }
  }
  return { WebviewWindow: FakeWebviewWindow }
})

vi.mock('@tauri-apps/api/window', () => ({
  PhysicalPosition: class {
    constructor(public x: number, public y: number) {}
  },
  primaryMonitor: vi.fn(async () => null),
}))

vi.mock('@/composables/useRustConfig', () => ({
  useRustConfig: () => ({ get: h.getMock, set: h.setMock }),
}))

describe('useDeskPet', () => {
  afterEach(() => {
    h.instances.length = 0
    h.getMock.mockReset()
    h.setMock.mockReset()
    h.byLabel = null
  })

  it('建窗后等 tauri://created 再定位：窗口未注册时先 setPosition 会 window not found', async () => {
    h.getMock.mockImplementation(async (key: string) =>
      key === 'deskpet.x' ? 640 : key === 'deskpet.y' ? 360 : null
    )
    const { useDeskPet } = await import('../useDeskPet')
    const pending = useDeskPet().createDeskPetWindow()

    await vi.waitFor(() => expect(h.instances).toHaveLength(1))
    const win = h.instances[0]
    expect(win.setPosition).not.toHaveBeenCalled()

    win.fire('tauri://created')
    await pending
    expect(win.setPosition).toHaveBeenCalledTimes(1)
    expect(win.setPosition.mock.calls[0][0]).toMatchObject({ x: 640, y: 360 })
  })

  it('销毁后被取用：close 落在已不存在的桌宠窗口上不抛错，开关正常熄灭（2026-10-31 13:00:37 形状）', async () => {
    const infoSpy = vi.spyOn(console, 'info').mockImplementation(() => {})
    const { useDeskPet } = await import('../useDeskPet')
    const { isDeskPetActive, createDeskPetWindow, closeDeskPetWindow } = useDeskPet()

    // 正常建窗
    const pending = createDeskPetWindow()
    await vi.waitFor(() => expect(h.instances).toHaveLength(1))
    h.instances[0].fire('tauri://created')
    await pending
    expect(isDeskPetActive.value).toBe(true)

    // 模拟窗口被其它路径销毁：close 抛 window not found
    ;(h.instances[0] as unknown as { close: ReturnType<typeof vi.fn> }).close
      = vi.fn(async () => { throw 'window not found' })
    await expect(closeDeskPetWindow()).resolves.toBeUndefined()
    expect(isDeskPetActive.value).toBe(false)
    expect(infoSpy).toHaveBeenCalledWith(expect.stringContaining('视为已关闭'))
    infoSpy.mockRestore()
  })

  it('销毁中被取用：existing 句柄 show 落空（垂死窗口）时降级走新建，不打断创建链', async () => {
    h.getMock.mockImplementation(async () => null)
    // 第一次 getByLabel（existing 探测）返回一个垂死句柄：show 落空
    const dying = {
      label: 'deskpet',
      unminimize: async () => {},
      show: async () => { throw 'window not found' },
      setFocus: async () => {},
      close: async () => {},
      once: async () => () => {},
      fire: () => {},
    }
    let probe = 0
    h.byLabel = () => (++probe === 1 ? dying : null)
    const { useDeskPet } = await import('../useDeskPet')
    const { createDeskPetWindow, isDeskPetActive } = useDeskPet()

    const pending = createDeskPetWindow()
    // 垂死句柄被判 gone → 落到 new WebviewWindow 重建
    await vi.waitFor(() => expect(h.instances).toHaveLength(1))
    h.instances[0].fire('tauri://created')
    await expect(pending).resolves.toBeUndefined()
    expect(isDeskPetActive.value).toBe(true)
  })

  it('窗口销毁事件清空模块句柄并熄灭开关（外部销毁不留下幽灵开关）', async () => {
    h.getMock.mockImplementation(async () => null)
    const { useDeskPet } = await import('../useDeskPet')
    const { isDeskPetActive, createDeskPetWindow } = useDeskPet()

    const pending = createDeskPetWindow()
    await vi.waitFor(() => expect(h.instances).toHaveLength(1))
    h.instances[0].fire('tauri://created')
    await pending
    expect(isDeskPetActive.value).toBe(true)

    // 窗口被用户/系统从外部销毁（不走 closeDeskPetWindow）
    h.instances[0].fire('tauri://destroyed')
    expect(isDeskPetActive.value).toBe(false)
  })
})
