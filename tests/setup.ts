import { vi, beforeEach } from 'vitest'
import { mockInvoke, mockConvertFileSrc } from './mocks/tauri-core'
import { mockEmit, mockEmitTo, mockListen } from './mocks/tauri-event'
import { mockGetCurrentWindow, mockPhysicalPosition, mockPrimaryMonitor, mockAvailableMonitors } from './mocks/tauri-window'
import { mockWebviewWindow } from './mocks/tauri-webview'
import { mockAppDataDir, mockHomeDir, mockJoin } from './mocks/tauri-path'
import { mockStore, mockLoad } from './mocks/tauri-store'
import { mockReadTextFile, mockWriteTextFile, mockMkdir, mockExists, mockReadDir, mockStat, mockWriteFile, mockRemove, mockRename } from './mocks/tauri-fs'
import { mockOpen } from './mocks/tauri-dialog'

vi.mock('@tauri-apps/api/core', () => ({
  invoke: mockInvoke,
  convertFileSrc: mockConvertFileSrc,
}))

vi.mock('@tauri-apps/api/event', () => ({
  emit: mockEmit,
  emitTo: mockEmitTo,
  listen: mockListen,
}))

vi.mock('@tauri-apps/api/window', () => ({
  getCurrentWindow: mockGetCurrentWindow,
  PhysicalPosition: mockPhysicalPosition,
  primaryMonitor: mockPrimaryMonitor,
  availableMonitors: mockAvailableMonitors,
}))

vi.mock('@tauri-apps/api/webviewWindow', () => ({
  WebviewWindow: mockWebviewWindow,
}))

vi.mock('@tauri-apps/api/path', () => ({
  appDataDir: mockAppDataDir,
  homeDir: mockHomeDir,
  join: mockJoin,
}))

vi.mock('@tauri-apps/plugin-store', () => ({
  load: mockLoad,
  Store: vi.fn(() => mockStore),
}))

vi.mock('@tauri-apps/plugin-fs', () => ({
  readTextFile: mockReadTextFile,
  writeTextFile: mockWriteTextFile,
  mkdir: mockMkdir,
  exists: mockExists,
  readDir: mockReadDir,
  stat: mockStat,
  // 数值取自插件本体（`import { BaseDirectory } from '@tauri-apps/plugin-fs'` 实测：
  // Audio=1 … Resource=11, Temp=12, AppConfig=13, AppData=14, AppLocalData=15, AppCache=16, AppLog=17）
  // 原先写的 0/1/2 是顺序占位数 —— 枚举值不参与断言所以没暴露，但它是夹具里的一句假话
  BaseDirectory: { AppData: 14, Resource: 11, AppLog: 17 },
  writeFile: mockWriteFile,
  remove: mockRemove,
  // 缺 rename 时 Database.ts 的 try/catch 会把 TypeError 咽成 warn ⇒ 搬迁备份从未真跑（§7.58）
  rename: mockRename,
}))

vi.mock('@tauri-apps/plugin-dialog', () => ({
  open: mockOpen,
}))

// jsdom 没有布局引擎，也就没有 ResizeObserver；MessageList 吸底跟随等组件依赖它。
// 提供记录式 mock：真实 RO 在布局变化后自动触发，jsdom 无布局 → 用例通过
// __fireResizeObservers() 手动触发全部已挂实例的回调。
class MockResizeObserver {
  static instances: MockResizeObserver[] = []
  callback: ResizeObserverCallback
  observed: Element[] = []
  constructor(callback: ResizeObserverCallback) {
    this.callback = callback
    MockResizeObserver.instances.push(this)
  }
  observe(target: Element) { this.observed.push(target) }
  unobserve(target: Element) { this.observed = this.observed.filter(t => t !== target) }
  disconnect() { this.observed = [] }
}
;(globalThis as unknown as Record<string, unknown>).ResizeObserver = MockResizeObserver
;(globalThis as unknown as Record<string, unknown>).__fireResizeObservers = () => {
  for (const ro of [...MockResizeObserver.instances]) ro.callback([], ro as unknown as ResizeObserver)
}

beforeEach(() => {
  MockResizeObserver.instances.length = 0
  mockInvoke.mockReset()
  mockConvertFileSrc.mockReset()
  mockEmit.mockReset()
  mockEmitTo.mockReset()
  mockListen.mockReset()
  // mockReset() 会清掉默认实现，这里重建：让 listen 默认返回 unlisten 函数（与真实 API 一致）
  mockListen.mockImplementation(() => vi.fn())
  mockGetCurrentWindow.mockReset()
  mockPhysicalPosition.mockReset()
  mockPrimaryMonitor.mockReset()
  mockPrimaryMonitor.mockImplementation(async () => ({
    workArea: { position: { x: 0, y: 0 }, size: { width: 1920, height: 1040 } },
  }))
  mockAvailableMonitors.mockReset()
  mockAvailableMonitors.mockImplementation(async () => [
    { workArea: { position: { x: 0, y: 0 }, size: { width: 1920, height: 1040 } } },
  ])
  mockWebviewWindow.mockReset()
  mockAppDataDir.mockReset()
  mockHomeDir.mockReset()
  mockJoin.mockReset()
  mockStore.get.mockReset()
  mockStore.set.mockReset()
  mockStore.save.mockReset()
  mockLoad.mockReset()
  mockReadTextFile.mockReset()
  mockWriteTextFile.mockReset()
  mockMkdir.mockReset()
  mockExists.mockReset()
  mockReadDir.mockReset()
  mockStat.mockReset()
  mockWriteFile.mockReset()
  mockRemove.mockReset()
  mockRename.mockReset()
  mockOpen.mockReset()
})
