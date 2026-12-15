import { vi } from 'vitest'

export const mockGetCurrentWindow = vi.fn(() => ({
  label: 'hub',
  setShadow: vi.fn(),
  onResized: vi.fn(),
  onCloseRequested: vi.fn(),
  outerPosition: vi.fn(async () => ({ x: 0, y: 0 })),
  onMoved: vi.fn(async () => vi.fn()),
  startDragging: vi.fn(),
}))
export const mockPhysicalPosition = vi.fn()
export const mockPrimaryMonitor = vi.fn(async () => ({
  workArea: { position: { x: 0, y: 0 }, size: { width: 1920, height: 1040 } },
}))
export const mockAvailableMonitors = vi.fn(async () => [
  { workArea: { position: { x: 0, y: 0 }, size: { width: 1920, height: 1040 } } },
])
