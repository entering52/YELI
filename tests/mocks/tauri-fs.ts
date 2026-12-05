import { vi } from 'vitest'

export const mockReadTextFile = vi.fn(async () => '')
export const mockWriteTextFile = vi.fn(async () => {})
export const mockMkdir = vi.fn(async () => {})
export const mockExists = vi.fn(async () => true)
export const mockReadDir = vi.fn(async () => [])
export const mockStat = vi.fn(async () => ({ size: 0, isDir: false, isFile: true }))
export const mockWriteFile = vi.fn(async () => {})
export const mockRemove = vi.fn(async () => {})
export const mockRename = vi.fn(async (_oldPath: string, _newPath: string) => {})
