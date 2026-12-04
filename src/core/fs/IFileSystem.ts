export interface DirEntry {
  name: string
  isDirectory: boolean
  isFile: boolean
  isSymlink: boolean
}

export interface FileStat {
  size: number
  mtime: string | null
  isDirectory: boolean
  isFile: boolean
}

export interface IFileSystem {
  readTextFile(path: string): Promise<string>
  writeTextFile(path: string, content: string): Promise<void>
  readDir(path: string): Promise<DirEntry[]>
  stat(path: string): Promise<FileStat>
  exists(path: string): Promise<boolean>
  mkdir(path: string, options?: { recursive?: boolean }): Promise<void>
  rename(oldPath: string, newPath: string): Promise<void>
}
