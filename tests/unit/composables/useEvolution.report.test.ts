import { describe, expect, it } from 'vitest'
import { reportDetail, summarizeReport, type CycleReportView } from '@/composables/useEvolution'

const base: CycleReportView = {
  ranAt: 1,
  harvested: 4,
  rawProposals: 2,
  accepted: 1,
  rejected: 1,
  rejectReasons: ['dom1: x: confidence 不足 (0.30)'],
}

describe('useEvolution 报告文案（Harness² 一步递归）', () => {
  it('错误报告原样显示', () => {
    expect(summarizeReport({ ...base, error: '任务证据不足（2/3）' })).toBe('任务证据不足（2/3）')
  })

  it('旧格式报告（无 rsi）只显示计数', () => {
    const s = summarizeReport(base)
    expect(s).toContain('4 条任务证据')
    expect(s).toContain('1 个进入待审')
    expect(s).toContain('1 个被门控拦截')
    expect(s).not.toContain('Harness²')
  })

  it('带 rsi 时显示各阶段、探针复用与新经验', () => {
    const s = summarizeReport({
      ...base,
      rsi: {
        method: 'm',
        probeTask: 'T3',
        rollouts: 4,
        cachedRollouts: 1,
        sessions: 3,
        expectedRollouts: 4,
        expectedSessions: 3,
        keptBase: false,
        lesson: '给超时写有界兜底',
        stages: [
          { label: 'inv1', dim: 'INV', keptBase: false, fellBack: false, attempts: 2, edits: ['create a'], notes: 'n', error: '' },
          { label: 'dom1', dim: 'DOM', keptBase: true, fellBack: false, attempts: 1, edits: [], notes: '', error: '' },
          { label: 'agg1', dim: 'AGG', keptBase: false, fellBack: false, attempts: 1, edits: ['create a'], notes: '', error: '' },
        ],
      },
    })
    expect(s).toContain('INV 1 处编辑 / DOM 不改 / 合成 1 处编辑')
    expect(s).toContain('探针 4 次，其中复用 1')
    expect(s).toContain('新经验：给超时写有界兜底')
  })

  it('合成保持原样、阶段退回时如实标注', () => {
    const s = summarizeReport({
      ...base,
      rsi: {
        method: 'm', probeTask: 'T1', rollouts: 4, cachedRollouts: 2, sessions: 3,
        expectedRollouts: 4, expectedSessions: 3, keptBase: true,
        stages: [{ label: 'inv1', dim: 'INV', keptBase: true, fellBack: true, attempts: 2, edits: [], notes: '', error: '门控拒绝' }],
      },
    })
    expect(s).toContain('INV 退回')
    expect(s).toContain('DOM —')
    expect(s).toContain('合成 保持原样')
  })

  it('悬停详情列出阶段说明、账本异常与被拒原因', () => {
    const d = reportDetail({
      ...base,
      rsi: {
        method: 'm', probeTask: 'T1', rollouts: 3, cachedRollouts: 0, sessions: 3,
        expectedRollouts: 4, expectedSessions: 3, keptBase: true, ledgerError: '预算恒等式不成立',
        stages: [{ label: 'agg1', dim: 'AGG', keptBase: true, fellBack: false, attempts: 1, edits: [], notes: 'dropped -> x', error: '' }],
      },
    })
    expect(d.split('\n')).toEqual([
      'agg1（AGG，尝试 1 次）：dropped -> x',
      '预算恒等式不成立',
      'dom1: x: confidence 不足 (0.30)',
    ])
    expect(reportDetail(null)).toBe('')
  })
})
