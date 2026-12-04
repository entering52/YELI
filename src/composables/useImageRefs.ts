import { reactive } from 'vue'
import { convertFileSrc } from '@tauri-apps/api/core'
import { imageRefPath } from '@/api/fs'

/**
 * 图片引用渲染（2026-08-22 附件链路）：历史/流式消息中的 [image:sha256:...]
 * 标记 → asset URL。模块级单例缓存（跨 MessageBubble 实例共享，同一引用
 * 只解析一次）；解析结果进 reactive Map，落定后所有引用处自动重渲染。
 *
 * 解析失败（存储文件被清理/引用无效）落 null → 气泡显示「图片已失效」占位。
 * ChatView 发图时 imageAdmit 已返回 path，可经 remember() 预热缓存跳过回查。
 */

type RefState = string | null | undefined
// undefined = 解析中；null = 失效；string = asset URL
const cache = reactive(new Map<string, RefState>())
const inflight = new Set<string>()

/** asset URL 生成（路径规整：反斜杠/百分号编码统一为 /；附件、模型封面等调用方共用） */
export function toAssetUrl(path: string): string {
  return convertFileSrc(path).replace(/%5C/ig, '/').replace(/%2F/ig, '/').replace(/\\\\/g, '/')
}

/** 预热：入场路径已知（imageAdmit 返回），无需 RPC 回查 */
export function rememberImageRef(id: string, path: string) {
  cache.set(id, toAssetUrl(path))
}

/** 取引用 URL；未解析时触发后台解析并返回 undefined（落定后响应式重渲染） */
export function useImageRefUrl(id: string): RefState {
  if (!cache.has(id)) {
    cache.set(id, undefined)
    if (!inflight.has(id)) {
      inflight.add(id)
      imageRefPath(id)
        .then((r) => { cache.set(id, r ? toAssetUrl(r.path) : null) })
        .catch(() => { cache.set(id, null) })
        .finally(() => { inflight.delete(id) })
    }
  }
  return cache.get(id)
}
