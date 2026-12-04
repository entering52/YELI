/**
 * 会话分叉（fork）唯一写入口。
 *
 * 后端 fork_session_thread 是 reference-backed（ForkMode::Reference）：子线程只在
 * SessionMeta.history_base 记一个源 rollout 前缀指针，不复制任何条目——LLM 上下文
 * 继承了，但前端 chat_history 没有对应行，新会话首屏会是空白。所以这里必须
 * 「建线程 + 复制显示历史 + 注册会话」三步一起做，缺一步都是半成品。
 *
 * 顺序上有个硬约束（I-2 / N-1）：新会话注册的 unshift → activeSessionId →
 * pollClaimedTurns → clearBubbleMessage 必须在同一个同步块内完成，中间不能夹 await。
 * 否则旧的 explicitSessionId 会被永久钉住：新会话的 turn://available 漏认领，
 * 旧会话在飞的事件被写进新会话历史。
 */
import { ref } from 'vue'
import type { Ref } from 'vue'
import { emit } from '@tauri-apps/api/event'
import type { SessionMeta } from '@/types/session'
import { EVENT } from '@/types/events'
import { forkSessionThread, threadStatusSnapshot, type ForkBoundary } from '@/api/threads'
import { copySessionHistory } from '@/core/Database'
import { useConfirm } from '@/composables/useConfirm'
import { getErrorMessage } from '@/core/errors'

export interface ForkSessionDeps {
  sessions: Ref<SessionMeta[]>
  activeSessionId: Ref<string>
  /** 源会话是活跃会话时，进行中的发送会阻塞分叉（边界不确定） */
  isSending: Ref<boolean>
  pollClaimedTurns: (sessionId: string) => void
  clearBubbleMessage: () => void
  saveSessions: () => Promise<void>
  loadChatHistory: () => Promise<void>
}

/** 分叉标题：`源标题 · 分叉`，同名再撞则追加序号 */
function forkTitle(sessions: SessionMeta[], sourceTitle: string): string {
  const base = `${sourceTitle} · 分叉`
  if (!sessions.some(s => s.title === base)) return base
  for (let n = 2; n < 1000; n++) {
    const candidate = `${base} ${n}`
    if (!sessions.some(s => s.title === candidate)) return candidate
  }
  return `${base} ${Date.now()}`
}

export function useForkSession(deps: ForkSessionDeps) {
  const { confirm: confirmDialog, notify: notifyDialog } = useConfirm()
  const isForking = ref(false)

  /**
   * 从 sourceSessionId 分叉出一个新会话并切换过去。
   * @param boundary P1：消息级边界（through_turn 含该回合 / before_turn 不含）；省略 = latest 全复制
   * @returns 是否真的建成了新会话（守卫拦下 / 后端失败均为 false，绝不虚报成功）
   */
  async function forkSession(
    sourceSessionId: string,
    boundary?: { kind: 'through_turn' | 'before_turn'; turnId: string }
  ): Promise<boolean> {
    if (isForking.value) return false

    const source = deps.sessions.value.find(s => s.id === sourceSessionId)
    if (!source) {
      await notifyDialog({ title: '无法分叉', message: '找不到这个对话，可能已被删除。' })
      return false
    }
    // 仅本地会话可分叉：IM 会话的历史归外部渠道所有，分叉出的副本没有可回写的对端
    if (source.type !== 'local') {
      await notifyDialog({ title: '无法分叉', message: 'IM 渠道会话暂不支持分叉。' })
      return false
    }
    if (deps.isSending.value && deps.activeSessionId.value === sourceSessionId) {
      await notifyDialog({ title: '稍等一下', message: '当前回合还在进行中，等它结束再分叉吧。' })
      return false
    }

    isForking.value = true
    try {
      // 后端会拒绝把进行中回合当边界，这里先探一次给出可读提示（而不是让 RPC 报错）
      const snapshot = await threadStatusSnapshot(sourceSessionId)
      if (snapshot?.activeTurn) {
        await notifyDialog({ title: '稍等一下', message: '这个对话还有回合在进行中，等它结束再分叉吧。' })
        return false
      }

      const ok = await confirmDialog({
        title: '分叉对话',
        message: `将从「${source.title}」复制一个新对话，包含当前全部上下文。原对话不受影响。`,
        confirmText: '分叉',
      })
      if (!ok) return false

      const newId = 'session_' + Date.now()

      // 建线程：写类调用，失败 rethrow → 下面 catch 提示用户，不留下半个会话
      const rustBoundary: ForkBoundary | undefined = boundary
        ? ({ kind: boundary.kind, turnId: boundary.turnId } as ForkBoundary)
        : undefined
      await forkSessionThread(sourceSessionId, newId, rustBoundary)

      // 显示历史复制（P0 边界 = latest 全复制；P1 边界 = turn_id 过滤）。失败不回滚线程：
      // 线程已建、上下文已继承，空白首屏比丢掉分叉更可接受，但要明确告知。
      const copied = await copySessionHistory(sourceSessionId, newId, boundary)

      // ↓↓↓ I-2 / N-1：以下四步必须同步连续，中间不得 await ↓↓↓
      deps.sessions.value.unshift({
        id: newId,
        title: forkTitle(deps.sessions.value, source.title),
        updatedAt: Date.now(),
        type: 'local',
        forkedFrom: sourceSessionId,
        forkedAtTurnId: boundary?.turnId, // P1：消息级分叉记边界 turnId
      })
      deps.activeSessionId.value = newId
      deps.pollClaimedTurns(newId)
      deps.clearBubbleMessage()
      // ↑↑↑ 同步块结束 ↑↑↑

      await deps.saveSessions()
      await deps.loadChatHistory()
      await emit(EVENT.SESSION_CHANGED, { sessionId: newId })

      if (copied === null) {
        await notifyDialog({
          title: '分叉已创建',
          message: '上下文已继承，但历史消息复制失败，新对话的消息列表是空的。',
        })
      }
      return true
    } catch (err) {
      console.error('[fork] forkSession failed:', err)
      await notifyDialog({ title: '分叉失败', message: getErrorMessage(err) })
      return false
    } finally {
      isForking.value = false
    }
  }

  return { isForking, forkSession }
}
