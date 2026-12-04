import { describe, it, expect } from 'vitest'
import { parseGoalProposal, stripGoalProposalMarker } from '../goalProposal'

describe('parseGoalProposal', () => {
  it('解析合法 GOAL_PROPOSAL 标记', () => {
    const text = '我可以帮你。\n[GOAL_PROPOSAL]{"goal":"把 README 写完"}[/GOAL_PROPOSAL]'
    expect(parseGoalProposal(text)).toEqual({ goal: '把 README 写完' })
  })

  it('无标记 → null（普通文本）', () => {
    expect(parseGoalProposal('只是普通聊天')).toBeNull()
  })

  it('标记内 JSON 非法 → null（格式错误视为普通文本）', () => {
    expect(parseGoalProposal('[GOAL_PROPOSAL]{broken[/GOAL_PROPOSAL]')).toBeNull()
  })

  it('标记内缺 goal 字段 → null', () => {
    expect(parseGoalProposal('[GOAL_PROPOSAL]{"title":"x"}[/GOAL_PROPOSAL]')).toBeNull()
  })

  it('goal 为空串 → null', () => {
    expect(parseGoalProposal('[GOAL_PROPOSAL]{"goal":""}[/GOAL_PROPOSAL]')).toBeNull()
  })

  it('多行 JSON（格式化）也能解析', () => {
    const text = `[GOAL_PROPOSAL]{
  "goal": "重构代码"
}[/GOAL_PROPOSAL]`
    expect(parseGoalProposal(text)).toEqual({ goal: '重构代码' })
  })

  it('空输入 → null', () => {
    expect(parseGoalProposal('')).toBeNull()
  })
})

describe('stripGoalProposalMarker', () => {
  it('有合法提案 → 剥离标记原文（气泡只留纯文本）', () => {
    const text = '我可以帮你。\n[GOAL_PROPOSAL]{"goal":"写 README"}[/GOAL_PROPOSAL]'
    expect(stripGoalProposalMarker(text, true)).toBe('我可以帮你。')
  })

  it('无合法提案（格式错误）→ 保留原文（视为普通文本）', () => {
    const text = '[GOAL_PROPOSAL]{broken[/GOAL_PROPOSAL]'
    expect(stripGoalProposalMarker(text, false)).toBe(text)
  })

  it('空输入 → 原样返回', () => {
    expect(stripGoalProposalMarker('', true)).toBe('')
  })
})
