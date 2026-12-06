import { invoke } from '@tauri-apps/api/core'
import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import type { Memory } from '@bindings/Memory'
import type { RecalledMemory } from '@bindings/RecalledMemory'
import type { AnimaStats } from '@bindings/AnimaStats'
import type { MoodResponse } from '@bindings/MoodResponse'
import type { EmbeddingStatusResponse } from '@bindings/EmbeddingStatusResponse'
import type { ReembedProgressPayload } from '@bindings/ReembedProgressPayload'
import type { EmbedderStatusPayload } from '@bindings/EmbedderStatusPayload'
import type { GraphPage } from '@bindings/GraphPage'
import type { GraphQueryRequest } from '@bindings/GraphQueryRequest'
import type { GraphDetailRequest } from '@bindings/GraphDetailRequest'
import type { GraphNode } from '@bindings/GraphNode'
import type { GraphEdge } from '@bindings/GraphEdge'
import type { GraphCursor } from '@bindings/GraphCursor'
import type { GraphActivationPayload } from '@bindings/GraphActivationPayload'
import type { GraphChangedPayload } from '@bindings/GraphChangedPayload'
import type { EraseFilter } from '@bindings/EraseFilter'
import type { Relation } from '@bindings/Relation'
import type { MemoryVersion } from '@bindings/MemoryVersion'
import type { MemoryRevisedPayload } from '@bindings/MemoryRevisedPayload'
import type { MemoryListQuery } from '@bindings/MemoryListQuery'
import type { MemoryEntry } from '@bindings/MemoryEntry'
import type { MemoryListPage } from '@bindings/MemoryListPage'
import type { PinResult } from '@bindings/PinResult'
import type { CorrectResult } from '@bindings/CorrectResult'
import type { ForgetResult } from '@bindings/ForgetResult'
import { EVENT } from '@/types/events'

export type { Memory, RecalledMemory, AnimaStats, EmbeddingStatusResponse, ReembedProgressPayload, EmbedderStatusPayload, GraphPage, GraphQueryRequest, GraphDetailRequest, GraphNode, GraphEdge, GraphCursor, GraphActivationPayload, GraphChangedPayload, EraseFilter, Relation, MemoryVersion, MemoryRevisedPayload, MemoryListQuery, MemoryEntry, MemoryListPage, PinResult, CorrectResult, ForgetResult }

export interface RememberInput {
  content: string
  memory_type?: 'Episodic' | 'Semantic' | 'Procedural' | 'Dream'
  valence?: number
  arousal?: number
  importance?: number
  tags?: string[]
}

export function animaRemember(input: RememberInput): Promise<Memory> {
  return invoke<Memory>('anima_remember', { input })
}

/** 召回（2026-09-22 新增可选 `memoryType`：'episodic'|'semantic'|'procedural'|'dream'；
 *  省略/空串 = 不过滤，与改造前一致）。角色侧 drift 的「近义经历」检索依赖它。 */
export function animaRecall(query: string, topK?: number, memoryType?: string): Promise<RecalledMemory[]> {
  return invoke<RecalledMemory[]>('anima_recall', { query, topK, memoryType })
}

export function animaGetMood(): Promise<MoodResponse> {
  return invoke<MoodResponse>('anima_get_mood')
}

export function animaReflect(): Promise<string> {
  return invoke<string>('anima_reflect')
}

export function animaWander(fromId: string, steps?: number): Promise<Memory[]> {
  return invoke<Memory[]>('anima_wander', { fromId, steps })
}

export function animaStats(): Promise<AnimaStats> {
  return invoke<AnimaStats>('anima_stats')
}

/** 一键清除所有记忆数据 */
export function animaClearAll(): Promise<void> {
  return invoke<void>('anima_clear_all')
}

/** 删除单条记忆 */
export function animaDeleteMemory(id: string): Promise<void> {
  return invoke<void>('anima_delete_memory', { id })
}

