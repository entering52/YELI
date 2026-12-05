// 标定脚本的行为契约测试（2026-09-14）
//
// 为什么值得测：这个脚本是"权重怎么来的"的唯一依据。它算错不会让任何功能报错，
// 只会让人**依据错的数据**去改权重——而权重错了是"关怀变得烦人或彻底沉默"，
// 症状与原因之间隔着一整个月的使用。所以它的每一处计算都要有锚。
//
// 测试方式：造一个真实 SQLite（node:sqlite）+ 跑真实的 CLI（子进程）——
// 不 import 内部函数，因为要保证的是**用户实际执行的那条路径**（含参数解析与退出码）。

import { test } from 'node:test'
import assert from 'node:assert/strict'
import { DatabaseSync } from 'node:sqlite'
import { execFileSync } from 'node:child_process'
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, dirname } from 'node:path'
import { fileURLToPath } from 'node:url'

const SCRIPT = join(dirname(fileURLToPath(import.meta.url)), 'calibrate-care-weights.mjs')

function todayLocal() {
  const d = new Date()
  const p = (n) => String(n).padStart(2, '0')
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}`
}

/** 造一个含 v14 统计表的库并插入样本 */
function makeDb(rows) {
  const dir = mkdtempSync(join(tmpdir(), 'yeli-calib-'))
  const dbPath = join(dir, 'yeli.db')
  const db = new DatabaseSync(dbPath)
  db.exec(`CREATE TABLE anima_perception_stats (
    id INTEGER PRIMARY KEY AUTOINCREMENT, day TEXT NOT NULL, ts INTEGER NOT NULL,
    kind TEXT NOT NULL, rule TEXT, category TEXT, importance REAL, novelty REAL,
    duration REAL, relevance REAL, user_state REAL, satiety REAL, care_score REAL,
    neva REAL, route TEXT NOT NULL, deny_reason TEXT);`)
  const ins = db.prepare(`INSERT INTO anima_perception_stats
    (day, ts, kind, rule, category, importance, novelty, duration, relevance, user_state,
     satiety, care_score, neva, route, deny_reason)
    VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,NULL)`)
  const day = todayLocal()
  let ts = Math.floor(Date.now() / 1000) - rows.length
  for (const r of rows) {
    ins.run(day, ts++, 'rule_hit', r.rule ?? 'focus_streak', 'programming',
      r.importance, r.novelty, r.duration, r.relevance, r.user_state,
      0.0, r.care, r.neva ?? null, r.route)
  }
  db.close()
  return { dir, dbPath }
}

function runJson(dbPath, extra = []) {
  const out = execFileSync('node', [SCRIPT, '--db', dbPath, '--json', '--days', '30', ...extra], {
    encoding: 'utf8',
  })
  return JSON.parse(out)
}

/** 一批样本：一维变化明显（区分度高）、一维恒定（近乎常量） */
function sampleRows() {
  const rows = []
  // 20 条被忽略：importance 低
  for (let i = 0; i < 20; i++) {
    rows.push({ importance: 0.2, novelty: 0.5, duration: 0.3, relevance: 0.2, user_state: 0.5, care: 0.2, route: 'ignore' })
  }
  // 6 条送 LLM：importance 高
  for (let i = 0; i < 6; i++) {
    rows.push({ importance: 0.9, novelty: 0.5, duration: 0.9, relevance: 1.0, user_state: 0.8, care: 0.85, neva: 0.4, route: 'care_llm_queue' })
  }
  // 4 条短期
  for (let i = 0; i < 4; i++) {
    rows.push({ importance: 0.35, novelty: 0.5, duration: 0.5, relevance: 1.0, user_state: 0.6, care: 0.3, route: 'short_term' })
  }
  return rows
}

test('报告样本量与分档分布（含被忽略的事件）', () => {
  const { dir, dbPath } = makeDb(sampleRows())
  try {
    const rep = runJson(dbPath)
    assert.equal(rep.window.rows, 30, '样本数应为全部行（含 ignore）')
    assert.equal(rep.routeCounts.ignore, 20)
    assert.equal(rep.routeCounts.care_llm_queue, 6)
    assert.equal(rep.routeCounts.short_term, 4)
    assert.equal(rep.routeCounts.memory_candidate, 0)
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('区分度：变化的维分离度显著高于恒定的维', () => {
  const { dir, dbPath } = makeDb(sampleRows())
  try {
    const rep = runJson(dbPath)
    // novelty 在样本里恒为 0.5 → σ≈0 → 近乎常量
    assert.ok(rep.dims.novelty.nearConstant, `novelty 应被判为近乎常量: ${JSON.stringify(rep.dims.novelty)}`)
    assert.ok(rep.dims.importance.separation > rep.dims.novelty.separation, 'importance 的区分度应高于 novelty')
    // 恒定维的分离度必须是 0（不是 NaN——JSON 里 NaN 会变成 null 或报错）
    assert.equal(rep.dims.novelty.separation, 0)
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('权重建议：归一化到 1，且任一维不低于下限 0.10', () => {
  const { dir, dbPath } = makeDb(sampleRows())
  try {
    const rep = runJson(dbPath)
    const sum = Object.values(rep.suggestedWeights).reduce((a, b) => a + b, 0)
    assert.ok(Math.abs(sum - 1) < 0.01, `建议权重之和应≈1，实际 ${sum}`)
    for (const [d, w] of Object.entries(rep.suggestedWeights)) {
      assert.ok(w >= 0.10 - 1e-9, `${d} 不得低于下限 0.10，实际 ${w}`)
    }
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('阈值建议对齐预算；样本不足时明确说明而不是硬给一个数', () => {
  const { dir, dbPath } = makeDb(sampleRows())
  try {
    const rep = runJson(dbPath, ['--budget', '30'])
    // 30 天 × 30/日 × 0.8 = 720 容量 > 30 条样本 → 样本不足
    assert.equal(rep.thresholds.suggestedTop, null)
    assert.match(rep.thresholds.note, /样本量不足/)

    // 预算调小到 1/日：容量 = 24 → 样本 30 > 24 → 应给出建议阈值
    const rep2 = runJson(dbPath, ['--budget', '1'])
    assert.equal(typeof rep2.thresholds.suggestedTop, 'number')
    assert.match(rep2.thresholds.note, /预算需要阈值/)
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('不变量 I-5：Silent 占比被计算且给出结论', () => {
  const { dir, dbPath } = makeDb(sampleRows())
  try {
    const rep = runJson(dbPath)
    // ignore 20 + short_term 4 = 24/30 = 0.8 → 低于 0.95 → 必须报"不达标"
    assert.ok(Math.abs(rep.invariantI5.silentShare - 0.8) < 1e-6, `实际 ${rep.invariantI5.silentShare}`)
    assert.equal(rep.invariantI5.ok, false, '0.8 < 0.95 必须判为不达标')
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('空库：非零退出码 + 可操作的提示（不是静默成功）', () => {
  const { dir, dbPath } = makeDb([])
  try {
    assert.throws(
      () => execFileSync('node', [SCRIPT, '--db', dbPath], { encoding: 'utf8', stdio: 'pipe' }),
      (err) => {
        assert.equal(err.status, 1)
        assert.match(String(err.stderr), /没有可用的统计样本/)
        assert.match(String(err.stderr), /默认关闭/, '提示要说明为什么没数据（功能默认关）')
        return true
      },
    )
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('不存在的库：退出码 1 且提示可用 --jsonl 替代', () => {
  assert.throws(
    () => execFileSync('node', [SCRIPT, '--db', join(tmpdir(), 'no-such-db-xyz.db')], { encoding: 'utf8', stdio: 'pipe' }),
    (err) => {
      assert.equal(err.status, 1)
      assert.match(String(err.stderr), /--jsonl/)
      return true
    },
  )
})

test('非法参数被拒（退出码 2）', () => {
  for (const bad of [['--budget', '-1'], ['--days', '0'], ['--nope']]) {
    assert.throws(
      () => execFileSync('node', [SCRIPT, ...bad], { encoding: 'utf8', stdio: 'pipe' }),
      (err) => err.status === 2,
      `${bad.join(' ')} 应以退出码 2 拒绝`,
    )
  }
})

test('JSONL 路径：能从 .care.jsonl 导出读入（含坏行容忍）', () => {
  const dir = mkdtempSync(join(tmpdir(), 'yeli-calib-jsonl-'))
  const p = join(dir, 'export.care.jsonl')
  const lines = []
  lines.push(JSON.stringify({ table: 'deferred_care', id: 'd1' })) // 非统计行应被跳过
  lines.push('{ 坏行 —— 应被容忍')
  for (let i = 0; i < 5; i++) {
    lines.push(JSON.stringify({
      table: 'perception_stats', ts: 1_700_000_000 + i, kind: 'rule_hit', rule: 'focus_streak',
      category: 'programming', route: 'ignore',
      scores: { care: 0.2, importance: 0.2, novelty: 0.5, duration: 0.3, relevance: 0.2, user_state: 0.5, satiety: 0 },
    }))
  }
  writeFileSync(p, lines.join('\n'))
  try {
    const out = execFileSync('node', [SCRIPT, '--jsonl', p, '--json'], { encoding: 'utf8' })
    const rep = JSON.parse(out)
    assert.equal(rep.window.rows, 5, '只应统计 perception_stats 行；坏行被跳过')
    assert.equal(rep.routeCounts.ignore, 5)
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})
