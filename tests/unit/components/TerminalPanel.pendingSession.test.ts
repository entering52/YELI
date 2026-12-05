// TerminalPanel：openNative 传入的 pendingSessionId 必须精确选中，而不是随机 ptyList 首项
import { describe, it, expect, beforeEach, vi } from 'vitest'
import { mount, flushPromises } from '@vue/test-utils'

const mocks = vi.hoisted(() => ({
  ptyList: vi.fn(),
  ptyReadFrom: vi.fn(),
  ptyResize: vi.fn(),
  ptySpawn: vi.fn(),
  ptyWrite: vi.fn(),
  ptyKill: vi.fn(),
}))

vi.mock('@xterm/xterm', () => ({
  Terminal: class {
    element: HTMLElement | null = null
    cols = 80
    rows = 24
    options: Record<string, unknown>
    constructor(options: Record<string, unknown>) { this.options = options }
    loadAddon() {}
    open(el: HTMLElement) { this.element = el }
    onData() {}
    write() {}
    focus() {}
    dispose() {}
  },
}))
vi.mock('@xterm/addon-fit', () => ({ FitAddon: class { fit() {} } }))
vi.mock('@/api/pty', () => ({
  ptyList: mocks.ptyList,
  ptyReadFrom: mocks.ptyReadFrom,
  ptyResize: mocks.ptyResize,
  ptySpawn: mocks.ptySpawn,
  ptyWrite: mocks.ptyWrite,
  ptyKill: mocks.ptyKill,
  onTerminalOutput: vi.fn(() => Promise.resolve(vi.fn())),
  onTerminalExit: vi.fn(() => Promise.resolve(vi.fn())),
}))
vi.mock('@/composables/useRustConfig', () => ({
  useRustConfig: () => ({ get: vi.fn(() => Promise.resolve(undefined)) }),
}))

import TerminalPanel from '@/components/TerminalPanel.vue'

function pty(id: string) {
  return { id, shell: 'powershell.exe', cwd: 'D:/w', cols: 80, rows: 24, running: true, exitCode: null, pid: 1 }
}

describe('TerminalPanel pendingSessionId', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    mocks.ptyReadFrom.mockResolvedValue({ base: 0, cursor: 0, data: '' })
    mocks.ptyResize.mockResolvedValue(undefined)
    mocks.ptyWrite.mockResolvedValue(undefined)
    mocks.ptySpawn.mockResolvedValue(pty('fresh'))
  })

  it('6+ 个随机顺序会话中仍精确选中 pending PTY，并把它排到首位', async () => {
    mocks.ptyList.mockResolvedValue([pty('rand-a'), pty('rand-b'), pty('rand-c'), pty('rand-d'), pty('rand-e'), pty('preferred'), pty('rand-f')])
    const wrapper = mount(TerminalPanel, { props: { pendingSessionId: 'preferred' } })
    await flushPromises()

    expect(mocks.ptyResize.mock.calls[0][0]).toBe('preferred')
    expect(wrapper.find('.session-tab.active').text()).toContain('powershell.exe')
    wrapper.unmount()
  })

  it('pending PTY 不存在时明确提示且不随机选中其它会话、不新建 shell', async () => {
    mocks.ptyList.mockResolvedValue([pty('rand-a'), pty('rand-b')])
    const wrapper = mount(TerminalPanel, { props: { pendingSessionId: 'missing' } })
    await flushPromises()

    expect(wrapper.text()).toContain('未找到刚打开的终端会话')
    expect(mocks.ptyResize).not.toHaveBeenCalled()
    expect(mocks.ptySpawn).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it('无 pending 时保持原行为：恢复并选中第一个会话', async () => {
    mocks.ptyList.mockResolvedValue([pty('first'), pty('second')])
    const wrapper = mount(TerminalPanel)
    await flushPromises()

    expect(mocks.ptyResize.mock.calls[0][0]).toBe('first')
    wrapper.unmount()
  })
})
