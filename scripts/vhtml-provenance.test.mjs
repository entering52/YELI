// v-html / 直接 DOM 写入的门禁（草稿，装在 scripts/ 之前先在仓库外调绿）。
// 目标四条要求里「安全优先 · XSS」到今天**没有任何会红的检查**：消毒器一直存在
// （`src/core/markdownRenderer.ts` = marked + DOMPurify + highlight.js，未就绪时 escapeHtml 兜底），
// 缺的不是"有没有消毒"，而是**"这一处 v-html 接的是谁"** —— 65 处绑定里 60 处是仓库内 SVG 常量，
// 真正接远端内容的只有 MessageBubble 的两处。任何新增的 `v-html="某远端字符串"` 今天全绿。
//
// 三条判据：
//   V1 采集器自检（不读仓库）：形状的正例/反例各一组 —— 注释里的 v-html 不许进账、单引号写法要认、
//      `v-html` 出现在字符串字面量里要认（那是同一把危险）、`:srcdoc` 也要采。
//   V2 出处登记表：每处表达式的**出处**必须能一句话说清（UI_ 常量/三元 ⇒ 规则放行；其余必须登记），
//      新增未登记即红、条目变僵尸也红（登记表按**表达式**登记，不按行号 —— 同一个表达式有多处，
//      按行号登记会让一次移动行就制造僵尸）。
//   V3 直接写 DOM 的六个入口零位线（innerHTML / outerHTML / insertAdjacentHTML / document.write /
//      eval / new Function）—— 实测今天全 0；它们一旦回来，V2 的"只有消毒过的两条接远端内容"就不成立。
//   V4 消毒链条本身有牙：renderMd 必须仍在 DOMPurify.sanitize 上、highlightCode 必须仍有 escapeHtml
//      兜底；并把"hljs 会转义输入"这条**信任假设跑成实测**（直接 require 同一份 highlight.js）。
import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync, readdirSync, statSync } from 'node:fs'
import { join, extname } from 'node:path'
import { createRequire } from 'node:module'

const ROOT = process.env.VHTML_ROOT || process.cwd()
const SRC = join(ROOT, 'src')

function walk(dir, out = []) {
  for (const e of readdirSync(dir)) {
    const p = join(dir, e)
    if (statSync(p).isDirectory()) walk(p, out)
    else if (['.vue', '.ts'].includes(extname(p).toLowerCase())) out.push(p.slice(ROOT.length + 1).replace(/\\/g, '/'))
  }
  return out.sort()
}
const read = (rel) => readFileSync(join(ROOT, rel), 'utf8')

/** 抹掉 HTML 注释与 JS 块注释：注释里的 v-html 不是绑定（但 `v-html` 出现在字符串里**不**抹，那是要报的）。 */
function stripComments(src) {
  return src.replace(/<!--[\s\S]*?-->/g, (m) => ' '.repeat(m.length))
    .replace(/[ \t]*\/\/[^\n]*/g, '')
}

const RE_VHTML = /v-html\s*=\s*(?:"([^"]*)"|'([^']*)')/g
const RE_SRCDOC = /:srcdoc\s*=\s*(?:"([^"]*)"|'([^']*)')/g
/** 只放行"看得出是仓库内常量"的表达式：`UI_FOO`、三元两端都是 UI_ 常量、**以及不含 `<` 的
 *  字符串字面量**（`v-html="'⚙️'"` 这种：字面量在编译期就定死了，不可能来自远端 —— 但带 `<`
 *  的字面量不放行，那等于允许有人把一段 HTML 硬编码进模板，而那正是要拿出来登记的形状）。 */
