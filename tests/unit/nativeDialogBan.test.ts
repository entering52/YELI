// 原生弹窗零容忍门禁 —— 第二百五十批装。
//
// 为什么是「禁止」而不是「只减不增」：本批把 src/ 里 23 处原生 `alert(` / `confirm(` 全迁到
// `useConfirm`，迁完之后那张表就是**空的** ⇒ 新增一处直接红，没有「把表抬一格」这条路可走。
// 如果做成棘轮，零档位的棘轮等于没有棘轮。
//
// 为什么要装它（真机量出来的，不是读代码读出来的）：本应用 **`confirm()` 静默返回 true 且完全没有 UI**。
// 同一个窗口、同一次交互里点模型卡片的删除按钮，5 秒 / 20 次 `list_windows` 轮询一个新窗口都没有，
// 模型已经删掉了；而 `alert()` 会弹 WebView2 默认的原生 TaskDialog（实测阻塞到点「确定」）。
// 机制对得上：`wry-0.54.4` 的 Windows 后端不实现脚本对话框，`tauri-runtime-wry` / `tauri` 里
// `ScriptDialog` 0 命中 ⇒ 走 WebView2 默认 UI，而默认 UI 只给单按钮那一形。
// ⇒ 那 8 处 `if (!confirm(...)) return` 不是「确认样式丑」，是**闸门根本不存在**，
//   而且它**读起来**像有二次确认 —— 比没有确认更坏，因为它骗过了审查的人（批 249 就是这么被骗过去的）。
//
// 为什么用 AST 而不是 grep：`confirm({…})` 是 `useConfirm` 自己的同名 API、`confirm('…')` 才是原生，
// 这个区别靠正则「看第一个参数长什么样」判，就得再养一个掩码器 —— 而掩码器在本仓已经栽过
// 三次（`errorSinkRatchet` 文件头记着：正则字面量里的引号抹平后半棵文件、块注释嵌套计数抹平整文件、
// `/*` 起点差一字符）。⇒ 直接让 typescript 解析出 CallExpression，形状不靠猜，注释和字符串天然不在树上。
// 代价也写清楚：只认 `.ts/.tsx` 全文与 `.vue` 的 `<script>` 块，**模板里的 `@click="alert(1)"` 看不见**
// （实测 src/ 里模板事件属性没有原生弹窗，但这条是判据的边界，见文件末尾在册盲区）。
import { readFileSync, readdirSync } from 'node:fs'
import { join, extname } from 'node:path'
import ts from 'typescript'
import { describe, it, expect } from 'vitest'

const ROOT = process.cwd()
const SCAN = ['src']
// useConfirm 的渲染端与 API 本体当然要出现这些名字；测试夹具不算产品码
const EXCLUDE = /[/\\]composables[/\\]useConfirm\.ts$|[/\\]components[/\\]AppConfirmDialog\.vue$|[/\\]__tests__[/\\]|\.test\.ts$/
const NATIVE_NAMES = new Set(['alert', 'confirm', 'prompt'])

/** 目标状态：**空表**。这里不许填任何文件 —— 填了就等于把这条门禁关掉。 */
const BANNED: Record<string, number> = {}

/** 判据的覆盖面下限。数的是"真的解析成功的文件数"，不是"走到的文件数" ⇒ 把 SCAN 改窄、
 *  或让某个文件解析失败，都会当场掉下这个数。
 *  实测 **215**（2026-10-22）：`src/` 下 `.ts/.vue/.tsx` 共 229 个，减掉 EXCLUDE 的 14 个
 *  （`__tests__/`、`*.test.ts`、`useConfirm.ts`、`AppConfirmDialog.vue`）。
 *  ⚠️ 别拿 `errorSinkRatchet` 的 343 当对照 —— 那个数走的是它自己的口径，两边不同名也不同面。 */
// 2026-12-07 阶段四 Commit 3：src/core/im/ 整目录（14 个非测试文件）下沉 Rust 后删除、新增 src/types/im.ts：215 → 203，等于实测，未低于实测。
// 2026-12-07 阶段四 Commit 4：孤儿 src/api/ws.ts 与 src/core/http.ts 删除：203 → 201，等于实测，未低于实测。
const FACE_FLOOR = 201

/** .vue 只取 `<script>` 块（可能有两个：普通 + setup）；偏移按整份原文算，好让行号对得上人眼。 */
function scriptChunks(rel: string, src: string): Array<{ text: string, base: number }> {
  if (extname(rel) !== '.vue') return [{ text: src, base: 0 }]
  const out: Array<{ text: string, base: number }> = []
  const re = /<script\b[^>]*>[\s\S]*?<\/script>/g
  let m
  while ((m = re.exec(src))) {
    const open = m.index + m[0].indexOf('>') + 1
    const close = m.index + m[0].length - '</script>'.length
    out.push({ text: '\n'.repeat(countLines(src.slice(0, open))) + src.slice(open, close), base: open })
  }
  return out
}
function countLines(s: string): number {
  let n = 0
  for (let i = 0; i < s.length; i++) if (s[i] === '\n') n++
  return n
}

