// Agent 工作空间各卡片共用的纯格式化 / 状态映射函数（无状态，便于单测）

/** m:ss 计时格式（NOW 卡 + 委托卡共用） */
export function fmtClock(secs: number): string {
  const m = Math.floor(secs / 60)
  const s = secs % 60
  return `${m}:${String(s).padStart(2, '0')}`
}

/** 委托卡状态点颜色类（running→cyan / completed→绿 / failed·timeout→红 / 其余→灰） */
export function deleStatusClass(s: string): string {
  switch (s) {
    case 'running': return 'st-run'
    case 'completed': case '已完成': return 'st-done'
    case 'failed': case '失败': case 'timeout': case '超时': return 'st-fail'
    default: return 'st-dim'
  }
}

/** TodoItem 五态附加类（tl-item 修饰类；pending/未知不加额外类） */
export function todoStatusClass(s: string): string {
  switch (s) {
    case 'in_progress': return 'running'
    case 'completed': return 'done'
    case 'failed': return 'failed'
    case 'cancelled': return 'cancelled'
    default: return ''
  }
}

export function formatTime(ts: number): string {
  const d = new Date(ts)
  const pad = (n: number) => String(n).padStart(2, '0')
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`
}

/** 从序列化的 SessionUpdate JSON 中提取 tool_call 标题作为进度摘要（解析失败返回 null） */
export function progressSummary(raw: string | null): string | null {
  if (!raw) return null
  try {
    const parsed: unknown = JSON.parse(raw)
    if (typeof parsed === 'object' && parsed !== null) {
      const obj = parsed as Record<string, unknown>
      if (typeof obj.title === 'string' && obj.title.trim()) return obj.title
    }
    return null
  } catch {
    return null
  }
}
