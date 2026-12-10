import { defineStore } from 'pinia'
import { ref } from 'vue'
import type { ActiveDelegation } from '@/core/persona/delegationBridge'
import type { DelegationSessionRecord, TaskTranscriptEvent } from '@/core/delegation/types'
export type { ActiveDelegation }

/** 单任务实时事件保留上限（超出丢弃最旧，防长任务撑爆内存） */
const TRANSCRIPT_EVENT_CAP = 800
const TRANSCRIPT_TEXT_CAP = 64 * 1024

/** 事件（内存实时事实）是否覆盖已有档案；终态不倒退，时间相同以事件为准。 */
function shouldReplaceRecord(current: DelegationSessionRecord | undefined, incoming: DelegationSessionRecord): boolean {
  if (!current) return true
  if (current.status !== 'running' && incoming.status === 'running') return false
  const currentTime = current.finished_at ?? current.started_at
  const incomingTime = incoming.finished_at ?? incoming.started_at
  return incomingTime >= currentTime
}

/**
 * 磁盘快照比事件弱：同代 running 不覆盖已有内存记录（保住 native 字段），
 * 但 running→终态必须推进；终态→更晚终态也可推进，同时间不覆盖。
 */
function shouldApplySnapshot(current: DelegationSessionRecord | undefined, incoming: DelegationSessionRecord): boolean {
  if (!current) return true
  if (current.status === 'running') return incoming.status !== 'running'
  if (incoming.status === 'running') return false
  const currentTime = current.finished_at ?? current.started_at
  const incomingTime = incoming.finished_at ?? incoming.started_at
  return incomingTime > currentTime
}

/** 快照推进时只补空，不用 null 抹掉内存里已绑定的原生会话字段 */
function mergeSnapshot(current: DelegationSessionRecord, incoming: DelegationSessionRecord): DelegationSessionRecord {
  return {
    ...incoming,
    origin_thread_id: incoming.origin_thread_id ?? current.origin_thread_id,
    native_session_id: incoming.native_session_id ?? current.native_session_id,
    native_background_id: incoming.native_background_id ?? current.native_background_id,
    native_log_path: incoming.native_log_path ?? current.native_log_path,
    transcript_path: incoming.transcript_path ?? current.transcript_path,
    summary: incoming.summary ?? current.summary,
    errors: incoming.errors?.length ? incoming.errors : (current.errors ?? []),
    diagnostic: incoming.diagnostic ?? current.diagnostic,
    failure_stage: incoming.failure_stage ?? current.failure_stage,
  }
}

