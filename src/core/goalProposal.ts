// L5 前端服务层 — GOAL_PROPOSAL 标记解析（L2 目标提案）
// 规则: 解析容错——格式错误视为普通文本（标记只触发 UI 提案，无副作用）

export interface GoalProposal {
  goal: string
}

/**
 * 解析 `[GOAL_PROPOSAL]{...}[/GOAL_PROPOSAL]` 标记。
 * - 无标记 / 标记内 JSON 非法 / goal 字段缺失或为空 → null（视为普通文本，不触发提案）。
 * - 合法 → { goal }。
 */
export function parseGoalProposal(text: string): GoalProposal | null {
  if (!text) return null
  const m = text.match(/\[GOAL_PROPOSAL\]([\s\S]*?)\[\/GOAL_PROPOSAL\]/)
  if (!m) return null
  try {
    const parsed: unknown = JSON.parse(m[1].trim())
    if (typeof parsed === 'object' && parsed !== null) {
      const obj = parsed as Record<string, unknown>
      if (typeof obj.goal === 'string' && obj.goal.trim()) {
        return { goal: obj.goal }
      }
    }
    return null
  } catch {
    return null // 格式错误 → 普通文本
  }
}

/**
 * M4：剥离 `[GOAL_PROPOSAL]...[/GOAL_PROPOSAL]` 标记原文（气泡只渲染纯文本，提案卡片在下文）。
 * 仅当 `hasValidProposal` 为 true 时剥离——格式错误的标记视为普通文本，保留原文。
 */
export function stripGoalProposalMarker(text: string, hasValidProposal: boolean): string {
  if (!hasValidProposal || !text) return text
  return text.replace(/\[GOAL_PROPOSAL\][\s\S]*?\[\/GOAL_PROPOSAL\]/g, '').trim()
}
