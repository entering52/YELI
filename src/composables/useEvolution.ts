// src/composables/useEvolution.ts
// 自我进化 UI — AgentSpaceView 历史 Tab 进化区块
// Rust skill_evolution.rs：harvest → Harness² 一步递归（INV/DOM 提案 → 计划探针 → 合成 → 反思写改进库）→ gate → stage → adopt。
// 前端只做展示与用户裁决（采纳/放弃 = Harness² 的选择步），循环与安全校验全部在 Rust 侧。

import { computed, ref } from 'vue'
import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { createUnlistenRegistry } from '@/composables/useTauriEvents'
import { EVENT } from '@/types/events'

/** staging 中的技能提案（Rust SkillProposal，camelCase） */
export interface SkillProposalView {
  id: string
  action: 'create' | 'update' | string
  name: string
  description: string
  content: string
  rationale: string
  confidence: number
  sourceTasks: string[]
  createdAt: number
}

/** Harness² 一个改进阶段（Rust rsi::StageView） */
export interface RsiStageView {
  label: string
  /** INV | DOM | AGG */
  dim: string
  keptBase: boolean
  fellBack: boolean
  attempts: number
  edits: string[]
  notes: string
  error: string
}

/** Harness² 一步递归的账（Rust rsi::RsiSummary） */
export interface RsiSummaryView {
  method: string
  probeTask: string
  stages: RsiStageView[]
  rollouts: number
  cachedRollouts: number
  sessions: number
  expectedRollouts: number
  expectedSessions: number
  keptBase: boolean
  lesson?: string | null
  ledgerError?: string | null
}

/** 一次进化循环报告（Rust CycleReport） */
export interface CycleReportView {
  ranAt: number
  harvested: number
  rawProposals: number
  /** 本轮进入 staging 的提案数 */
  accepted: number
  rejected: number
  rejectReasons: string[]
  error?: string | null
  rsi?: RsiSummaryView | null
}

/** 报告一行摘要（模板里只放插值，AgentSpaceView 受行数棘轮约束） */
export function summarizeReport(r: CycleReportView | null): string {
  if (!r) return ''
  if (r.error) return r.error
  const head = `上次循环：${r.harvested} 条任务证据 → ${r.rawProposals} 个编辑提案，${r.accepted} 个进入待审`
    + (r.rejected > 0 ? `，${r.rejected} 个被门控拦截` : '')
  const s = r.rsi
  if (!s) return head
  const stage = (label: string) => {
    const st = s.stages.find(x => x.label === label)
    if (!st) return '—'
    if (st.fellBack) return '退回'
    return st.keptBase ? '不改' : `${st.edits.length} 处编辑`
  }
  const steps = `Harness²：INV ${stage('inv1')} / DOM ${stage('dom1')} / 合成 ${s.keptBase ? '保持原样' : stage('agg1')}`
  return `${head}。${steps}（探针 ${s.rollouts} 次，其中复用 ${s.cachedRollouts}）${s.lesson ? `。新经验：${s.lesson}` : ''}`
}

/** 悬停提示：各阶段说明 + 被拒原因 */
export function reportDetail(r: CycleReportView | null): string {
  if (!r) return ''
  const lines = (r.rsi?.stages ?? []).map(st => `${st.label}（${st.dim}，尝试 ${st.attempts} 次）：${st.error || st.notes || '—'}`)
  if (r.rsi?.ledgerError) lines.push(r.rsi.ledgerError)
  return [...lines, ...r.rejectReasons].join('\n')
}

export function useEvolution() {
  const proposals = ref<SkillProposalView[]>([])
  const lastReport = ref<CycleReportView | null>(null)
  const reportSummary = computed(() => summarizeReport(lastReport.value))
  const reportTooltip = computed(() => reportDetail(lastReport.value))
  const loading = ref(false)
  const adopting = ref<string | null>(null)

  async function loadStaging() {
    try {
      proposals.value = await invoke<SkillProposalView[]>('evolution_staging_list')
    } catch (e) {
      console.warn('[Evolution] 读取 staging 失败:', e)
    }
    try {
      lastReport.value = await invoke<CycleReportView | null>('evolution_last_report')
    } catch {
      lastReport.value = null
    }
  }

  /** 运行一次进化循环（harvest→Harness² 一步递归→gate→stage，Rust 侧执行） */
  async function runCycle() {
    loading.value = true
    try {
      lastReport.value = await invoke<CycleReportView>('evolution_run_cycle')
      await loadStaging()
    } catch (e) {
      console.error('[Evolution] 进化循环失败:', e)
    } finally {
      loading.value = false
    }
  }

  /** 采纳提案（Rust 备份 skill 列表后应用） */
  async function adopt(id: string) {
    adopting.value = id
    try {
      await invoke('evolution_adopt', { id })
      proposals.value = proposals.value.filter(p => p.id !== id)
    } catch (e) {
      console.error('[Evolution] 采纳失败:', e)
    } finally {
      adopting.value = null
    }
  }

  /** 放弃提案 */
  async function discard(id: string) {
    try {
      await invoke('evolution_discard', { id })
      proposals.value = proposals.value.filter(p => p.id !== id)
    } catch (e) {
      console.error('[Evolution] 放弃失败:', e)
    }
  }

  /** 订阅变更事件（窗口生命周期内调用；init/destroy 可重复调用） */
  let listeners = createUnlistenRegistry()
  async function init() {
    // 重入安全：清掉上一轮登记（含尚未 resolve 的），再建新登记器
    listeners.dispose()
    listeners = createUnlistenRegistry()
    await loadStaging()
    listeners.track(await listen(EVENT.EVOLUTION_CHANGED, () => { loadStaging() }))
  }
  function destroy() {
    listeners.dispose()
  }

  return {
    proposals,
    lastReport,
    reportSummary,
    reportTooltip,
    loading,
    adopting,
    loadStaging,
    runCycle,
    adopt,
    discard,
    init,
    destroy,
  }
}
