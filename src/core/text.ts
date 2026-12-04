// L5 前端服务层 — 通用展示文本工具（无副作用、无框架依赖）

/** 展示用文本截断：超长追加省略号（Agent 空间 / 外部任务面板 / 记忆星图详情卡共用）。
 *  原先两个视图各有一份逐字相同的局部实现（批 265 收口到此处）。 */
export function truncateText(text: string, maxLen: number): string {
  return text.length > maxLen ? text.slice(0, maxLen) + '…' : text
}
