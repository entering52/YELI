// 聊天消息模型（opencode Message.parts 语义，2026-08-15 全面落地）：
// 一条消息 = parts 数组（text / tool / reasoning / media 按真实顺序交错），**无 offset 切片**——
// 工具痕迹与思考是消息的结构化组成部分，流式事件直接映射 parts，渲染直接遍历。
// 参考：opencode packages/opencode/src/session/message.ts（TextPart/ToolInvocationPart/
// ReasoningPart 状态机 call→result）；grok-build tool entries 持久条目语义。
//
// 迁移说明：旧模型（content 全文 + ToolEntry.offset 事后切片）的残留仅存在于
// DB 旧数据——加载时 migrateLegacyTools 一次性转换为 parts；新数据直接存 parts。

/** 回合内工具调用条目（grok-build 语义：持久条目 + 状态机）。
 *  detail 存**完整**结果/错误（渲染层截断 + 点击展开，回溯可查成败原因）。 */
export interface ToolEntry {
  id: string
  name: string
  argsBrief: string
  status: 'running' | 'done' | 'failed'
  detail: string
}

/** 一次生成产出的媒体资产（字段镜像 Rust `media_tools::emit_media_generated` 的 asset，camelCase）。
 *  width/height 是**供应商实际返回**的尺寸——请求值无溯源价值，故不进模型。
 *  null = 未回报（视频/未知格式），与 0 不同义，UI 必须区分两者。 */
export interface MediaAsset {
  /** content-addressed 引用 id（`sha256:<hex>`）；经 imageRefPath 解析为媒体库文件路径 */
  id: string
  kind: 'image' | 'video'
  mediaType: string
  bytes: number
  width?: number | null
  height?: number | null
  durationSecs?: number | null
}

/** 能力 → 中文文案。**单一真相源**：气泡（MediaParts）与任务卡（MediaTaskStrip）
 *  各自维护一份的话，两边会对同一个 capability 给出不同说法。 */
export const MEDIA_CAPABILITY_LABELS: Record<string, string> = {
  text_to_image: '文生图',
  image_edit: '图生图',
  image_compose: '多图合成',
  text_to_video: '文生视频',
  image_to_video: '图生视频',
  first_last_frame: '首尾帧生视频',
  reference_to_video: '多参考生视频',
}

/** 未知/缺省能力时的兜底文案。空字符串是**合法**输入：进度事件先于任何一次
 *  RPC 拉取到达时，capability 可能还没拿到——这时要说"生成媒体"，不能编一个具体的。 */
export const mediaCapabilityLabel = (capability: string | null | undefined): string =>
  (capability && MEDIA_CAPABILITY_LABELS[capability]) || '生成媒体'

/** 媒体 part 载荷：同一能力同一批次产出的资产集合（渲染为一个网格/单图）。
 *  ⚠️ 本类型**故意没有 text 字段**——ChatPart 是可辨识联合，正因如此 MessageList
 *  的分段兜底才会在新 kind 上编译报错（vue-tsc），逼渲染层显式表态而非静默兜底。 */
export interface MediaPart {
  /** 能力标识（text_to_image / image_edit / image_compose / 视频能力），仅用于文案 */
  capability: string
  assets: MediaAsset[]
  /** 生成失败说明（assets 为空时仍要有结论可看） */
  error?: string
}

/** 表情 part 载荷（send_sticker chat 通道；Rust 落库的独立表情消息）。
 *  与 MediaPart 同理**故意无 text**——可辨识联合逼渲染层显式表态。 */
export interface StickerPart {
  label: string
  /** 内置 = `/stickers/<file>`；用户表情 = 绝对路径（MessageBubble 经 convertFileSrc 渲染） */
  url: string
  userAdded: boolean
  placement?: { turnId: string; afterToolId: string }
}

export function readStickerPlacement(value: unknown): StickerPart['placement'] {
  if (!value || typeof value !== 'object') return undefined
  const p = value as Record<string, unknown>
  return typeof p.turnId === 'string' && p.turnId && typeof p.afterToolId === 'string' && p.afterToolId
    ? { turnId: p.turnId, afterToolId: p.afterToolId } : undefined
}

