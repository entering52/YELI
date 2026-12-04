// src/api/media.ts — 媒体生成配置/探针 RPC 包装（rpc_handler 单一命令，camelCase 线格式）
// 读类给降级值（配置存储不可用时页面照样能渲染），写类一律不给：写失败必须抛出，
// 绝不在 UI 上虚报「已保存」（口径同 api/rpc.ts:59-66）。
import { invokeRpc, CONFIG_UNAVAILABLE_MSG } from '@/api/rpc'

/** 配置组（镜像 Rust MediaGroup，serde rename_all=lowercase） */
export type MediaGroup = 'image' | 'video'

/** 日预算（0 = 该项不限额——Rust check_budget 的口径，UI 文案不得写成「关闭生成」） */
export interface MediaBudget {
  maxCallsPerDay: number
  maxImagesPerCall: number
  maxVideoSecondsPerDay: number
}

/** 一组供应商配置的前端视图。**永不带密钥值**，只有 apiKeyExists 布尔位（R3） */
export interface MediaGroupView {
  baseUrl: string
  model: string | null
  kind: string | null
  presetId: string | null
  enabled: boolean
  apiKeyExists: boolean
  budget: MediaBudget
}

/** 前端可写的那部分（= MediaGroupView 去掉 apiKeyExists；写密钥是独立命令） */
export interface MediaGroupPatch {
  baseUrl: string
  model: string | null
  kind: string | null
  presetId: string | null
  enabled: boolean
  budget: MediaBudget
}

/** 预设项（后端下发，预填 base_url 与建议模型；**不含任何密钥**） */
export interface MediaPresetView {
  id: string
  label: string
  kind: string
  imageBaseUrl: string
  imageModels: string[]
  videoBaseUrl: string
  videoModels: string[]
}

export interface MediaConfigView {
  image: MediaGroupView
  video: MediaGroupView
  presets: MediaPresetView[]
}

export const emptyBudget = (): MediaBudget => ({
  maxCallsPerDay: 0,
  maxImagesPerCall: 0,
  maxVideoSecondsPerDay: 0,
})

export const emptyGroupView = (): MediaGroupView => ({
  baseUrl: '',
  model: null,
  kind: null,
  presetId: null,
  enabled: false,
  apiKeyExists: false,
  budget: emptyBudget(),
})

const emptyConfig = (): MediaConfigView => ({
  image: emptyGroupView(),
  video: emptyGroupView(),
  presets: [],
})

export interface MediaTestAsset {
  id: string
  mediaType: string
  bytes: number
  width: number | null
  height: number | null
}

export interface MediaTestResult {
  ok: boolean
  message: string
  /** 与 providers 探针同一套分类（见 api/provider.ts ProbeErrorKind），Rust 侧决定取值 */
  errorKind?: string
  assets?: MediaTestAsset[]
}

export function mediaGetConfig(): Promise<MediaConfigView> {
  return invokeRpc<MediaConfigView>({ type: 'mediaGetConfig' }, emptyConfig())
}

export function mediaSetConfig(group: MediaGroup, config: MediaGroupPatch): Promise<void> {
  return invokeRpc<void>({ type: 'mediaSetConfig', group, config })
}

/** 写密钥（独立命令，密钥永不进 config 表）；apiKey 传空串 = 删除已存密钥 */
/** 写入或清空（空串 = 撤销）某组的媒体密钥。
 *  resolve 的值是**后端的诚实结论**：`null` = 已确认清干净；字符串 = "有一层问不到"的文案
 *  （评审批次 87 的 B1：这个值过去只进日志，弹窗照样说"已删除"）。绝不回传密钥内容。 */
export function mediaSetApiKey(group: MediaGroup, apiKey: string): Promise<string | null> {
  return invokeRpc<string | null>({ type: 'mediaSetApiKey', group, apiKey })
}

/** 组探针：两个组共用一条 RPC（Rust 按 group 选端点，image 走一次真实生成，
 *  video 只做连通性探测——生成一条视频的成本不适合放在测试按钮上） */
export function mediaTestImage(group: MediaGroup = 'image'): Promise<MediaTestResult> {
  // 读类：CONFIG_UNAVAILABLE → 降级为「测试失败 + 降级原因」，调用方按 ok=false 呈现
  return invokeRpc<MediaTestResult>(
    { type: 'mediaTestImage', group },
    { ok: false, message: CONFIG_UNAVAILABLE_MSG },
  )
}

/** 一条在跑的媒体任务：**直接用 codegen 产物**（源 `media/task.rs::MediaTask`）。
 *  刻意不手写镜像——Rust 侧加字段/改名时手抄本不会报错，而这张卡上的每个字段都是
 *  要给用户看的。类型本体不含任何凭据字段。 */
export type { MediaTask } from '@bindings/MediaTask'
import type { MediaTask } from '@bindings/MediaTask'

/** 拉取仍在跑的任务。进度事件只发一次、不补发，所以窗口重开后必须能补一次，
 *  否则任务卡永远不出现（读类：给空数组降级——没有卡不等于任务没在跑）。 */
export function mediaListTasks(): Promise<MediaTask[]> {
  return invokeRpc<{ tasks: MediaTask[] }>({ type: 'mediaListTasks' }, { tasks: [] }).then(
    (r) => r.tasks ?? [],
  )
}

/** 用户取消一条任务。**写类不降级**：取消失败必须让调用方知道，
 *  否则卡片收起而任务还在跑——那是"假装停了"。
 *  返回 false = 任务已是终态（幂等，不是错误）。 */
export function mediaCancelTask(taskId: string): Promise<boolean> {
  return invokeRpc<{ cancelled: boolean }>({ type: 'mediaCancelTask', taskId }).then(
    (r) => r.cancelled === true,
  )
}
