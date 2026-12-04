import { readTextFile, writeTextFile, readDir, stat, exists, mkdir, rename } from '@tauri-apps/plugin-fs'
import type { DirEntry, FileStat, IFileSystem } from './IFileSystem'

export class TauriFileSystem implements IFileSystem {
  readTextFile(path: string): Promise<string> {
    return readTextFile(path)
  }

  writeTextFile(path: string, content: string): Promise<void> {
    return writeTextFile(path, content)
  }

  async readDir(path: string): Promise<DirEntry[]> {
    const entries = await readDir(path)
    return entries.map(e => ({
      name: e.name ?? '',
      isDirectory: e.isDirectory ?? false,
      isFile: e.isFile ?? false,
      isSymlink: e.isSymlink ?? false,
    }))
  }

  async stat(path: string): Promise<FileStat> {
    const info = await stat(path)
    return {
      size: info.size,
      mtime: info.mtime?.toISOString() ?? null,
      isDirectory: info.isDirectory,
      isFile: info.isFile,
    }
  }

  exists(path: string): Promise<boolean> {
    return exists(path)
  }

  mkdir(path: string, options?: { recursive?: boolean }): Promise<void> {
    return mkdir(path, options)
  }

  rename(oldPath: string, newPath: string): Promise<void> {
    return rename(oldPath, newPath)
  }
}
