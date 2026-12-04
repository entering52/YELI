import { TauriIpcBridge } from './TauriIpcBridge'
import type { IpcBridge } from './IpcBridge'

let _instance: IpcBridge | null = null

export function getIpcBridge(): IpcBridge {
  if (!_instance) {
    _instance = new TauriIpcBridge()
  }
  return _instance
}

export function setIpcBridge(mock: IpcBridge): void {
  _instance = mock
}

export type { IpcBridge }