/** 消息 parts（opencode MessagePart 轻量版）——顺序即时间线 */
export type ChatPart =
  /** 文本段（流式期间最后一个 text part 原地增长） */
  | { kind: 'text'; text: string }
  /** 工具痕迹（开始即入列 running，完成/失败变状态） */
  | { kind: 'tool'; tool: ToolEntry }
  /** 思考过程（模型 reasoning；折叠显示，供回溯） */
  | { kind: 'reasoning'; text: string }
  /** 生成媒体（media://generated 事件产出；无 text，见 MediaPart 注释） */
  | { kind: 'media'; media: MediaPart }
  /** 表情包（sticker://chat 事件 + Rust 落库的独立表情消息） */
  | { kind: 'sticker'; sticker: StickerPart }

/** 渲染模型条目：一条消息（user/assistant）= 结构化 parts。
 *  - parts 顺序即时间线（text 段与工具痕迹天然交错，模型怎么输出就怎么渲染）
 *  - content 为全部 text parts 拼接的全文（LLM 上下文/搜索/Anima/DB content 列兼容）
 *  - 流式期间最后一条 assistant entry 的 parts 原地更新（deep reactive）
 *  - turnId 来源（P1，2026-09-01）：DB 行 = turn_id 列（NULL 视作无 id）；运行时回合 = liveEntryId（uuid）
 */
export interface ChatEntry {
  /** 稳定 id：DB 行用自增 id，运行时回合用 uuid（refetch 后 key 稳定） */
  id: string
  role: 'user' | 'assistant'
  parts: ChatPart[]
  timestamp: number | string
  source?: string
  /** P1：回合标识（与 Rust rollout turn_id 对齐；消息级分叉边界用） */
  turnId?: string
  /** 兼容字段：旧数据（全文+offset 工具）加载时转换，新数据不填 */
  content?: string
  tools?: ToolEntry[]
}

/** 文本段便捷访问：entry 当前可见文本（hub SpeechBubble / 保存用） */
export function entryText(entry: ChatEntry): string {
  let out = ''
  for (const p of entry.parts) {
    if (p.kind === 'text') out += p.text
  }
  return out
}

/** 追加文本到 entry 末尾 text part（无则创建）——流式 delta 唯一入口 */
export function appendText(entry: ChatEntry, text: string): void {
  const last = entry.parts[entry.parts.length - 1]
  if (last && last.kind === 'text') {
    last.text += text
  } else {
    entry.parts.push({ kind: 'text', text })
  }
}

/**
 * 旧数据一次性转换（DB 加载路径）：旧 tool_entries（ToolEntry[] 带 offset）→ 按
 * offset 把 content 切成 text parts 并与工具交错（旧模型的事后切片只在这里发生一次，
 * 转换结果即 parts——渲染层不再有任何切片逻辑）。
 * 无工具 / 无 offset 信息 → 整段文本单 part。
 */
export function migrateLegacyToParts(content: string, tools: ToolEntry[]): ChatPart[] {
  const parts: ChatPart[] = []
  const settled = [...tools].sort((a, b) => (a as ToolEntry & { offset?: number }).offset! - (b as ToolEntry & { offset?: number }).offset!)
  let cursor = 0
  for (const t of settled) {
    const off = Math.min(Math.max((t as ToolEntry & { offset?: number }).offset ?? 0, 0), content.length)
    if (off > cursor) {
      const seg = content.slice(cursor, off)
      if (seg.trim() !== '') parts.push({ kind: 'text', text: seg })
      cursor = off
    }
    parts.push({ kind: 'tool', tool: t })
  }
  if (cursor < content.length) {
    const tail = content.slice(cursor)
    if (tail.trim() !== '') parts.push({ kind: 'text', text: tail })
  }
  if (parts.length === 0 && content) {
    parts.push({ kind: 'text', text: content })
  }
  return parts
}

/** 序列化 parts 为 DB 列 JSON（tool 只存 done/failed——running 未完成无结论；
 *  media 无中间态，落盘即终态，恒存） */