/** 📤 导出所有活跃记忆到指定路径（JSONL 格式） */
export function animaExport(path: string): Promise<number> {
  return invoke<number>('anima_export', { path })
}

/** 查询语义嵌入状态及目标目录、缺失模型文件 */
export function animaGetEmbeddingStatus(): Promise<EmbeddingStatusResponse> {
  return invoke<EmbeddingStatusResponse>('anima_get_embedding_status')
}

/** 由后端创建并打开模型目标目录，前端不传路径、不调用 shell */
export function animaOpenEmbeddingDir(): Promise<void> {
  return invoke<void>('anima_open_embedding_dir')
}

/** 启动后台重嵌入任务（单飞：已运行返回当前状态） */
export function animaStartReembed(): Promise<EmbeddingStatusResponse> {
  return invoke<EmbeddingStatusResponse>('anima_start_reembed')
}

/** 停止后台重嵌入任务（≤1 批内生效） */
export function animaStopReembed(): Promise<boolean> {
  return invoke<boolean>('anima_stop_reembed')
}

/** 切换语义嵌入模型（id 批次的 sha256 校验失败 → degraded 不阻断） */
export function animaSetEmbedder(model: string, sha256: string): Promise<EmbeddingStatusResponse> {
  return invoke<EmbeddingStatusResponse>('anima_set_embedder', { input: { model, sha256 } })
}

/** 订阅重嵌入进度事件 */
export function onReembedProgress(handler: (p: ReembedProgressPayload) => void): Promise<UnlistenFn> {
  return listen<ReembedProgressPayload>(EVENT.ANIMA_REEMBED_PROGRESS, (e) => handler(e.payload))
}

/** 订阅嵌入器状态事件（降级/切模型/任务完成时推送） */
export function onEmbedderStatus(handler: (p: EmbedderStatusPayload) => void): Promise<UnlistenFn> {
  return listen<EmbedderStatusPayload>(EVENT.ANIMA_EMBEDDER_STATUS, (e) => handler(e.payload))
}

/** v1.3 记忆星图 — 分页/BFS 查询联想网络（只读） */
export function animaGraphQuery(request: GraphQueryRequest): Promise<GraphPage> {
  return invoke<GraphPage>('anima_graph_query', { request })
}

/** v1.3 记忆星图 — 单节点详情（embedding 已在 Rust 侧剥离，不经过 IPC） */
export function animaGraphDetail(id: string): Promise<GraphNode> {
  return invoke<GraphNode>('anima_graph_detail', { request: { id } })
}

/** v1.3 记忆星图 — 订阅激活扩散（recall/wander 时推送被激活的节点 id） */
export function onGraphActivation(handler: (p: GraphActivationPayload) => void): Promise<UnlistenFn> {
  return listen<GraphActivationPayload>(EVENT.ANIMA_GRAPH_ACTIVATION, (e) => handler(e.payload))
}

/** v1.3 记忆星图 — 订阅图变更（记忆增删/梦境产出时推送，前端刷新失效缓存） */
export function onGraphChanged(handler: (p: GraphChangedPayload) => void): Promise<UnlistenFn> {
  return listen<GraphChangedPayload>(EVENT.ANIMA_GRAPH_CHANGED, (e) => handler(e.payload))
}

// 性格演化 / 生物节律的前端入口已于 2026-12-04 下线（docs/重点anima.md 阶段二）：
// Live2D 姿态不再订阅节律事件（2026-12-04）。

// ── v1.6 记忆免疫（被遗忘权） ──────────────────────────────

/** 被遗忘权擦除：按 filter 软撤销记忆，返回受影响条数 */
export function animaMemoryErase(filter: EraseFilter): Promise<number> {
  return invoke<number>('anima_memory_erase', { filter })
}

/** 恢复一条已撤销记忆 */
export function animaMemoryRestore(id: string): Promise<void> {
  return invoke<void>('anima_memory_restore', { id })
}

/** 记忆撤销事件 payload（v1.6） */
export interface MemoryRevokedPayload {
  id: string
  content: string
  revokedAt: number
}

