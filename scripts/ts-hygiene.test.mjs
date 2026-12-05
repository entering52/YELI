// TS/Vue 侧"卫生"的零位线：`@ts-ignore` / `@ts-expect-error` / `as any` / 生产代码里的 `: any` 注解 /
// `innerHTML =` 赋值 / `document.write(` —— 这些都是一句"我知道这里有问题，先按下"的写法，
// 而它们一旦落地就只会往上加（零位线只有在真为 0 的时候才守得住）。
//
// 为什么要这张表（任务 #8）：今天这几项**全是 0，但没有任何自动化看着它们** ⇒ 任何人加一条 `@ts-ignore`
// 都不会被拦下，而 `vue-tsc --noEmit` 恰恰就是被 `@ts-ignore` 一行注释关掉的（= 门禁自己能被它挡掉的注释废掉）。
// ⚠️ `v-html` 今天有 65 处，**不在这里记账** —— 它由 `vhtml-provenance.test.mjs` 逐处看着来源，
//   同一条尺子只留一份实现（本仓 B-160-1 的规矩），这里再数一遍只会造出第二份真相。
//
// 采集口径三条（这条最要紧，别退回"git grep 一把梭"）：
//   ① `.vue` 必须先切出 `<script>` 段 —— 模板里的 `:class="{ 'is-running': anyRunning }"` 与 CSS 里的
//      `overflow-wrap: anywhere` 都不是 TS 类型注解，整文件子串搜会当场造出假阳
//      （实测 `git grep -F ": any"` 的 8 个命中里 6 个是这种 + 注释）。
//   ② **两个扫面分开**：抑制指令（`@ts-ignore`/`@ts-expect-error`）**只能扫原文** —— 它们本来就是注释，
//      剥完注释再找等于自欺（这条是我自己写第一版时被 H0 的正例当场抓住的）；
//      而类型逃逸与 DOM sink 要扫**剥完注释的文本** —— 否则 `src/core/errors.ts:3` 那句"避免各处 catch (e: any)"
//      会被判成"这么干了"（§7.14"注释喂绿/喂红"那一族，只是这次方向反过来）。
//      剥注释复用 `lib-mask.mjs` 的规范实现，**不要在这里再写一份**（它与 `lib-sql-scan.mjs`、
//      `config-contract.mjs` 那两份不是同一个等价类，混用会让几条锚对同一段代码给出不同答案）。
//   ③ 词边界必须 `\b` —— `anyRunning` / `anything` 不算；指令还要求 `//` 或 `/*` 之后**只隔空白**就是它，
//      免得散文里"别用 @ts-ignore"这种话被当成一次按下。
//
// 两条判据：
//   H0 采集器自检（合成输入，不读仓库）：每个 needle 各一枚正例；反例钉"散文里的指令不算 / 标识符前缀不算 /
//      .vue 的 template 与 style 段不算"；并且**取段器自己**要有一格"该取到的 <script> 没取到 ⇒ 当场红"
//      （否则整张面是空的，"0 处"就是假的）。
//   H1 零位线 + 豁免账对账：未登记即红；EXEMPT 每条按 (文件, needle) 对上**实际条数**（多了红、少了僵尸红），
//      不按行号记。
import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { join, extname } from 'node:path'
import { execFileSync } from 'node:child_process'
import { stripComments } from './lib-mask.mjs'

