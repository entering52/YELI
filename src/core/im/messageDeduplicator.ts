function contentHash(texts: string[]): number {
  const str = texts.join('')
  let hash = 0
  for (let i = 0; i < str.length; i++) {
    const char = str.charCodeAt(i)
    hash = ((hash << 5) - hash) + char
    hash = hash & hash
  }
  return hash
}

const DEFAULT_MAX_AGE_MS = 60 * 60 * 1000 // 1 hour

/**
 * 通用入站消息去重（渠道无关）：
 * - msg_id 优先（网关重连/resume 后重投同一条消息的典型场景）
 * - 无 msg_id 但有文本内容时退化为内容哈希去重（item_list 微信形态）
 * - 空 msg_id 不计入 id 去重（否则首条空 id 会把后续所有无 id 消息误判为重复）
 */
export class MessageDeduplicator {
  private seenIds = new Map<string, number>()
  private seenContentHashes = new Map<number, number>()

  isDuplicate(msg: {
    msg_id: string
    item_list: Array<{ type: number; text_item?: { text: string } }>
  }): boolean {
    const now = Date.now()
    if (msg.msg_id && this.seenIds.has(msg.msg_id)) return true

    const texts: string[] = []
    for (const item of msg.item_list) {
      if (item.text_item?.text) {
        texts.push(item.text_item.text)
      }
    }
    const hash = contentHash(texts)
    if (texts.length > 0 && this.seenContentHashes.has(hash)) return true

    if (msg.msg_id) this.seenIds.set(msg.msg_id, now)
    if (texts.length > 0) this.seenContentHashes.set(hash, now)
    return false
  }

  /** Remove entries older than maxAgeMs (default 1 hour) to prevent unbounded growth. */
  cleanup(maxAgeMs: number = DEFAULT_MAX_AGE_MS): void {
    const cutoff = Date.now() - maxAgeMs
    for (const [key, ts] of this.seenIds) {
      if (ts < cutoff) this.seenIds.delete(key)
    }
    for (const [key, ts] of this.seenContentHashes) {
      if (ts < cutoff) this.seenContentHashes.delete(key)
    }
  }

  reset(): void {
    this.seenIds.clear()
    this.seenContentHashes.clear()
  }
}
