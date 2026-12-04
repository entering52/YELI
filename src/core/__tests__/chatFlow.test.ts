// parts 消息模型核心验证：appendText / entryText / migrateLegacyToParts /
// serializeParts / deserializeParts / deserializeToolEntries。
import { describe, it, expect } from 'vitest'
import {
  appendText,
  entryText,
  migrateLegacyToParts,
  serializeParts,
  deserializeParts,
  deserializeToolEntries,
  type ChatEntry,
  type ChatPart,
  type MediaPart,
  type ToolEntry,
} from '@/core/chatFlow'

const tool = (over: Partial<ToolEntry> = {}): ToolEntry => ({
  id: 't1',
  name: 'read',
  argsBrief: '{"path":"a.txt"}',
  status: 'done',
  detail: 'file content',
  ...over,
})

const HEX_A = `sha256:${'a'.repeat(64)}`
const HEX_B = `sha256:${'b'.repeat(64)}`

const media = (over: Partial<MediaPart> = {}): MediaPart => ({
  capability: 'text_to_image',
  assets: [
    { id: HEX_A, kind: 'image', mediaType: 'image/png', bytes: 12345, width: 1024, height: 768 },
    { id: HEX_B, kind: 'image', mediaType: 'image/webp', bytes: 999, width: null, height: null },
  ],
  ...over,
})

const entry = (over: Partial<ChatEntry> = {}): ChatEntry => ({
  id: 'e1',
  role: 'assistant',
  parts: [],
  timestamp: 123,
  ...over,
})

describe('appendText / entryText', () => {
  it('连续追加合并到同一个 text part', () => {
    const e = entry()
    appendText(e, '你好')
    appendText(e, '世界')
    expect(e.parts).toEqual([{ kind: 'text', text: '你好世界' }])
    expect(entryText(e)).toBe('你好世界')
  })

  it('工具 part 之后追加文本 → 新 text part（顺序即时间线）', () => {
    const e = entry()
    appendText(e, '我先查一下')
    e.parts.push({ kind: 'tool', tool: tool({ id: 't1', name: 'grep', status: 'running' }) })
    appendText(e, '找到了')
    expect(e.parts.map(p => p.kind)).toEqual(['text', 'tool', 'text'])
    expect(entryText(e)).toBe('我先查一下找到了')
  })

  it('reasoning part 后追加文本 → 新 text part', () => {
    const e = entry()
    e.parts.push({ kind: 'reasoning', text: '思考中' })
    appendText(e, '正文')
    expect(e.parts.map(p => p.kind)).toEqual(['reasoning', 'text'])
  })

  it('media part 之后追加文本 → 新 text part（图片不被文本吞掉）', () => {
    const e = entry()
    e.parts.push({ kind: 'media', media: media() })
    appendText(e, '还要改吗')
    expect(e.parts.map(p => p.kind)).toEqual(['media', 'text'])
    expect(e.parts[0].kind).toBe('media')
  })

  it('entryText 只拼接 text parts（工具/思考不计入全文）', () => {
    const e = entry({
      parts: [
        { kind: 'text', text: 'A' },
        { kind: 'tool', tool: tool() },
        { kind: 'reasoning', text: '想' },
        { kind: 'text', text: 'B' },
      ],
    })
    expect(entryText(e)).toBe('AB')
  })

  it('media part 不进 entryText 全文（图像不是文本，模型侧靠引用标记）', () => {
    const e = entry({ parts: [{ kind: 'text', text: 'A' }, { kind: 'media', media: media() }] })
    expect(entryText(e)).toBe('A')
  })
})

