import type { IFileSystem } from './IFileSystem'
import { TauriFileSystem } from './TauriFileSystem'

let instance: IFileSystem | null = null

export function getFileSystem(): IFileSystem {
  if (!instance) {
    instance = new TauriFileSystem()
  }
  return instance
}

/** For testing only */
export function setFileSystem(mock: IFileSystem): void {
  instance = mock
}

export type { IFileSystem, DirEntry, FileStat } from './IFileSystem'