/** 本文件里的裸 `confirm(` 是不是 `useConfirm` 的那个 API —— 按**本地绑定**判，不按"有没有 import"判。
 *  差别是真仓给的：`AiProviderSettings.vue` import 了 useConfirm 但只解构 `notify: notifyDialog`，
 *  它第 186 行那句裸 `confirm('确定要删除这个 AI 引擎配置吗？')` 是**原生**调用。
 *  上一版按 import 判 ⇒ 那一格被静默放过（写这条的时候我自己先中招）。 */
function confirmIsBoundToLocal(sf: ts.SourceFile): boolean {
  let bound = false
  const visit = (n: ts.Node) => {
    if (ts.isVariableDeclaration(n) && ts.isObjectBindingPattern(n.name) && n.initializer
      && ts.isCallExpression(n.initializer) && ts.isIdentifier(n.initializer.expression) && n.initializer.expression.text === 'useConfirm') {
      for (const p of n.name.elements) {
        // 无别名时 propertyName 是 undefined（`const { confirm } = …`），直接喂给 ts.isIdentifier 会抛
        const prop = (p.propertyName ?? p.name).getText(sf)
        const local = ts.isIdentifier(p.name) ? p.name.text : ''
        if (prop === 'confirm' && local === 'confirm') bound = true
      }
    }
    n.forEachChild(visit)
  }
  sf.forEachChild(visit)
  return bound
}

function calleeName(callee: ts.Expression): { name: string, viaWindow: boolean } | null {
  if (ts.isIdentifier(callee)) return { name: callee.text, viaWindow: false }
  if (ts.isPropertyAccessExpression(callee) && ts.isIdentifier(callee.expression) && callee.expression.text === 'window') {
    return { name: callee.name.text, viaWindow: true }
  }
  return null
}

/** 返回 null = 解析失败（判据要显式红，不许静默少扫一个文件） */
function collect(rel: string, src: string): { hits: Array<{ line: number, text: string }>, parsed: boolean } | null {
  const hits: Array<{ line: number, text: string }> = []
  let chunks = 0
  for (const c of scriptChunks(rel, src)) {
    const sf = ts.createSourceFile(rel, c.text, ts.ScriptTarget.Latest, true, ts.ScriptKind.TS)
    if ((sf as unknown as { parseDiagnostics?: unknown[] }).parseDiagnostics?.length) return null
    chunks++
    const confirmIsComposable = confirmIsBoundToLocal(sf)
    const visit = (n: ts.Node) => {
      if (ts.isCallExpression(n)) {
        const cal = calleeName(n.expression)
        if (cal && NATIVE_NAMES.has(cal.name)) {
          const isComposable = cal.name === 'confirm' && !cal.viaWindow && confirmIsComposable
          if (!isComposable) {
            const line = sf.getLineAndCharacterOfPosition(n.getStart(sf)).line
            hits.push({ line: line + 1, text: n.getText(sf).slice(0, 60) })   // chunk 前面垫过等量换行 ⇒ 行号已经是全文件的
          }
        }
      }
      n.forEachChild(visit)
    }
    sf.forEachChild(visit)
  }
  return chunks ? { hits, parsed: true } : null
}

function walk(dir: string, out: string[] = []): string[] {
  for (const e of readdirSync(join(ROOT, dir), { withFileTypes: true })) {
    const child = `${dir}/${e.name}`
    if (e.isDirectory()) walk(child, out)
    else if (['.ts', '.vue', '.tsx'].includes(extname(e.name)) && !EXCLUDE.test(child)) out.push(child)
  }
  return out
}

function scanAll() {
  const files = SCAN.flatMap((d) => walk(d))
  const perFile = new Map<string, Array<{ line: number, text: string }>>()
  const unparsed: string[] = []
  let parsed = 0
  for (const rel of files) {
    const r = collect(rel, readFileSync(join(ROOT, rel), 'utf8'))
    if (!r) { unparsed.push(rel); continue }
    parsed++
    if (r.hits.length) perFile.set(rel, r.hits)
  }
  return { perFile, unparsed, parsed }
}

const NOW = scanAll()