describe('migrateLegacyToParts（旧数据一次性转换）', () => {
  it('旧 ToolEntry（带 offset）→ text/tool 交错 parts，空白段丢弃', () => {
    const legacy = [
      { ...tool({ id: 'r1', name: 'read' }), offset: 10 },
      { ...tool({ id: 'w1', name: 'write' }), offset: 20 },
    ]
    const parts = migrateLegacyToParts('0123456789ABCDEFGHIJ', legacy)
    expect(parts).toEqual([
      { kind: 'text', text: '0123456789' },
      { kind: 'tool', tool: expect.objectContaining({ name: 'read' }) },
      { kind: 'text', text: 'ABCDEFGHIJ' },
      { kind: 'tool', tool: expect.objectContaining({ name: 'write' }) },
    ])
  })

  it('尾段纯空白（旧模型空气泡根因）→ 不产生 text part', () => {
    const legacy = [{ ...tool(), offset: 21 }]
    const parts = migrateLegacyToParts('首先，读取一个现有文件：\n\n\n\n', legacy)
    expect(parts.filter(p => p.kind === 'text')).toHaveLength(1)
    expect(parts.some(p => p.kind === 'tool')).toBe(true)
  })

  it('无工具 → 整段文本单 part', () => {
    expect(migrateLegacyToParts('普通消息', [])).toEqual([{ kind: 'text', text: '普通消息' }])
  })

  it('offset 越界钳制到文本长度', () => {
    const legacy = [{ ...tool(), offset: 999 }]
    const parts = migrateLegacyToParts('短文本', legacy)
    expect(parts).toEqual([
      { kind: 'text', text: '短文本' },
      { kind: 'tool', tool: expect.objectContaining({ name: 'read' }) },
    ])
  })
})

