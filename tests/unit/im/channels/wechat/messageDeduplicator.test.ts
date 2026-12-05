import { describe, it, expect } from 'vitest'
import { MessageDeduplicator } from '@/core/im/messageDeduplicator'

function makeMsg(msg_id: string, texts: string[] = []): {
  msg_id: string
  item_list: Array<{ type: number; text_item?: { text: string } }>
} {
  return {
    msg_id,
    item_list: texts.map(text => ({ type: 1, text_item: { text } })),
  }
}

describe('MessageDeduplicator', () => {
  it('returns false for first occurrence of a msg_id', () => {
    const dedup = new MessageDeduplicator()
    expect(dedup.isDuplicate(makeMsg('msg1'))).toBe(false)
  })

  it('returns true for duplicate msg_id', () => {
    const dedup = new MessageDeduplicator()
    dedup.isDuplicate(makeMsg('msg1'))
    expect(dedup.isDuplicate(makeMsg('msg1'))).toBe(true)
  })

  it('returns true for duplicate content with different msg_id', () => {
    const dedup = new MessageDeduplicator()
    dedup.isDuplicate(makeMsg('msg1', ['hello world']))
    expect(dedup.isDuplicate(makeMsg('msg2', ['hello world']))).toBe(true)
  })

  it('does not flag different content with different msg_id', () => {
    const dedup = new MessageDeduplicator()
    dedup.isDuplicate(makeMsg('msg1', ['hello']))
    expect(dedup.isDuplicate(makeMsg('msg2', ['world']))).toBe(false)
  })

  it('reset clears state', () => {
    const dedup = new MessageDeduplicator()
    dedup.isDuplicate(makeMsg('msg1', ['hello']))
    dedup.reset()
    expect(dedup.isDuplicate(makeMsg('msg1', ['hello']))).toBe(false)
  })

  it('handles multi-item text concatenation for content dedup', () => {
    const dedup = new MessageDeduplicator()
    dedup.isDuplicate(makeMsg('msg1', ['hello', 'world']))
    expect(dedup.isDuplicate(makeMsg('msg2', ['hello', 'world']))).toBe(true)
  })

  it('handles empty item_list', () => {
    const dedup = new MessageDeduplicator()
    expect(dedup.isDuplicate(makeMsg('msg1'))).toBe(false)
    expect(dedup.isDuplicate(makeMsg('msg1'))).toBe(true)
  })
})
