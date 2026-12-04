// src/live2d/posture-feed.ts
// 姿态/状态层的事件订阅（Tauri 依赖集中在这里；存与算在 posture-store.ts / posture-map.ts）。
// 每窗口一份（hub / deskpet 各自的 Live2D 各自读各自的 store），由 useEmotionExpression.init 挂载。
//
// 订阅的事件（前两条是**复用**既有事件，只有 anima://posture 是为本功能新增的）：
//   agent://state                      — 工具调用中 / 有活动（useAgentState 同源）
//   orchestrator://task-status-changed — 委托任务运行中
//   anima://posture                    — 心境 valence/arousal + 亲密度 + 精力（5s 采样、变化或 15s 心跳）
import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import { EVENT } from '@/types/events'
import type { PosturePayload } from '@bindings/PosturePayload'
import type { TaskStatusEvent } from '@bindings/TaskStatusEvent'
import type { AgentStatePayload } from '@bindings/AgentStatePayload'
import { noteAgentState, noteTaskStatus, setPosture } from '@/live2d/posture-store'

/** 注册全部监听；返回 dispose（R47：监听器不得悬挂；中途 dispose 也不泄漏已 resolve 的监听） */
export async function startPostureFeed(): Promise<() => void> {
  const unlistens: UnlistenFn[] = []
  let disposed = false
  const track = (fn: UnlistenFn): void => {
    if (disposed) fn()
    else unlistens.push(fn)
  }
  track(await listen<PosturePayload>(EVENT.ANIMA_POSTURE, (e) => setPosture(e.payload)))
  track(await listen<AgentStatePayload>(EVENT.AGENT_STATE, (e) => noteAgentState(e.payload.state, Date.now())))
  track(await listen<TaskStatusEvent>(EVENT.TASK_STATUS, (e) => noteTaskStatus(e.payload.task_id, e.payload.status, Date.now())))
  return () => {
    disposed = true
    unlistens.splice(0).forEach((fn) => fn())
  }
}
