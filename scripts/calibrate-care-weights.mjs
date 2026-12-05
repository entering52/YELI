#!/usr/bin/env node
// 感知关怀权重标定脚本（设计定稿 §5.5 的闭环）
//
// 用途：读 `anima_perception_stats` 的 **shadow scoring** 数据（每一次本地评分都有一行，
//       包括最终被路由到 Ignore 的事件），产出**建议的**五维权重与分流阈值。
//
// ★ 本脚本**不修改任何代码、不写任何配置**。它只打印建议，由人判断后再改
//   `scores.rs` 的 `WEIGHTS` / `DEFAULT_THRESHOLDS` 与配置默认值。
//   为什么不做成自动漂移：30 天的样本里混着"用户这阵子在忙"这类**阶段性**因素，
//   自动跟随后果是"策略随噪声漂移"，而且漂移后无从复盘（没有人拍过板）。
//
// 用法：
//   node scripts/calibrate-care-weights.mjs                    # 用默认 DB 路径
//   node scripts/calibrate-care-weights.mjs --db <path>
//   node scripts/calibrate-care-weights.mjs --jsonl <path.care.jsonl>
//   node scripts/calibrate-care-weights.mjs --budget 30 --days 30
//   node scripts/calibrate-care-weights.mjs --json               # 机器可读输出
//
// 无 ground truth 是**刻意**的：我们没有"这条本该投递"的人工标注，所以本脚本做的
// 是**可计算的诊断**（哪一维不区分、阈值会把多少事件放进来），而不是监督学习。
// 把它说成"训练"会给人"结果可信"的错觉。

import { DatabaseSync } from 'node:sqlite'
import { readFileSync, existsSync } from 'node:fs'
import { homedir } from 'node:os'
import { join } from 'node:path'

const DIMS = ['importance', 'novelty', 'duration', 'relevance', 'user_state']
const ROUTES = ['ignore', 'short_term', 'memory_candidate', 'care_llm_queue']
const CURRENT_WEIGHTS = { importance: 0.30, novelty: 0.15, duration: 0.20, relevance: 0.15, user_state: 0.20 }
const CURRENT_THRESHOLDS = [0.15, 0.35, 0.70]
const ROUTE_ZH = {
  ignore: '忽略',
  short_term: '短期',
  memory_candidate: '记忆候选',
  care_llm_queue: '送 LLM 关怀',
}

function parseArgs(argv) {
  const out = { db: null, jsonl: null, budget: 30, days: 30, json: false }
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i]
    if (a === '--db') out.db = argv[++i]
    else if (a === '--jsonl') out.jsonl = argv[++i]
    else if (a === '--budget') out.budget = Number(argv[++i])
    else if (a === '--days') out.days = Number(argv[++i])
    else if (a === '--json') out.json = true
    else if (a === '--help' || a === '-h') {
      console.log(readFileSync(new URL(import.meta.url)).toString().split('\n').slice(0, 26).join('\n'))
      process.exit(0)
    } else {
      console.error(`未知参数: ${a}（--help 看用法）`)
      process.exit(2)
    }
  }
  if (!Number.isFinite(out.budget) || out.budget < 0) {
    console.error('--budget 必须是非负数字')
    process.exit(2)
  }
  if (!Number.isFinite(out.days) || out.days < 1) {
    console.error('--days 必须是正整数')
    process.exit(2)
  }
  return out
}

function defaultDbPath() {
  // Tauri 的 app_data_dir：Windows 上是 %APPDATA%\<identifier>
  const base = process.env.APPDATA || join(homedir(), 'AppData', 'Roaming')
  return join(base, 'com.fg.yeli', 'data', 'yeli.db')
}

