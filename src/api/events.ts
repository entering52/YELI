import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import { EVENT, type AgentStatePayload, type ConfigChangedPayload } from '@/types/events'

export function onConfigChanged(cb: (payload: ConfigChangedPayload) => void): Promise<UnlistenFn> {
  return listen<ConfigChangedPayload>(EVENT.CONFIG_CHANGED, (event) => cb(event.payload))
}
export function onAgentState(cb: (payload: AgentStatePayload) => void): Promise<UnlistenFn> {
  return listen<AgentStatePayload>(EVENT.AGENT_STATE, (event) => cb(event.payload))
}
export function onDpiChanged(cb: (scaleFactor: number) => void): Promise<UnlistenFn> {
  return listen<{ scaleFactor: number }>(EVENT.DPI_CHANGED, (event) => cb(event.payload.scaleFactor))
}