describe('serializeParts / deserializeParts', () => {
  it('round-trip：text/tool/reasoning 完整还原', () => {
    const parts: ChatPart[] = [
      { kind: 'text', text: '好的' },
      { kind: 'reasoning', text: '思考' },
      { kind: 'tool', tool: tool({ status: 'done', detail: 'x'.repeat(300) }) },
    ]
    const json = serializeParts(parts)!
    expect(deserializeParts(json)).toEqual(parts)
  })

  it('round-trip：media part 完整还原（漏进 deserializeParts 白名单 = 刷新/切会话后图静默消失）', () => {
    const parts: ChatPart[] = [
      { kind: 'text', text: '图好了' },
      { kind: 'media', media: media() },
    ]
    const json = serializeParts(parts)!
    expect(json).toContain('"kind":"media"')
    expect(deserializeParts(json)).toEqual(parts)
  })

  it('round-trip：视频资产 + 失败说明（durationSecs/error 不丢）', () => {
    const m = media({
      capability: 'text_to_video',
      assets: [{ id: `sha256:${'c'.repeat(64)}`, kind: 'video', mediaType: 'video/mp4', bytes: 7, durationSecs: 5.2 }],
      error: '上游队列已满',
    })
    const parts: ChatPart[] = [{ kind: 'media', media: m }]
    expect(deserializeParts(serializeParts(parts)!)).toEqual(parts)
  })

  it('serializeParts 的 running 过滤不误伤 media（media 无中间态，恒存）', () => {
    const parts: ChatPart[] = [
      { kind: 'tool', tool: tool({ status: 'running' }) },
      { kind: 'media', media: media() },
    ]
    expect(deserializeParts(serializeParts(parts)!)).toEqual([{ kind: 'media', media: media() }])
  })

  it('反序列化防御：media 畸形条目跳过而不抛，合法行照常保留', () => {
    const json = JSON.stringify([
      { kind: 'media', media: { capability: 'x', assets: 'not-an-array' } },
      { kind: 'media', media: { capability: 'x', assets: [{ kind: 'image', mediaType: 'a/b', bytes: 1 }] } }, // 缺 id
      { kind: 'media', media: { capability: 'x', assets: [{ id: 'x', kind: 'audio', mediaType: 'a/b', bytes: 1 }] } }, // kind 非法
      { kind: 'media', media: { capability: 'x', assets: [{ id: 'x', kind: 'image', mediaType: 'a/b' }] } }, // 缺 bytes
      { kind: 'text', text: '尾巴还在' },
    ])
    expect(deserializeParts(json)).toEqual([{ kind: 'text', text: '尾巴还在' }])
  })

  it('media 畸形资产：坏的丢掉、好的留下（一个破引用不该带走整批图）', () => {
    const good = { id: HEX_A, kind: 'image', mediaType: 'image/png', bytes: 1 }
    const json = JSON.stringify([
      { kind: 'media', media: { capability: 'c', assets: [{ kind: 'image' }, good] } },
    ])
    expect(deserializeParts(json)).toEqual([{ kind: 'media', media: { capability: 'c', assets: [good] } }])
  })

  it('零资产 + 失败说明的 media 仍还原（生成失败也要有结论可看）', () => {
    const json = JSON.stringify([
      { kind: 'media', media: { capability: 'text_to_image', assets: [], error: '上游 503' } },
    ])
    expect(deserializeParts(json)).toEqual([
      { kind: 'media', media: { capability: 'text_to_image', assets: [], error: '上游 503' } },
    ])
  })

  it('running 工具不序列化（未完成无结论）', () => {
    const parts: ChatPart[] = [{ kind: 'tool', tool: tool({ status: 'running' }) }]
    expect(serializeParts(parts)).toBeNull()
    const mixed = serializeParts([
      { kind: 'text', text: 'a' },
      { kind: 'tool', tool: tool({ status: 'running' }) },
    ])
    expect(deserializeParts(mixed)).toEqual([{ kind: 'text', text: 'a' }])
  })

  it('空 parts → null（列留空，兼容旧版）', () => {
    expect(serializeParts([])).toBeNull()
  })

  it('反序列化防御：null/损坏 JSON/非法行', () => {
    expect(deserializeParts(null)).toBeNull()
    expect(deserializeParts('not json')).toBeNull()
    expect(deserializeParts('{"a":1}')).toBeNull()
    expect(deserializeParts('[{"kind":"text"}]')).toBeNull() // 缺 text 字段
    expect(deserializeParts('[{"kind":"tool","tool":{"name":"x","status":"running"}}]')).toBeNull() // running 不还原
    expect(deserializeParts('[{"kind":"unknown"}]')).toBeNull()
  })

  it('部分非法行混合：合法行保留', () => {
    const json = JSON.stringify([
      { kind: 'text', text: 'ok' },
      { junk: true },
      { kind: 'tool', tool: tool({ status: 'failed' }) },
    ])
    const parts = deserializeParts(json)!
    expect(parts).toHaveLength(2)
  })

  it('sticker part 往返保留（刷新/切会话后表情不消失）', () => {
    const parts: ChatPart[] = [
      { kind: 'sticker', sticker: { label: '让我想想', url: '/stickers/s17.png', userAdded: false } },
    ]
    expect(deserializeParts(serializeParts(parts))).toEqual(parts)
    const userJson = JSON.stringify([
      { kind: 'sticker', sticker: { label: '加油', url: 'D:\\data\\stickers\\cheer.gif', userAdded: true } },
    ])
    expect(deserializeParts(userJson)).toEqual([
      { kind: 'sticker', sticker: { label: '加油', url: 'D:\\data\\stickers\\cheer.gif', userAdded: true } },
    ])
  })

  it('sticker part 缺 url → 丢弃（不渲染空壳）', () => {
    expect(deserializeParts('[{"kind":"sticker","sticker":{"label":"x"}}]')).toBeNull()
  })
})

describe('deserializeToolEntries（旧 tool_entries 列）', () => {
  it('解析合法条目；running/非法行过滤', () => {
    const json = JSON.stringify([
      tool({ status: 'done' }),
      tool({ status: 'running', id: 't2' }),
      { junk: 1 },
    ])
    const entries = deserializeToolEntries(json)
    expect(entries).toHaveLength(1)
    expect(entries[0].id).toBe('t1')
  })

  it('null/损坏 JSON → 空数组', () => {
    expect(deserializeToolEntries(null)).toEqual([])
    expect(deserializeToolEntries('bad')).toEqual([])
  })
})