const ROOT = process.env.TS_HYGIENE_ROOT || process.cwd()
const THIRD = ['node_modules', 'dist', 'src-tauri']
/** `面`：directive = 扫原文（它们活在注释里）；code = 扫剥完注释的文本。 */
const NEEDLES = [
  ['ts-ignore', /(?:^|\/\/|\/\*)[ \t]*@ts-ignore\b/, 'directive'],
  ['ts-expect-error', /(?:^|\/\/|\/\*)[ \t]*@ts-expect-error\b/, 'directive'],
  ['as-any', /\bas\s+any\b/, 'code'],
  ['annot-any', /:\s*any\b/, 'code'],
  // 泛参位上的 any（`Promise<any>` / `Record<string, any>` / `ref<any>`）与注解位是同一条逃逸，
  // 只是形状不同 ⇒ 单开一项，红的时候能直接说出是哪一种形状。实测今天**0 处** ⇒ 加上不欠登记。
  ['generic-any', /<[^<>]*\bany\b[^<>]*>/, 'code'],
  ['innerhtml-assign', /\.innerHTML\s*=[^=]/, 'code'],
  ['document-write', /\bdocument\.write\s*\(/, 'code'],
]
/** 豁免账：今天实测**空**（生产代码这几项都是 0）。加条目必须写清"为什么这一处可以留"，
 *  且 `n` 要等于当次实得条数 ⇒ 表与现实双向对账。测试文件也在面内（它们同样会被写成"永久按下"）。 */
const EXEMPT = []

/** `.vue` 只取 `<script>` 段；`.ts` 整份都是。 */
function scriptBlocks (file, raw) {
  if (extname(file).toLowerCase() !== '.vue') return [raw]
  const out = []
  const re = /<script\b[^>]*>([\s\S]*?)<\/script>/gi
  let m
  while ((m = re.exec(raw))) out.push(m[1])
  return out
}
/** 该文件里每个 needle 命中几行（逐段、按各自的面扫）。 */
function tally (file, raw) {
  const counts = new Map()
  for (const b of scriptBlocks(file, raw)) {
    const code = stripComments(b).split(/\r?\n/)
    const text = b.split(/\r?\n/)
    for (const [name, re, face] of NEEDLES) {
      const lines = face === 'directive' ? text : code
      let n = 0
      for (const line of lines) if (re.test(line)) n++
      if (n) counts.set(name, (counts.get(name) ?? 0) + n)
    }
  }
  return counts
}
function tsCorpus () {
  return execFileSync('git', ['ls-files', '-z', 'src/**/*.ts', 'src/**/*.vue'], { cwd: ROOT, encoding: 'utf8' })
    .split('\0').filter(Boolean).filter((f) => !THIRD.some((d) => f.startsWith(d)))
}

test('H0 采集器自检：两个面各抓各的，散文/标识符前缀/模板与 CSS 段都不许算', () => {
  const bad = []
  const POS = [
    ['const x = 1\n// @ts-ignore', 'ts-ignore'],
    ['/* @ts-expect-error 类型确实推不出来 */\nconst y = 1', 'ts-expect-error'],
    ['const z = (q as any).p', 'as-any'],
    ['function f (a: string, b: any) {}', 'annot-any'],
    ['const p: Promise<any> = go()', 'generic-any'],
    ['const r = {} as Record<string, any>', 'generic-any'],
    ['el.innerHTML = unsafe', 'innerhtml-assign'],
    ['document.write(html)', 'document-write'],
  ]
  for (const [src, want] of POS) {
    const got = tally('a.ts', src)
    if (!got.get(want)) bad.push(`正例没抓到 ${want}：${JSON.stringify(src)}（实得 [${[...got.keys()].join(',')}]）`)
  }
  const NEG = [
    ['// 这里别学它写 @ts-ignore，改成窄化类型', 'ts-ignore'], // 散文里提到 ⇒ 不是一次按下
    ['/* 以前这里是 el.innerHTML = x; 现在走 textContent */', 'innerhtml-assign'], // 注释里的旧写法 ⇒ 不算
    ['const anyRunning = ref(false)', 'annot-any'],
    ['const anything = 1', 'as-any'],
    ['type T = { anything: string; anyOther: number }', 'annot-any'],
  ]
  for (const [src, name] of NEG) {
    const got = tally('a.ts', src)
    if (got.get(name)) bad.push(`反例被误判 ${name}（${got.get(name)} 次）：${JSON.stringify(src)}`)
  }
  const sfc = ['<template>', "  <div :class=\"{ 'is-running': anyRunning }\" />", '</template>',
    '<script setup lang="ts">', '  const a: string = ""', '</script>',
    '<style scoped>', '  .x { overflow-wrap: anywhere; flex: 0 0 auto; }', '</style>'].join('\n')
  const sfcHits = [...tally('C.vue', sfc).entries()].filter(([, n]) => n > 0)
  if (sfcHits.length) bad.push(`.vue 的 template/style 段被扫进来了 ${JSON.stringify(sfcHits)} ⇒ 取段坏了`)
  const withReal = ['<script>', 'const bad = x as any', '</script>', '<style>.a{overflow-wrap: anywhere}</style>'].join('\n')
  if (!tally('D.vue', withReal).get('as-any')) bad.push('该取到的 <script> 段没取到 ⇒ 整张面是空的，"0 处"是假的')
  assert.deepEqual(bad, [], '采集口径变了 ⇒ 零位线与豁免账的读数都不再可信（先把这里修对）')
})

test('H1 卫生项不许新增：未登记即红；取段器自己也要自证', () => {
  const files = tsCorpus()
  // 面下限（实测 221 个 tracked src/**/*.{ts,vue}）⇒ 采集塌了会把"0 处"伪装成干净
  assert.ok(files.length >= 200, `TS/Vue 语料只有 ${files.length} 个（实测 221）⇒ pathspec 或目录结构变了，别把空集合当安全`)
  const vue = files.filter((f) => f.endsWith('.vue'))
  assert.ok(vue.length >= 50, `.vue 只有 ${vue.length} 个 ⇒ 取段那一半根本没被量到`)
  const seen = new Map(), unregistered = [], extractorBlind = []
  for (const f of files) {
    let raw
    try { raw = readFileSync(join(ROOT, f), 'utf8') } catch { continue }
    // 取段自证：原文里有 `<script` 却一段都没取到 ⇒ 取段器坏了（宁红不哑）
    if (f.endsWith('.vue') && /<script\b/i.test(raw) && scriptBlocks(f, raw).length === 0) extractorBlind.push(f)
    for (const [name, n] of tally(f, raw)) {
      const key = `${f}|${name}`
      seen.set(key, (seen.get(key) || 0) + n)
      if (!EXEMPT.some((e) => `${e.file}|${e.needle}` === key)) unregistered.push(`${f} [${name}] ${n} 处`)
    }
  }
  const stale = EXEMPT.map((e) => {
    const got = seen.get(`${e.file}|${e.needle}`) || 0
    return got === e.n ? null : `${e.file} [${e.needle}] 登记 ${e.n}，实得 ${got}`
  }).filter(Boolean)
  if (process.env.TS_HYGIENE_DUMP) {
    console.error(`H1 语料=${files.length}（.vue=${vue.length}） 命中条目=${seen.size} 登记=${EXEMPT.length} 取段失明=${extractorBlind.length}`)
    console.error('分布: ' + JSON.stringify(Object.fromEntries([...seen.entries()].sort())) + '  未登记: ' + (unregistered.join(' ; ') || '（无）') + '  账不符: ' + (stale.join(' ; ') || '（无）'))
  }
  assert.deepEqual(extractorBlind, [], '有 .vue 含 <script> 却一段都没取到 ⇒ 取段器坏了，整张面会是空的')
  assert.deepEqual(unregistered, [], '出现未登记的"按下不查"写法 ⇒ 要么写对类型/去掉覆盖，要么在 EXEMPT 里写清为什么这一处可以留（这几项今天全是 0）')
  assert.deepEqual(stale, [], '豁免账与实际条数不符 ⇒ 多的要新登记，少的要删（僵尸条目会让这张表烂成随便加的口子）')
  assert.ok(EXEMPT.every((e) => e.why && !/没处理|忘了|待办/.test(e.why)), '每条豁免都必须回答"为什么这一处可以留"')
})
