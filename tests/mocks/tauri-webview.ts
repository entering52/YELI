import { vi } from 'vitest'

export const mockWebviewWindow = vi.fn(() => ({
  label: 'test',
  show: vi.fn(),
  hide: vi.fn(),
  close: vi.fn(),
  setSize: vi.fn(),
  setPosition: vi.fn(),
  onCloseRequested: vi.fn(),
  emit: vi.fn(),
}))

mockWebviewWindow.getByLabel = vi.fn(async () => null)