function loadFromDb(dbPath, days) {
  if (!existsSync(dbPath)) {
    console.error(`找不到数据库：${dbPath}`)
    console.error('请用 --db 指定路径，或从应用里导出一份 .care.jsonl 后用 --jsonl 读取。')
    process.exit(1)
  }
  const db = new DatabaseSync(dbPath, { readOnly: true })
  try {
    // 按本地日窗口取（day 是 "YYYY-MM-DD" 字符串，字典序即时间序）
    const since = new Date(Date.now() - days * 86400_000)
    const sinceDay = `${since.getFullYear()}-${String(since.getMonth() + 1).padStart(2, '0')}-${String(since.getDate()).padStart(2, '0')}`
    const stmt = db.prepare(
      `SELECT day, ts, kind, rule, category, importance, novelty, duration, relevance,
              user_state, satiety, care_score, neva, route, deny_reason
         FROM anima_perception_stats
        WHERE day >= ?
        ORDER BY ts ASC`,
    )
    return { rows: stmt.all(sinceDay), sinceDay }
  } finally {
    db.close()
  }
}

function loadFromJsonl(path) {
  if (!existsSync(path)) {
    console.error(`找不到 JSONL：${path}`)
    process.exit(1)
  }
  const rows = []
  for (const line of readFileSync(path, 'utf8').split('\n')) {
    const t = line.trim()
    if (!t) continue
    let obj
    try {
      obj = JSON.parse(t)
    } catch {
      continue // 单行损坏不该让整份导出作废
    }
    if (obj.table !== 'perception_stats') continue
    const s = obj.scores ?? {}
    rows.push({
      day: (obj.ts ? new Date(obj.ts * 1000).toISOString().slice(0, 10) : ''),
      ts: obj.ts,
      kind: obj.kind,
      rule: obj.rule,
      category: obj.category,
      importance: s.importance ?? null,
      novelty: s.novelty ?? null,
      duration: s.duration ?? null,
      relevance: s.relevance ?? null,
      user_state: s.user_state ?? null,
      satiety: s.satiety ?? null,
      care_score: s.care ?? null,
      neva: s.neva ?? null,
      route: obj.route,
      deny_reason: obj.deny_reason ?? null,
    })
  }
  return { rows, sinceDay: rows.length ? rows[0].day : '(未知)' }
}

function mean(xs) {
  return xs.length ? xs.reduce((a, b) => a + b, 0) / xs.length : 0
}
function stddev(xs) {
  if (xs.length < 2) return 0
  const m = mean(xs)
  return Math.sqrt(xs.reduce((a, b) => a + (b - m) ** 2, 0) / (xs.length - 1))
}
function round(x, n = 3) {
  const f = 10 ** n
  return Math.round(x * f) / f
}

/**
 * 按原始份额分配权重，并保证**每一维不低于 `floor`**（注水法 / water-filling）。
 *
 * ★ 为什么不能"先夹下限再归一化"（本脚本初版就是那么写的，被测试抓出）：
 *   夹下限会破坏和为 1，于是要再归一化；而归一化又把它乘回下限以下——
 *   结果是建议权重里出现 0.098 这种低于任何合法维度权的值，采用它等于**把该维抹掉**。
 *   抹掉一个维度是"改模型结构"，不该由标定脚本顺手做掉（脚本只调权重，不删维度）。
 *   注水法算的是**带下界约束的精确解**：分不到下限的维钉在下限，
 *   剩下的自由维按比例分余额，一轮到底不用迭代。
 */
function weightsWithFloor(rawShares, floor) {
  const dims = Object.keys(rawShares)
  let free = [...dims]
  let remaining = 1
  const out = {}
  while (free.length > 0) {
    const freeSum = free.reduce((a, d) => a + rawShares[d], 0)
    const perUnit = freeSum > 1e-9 ? remaining / freeSum : remaining / free.length
    const value = (d) => (freeSum > 1e-9 ? rawShares[d] * perUnit : perUnit)
    const starved = free.filter((d) => value(d) < floor - 1e-12)
    if (starved.length === 0) {
      for (const d of free) out[d] = value(d)
      break
    }
    for (const d of starved) {
      out[d] = floor
      remaining -= floor
    }
    free = free.filter((d) => !starved.includes(d))
    if (remaining <= 1e-9) {
      // 维度太多/下限太高：余额不足以继续，自由维均分残余（不产生负权重）
      for (const d of free) out[d] = Math.max(0, remaining) / Math.max(1, free.length)
      break
    }
  }
  for (const d of dims) if (out[d] === undefined) out[d] = floor
  return out
}

