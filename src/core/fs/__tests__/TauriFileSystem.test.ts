import { describe, it, expect, vi, beforeEach } from 'vitest'

vi.mock('@tauri-apps/plugin-fs', () => ({
  readTextFile: vi.fn(async () => 'file content'),
  writeTextFile: vi.fn(async () => {}),
  readDir: vi.fn(async () => [{ name: 'a.md', isDirectory: false, isFile: true, isSymlink: false }]),
  stat: vi.fn(async () => ({ size: 100, mtime: new Date('2024-01-01T00:00:00Z'), isDirectory: false, isFile: true, isSymlink: false })),
  exists: vi.fn(async () => true),
  mkdir: vi.fn(async () => {}),
  rename: vi.fn(async () => {}),
}))

import { TauriFileSystem } from '../TauriFileSystem'

const fs = new TauriFileSystem()

beforeEach(() => {
  vi.clearAllMocks()
})

describe('TauriFileSystem', () => {
  it('readTextFile delegates to plugin-fs', async () => {
    const result = await fs.readTextFile('/test.md')
    expect(result).toBe('file content')
  })

  it('writeTextFile delegates to plugin-fs', async () => {
    await fs.writeTextFile('/test.md', 'hello')
    const { writeTextFile } = await import('@tauri-apps/plugin-fs')
    expect(writeTextFile).toHaveBeenCalledWith('/test.md', 'hello')
  })

  it('readDir normalizes entries', async () => {
    const entries = await fs.readDir('/dir')
    expect(entries[0]).toEqual({ name: 'a.md', isDirectory: false, isFile: true, isSymlink: false })
  })

  it('stat normalizes mtime and isDir fields', async () => {
    const info = await fs.stat('/test.md')
    expect(info).toEqual({ size: 100, mtime: '2024-01-01T00:00:00.000Z', isDirectory: false, isFile: true })
  })

  it('exists delegates to plugin-fs', async () => {
    const result = await fs.exists('/path')
    expect(result).toBe(true)
  })

  it('mkdir delegates to plugin-fs', async () => {
    await fs.mkdir('/dir', { recursive: true })
    const { mkdir } = await import('@tauri-apps/plugin-fs')
    expect(mkdir).toHaveBeenCalledWith('/dir', { recursive: true })
  })

  it('rename delegates to plugin-fs', async () => {
    await fs.rename('/a/yeli_memory.db', '/a/yeli_memory.db.bak-1')
    const { rename } = await import('@tauri-apps/plugin-fs')
    expect(rename).toHaveBeenCalledWith('/a/yeli_memory.db', '/a/yeli_memory.db.bak-1')
  })
})
