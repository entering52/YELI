// 长媒体任务（视频）的前端台账：把 media://task-progress 的**瞬时广播**收敛成一份
// 可渲染、可取消、可跨窗口重开恢复的状态。
//
// 为什么要单独一个 composable 而不是在 ChatView 里摆个 ref：
// - 进度事件只发一次、**不补发**，所以窗口重开时必须 `mediaListTasks()` 补一次；
// - 完成时另有一条 `media://generated` 事件负责把资产插进气泡——卡片与资产是两回事，
//   卡片只负责"还在跑"和"跑失败了"，成功态一闪就收（否则同一内容出现两次）；
// - 取消是**异步收敛**的：RPC 返回 true 只表示"标志已置上"，真正变终态要等下一次轮询
//   （最长 POLL_CAP_SECS=15s），所以这里必须区分"已受理"与"已停止"，不能一调用就收卡。
import { computed, reactive } from 'vue'
import { mediaCancelTask, mediaListTasks } from '@/api/media'
import { getErrorMessage } from '@/core/errors'
import type { MediaTask } from '@bindings/MediaTask'
import type { MediaTaskProgressPayload, MediaTaskStatus } from '@/types/events'

/** 终态：收到即可收卡（成功态另有 media://generated 负责渲染资产） */
export const TERMINAL_STATUSES: readonly MediaTaskStatus[] = [
  'done',
  'failed',
  'expired',
  'cancelled',
]

/** 失败/取消的卡片多留一会儿：用户得看见"为什么没了"，不能无声消失 */
export const FAILURE_LINGER_MS = 12_000
/** 成功的卡片只闪一下——资产气泡紧随其后，留久了就是重复信息 */
export const DONE_LINGER_MS = 4_000

/** 卡片渲染所需的那部分任务事实：进度事件与 `MediaTask` **两个来源的交集**。
 *  刻意不 `extends MediaTask`——事件里没有 prompt/vendorTaskId/transportFailures，
 *  硬要凑齐就得给它们编默认值，而那正是这张卡最容易说谎的地方。 */
export interface MediaTaskEntry {
  taskId: string
  sessionId: string
  status: MediaTaskStatus
  /** null = 供应商没报进度；UI 画不确定态，不得当 0% */
  progress: number | null
  /** '' = 还不知道是什么能力（卡片说"生成媒体"，不编一个具体的） */
  capability: string
  model: string
  createdAt: number
  error: string | null
  /** 用户点了取消、Rust 侧尚未落到终态 */
  cancelling: boolean
}

const store = reactive(new Map<string, MediaTaskEntry>())
const timers = new Map<string, number>()
let seeded = false

export const isTerminal = (s: MediaTaskStatus): boolean => TERMINAL_STATUSES.includes(s)

/** 按会话过滤后的任务卡数据（视频任务与产生它的那个会话绑定，跨会话不该互相打扰）。
 *  传 null/undefined 会话 = 看全部（台账本身是全局的）。 */
export function useMediaTasks(sessionId?: { value: string | null }) {
  const visible = computed(() => {
    const all = [...store.values()].sort((a, b) => a.createdAt - b.createdAt)
    const sid = sessionId?.value
    return sid ? all.filter((t) => t.sessionId === sid) : all
  })
  return { tasks: visible, applyProgress, seed, cancel }
}

function clearTimer(taskId: string) {
  const t = timers.get(taskId)
  if (t !== undefined) {
    window.clearTimeout(t)
    timers.delete(taskId)
  }
}

function scheduleDrop(taskId: string, status: MediaTaskStatus) {
  clearTimer(taskId)
  const ms = status === 'done' ? DONE_LINGER_MS : FAILURE_LINGER_MS
  timers.set(taskId, window.setTimeout(() => {
    timers.delete(taskId)
    store.delete(taskId)
  }, ms))
}

/** 事件入口。状态**单调**：终态之后迟到的 running/queued 一律丢弃——
 *  后台循环收尾时可能还有在途的一轮，让它把已收的卡复活就是幽灵进度条。 */
export function applyProgress(p: MediaTaskProgressPayload) {
  if (!p?.taskId) return
  const existing = store.get(p.taskId)
  if (existing && isTerminal(existing.status) && !isTerminal(p.status)) return
  store.set(p.taskId, {
    taskId: p.taskId,
    sessionId: p.sessionId ?? existing?.sessionId ?? '',
    status: p.status,
    progress: p.progress ?? null,
    capability: p.capability || existing?.capability || '',
    model: p.model || existing?.model || '',
    createdAt: existing?.createdAt ?? Math.floor(Date.now() / 1000),
    error: existing?.error ?? null,
    cancelling: existing?.cancelling ?? false,
  })
  if (isTerminal(p.status)) scheduleDrop(p.taskId, p.status)
  else clearTimer(p.taskId)
}

/** 冷启动补账：只在首次挂载时拉一次（重复拉会把已被用户取消、正等在途终态的任务复活） */
export async function seed(): Promise<void> {
  if (seeded) return
  seeded = true
  try {
    for (const row of await mediaListTasks()) {
      if (store.has(row.taskId)) continue // 事件里的实时值赢过冷启动快照
      store.set(row.taskId, entryFromRow(row))
      if (isTerminal(row.status)) scheduleDrop(row.taskId, row.status)
    }
  } catch {
    // 拉不到台账不等于没有任务在跑。这里刻意**不**清空 store：
    // 事件那一路还在，卡片该出现时照样会出现。降级静默，不打扰用户。
  }
}

const entryFromRow = (row: MediaTask): MediaTaskEntry => ({
  taskId: row.taskId,
  sessionId: row.sessionId,
  status: row.status,
  progress: row.progress,
  capability: row.capability,
  model: row.model,
  createdAt: row.createdAt,
  error: row.error,
  cancelling: false,
})

/** 取消一条任务。返回给用户看的文案（null=已受理）。
 *  失败时必须回话：卡片收起而任务还在跑，等于"假装停了"。 */
export async function cancel(taskId: string): Promise<string | null> {
  const entry = store.get(taskId)
  if (!entry || isTerminal(entry.status)) return null
  entry.cancelling = true
  try {
    const accepted = await mediaCancelTask(taskId)
    if (!accepted) {
      // false = Rust 侧那一行**已是终态**（cancel 幂等，不覆盖既有结论）。
      // 此时不能再猜一个状态写上去（把一条其实成功的视频说成"被取消了"是撒谎），
      // 也不该留着卡片——它已不在跑，而终态事件多半在我们订阅之前就走完了。
      // 成功的话资产会由 media://generated 自己出现在会话里，不需要这张卡。
      entry.cancelling = false
      clearTimer(taskId)
      store.delete(taskId)
      return null
    }
    return null
  } catch (e) {
    entry.cancelling = false
    return `取消失败：${getErrorMessage(e)}（任务仍在运行）`
  }
}

/** 仅测试用：清干净模块级状态（每个用例都该拿到一张空台账） */
export function __resetMediaTasksForTest() {
  for (const t of timers.values()) window.clearTimeout(t)
  timers.clear()
  store.clear()
  seeded = false
}