describe('原生弹窗零容忍（confirm 在本应用静默为真 ⇒ 破坏性操作必须走 useConfirm）', () => {
  it('① 采集器自检：认得出原生与 useConfirm 同名 API，注释/字符串里的不算', () => {
    const cases: Array<[string, number, string]> = [
      [`alert('x')`, 1, '裸 alert 一定是原生（useConfirm 那边叫 notify）'],
      [`window.alert('x')`, 1, 'window.alert 也算'],
      [`window.confirm('x')`, 1, 'window.confirm 一定是原生'],
      [`confirm('x')`, 1, '本地没有 confirm 绑定 ⇒ 裸 confirm 就是原生'],
      [`import { useConfirm } from '@/composables/useConfirm'\nconst { confirm } = useConfirm()\nawait confirm({ title: '删除', message: 'x' })`, 0, '解构出来的 confirm 不算'],
      [`import { useConfirm } from '@/composables/useConfirm'\nconst { confirm } = useConfirm()\nawait confirm(opts)`, 0, '变量形参也不算 —— 按本地绑定判，不按形状猜'],
      [`import { useConfirm } from '@/composables/useConfirm'\nconst { notify: notifyDialog } = useConfirm()\nconfirm('确定要删除这个 AI 引擎配置吗？')`, 1, '只解构 notify 的文件里裸 confirm **是原生**（真仓 AiProviderSettings.vue:186 那一形；上一版按 import 判 ⇒ 这一格静默放过）'],
      [`import { useConfirm } from '@/composables/useConfirm'\nconst { confirm } = useConfirm()\nwindow.confirm('x')`, 1, '有本地绑定也挡不住 window.confirm'],
      ['confirm(`删掉「${a}」？`)', 1, '模板串实参同样是原生（按 callee 判，不看第一个参数长什么样）'],
      [`prompt('输入')`, 1, 'prompt 也算 —— 原生形在本应用同样不可用'],
      [`// 以前这里写的是 alert('x')\nconst y = 1`, 0, '注释里的不算（AST 里没有这个调用）'],
      [`const s = "点确定会调用 alert('x')"\nconst y = 1`, 0, '字符串里的不算'],
      [`const re = /[<>:"/\\\\|?*]/g\nconst y = 1`, 0, '正则字面量里的引号不该牵动判定（掩码器栽过的那一格）'],
      [`notify({ message: 'x' })`, 0, 'notify 是正确写法'],
    ] as Array<[string, number, string]>
    const bad: string[] = []
    for (const [src, want, why] of cases) {
      const got = collect('fixture.ts', src)
      if (!got) { bad.push(`${why} ⇒ 夹具解析失败`); continue }
      if (got.hits.length !== want) bad.push(`${why}：期望 ${want}，实得 ${got.hits.length} ⇒ ${JSON.stringify(got.hits)}`)
    }
    expect(bad, bad.join('\n')).toEqual([])
  })

  it('② src/ 里不许有原生弹窗：表必须是空的', () => {
    const measured = new Map(NOW.perFile)
    const offenders: string[] = []
    for (const [rel, hits] of measured) {
      if (!(rel in BANNED)) offenders.push(`新增未登记站点 ${rel}（${hits.length} 处）`)
      for (const h of hits) offenders.push(`${rel}:${h.line}  ${h.text}`)
    }
    for (const rel of Object.keys(BANNED)) if (!measured.has(rel)) offenders.push(`BANNED 里还留着 ${rel}，但它已经不在读数里 ⇒ 把那一格删掉`)
    const table = [...measured.entries()].map(([f, h]) => `  '${f}': ${h.length},`).join('\n')
    expect(offenders, `发现 ${measured.size} 个文件仍有原生弹窗（本批目标为 0，表**不许**跟着现状填）：\n${table}\n\n${offenders.join('\n')}`).toEqual([])
  })

  it('③ 覆盖面不许缩：每个文件都必须真的解析成功', () => {
    expect(NOW.unparsed, `这些文件解析失败 ⇒ 它们对判据隐形，必须修而不是跳过：\n${NOW.unparsed.join('\n')}`).toEqual([])
    expect(NOW.parsed).toBeGreaterThanOrEqual(FACE_FLOOR)
    expect(NOW.parsed).toBeLessThanOrEqual(600)   // 上限挡"把 node_modules 卷进来"这类口径失控
  })
})

// ── 在册盲区（明说，别当已覆盖）────────────────────────────────────────────
// 1. `.vue` **模板**里的原生弹窗看不见：`@click="alert('x')"` 是模板表达式，不在 `<script>` 块里。
//    实测 src/ 的模板事件属性里没有 alert/confirm/prompt 站点（批 250 迁移时逐文件看过），
//    但这一格没有判据钉住 —— 要钉得先把模板也过一遍 @vue/compiler-sfc 的 AST。
// 2. 别名写法看不见：`const a = window.alert; a('x')`、`globalThis.confirm('x')`。
//    这类绕行在本仓没有先例，且 ① 的夹具表刻意不含它们 —— 加了也不代表判据变强，只是把盲区换个位置。
// 3. `src-tauri/` 的 Rust 侧与 `scripts/` 不在 SCAN 里：本门禁管的是**前端产品码**。