function analyze(rows, days, budget) {
  const scored = rows.filter((r) => typeof r.care_score === 'number')
  const routeCounts = Object.fromEntries(ROUTES.map((r) => [r, 0]))
  for (const r of rows) {
    if (routeCounts[r.route] === undefined) routeCounts[r.route] = 0
    routeCounts[r.route] += 1
  }
  const total = rows.length
  const perDay = total / days

  // ① 每维：整体均值/标准差 + 「送 LLM 关怀」与「忽略」两档的均值差
  //    分离度 = |mean(queued) − mean(ignore)| / stddev(全体)
  //    低分离度 = 这一维几乎不区分两档 → 它在公式里贡献的是噪声，权重该降
  const dims = {}
  for (const d of DIMS) {
    const all = scored.map((r) => r[d]).filter((v) => typeof v === 'number')
    const queued = scored.filter((r) => r.route === 'care_llm_queue').map((r) => r[d]).filter((v) => typeof v === 'number')
    const ignored = scored.filter((r) => r.route === 'ignore').map((r) => r[d]).filter((v) => typeof v === 'number')
    const sd = stddev(all)
    const separation = sd > 1e-6 ? Math.abs(mean(queued) - mean(ignored)) / sd : 0
    dims[d] = {
      mean: round(mean(all)),
      stddev: round(sd),
      meanQueued: queued.length ? round(mean(queued)) : null,
      meanIgnored: ignored.length ? round(mean(ignored)) : null,
      separation: round(separation),
      // 近乎常量的一维在乘积模型里等于一个固定系数——它不区分任何东西
      nearConstant: sd < 0.02,
    }
  }

  // ② 阈值建议：把「送 LLM 关怀」的容量对齐到预算
  //    只看**已经过了状态闸**的那些（被 hard_block/no_viewer 挡下的不该占额度）
  const eligible = scored.filter((r) => r.route === 'ignore' || r.route === 'short_term' || r.route === 'memory_candidate' || r.route === 'care_llm_queue')
  const sorted = eligible.map((r) => r.care_score).sort((a, b) => b - a)
  const capacity = Math.floor(budget * days * 0.8) // 留 20% 余量：预算不该恰好打满
  const suggestedTop = sorted.length > capacity && capacity > 0 ? round(sorted[capacity]) : null
  const admissionRate = sorted.length ? (sorted.filter((s) => s >= CURRENT_THRESHOLDS[2]).length / sorted.length) : 0

  // ③ 权重建议：与当前权重各半融合（避免单批样本把权重甩飞），再归一化
  const sepSum = DIMS.reduce((a, d) => a + dims[d].separation, 0)
  let suggestedWeights = { ...CURRENT_WEIGHTS }
  if (sepSum > 1e-6) {
    // 与当前权重各半融合（避免单批样本把权重甩飞），再按下限 0.10 注水分配。
    // 下限的含义：任一维都不被完全抹掉——抹掉等于"该维不再参与判定"，
    // 而那是删维度、不是调权重，不该由标定脚本顺手做掉。
    const blended = {}
    let acc = 0
    for (const d of DIMS) {
      blended[d] = 0.5 * CURRENT_WEIGHTS[d] + 0.5 * (dims[d].separation / sepSum)
      acc += blended[d]
    }
    for (const d of DIMS) blended[d] /= acc
    const filled = weightsWithFloor(blended, 0.10)
    suggestedWeights = Object.fromEntries(DIMS.map((d) => [d, round(filled[d], 4)]))
  }

  // ④ 不变量 I-5 检查：Silent 是常态（Ignore + ShortTerm ≥ 95%）
  const silentShare = total ? (routeCounts.ignore + routeCounts.short_term) / total : 1

  return {
    window: { days, sinceDay: null, rows: total, perDay: round(perDay, 1) },
    routeCounts,
    routeShares: Object.fromEntries(Object.entries(routeCounts).map(([k, v]) => [k, round(total ? v / total : 0)])),
    dims,
    thresholds: {
      current: CURRENT_THRESHOLDS,
      admissionRate: round(admissionRate),
      suggestedTop,
      budget,
      note:
        suggestedTop === null
          ? `样本量不足以给出建议（需要 > ${capacity} 条可评分事件，当前 ${sorted.length} 条）`
          : `当前 0.70 阈值放行 ${(admissionRate * 100).toFixed(1)}% 的事件；对齐到 ${budget}/日 的预算需要阈值 ≈ ${suggestedTop}`,
    },
    suggestedWeights,
    invariantI5: {
      silentShare: round(silentShare),
      ok: silentShare >= 0.95,
      note: `Ignore + ShortTerm 占比 ${(silentShare * 100).toFixed(1)}%（设计定稿要求 ≥ 95%）`,
    },
  }
}

