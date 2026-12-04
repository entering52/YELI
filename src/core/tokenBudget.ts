// src/core/tokenBudget.ts
// Token 估算与预算化截断的唯一真相源。
//
// 2026-12-01：从 core/memory/checkpoint.ts 与 core/memory/trigger.ts 中抽出——
// 这两个文件承载的「checkpoint 11 段结构 + 触发判定」整套机制已删除（生产从未真正
// 落盘：门槛 43200 token 在本产品规模达不到，实测单会话上限 ≈16,197），但
// `estimateTokens` / `truncateToTokenBudget` 是通用的 token 预算工具，仍被
// `core/orchestrator/briefing.ts` 使用，故单独留存。

/**
 * Token 估算（适配中文）
 * 精度约 ±30%，适用于粗粒度预算判断，不适用于精确 token 控制。
 * 如需精确计数，引入 tiktoken/gpt-tokenizer。
 * - CJK 字符 × 1.8
 * - ASCII 字符 / 4
 * - 其他字符按 1 token 计
 */
export function estimateTokens(text: string): number {
  if (!text) return 0

  let cjkCount = 0
  let asciiCount = 0
  let otherCount = 0

  for (const char of text) {
    const code = char.codePointAt(0) ?? 0
    if (
      (code >= 0x4E00 && code <= 0x9FFF) ||   // CJK Unified
      (code >= 0x3400 && code <= 0x4DBF) ||   // CJK Extension A
      (code >= 0x3000 && code <= 0x303F) ||   // CJK Symbols
      (code >= 0xFF00 && code <= 0xFFEF) ||   // Fullwidth
      (code >= 0xAC00 && code <= 0xD7AF) ||   // Korean
      (code >= 0x3040 && code <= 0x30FF)      // Japanese Kana
    ) {
      cjkCount++
    } else if (code <= 0x7F) {
      asciiCount++
    } else {
      otherCount++
    }
  }

  return Math.ceil(cjkCount * 1.8 + asciiCount / 4 + otherCount)
}

/**
 * 截断文本到指定 token 预算内，在最后一个完整换行处截断。
 *
 * 首行即超预算时不得超发：lastGoodIndex 初值为 -1，首行超预算走
 * {@link hardCutToTokenBudget} 按字符硬切，保证不变量
 * estimateTokens(输出) ≤ maxTokens 恒成立。
 */
export function truncateToTokenBudget(text: string, maxTokens: number): string {
  const lines = text.split('\n')
  let tokens = 0
  let lastGoodIndex = -1

  for (let i = 0; i < lines.length; i++) {
    const lineTokens = estimateTokens(lines[i])
    if (tokens + lineTokens > maxTokens) break
    tokens += lineTokens
    lastGoodIndex = i
  }

  if (lastGoodIndex >= 0) return lines.slice(0, lastGoodIndex + 1).join('\n')

  // 首行即超预算（一行都放不下）：按字符硬切
  return hardCutToTokenBudget(lines[0], maxTokens)
}

/**
 * 按字符硬切到 token 预算内（用于「单行就超预算、无换行点可退」的情形）。
 * 用**同一个** estimateTokens 做二分，避免复刻口径造成第二真相源；
 * estimateTokens 对前缀单调不减 ⇒ 二分找到的最长前缀即最大可容纳文本。
 */
function hardCutToTokenBudget(text: string, maxTokens: number): string {
  if (maxTokens <= 0) return ''
  const chars = Array.from(text) // 按码点切，不劈开代理对
  let lo = 0
  let hi = chars.length
  while (lo < hi) {
    const mid = Math.ceil((lo + hi) / 2)
    if (estimateTokens(chars.slice(0, mid).join('')) <= maxTokens) lo = mid
    else hi = mid - 1
  }
  return chars.slice(0, lo).join('')
}