/** 订阅记忆撤销事件 */
export function onMemoryRevoked(handler: (payload: MemoryRevokedPayload) => void): Promise<UnlistenFn> {
  return listen<MemoryRevokedPayload>(EVENT.ANIMA_MEMORY_REVOKED, (e) => handler(e.payload))
}

/** 订阅记忆修订事件（v1.6 矛盾→修订链路，Rust `apply_revision` 提交后广播）。
 *  payload 用 ts-rs 绑定而非手写接口：新增事件**不再重蹈** `MemoryRevokedPayload`
 *  「文档 `{memoryId,reason,erasedBy}` / 代码 `{id,content,revokedAt}` 两套名字并存」的覆辙
 *  —— 字段名以 `events.rs::MemoryRevisedPayload` 为唯一真相源，改 Rust 即失效编译。 */
export function onMemoryRevised(handler: (payload: MemoryRevisedPayload) => void): Promise<UnlistenFn> {
  return listen<MemoryRevisedPayload>(EVENT.ANIMA_MEMORY_REVISED, (e) => handler(e.payload))
}

/** 列出已撤销记忆（v1.6 — 跨会话恢复列表）。返回完整 MemoryVersion：`isLatest === false` 的行是
 *  「已被更正取代的旧版」（有有效的新版接替它），恢复它会让新旧两版同时回到召回里，界面不提供恢复。 */
export function animaMemoryListRevoked(): Promise<MemoryVersion[]> {
  return invoke<MemoryVersion[]>('anima_memory_list_revoked')
}

/** 查询单条记忆的完整版本历史（v1.6 — 免疫系统版本链，supersedes/revoke 变更记录） */
export function animaMemoryHistory(id: string): Promise<MemoryVersion[]> {
  return invoke<MemoryVersion[]>('anima_memory_history', { id })
}

// ── 记忆册（PRD §7.2）：列表 / 置顶 / 更正 / 删除（软撤销）──────────────
// 用户可见的校验失败（过长 / 为空 / 找不到）走返回值的 `status` 字段，不会 reject：
// IPC 边界会把 Err 脱敏成通用文案，前端读不到具体原因。

/** 记忆册列表：只含当前有效的机主记忆（未撤销 / 未过期 / 未被新版取代）；置顶条目总在最前 */
export function animaMemoryBookList(query: Partial<MemoryListQuery> = {}): Promise<MemoryListPage> {
  const full: MemoryListQuery = { memoryType: null, pinned: null, keyword: null, sort: null, limit: null, offset: null, ...query }
  return invoke<MemoryListPage>('anima_memory_book_list', { query: full })
}

/** 置顶 / 取消置顶（进出核心画像）。单条 > 200 字 → status 'too_long'；画像块满 → 成功但 inProfile=false + hint */
export function animaMemorySetPinned(id: string, pinned: boolean): Promise<PinResult> {
  return invoke<PinResult>('anima_memory_set_pinned', { id, pinned })
}

/** 更正：走版本链新增一行，旧版保留在版本轨迹里（不再被召回）。status: ok / unchanged / empty / too_long / not_found / not_latest */
export function animaMemoryCorrect(id: string, content: string): Promise<CorrectResult> {
  return invoke<CorrectResult>('anima_memory_correct', { id, content })
}

/** 删除 = 软撤销（立即从召回与向量索引摘除，可在「已撤销」里恢复） */
export function animaMemoryForget(id: string): Promise<ForgetResult> {
  return invoke<ForgetResult>('anima_memory_forget', { id })
}

// ── v2.0 关系记忆（多人 CRUD 面板已下线，仅留单主人交互记录）────────────

/** v2.0 记录一次 IM 交互（消息交给 AI 前调用）：确保关系行存在并演化亲密/信任 */
export function animaRelationInteract(channel: string, userId: string, userName?: string): Promise<Relation> {
  return invoke<Relation>('anima_relation_interact', { channel, userId, userName: userName ?? '' })
}

