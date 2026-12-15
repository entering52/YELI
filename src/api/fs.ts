import { invokeRpc } from '@/api/rpc'

export function copyToAppData(source: string, filename: string): Promise<string> {
  return invokeRpc<string>({ type: 'copyToAppData', source, filename })
}

/**
 * 真正删除 app_data_dir()/backgrounds/ 下已保存的主界面背景文件（Rust 侧实现）。
 * 清除按钮 / 替换旧背景时调用 —— 仅从 config 清空 imagePath 不会删除磁盘文件，
 * 且固定文件名导致 asset:// URL 不变 → WebView 缓存旧图，替换后仍显示原壁纸。
 * @param imagePath copyToAppData 返回的背景文件绝对路径
 * @returns 是否确实存在并删除了文件（NotFound 返回 false，幂等）
 */
export function clearHubBackground(imagePath: string): Promise<boolean> {
  return invokeRpc<boolean>({ type: 'clearHubBackground', imagePath })
}

/**
 * 真正删除 app_data_dir()/models/<dirName>/ 模型目录（Rust 侧实现）。
 * 删除模型时调用 —— 仅从 registry 移除会残留磁盘文件；且同名 ZIP 重传会
 * 复用同一 asset URL 触发 WebView 缓存，导致"删除后重传加载失败（刷新才好）"。
 * @param dirName 模型导入目录名（如 mianfeimox_1700000000000，不含路径分隔符）
 * @returns 是否确实存在并删除了目录（NotFound 返回 false，幂等）
 */
export function deleteModelFolder(dirName: string): Promise<boolean> {
  return invokeRpc<boolean>({ type: 'deleteModelFolder', dirName })
}

/**
 * 将附件从任意路径复制进 app_data_dir()/attachments/（Rust 侧实现），返回目标绝对路径。
 * asset:// scope 已收窄到 $APPDATA/**：任意路径文件必须先复制进 attachments/ 再
 * convertFileSrc，否则被 asset scope 拒绝导致图片/视频必破。
 * @param sourcePath dialog 选中的源文件绝对路径
 * @returns 目标绝对路径（位于 app_data_dir()/attachments/ 内）
 */
export function attachmentsCopy(sourcePath: string): Promise<string> {
  return invokeRpc<string>({ type: 'attachmentsCopy', sourcePath })
}

/** 图片统一入场（Rust image_store::admit）返回的引用事实 */
export interface ImageAdmitResult {
  /** 引用 id（形如 sha256:<hex>），历史中标记为 [image:<id>] */
  id: string
  /** 规范化产物持久化绝对路径（app_data/attachments/img/...） */
  path: string
  mediaType: string
  bytes: number
  width: number
  height: number
}

/**
 * 图片统一入场（2026-08-22 附件链路）：读源 → 规范化（EXIF/长边≤2048px/重编码
 * ≤2MiB）→ content-addressed 持久存储。与 vision action=read 工具同管线，返回
 * [image:sha256:...] 引用标记的 id —— 用户发图与工具读图从此走同一条链路，
 * 模型在请求构建期真正看到图片字节（旧链路只把 asset:// URL 当文本发过去）。
 * @param sourcePath dialog 选中的源文件绝对路径（图片类；视频仍走 attachmentsCopy）
 */
export function imageAdmit(sourcePath: string): Promise<ImageAdmitResult> {
  return invokeRpc<ImageAdmitResult>({ type: 'imageAdmit', sourcePath })
}

/**
 * 粘贴图片字节入场（2026-12-15）：输入框 Ctrl+V / File 转 base64 经 IPC 传入，
 * Rust 解码后走与 imageAdmit 相同的规范化 + content-addressed 存储管线，
 * 返回同一引用事实结构。
 * @param dataBase64 不带 `data:...;base64,` 前缀的标准 base64 字符串
 */
export function imageAdmitBytes(dataBase64: string): Promise<ImageAdmitResult> {
  return invokeRpc<ImageAdmitResult>({ type: 'imageAdmitBytes', dataBase64 })
}

/**
 * 图片引用解析：历史消息中的 [image:sha256:...] 标记 → 持久化存储路径。
 * 前端渲染历史时调用（ImageRefPath RPC），配合 convertFileSrc 出 asset URL。
 * @param id 引用 id（sha256:<hex>）
 * @returns { path, mediaType }；未命中（文件被清理/引用无效）返回 null
 */
export function imageRefPath(id: string): Promise<{ path: string; mediaType: string } | null> {
  return invokeRpc<{ path: string; mediaType: string } | null>({ type: 'imageRefPath', id })
}
