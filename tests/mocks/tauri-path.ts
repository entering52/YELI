import { vi } from 'vitest'

export const mockAppDataDir = vi.fn(async () => 'C:/Users/test/AppData/yuki')
export const mockHomeDir = vi.fn(async () => 'C:/Users/test')
export const mockJoin = vi.fn(async (...segments: string[]) => segments.join('/'))
