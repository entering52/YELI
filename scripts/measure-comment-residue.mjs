// 「注释文本没被抹白」的复算脚本（评审批次 92 的 m4：自记账的数字必须能被别人重算）。
// 它**不是**门禁 —— 没有任何断言，只把当前读数按写死的口径打出来。口径变了就是另一个数，
// 所以口径连同判定条件都写在这里，账本引用命令而不是引用一个凭记忆的数。
//
// 用法（在仓库根）：node scripts/measure-comment-residue.mjs
// 读数一律打到 **stderr**：被 import 的那份采集器住在门禁文件里，连带会把它自己的判据跑一遍、
// TAP 打在 stdout 上 —— 两边混在一起就分不清哪个数是测量、哪个数是测试了。
// 口径 A：原文件里"行首是注释标记"的行 —— `//`、`///`、`//!`、`/*`、`*/`、或行首 `*`
//         **且** 经门禁的 stripComments 抹白之后，同一行仍有非空白字符 ⇒ 记为"没抹白"。
// 面 = 门禁自己扫的那三个前缀 × 三种扩展名（.rs / .ts / .vue），按 `git ls-files -z` 取
//     （中文路径在普通 `git ls-files` 里会被加引号 ⇒ 扩展名统计会错，这条在批 90 踩过）。
import { readFileSync } from 'node:fs'
import { join, extname } from 'node:path'
import { execFileSync } from 'node:child_process'
import { stripComments } from './lib-sql-scan.mjs'

const ROOT = process.env.RESIDUE_ROOT || process.cwd()
const files = execFileSync('git', ['ls-files', '-z', '--', 'src', 'src-tauri/src', 'src-tauri/crates'],
  { cwd: ROOT, encoding: 'utf8' }).split('\0').filter(Boolean)
const EXT = new Set(['.ts', '.vue', '.rs'])
const HEAD = /^\s*(\/\/[/!]?|\/\*|\*\/|\*)/
const acc = { '.rs': { files: 0, lines: 0 }, '.ts+.vue': { files: 0, lines: 0 } }
let scanned = 0
for (const f of files) {
  const e = extname(f).toLowerCase()
  if (!EXT.has(e)) continue
  scanned++
  const raw = readFileSync(join(ROOT, f), 'utf8')
  const masked = stripComments(raw, e === '.rs')
  const rl = raw.split('\n'), ml = masked.split('\n')
  let n = 0
  for (let i = 0; i < rl.length; i++) {
    if (!HEAD.test(rl[i])) continue
    if (ml[i] && /\S/.test(ml[i])) n++
  }
  if (!n) continue
  const k = e === '.rs' ? '.rs' : '.ts+.vue'
  acc[k].files++; acc[k].lines += n
}
const total = Object.values(acc).reduce((s, v) => s + v.lines, 0)
const filesHit = Object.values(acc).reduce((s, v) => s + v.files, 0)
console.error(`口径 A｜在扫文件 ${scanned}｜注释行没抹白 = ${total} 行 / ${filesHit} 个文件`)
for (const [k, v] of Object.entries(acc)) console.error(`  ${k.padEnd(10)} ${v.lines} 行 / ${v.files} 个文件`)
console.error('⇒ 账本引用这三个数；改判定条件就是改口径，必须连带说明为什么。')
