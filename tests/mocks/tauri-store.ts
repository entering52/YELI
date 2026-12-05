import { vi } from 'vitest'

export const mockStore = {
  get: vi.fn(),
  set: vi.fn(),
  save: vi.fn(),
}

export const mockLoad = vi.fn(async () => mockStore)