function printReport(rep) {
  const L = (s = '') => console.log(s)
  L('═══ 感知关怀 · 权重标定报告 ═══')
  L(`窗口：最近 ${rep.window.days} 天（起 ${rep.window.sinceDay}）｜样本 ${rep.window.rows} 条（日均 ${rep.window.perDay}）`)
  L()
  L('① 分流分布')
  for (const r of ROUTES) {
    const n = rep.routeCounts[r] ?? 0
    const share = ((rep.routeShares[r] ?? 0) * 100).toFixed(1)
    L(`   ${ROUTE_ZH[r].padEnd(10)} ${String(n).padStart(7)}  ${share.padStart(5)}%`)
  }
  L()
  L('② 不变量 I-5（Silent 是常态）')
  L(`   ${rep.invariantI5.ok ? '✅' : '❌'} ${rep.invariantI5.note}`)
  if (!rep.invariantI5.ok) {
    L('      → 系统说得太多。先查：饱和度惩罚是否生效、阈值是否被调低过。')
  }
  L()
  L('③ 各维区分度（meanQueued vs meanIgnored，分离度 = |Δ|/σ）')
  L('   维度          均值   σ      送LLM    忽略     分离度')
  for (const d of DIMS) {
    const m = rep.dims[d]
    const q = m.meanQueued === null ? '  n/a ' : String(m.meanQueued).padStart(6)
    const i = m.meanIgnored === null ? '  n/a ' : String(m.meanIgnored).padStart(6)
    L(`   ${d.padEnd(12)} ${String(m.mean).padStart(5)} ${String(m.stddev).padStart(6)} ${q} ${i} ${String(m.separation).padStart(7)}${m.nearConstant ? '   ← 近乎常量' : ''}`)
  }
  L('   分离度 < 0.2 的维几乎不区分两档：它在公式里贡献的是噪声，可考虑降权。')
  L('   σ ≈ 0 的维等于一个固定系数（不区分任何东西）——那是该删维度，不是调权重。')
  L()
  L('④ 阈值')
  L(`   当前：${JSON.stringify(rep.thresholds.current)}｜放行率 ${(rep.thresholds.admissionRate * 100).toFixed(1)}%`)
  L(`   ${rep.thresholds.note}`)
  L()
  L('⑤ 建议权重（与当前各半融合后归一化，**仅供参考**）')
  L(`   当前：${JSON.stringify(CURRENT_WEIGHTS)}`)
  L(`   建议：${JSON.stringify(rep.suggestedWeights)}`)
  L()
  L('⚠️ 本脚本不改任何代码或配置。要采用建议，请人工改')
  L('   `session_loop/perception/scores.rs` 的 `WEIGHTS` / `DEFAULT_THRESHOLDS`，')
  L('   并在 wiki/fn/12 的修改记录里写清"哪天、依据哪批数据、改了什么"。')
}

function main() {
  const args = parseArgs(process.argv.slice(2))
  const src = args.jsonl
    ? loadFromJsonl(args.jsonl)
    : loadFromDb(args.db ?? defaultDbPath(), args.days)
  const rep = analyze(src.rows, args.days, args.budget)
  rep.window.sinceDay = src.sinceDay
  if (args.json) {
    console.log(JSON.stringify(rep, null, 2))
    return
  }
  if (rep.window.rows === 0) {
    console.error('没有可用的统计样本。')
    console.error('提示：感知关怀默认关闭；开启后每次本地评分都会落一行（含被忽略的）。')
    process.exit(1)
  }
  printReport(rep)
}

main()
