// scripts/instructions-size.test.mjs
// 用户口径里两条一直没被任何检查覆盖的要求，在这里落地：
//   ① 「CLAUDE.md 保持在 200 行以内，避免加载不相关的文件」—— 上下文窗口是会衰减指令遵从的实体；
//   ② 「除了通用规则，还应有语言特定的规则目录来扩展通用规则」—— 本仓实料是 TS/Vue 与 Rust，
//      故 docs/rules/ 按域分文件；**不给仓库里不存在的语言（Python/Go）发明文件**。
// 本锚含 `.skip(` ⇒ 已登记进 gate-inventory 的 SKIP_GUARDED，守卫是下面第 2 条测试（其体内有真红断言，
// 不是静默跳过）。⚠️ G3 那条"守卫里必须有真红断言"的配对判据是拿**未剥注释的原文**去找那个断言的名的
// ⇒ 本文件任何注释里都不许写出那个名字，写了就等于锚自己给自己的守卫发通过券（评审批次 70 m2 实测：
//    把三处真红断言全换成恒等断言，G3 仍绿 —— 它命中的是我上一版头注里那句自述）。
import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync, readdirSync, existsSync } from 'node:fs'
import { join } from 'node:path'

const ROOT = process.env.INSTR_ROOT ?? process.cwd()
const RULES_DIR = 'docs/rules'
const read = (p) => readFileSync(join(ROOT, p), 'utf8').replace(/\r\n/g, '\n')
const lineCount = (p) => {
  const a = read(p).split('\n')
  if (a.at(-1) === '') a.pop()
  return a.length
}
const rulesFiles = () =>
  existsSync(join(ROOT, RULES_DIR)) ? readdirSync(join(ROOT, RULES_DIR)).filter((f) => f.endsWith('.md')).sort() : []

test('CLAUDE.md 不得超过 200 行（长文搬去 docs/rules/ 或 docs/history/，这里只留必读规则 + 索引）', () => {
  const n = lineCount('CLAUDE.md')
  assert.ok(n <= 200, `CLAUDE.md 当前 ${n} 行，超过 200 行口径`)
})

// ↓ 这条同时是下面两条 skip 的红守卫：条件不满足时必须真红，不能只"跳过"
test('规则目录必须存在、按域分份且每份尺寸在口径内（不校验"语言特定"这四个字）', () => {
  if (!existsSync(join(ROOT, RULES_DIR))) assert.fail(`${RULES_DIR}/ 不存在 ⇒ 「还应有语言特定规则目录」没有落点`)
  const files = rulesFiles()
  if (files.length < 2) assert.fail(`${RULES_DIR}/ 只有 ${files.length} 份 ⇒ 未按域/语言分目录`)
  for (const f of files) {
    const n = lineCount(`${RULES_DIR}/${f}`)
    if (n < 40 || n > 800) assert.fail(`${RULES_DIR}/${f} = ${n} 行，不在 40–800 口径内（<40 多半是空壳占位）`)
  }
})

test('CLAUDE.md 的规则索引与实际规则文件双向不悬空', (t) => {
  if (!existsSync(join(ROOT, RULES_DIR))) {
    t.skip(`${RULES_DIR}/ 还不存在 ⇒ 无从判定（不是"通过"；由「语言特定规则目录必须存在且有内容」负责红）`)
    return
  }
  const idx = read('CLAUDE.md')
  const 未列 = rulesFiles().filter((f) => !idx.includes(`${RULES_DIR}/${f}`))
  assert.deepEqual(未列, [], `规则文件存在但没进索引：${未列.join(', ')}`)
  const 引用规则 = [...idx.matchAll(/docs\/rules\/([\w.\-]+\.md)/g)].map((m) => m[1]).filter((v, i, a) => a.indexOf(v) === i)
  const 悬空规则 = 引用规则.filter((f) => !existsSync(join(ROOT, `${RULES_DIR}/${f}`)))
  const 引用其他 = [...idx.matchAll(/docs\/(?:architecture|history)\/[^\s$)\x60\]}]+/g)].map((m) => m[0])
  const 悬空其他 = [...new Set(引用其他)].filter((p) => !existsSync(join(ROOT, p)))
  assert.deepEqual([...悬空规则, ...悬空其他], [], `索引指向不存在的路径：${[...悬空规则, ...悬空其他].join(', ')}`)
})

test('代码与门禁里禁止按行号引用 CLAUDE.md（重排一次就集体指错）', () => {
  const offenders = []
  const walk = (dir) => {
    const abs = join(ROOT, dir)
    if (!existsSync(abs)) return
    for (const e of readdirSync(abs, { withFileTypes: true })) {
      if (['node_modules', 'target', '.git', 'dist'].includes(e.name)) continue
      const rel = `${dir}/${e.name}`
      if (e.isDirectory()) walk(rel)
      else if (/\.(mjs|ts|tsx|vue|rs)$/.test(e.name)) {
        read(rel).split('\n').forEach((line, i) => {
          if (/CLAUDE\.md:[0-9]/.test(line)) offenders.push(`${rel}:${i + 1}`)
        })
      }
    }
  }
  walk('scripts')
  walk('src')
  walk('src-tauri/src')
  walk('src-tauri/crates') // 评审批次 70 NF1：漏了这根就等于把 yeli-core（59 个破线文件里的 48 个）整个放在门禁之外
  assert.deepEqual(offenders, [], `出现 CLAUDE.md:<行号> 引用：${offenders.join(' ')} ⇒ 改成按文件名 + 小节名引用`)
})