export const useDelegationStore = defineStore('delegation', () => {
  const activeDelegations = ref<ActiveDelegation[]>([])
  /** 委托会话档案（含历史，落盘记录 + 内存实时更新） */
  const sessionRecords = ref<Record<string, DelegationSessionRecord>>({})
  /** 每任务实时 transcript 事件流（工具更新合并进同一条目） */
  const transcripts = ref<Record<string, TaskTranscriptEvent[]>>({})
  let elapsedTimer: ReturnType<typeof setInterval> | null = null

  function upsertRecord(record: DelegationSessionRecord) {
    const current = sessionRecords.value[record.task_id]
    if (shouldReplaceRecord(current, record)) sessionRecords.value[record.task_id] = record
  }

  function setRecords(records: DelegationSessionRecord[]) {
    // 快照与事件合并：快照只是某一刻的列表，不能用同代旧 running 覆盖内存里的新字段。
    const next: Record<string, DelegationSessionRecord> = { ...sessionRecords.value }
    for (const r of records) {
      const current = next[r.task_id]
      if (shouldApplySnapshot(current, r)) next[r.task_id] = current ? mergeSnapshot(current, r) : r
    }
    sessionRecords.value = next
  }

  // ── transcript：有界原始事件（seq 升序）→ 派生工具/text 视图 ──────────
  const rawTranscripts = new Map<string, TaskTranscriptEvent[]>()
  /** 保留窗口内的 seq，裁剪时同步删除；大小不超过 TRANSCRIPT_EVENT_CAP */
  const ingestedSeqs = new Map<string, Set<number>>()
  /** 已被窗口裁掉的最高 seq：更老的迟到回放不再写回，避免去重集合无限增长 */
  const trimmedThrough = new Map<string, number>()

  function ingestRaw(taskId: string, event: TaskTranscriptEvent): boolean {
    const floor = trimmedThrough.get(taskId)
    if (floor !== undefined && event.seq <= floor) return false
    let seen = ingestedSeqs.get(taskId)
    if (!seen) {
      seen = new Set()
      ingestedSeqs.set(taskId, seen)
    }
    if (seen.has(event.seq)) return false
    let raw = rawTranscripts.get(taskId)
    if (!raw) {
      raw = []
      rawTranscripts.set(taskId, raw)
    }
    let i = raw.length
    while (i > 0 && raw[i - 1].seq > event.seq) i--
    raw.splice(i, 0, { ...event })
    seen.add(event.seq)
    if (raw.length > TRANSCRIPT_EVENT_CAP) {
      const dropped = raw.splice(0, raw.length - TRANSCRIPT_EVENT_CAP)
      let maxDropped = floor ?? 0
      for (const d of dropped) {
        seen.delete(d.seq)
        if (d.seq > maxDropped) maxDropped = d.seq
      }
      trimmedThrough.set(taskId, maxDropped)
    }
    return true
  }

  /** 从有界原始事件派生视图：text 按 seq 合并、tool 按 id 合并（首次回放也应用 update） */
  function rebuildTranscript(taskId: string) {
    const out: TaskTranscriptEvent[] = []
    const toolIndex = new Map<string, number>()
    for (const event of rawTranscripts.get(taskId) ?? []) {
      const last = out[out.length - 1]
      if (event.kind === 'text') {
        if (last?.kind === 'text' && (last.text?.length ?? 0) + (event.text?.length ?? 0) <= TRANSCRIPT_TEXT_CAP) {
          last.text = `${last.text ?? ''}${event.text ?? ''}`
        } else {
          out.push({ ...event })
        }
        continue
      }
      if ((event.kind === 'tool_call' || event.kind === 'tool_update') && event.tool_call_id) {
        const idx = toolIndex.get(event.tool_call_id)
        if (idx !== undefined) {
          const existing = out[idx]
          if (event.status) existing.status = event.status
          if (event.title) existing.title = event.title
          if (event.input) existing.input = event.input
          if (event.output) existing.output = event.output
          continue
        }
        toolIndex.set(event.tool_call_id, out.length)
      }
      out.push({ ...event })
    }
    transcripts.value[taskId] = out
  }

  function appendTranscript(event: TaskTranscriptEvent) {
    if (ingestRaw(event.task_id, event)) rebuildTranscript(event.task_id)
  }

  function setTranscript(taskId: string, events: TaskTranscriptEvent[]) {
    rawTranscripts.delete(taskId)
    ingestedSeqs.set(taskId, new Set())
    trimmedThrough.delete(taskId)
    for (const event of [...events].sort((a, b) => a.seq - b.seq)) ingestRaw(taskId, event)
    rebuildTranscript(taskId)
  }

  /** 磁盘回放并入实时流：有界原始事件按 seq 去重/排序，再重建 text/tool 视图 */
  function mergeTranscript(taskId: string, events: TaskTranscriptEvent[]) {
    let changed = false
    for (const event of events) {
      if (ingestRaw(taskId, event)) changed = true
    }
    if (changed) rebuildTranscript(taskId)
  }

  function transcriptOf(taskId: string): TaskTranscriptEvent[] {
    return transcripts.value[taskId] ?? []
  }


  function startElapsedTimer() {
    if (elapsedTimer) return
    elapsedTimer = setInterval(() => {
      const now = Date.now()
      for (const d of activeDelegations.value) {
        if (d.status === 'running') {
          d.elapsedSecs = Math.floor((now - d.startedAt) / 1000)
        }
      }
      if (activeDelegations.value.every(d => d.status !== 'running')) {
        stopElapsedTimer()
      }
    }, 1000)
  }

  function stopElapsedTimer() {
    if (elapsedTimer) {
      clearInterval(elapsedTimer)
      elapsedTimer = null
    }
  }

  function addDelegation(d: ActiveDelegation) {
    activeDelegations.value.push(d)
    startElapsedTimer()
  }

  function updateStatus(
    taskId: string,
    status: ActiveDelegation['status'],
    summary?: string | null,
    originThreadId?: string,
    adapterName?: string,
  ) {
    const idx = activeDelegations.value.findIndex(d => d.taskId === taskId)
    if (idx >= 0) {
      activeDelegations.value[idx].status = status
      if (summary !== undefined) {
        activeDelegations.value[idx].summary = summary
      }
      if (originThreadId !== undefined) {
        activeDelegations.value[idx].originThreadId = originThreadId
      }
    } else if (status === 'failed') {
      // 本窗口未登记的委托（别的窗口/回合派发）失败：补一条 failed 记录让失败可见；
      // adapter 取事件里的真实名称，拿不到就明确写 unknown，不冒充任何一个 Agent
      activeDelegations.value.push({
        taskId,
        adapterName: adapterName || 'unknown',
        objective: '委托任务',
        status: 'failed',
        startedAt: Date.now(),
        elapsedSecs: 0,
        summary: summary ?? null,
        progress: null,
        originThreadId,
      })
    }
  }

  /** 派发前失败（Rust 落盘 failure_stage=dispatch，不发 TaskStatusEvent）：按档案登记一张 failed 卡，
   *  主窗委托面板由此可见、可点进详情。已有同 id 条目时不重复登记。 */
  function ingestDispatchFailure(record: DelegationSessionRecord) {
    if (record.failure_stage !== 'dispatch') return
    if (activeDelegations.value.some(d => d.taskId === record.task_id)) return
    activeDelegations.value.push({
      taskId: record.task_id,
      adapterName: record.adapter_name,
      objective: record.objective || record.task_id,
      status: 'failed',
      startedAt: record.started_at,
      elapsedSecs: 0,
      summary: record.summary,
      progress: null,
      originThreadId: record.origin_thread_id ?? undefined,
    })
  }

  /** 更新最近进度摘要（tool_call 序列化 JSON；找不到 taskId 静默忽略） */
  function updateProgress(taskId: string, payload: string | null) {
    const idx = activeDelegations.value.findIndex(d => d.taskId === taskId)
    if (idx >= 0) {
      activeDelegations.value[idx].progress = payload
    }
  }

  function removeDelegation(taskId: string) {
    activeDelegations.value = activeDelegations.value.filter(d => d.taskId !== taskId)
  }

  function clearFinished() {
    activeDelegations.value = activeDelegations.value.filter(d => d.status === 'running')
    if (activeDelegations.value.length === 0) {
      stopElapsedTimer()
    }
  }

  return {
    activeDelegations,
    sessionRecords,
    transcripts,
    upsertRecord,
    setRecords,
    appendTranscript,
    setTranscript,
    mergeTranscript,
    transcriptOf,
    addDelegation,
    updateStatus,
    ingestDispatchFailure,
    updateProgress,
    removeDelegation,
    clearFinished,
  }
})