export function serializeParts(parts: ChatPart[]): string | null {
  const settled = parts.filter(p => p.kind !== 'tool' || p.tool.status !== 'running')
  if (settled.length === 0) return null
  return JSON.stringify(settled)
}

/** media part 的资产条目校验：字段与 MediaAsset 逐一对齐，任一不符即判为畸形条目。
 *  这里做的是「读外部 JSON 的边界校验」，不是业务校验——id/kind 决定能否渲染，
 *  缺任一都会渲染出一个破图或一个 video 标签套 png，宁可不显示。 */
function readMediaAsset(v: unknown): MediaAsset | null {
  if (!v || typeof v !== 'object') return null
  const a = v as Record<string, unknown>
  if (typeof a.id !== 'string' || !a.id) return null
  if (a.kind !== 'image' && a.kind !== 'video') return null
  if (typeof a.mediaType !== 'string') return null
  if (typeof a.bytes !== 'number') return null
  return v as MediaAsset
}

/** DB parts 列反序列化（缺列 / 损坏 JSON / 非法行 → null，由调用方走旧数据转换） */
export function deserializeParts(json: string | null | undefined): ChatPart[] | null {
  if (!json) return null
  try {
    const arr: unknown = JSON.parse(json)
    if (!Array.isArray(arr)) return null
    const out: ChatPart[] = []
    for (const p of arr) {
      if (!p || typeof p !== 'object') continue
      const o = p as Record<string, unknown>
      if (o.kind === 'text' && typeof o.text === 'string') {
        out.push({ kind: 'text', text: o.text })
      } else if (o.kind === 'reasoning' && typeof o.text === 'string') {
        out.push({ kind: 'reasoning', text: o.text })
      } else if (o.kind === 'tool' && o.tool && typeof (o.tool as ToolEntry).name === 'string') {
        const t = o.tool as ToolEntry
        if (t.status === 'done' || t.status === 'failed') out.push({ kind: 'tool', tool: t })
      } else if (o.kind === 'media' && o.media && typeof o.media === 'object') {
        // 本函数是 kind 白名单：serializeParts 什么都写，这里不认的 kind 会被静默丢弃——
        // 新 kind 不加分支，就会出现「图存进了 DB，刷新/切会话后凭空消失」
        const m = o.media as Record<string, unknown>
        const assets = (Array.isArray(m.assets) ? m.assets : [])
          .map(readMediaAsset)
          .filter((a): a is MediaAsset => a !== null)
        const err = typeof m.error === 'string' ? m.error : null
        // 全部资产畸形且无失败说明 → 整条丢弃（渲染层拿到空壳只会吐一个空网格）
        if (assets.length > 0 || err !== null) {
          const media: MediaPart = { capability: typeof m.capability === 'string' ? m.capability : '', assets }
          if (err !== null) media.error = err
          out.push({ kind: 'media', media })
        }
      } else if (o.kind === 'sticker' && o.sticker && typeof o.sticker === 'object') {
        const s = o.sticker as Record<string, unknown>
        if (typeof s.url === 'string' && s.url) {
          const placement = readStickerPlacement(s.placement)
          out.push({
            kind: 'sticker',
            sticker: {
              label: typeof s.label === 'string' ? s.label : '表情',
              url: s.url,
              userAdded: s.userAdded === true,
              ...(placement ? { placement } : {}),
            },
          })
        }
      }
    }
    return out.length > 0 ? out : null
  } catch {
    return null
  }
}

/** 旧 tool_entries 列反序列化（加载旧数据用；损坏 JSON → 空数组） */
export function deserializeToolEntries(json: string | null | undefined): ToolEntry[] {
  if (!json) return []
  try {
    const arr: unknown = JSON.parse(json)
    if (!Array.isArray(arr)) return []
    return arr.filter(
      (t): t is ToolEntry =>
        !!t && typeof t === 'object' &&
        typeof (t as ToolEntry).name === 'string' &&
        ((t as ToolEntry).status === 'done' || (t as ToolEntry).status === 'failed'),
    )
  } catch {
    return []
  }
}