const CONST_SHAPE = /^(?:UI_[A-Z][A-Z0-9_]*|[A-Za-z_$][\w.]*\s*\?\s*UI_[A-Z][A-Z0-9_]*\s*:\s*UI_[A-Z][A-Z0-9_]*|copiedId\s*===\s*`[^`]*`\s*\?\s*UI_[A-Z][A-Z0-9_]*\s*:\s*UI_[A-Z][A-Z0-9_]*|[\w.]+\s*\?\s*UI_[A-Z][A-Z0-9_]*\s*:\s*UI_[A-Z][A-Z0-9_]*|'[^<']*'|"[^<"]*")$/
/** 表达式 → 出处与"为什么可信"。新增一行必须连带写清它接的是谁。 */
const PROVENANCE = {
  'part.html': 'MessageBubble 的 Markdown 段：renderMd() = marked + **DOMPurify**（未就绪时 escapeHtml 兜底）',
  'part.content': 'MessageBubble 的代码块：highlightCode() = hljs 的 .value（未就绪/超限/抛错退回 escapeHtml）。⚠️ 它**不过 DOMPurify**，靠的是"hljs 会转义输入"——V4 把这条假设跑成实测',
  'tab.icon': 'SettingsView 的页签表：字面数组里的 UI_* 常量（同文件 75-81 行）⇒ 静态',
  "agentMeta(d.adapterName).icon === 'terminal' ? UI_TERMINAL : UI_BOT": 'AgentDelegationList 委托卡片的 Agent 图标（从 AgentSpaceView 拆出，表达式原样没动）：三元两端都是 agent-space/icons.ts 的 UI_* SVG 常量，远端的 adapterName 只经 agentMeta() 查表决定**选哪一个**，不进 HTML',
  'statusIcon': 'TaskTreeNode：STATUS_ICONS[task.status] ?? 字面 SVG，而 STATUS_ICONS 是对象字面量 ⇒ 远端只控制**键**',
}
const SINKS = ['innerHTML', 'outerHTML', 'insertAdjacentHTML', 'document.write', 'eval(', 'new Function(']
const prod = (s) => s.replace(/\n\s*\/\/\s*eslint-disable[^\n]*/g, '')

test('V1 采集器自检：注释里的不算、单引号要认、:srcdoc 同族要采', () => {
  const a = stripComments('<div><!-- v-html="x" --><p v-html="UI_X"></p><b v-html=\'UI_Y\'></b><i :srcdoc="d"></i>')
  const got = [...a.matchAll(RE_VHTML)].map(m => m[1] ?? m[2])
  assert.deepEqual(got, ['UI_X', 'UI_Y'], '注释里的那条不许进账，单引号写法必须认')
  assert.deepEqual([...a.matchAll(RE_SRCDOC)].map(m => m[1] ?? m[2]), ['d'], 'iframe srcdoc 与 v-html 同族（绕过 CSP 的脚本面）')
  assert.equal(CONST_SHAPE.test('UI_X'), true)
  assert.equal(CONST_SHAPE.test('toast.ok ? UI_CHECK : UI_X'), true)
  assert.equal(CONST_SHAPE.test('msg.text'), false, '远端字段直接绑 ⇒ 不许被规则放行')
  assert.equal(CONST_SHAPE.test('a ? UI_CHECK : b'), false, '三元里只要有一端不是常量就不算常量')
  // 新加的"字符串字面量放行"规则必须两头各证一次：不含 `<` 的字面量放行、含 `<` 的**不放行**
  // （否则这条规则就是给"把一段 HTML 硬编码进模板"开的门，而那正是要拿出来登记的东西）。
  assert.equal(CONST_SHAPE.test("'⚙️'"), true, '实测站点：ConsoleView.vue:155 绑的就是这个字面量')
  assert.equal(CONST_SHAPE.test("'<img src=x onerror=alert(1)>'"), false, '带标签的字面量必须走登记表')
  assert.equal(CONST_SHAPE.test('"<b>粗</b>"'), false, '同上：双引号写法也一样拦')
})

test('V2 每个 v-html 的出处要么看得出是仓库内常量，要么在登记表里写明它接的是谁', () => {
  const files = walk(SRC).filter(f => f.endsWith('.vue'))
  assert.ok(files.length >= 40, `.vue 只采到 ${files.length} 个 ⇒ 采集路径坏了（分隔符/目录改动都会这样），别把"0 处"当安全`)
  const sites = []
  for (const f of files) {
    const src = stripComments(read(f))
    for (const m of src.matchAll(RE_VHTML)) sites.push({ f, line: src.slice(0, m.index).split('\n').length, expr: (m[1] ?? m[2]).trim() })
    for (const m of src.matchAll(RE_SRCDOC)) sites.push({ f, line: src.slice(0, m.index).split('\n').length, expr: (m[1] ?? m[2]).trim() + '  [:srcdoc]' })
  }
  assert.ok(sites.length >= 60, `v-html 站点只采到 ${sites.length}（本批实测 65）⇒ 采集退化`)
  const exprs = [...new Set(sites.map(s => s.expr))].sort()
  const unexplained = exprs.filter(e => !CONST_SHAPE.test(e) && !PROVENANCE[e])
  const zombie = Object.keys(PROVENANCE).filter(e => !exprs.includes(e))
  if (process.env.VHTML_DUMP) console.error(`v-html 站点=${sites.length} 不同表达式=${exprs.length} 登记表=${Object.keys(PROVENANCE).length}\n未登记=${JSON.stringify(unexplained)} 僵尸=${JSON.stringify(zombie)}`)
  assert.deepEqual(unexplained, [], '新增 v-html 绑定必须写明出处（接的是谁、消毒在哪一层）⇒ "远端字符串直接进 innerHTML" 就是这么来的')
  assert.deepEqual(zombie, [], '登记表里有已经不存在的绑定 ⇒ 该删，别让表烂成随便加的口子')
})

test('V3 直接写 DOM 的六个入口保持 0：innerHTML / outerHTML / insertAdjacentHTML / document.write / eval / new Function', () => {
  const hits = []
  for (const f of walk(SRC)) {
    const src = prod(stripComments(read(f)))
    for (const s of SINKS) {
      let i = -1
      while ((i = src.indexOf(s, i + 1)) >= 0) {
        // `x.innerHTML = ''` 这种清空写法也照样报：判据只有一条零位线，不区分"清空"与"写远端内容"，
        // 因为区分它就得再写一台解析器，而那台解析器自己会成为新的 fail-open 面。
        hits.push(`${f}:${src.slice(0, i).split('\n').length} ${s}`)
      }
    }
  }
  assert.deepEqual(hits, [], '出现了绕过 v-html 登记表、直接写 DOM 的入口 ⇒ 要么改走消毒路径，要么在这一批把它讲清楚')
})

test('V4 消毒链条自己也有牙：DOMPurify / escapeHtml 兜底在位，且 hljs 确实转义输入', () => {
  const r = prod(stripComments(read('src/core/markdownRenderer.ts')))
  // 形状按实测写：DOMPurify 是**懒加载**存进 `_DOMPurify`，用局部别名 `purify` 调 sanitize ⇒
  // 断言不能写死成 `DOMPurify.sanitize(`（第一版就是这么红的）。
  assert.match(r, /import\(['"]dompurify['"]\)/, 'DOMPurify 不再是懒加载依赖 ⇒ 这一面要重看')
  assert.match(r, /\bpurify\.sanitize\(/, 'renderMd 不再走 sanitize ⇒ v-html="part.html" 那条登记立刻过期')
  assert.ok((r.match(/return escapeHtml\(/g) || []).length >= 2,
    'highlightCode / renderMd 的"依赖未就绪就转义兜底"少了 ⇒ 某条路径会把原文直接交给浏览器')
  // 把"hljs 会转义"这条**信任假设**跑成实测（同一份依赖，不 import 仓库源码 ⇒ 不拖构建链）。
  const require = createRequire(join(ROOT, 'package.json'))
  const hljs = require('highlight.js/lib/core')
  hljs.registerLanguage('javascript', require('highlight.js/lib/languages/javascript'))
  const payload = '<img src=x onerror=alert(1)>'
  for (const [name, out] of [
    ['highlight', hljs.highlight(payload, { language: 'javascript' }).value],
    ['highlightAuto', hljs.highlightAuto(payload).value],
  ]) {
    assert.ok(!/<[a-z]/i.test(out.replace(/<span class="hljs-[^"]*">|<\/span>/g, '')),
      `hljs ${name} 的输出里除了它自己的 <span class="hljs-*">，还有裸标签 ⇒ "part.content 可信"这条登记作废：${out.slice(0, 60)}`)
    assert.ok(/&lt;img/.test(out), `hljs ${name} 没有转义 < ⇒ 升版改了行为，这条登记要连带改：${out.slice(0, 60)}`)
  }
})
