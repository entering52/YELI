// style-order-tie.test.mjs —— 「谁赢」判据（待拍板④：SettingsView 非 scoped 样式的前置）
//
// 判的问题：同一个 DOM 元素同时被「非 scoped 块里的规则 S」和「某组件自己 scoped 块的规则 T」命中，
//          且两条规则声明了同名属性时，决定权是否**与注入顺序无关**。
//   · ORDER ⇒ 特异性相等 ⇒ 谁后注入谁赢 ⇒ 赌博面。今天子面板是 static import（子 CSS 先、父侧非 scoped 后）
//            ⇒ 父赢；把任一面板改成懒加载（本仓确实在用异步视图）这批会整体静默翻转，界面上只是
//            悬停态/选中态变天，而现有任何门禁都不会响。
//   · GLOBAL_WINS ⇒ 子作者写的这条被父侧非 scoped 永久压住 ⇒ 也登记（搬家时会挪动它）。
//   · SCOPED_WINS ⇒ 符合预期，不登记。
//
// 两条承重前提（都实测过，别照记忆改）：
// ① @vue/compiler-sfc 3.5.31 的 scoped 变换把 [data-v-x] 追加在**最后一个复合段**（`:hover` 之前、
//    `::before` 之后），所以 scoped 规则的类级分量恰好 +1；祖先段不带属性 ⇒ 父 scoped 打不到子组件内部。
// ② 「同一元素能被两者命中」按**主段（subject）**比，不按整条选择器的类并集比 —— 用并集会把
//    `.switch .slider` × `.switch` 这种命中不同元素的对误算成碰撞（实测虚报 7 条）。
//
// 在册盲区（不判，别当成判过了）：
// · 带祖先限定的 S：用「T 的文件是否在设置窗内」近似可达性 = SettingsView 自身 / src/views/settings/**
//   / SettingsView 一层 import 闭包。近似偏保守（可能漏报），漏了不会假绿成"通过"。
// · 伪类的实际生效（hover/focus）与 `var()` 的最终颜色都不判：jsdom 不解析 var、不参与伪类。
//
// 与 `scripts/css-conflict-probe.mjs`（登记表 NON_ANCHOR 里的**浏览器侧**探针，不参与任何门禁）的分工 ——
// 落地时就是要说清这一条，免得被读成"第三把尺子"：
//   探针问「这个元素的这个属性，此刻是哪份文件在说了算」⇒ 要**真渲染的 DOM**（对每条规则跑
//     `el.matches`），所以进不了 CI；且它自己的头注写明桩的 `invoke` 回 null ⇒ 数据驱动的面板渲染不出，
//     "没报冲突"只等于"在当前可达的 DOM 里没有"。
//   本锚问一件**结构性质**：「两条规则的特异性相等 ⇒ 胜负由注入顺序决定」⇒ 不需要 DOM，因此能进 CI，
//     能在有人把某个面板改成懒加载的**那一天**当场红（探针要有人开着浏览器再点一遍才行）。
//   ⇒ 两半都要：CI 里钉"顺序赌博面没有新增"归本锚；"某一条具体属性在真屏幕上到底谁赢"归探针，
//     那 11 条**父子取值不同**的碰撞只有探针（或真浏览器）能判 ⇒ 本锚登记它们但不判胜负，不假装判过。
//   ⚠️ **特异度这件事有两份互相独立的实现，而且已经量出它们会分歧**：那边 `css-conflict-probe.mjs:50`
//     的 `specOf` 把选择器压成 `ids*10000 + 类级*100 + 元素级`（逗号分段取 max，`[data-v-x]`、`[属性]`、
//     `:伪类` 都记在"类级"），**但它不递归**：`:not(` / `:is(` / `:has(` 的函数名自己被当成一个伪类计进
//     类级 ⇒ 每个这样的函数**系统性多算 1 个类级分量**；`:where(x)` 也会被算成 1 类级（规范是 0）。
//     这边按规范递归取最特异的那支。本仓实测量级（`git ls-files '*.vue' '*.css' | xargs grep -o -F`）：
//     `:not(` **39** 处、`:is(` **4**、`:has(` **2**、`:where(` **0** ⇒ 分歧是**活着的**，不是假设。
//     ⇒ 用法上的结论：**两边不许互相否定**，但要知道各自强在哪 ——
//     探针强在"这条规则真的命中了这个元素"（`el.matches`，静态判不了）；
//     本锚强在"特异度的算法合规范"且**能让某个改动单独变红**（登记表双向对账），探针不能进 CI。
//     两边读数冲突时以 CSS 规范为准逐条读那条选择器；顺带说一句，探针那 45 处函数选择器的
//     `ownSpec/bySpec` 数字要按"偏高 1 个类级"来理解，别当成规范值。
import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync, readdirSync, statSync, existsSync } from 'node:fs'
import { join, relative, dirname } from 'node:path'
import { compileStyleAsync } from 'vue/compiler-sfc'

const ROOT = process.env.STYLE_TIE_ROOT ?? process.cwd()
const ALWAYS_ANCESTOR = new Set(['html', 'body', '#app']) // App.vue 的全局段，任何窗口都成立

function walk(dir, out = []) {
  if (!existsSync(dir)) return out
  for (const name of readdirSync(dir)) {
    const p = join(dir, name)
    if (statSync(p).isDirectory()) walk(p, out)
    else out.push(p)
  }
  return out
}

export function styleBlocks(text) {
  const blocks = []
  const re = /<style([^>]*)>([\s\S]*?)<\/style>/g
  let m
  while ((m = re.exec(text))) blocks.push({ scoped: /\bscoped\b/.test(m[1]), css: m[2] })
  return blocks
}

// 正确的块解析：按大括号深度切，@media/@supports/@layer/@container 递归进内部并标记 conditional
export function parseRules(css, conditional = false) {
  const out = []
  let i = 0
  const s = css.replace(/\/\*[\s\S]*?\*\//g, '')
  while (i < s.length) {
    const brace = s.indexOf('{', i)
    if (brace < 0) break
    const prelude = s.slice(i, brace).trim()
    let depth = 1, j = brace + 1
    while (j < s.length && depth > 0) {
      if (s[j] === '{') depth++
      else if (s[j] === '}') depth--
      j++
    }
    const inner = s.slice(brace + 1, j - 1)
    if (/^@(media|supports|layer|container)/i.test(prelude)) {
      out.push(...parseRules(inner, true))
    } else if (prelude && !prelude.startsWith('@')) {
      for (const sel of prelude.split(',')) {
        const t = sel.trim().replace(/\s+/g, ' ')
        if (t) out.push({ sel: t, body: inner.trim(), conditional })
      }
    }
    i = j
  }
  return out
}

// 顶层组合符切段（括号内的空格/组合符不切）
export function compounds(sel) {
  const out = []
  let cur = '', depth = 0
  for (const ch of sel) {
    if (ch === '(') { depth++; cur += ch; continue }
    if (ch === ')') { depth--; cur += ch; continue }
    if (depth === 0 && /[\s>+~]/.test(ch)) { if (cur.trim()) out.push(cur.trim()); cur = ''; continue }
    cur += ch
  }
  if (cur.trim()) out.push(cur.trim())
  return out
}
// 一个复合段里「要求存在的类」与 :not() 里「要求不存在的类」
export function segClasses(seg) {
  const neg = new Set()
  let s = seg.replace(/:not\(([^)]*)\)/gi, (_, arg) => {
    for (const m of arg.matchAll(/\.([A-Za-z_][\w-]*)/g)) neg.add(m[1])
    return ' '
  })
  const req = new Set([...s.matchAll(/\.([A-Za-z_][\w-]*)/g)].map((m) => m[1]))
  return { req, neg }
}

export function specificity(sel) {
  let a = 0, b = 0, c = 0
  c += (sel.match(/::[\w-]+/g) || []).length
  let s = sel.replace(/::[\w-]+/g, ' ')
  s = s.replace(/:where\(([^)]*)\)/gi, ' ')
  s = s.replace(/:(not|is|has)\(([^)]*)\)/gi, (_, fn, arg) => {
    const best = arg.split(',').map((x) => specificity(x.trim())).sort((x, y) => y[0] - x[0] || y[1] - x[1] || y[2] - x[2])[0] || [0, 0, 0]
    a += best[0]; b += best[1]; c += best[2]
    return ' '
  })
  a += (s.match(/#[\w-]+/g) || []).length
  b += (s.match(/\.[\w-]+/g) || []).length
  b += (s.match(/\[[^\]]+\]/g) || []).length
  b += (s.match(/:[\w-]+/g) || []).length
  c += (s.match(/(?:^|[\s>+~,])([a-z][\w-]*)/gi) || []).length
  return [a, b, c]
}

const fmtSpec = ([a, b, c]) => `${a}${String(b).padStart(2, '0')}${c}`
const propsOf = (body) => [...new Set([...body.matchAll(/([a-z-]+)\s*:/gi)].map((m) => m[1].toLowerCase()))]

// 设置窗可达性：SettingsView 自身 / settings 目录 / 它的一层 import
function settingsReachable(root) {
  const sv = join(root, 'src/views/SettingsView.vue')
  const set = new Set(['src/views/SettingsView.vue'])
  if (existsSync(sv)) {
    const text = readFileSync(sv, 'utf8')
    for (const m of text.matchAll(/from\s+['"](\.[^'"]+)['"]/g)) {
      const p = relative(root, join(dirname(sv), m[1])).replace(/\\/g, '/')
      set.add(p)
      set.add(p.replace(/\.vue$/, ''))
    }
  }
  return (rel) => set.has(rel) || rel.startsWith('src/views/settings/')
}

export async function collectCorpus(root = ROOT) {
  const inSettings = settingsReachable(root)
  const globalRules = [], scopedRules = []
  const files = walk(join(root, 'src')).filter((f) => /\.(vue|css)$/.test(f))
  for (const f of files) {
    const rel = relative(root, f).replace(/\\/g, '/')
    if (!rel.startsWith('src/')) continue
    const text = readFileSync(f, 'utf8')
    const blocks = rel.endsWith('.css') ? [{ scoped: false, css: text }] : styleBlocks(text)
    for (const blk of blocks) {
      let css = blk.css
      if (blk.scoped) {
        const r = await compileStyleAsync({ source: css, filename: rel, id: 'data-v-pin', scoped: true })
        if (r.errors.length) throw new Error(`${rel} scoped 编译失败：${r.errors[0]}`)
        css = r.code
      }
      for (const rule of parseRules(css)) {
        const segs = compounds(rule.sel)
        const subject = segClasses(segs[segs.length - 1] ?? '')
        const ancestor = new Set()
        for (const g of segs.slice(0, -1)) for (const x of segClasses(g).req) ancestor.add(x)
        const rec = { file: rel, sel: rule.sel, body: rule.body, conditional: rule.conditional, subject, ancestor, spec: specificity(rule.sel) }
        ;(blk.scoped ? scopedRules : globalRules).push(rec)
      }
    }
  }
  return { globalRules, scopedRules, inSettings }
}

export async function collectTies(root = ROOT) {
  const { globalRules, scopedRules, inSettings } = await collectCorpus(root)
  const out = []
  for (const S of globalRules) {
    if (!S.subject.req.size) continue
    for (const T of scopedRules) {
      if (!T.subject.req.size) continue
      // 同一元素：主段要求的类可以共存，且任何一侧 :not 排除的类不能被另一侧要求
      if ([...S.subject.req].some((x) => T.subject.neg.has(x))) continue
      if ([...T.subject.req].some((x) => S.subject.neg.has(x))) continue
      // 主段要求的类要**一侧包含另一侧**才算同一个元素：只共享一个类（如 .gbtn.danger × .primary-btn.danger）
      // 要求同一个节点同时挂两个不同组件的按钮类，那是假设出来的 DOM 不是真 DOM ⇒ 会虚报（实测多报 12 条）。
      const subST = [...S.subject.req].every((x) => T.subject.req.has(x))
      const subTS = [...T.subject.req].every((x) => S.subject.req.has(x))
      if (!subST && !subTS) continue
      const overlap = propsOf(S.body).filter((p) => propsOf(T.body).includes(p))
      if (!overlap.length) continue
      // 祖先限定：S 若要求设置窗内的祖先，T 的文件必须可达；html/body/#app 恒成立
      let reachable = true
      for (const anc of S.ancestor) {
        if (ALWAYS_ANCESTOR.has(anc)) continue
        if (!inSettings(T.file)) { reachable = false; break }
      }
      if (!reachable) continue
      const cmp = S.spec[0] - T.spec[0] || S.spec[1] - T.spec[1] || S.spec[2] - T.spec[2]
      const kind = /!important/.test(S.body) ? 'GLOBAL_IMPORTANT' : cmp === 0 ? 'ORDER' : cmp > 0 ? 'GLOBAL_WINS' : null
      if (!kind) continue
      out.push(`${kind} | ${S.file} [${S.sel}] ${fmtSpec(S.spec)} × ${T.file} [${T.sel}] ${fmtSpec(T.spec)}${S.conditional || T.conditional ? ' @cond' : ''}`)
    }
  }
  return [...new Set(out)].sort()
}

// ── 登记表（由本锚自己的 collectTies 生成后逐字复制；`data-v-pin` 是本锚喂给编译器的合成 scope id，
//    不是仓里真实存在的属性 —— 换这个 id 就要整表重取）
const REGISTRY = [
  'GLOBAL_WINS | src/views/SettingsView.vue [.action-text-btn.danger:hover] 0030 × src/views/settings/ThemeSettings.vue [.action-text-btn[data-v-pin]] 0020',
  'GLOBAL_WINS | src/views/SettingsView.vue [.settings-container .sidebar-item:not(.active)] 0030 × src/views/SettingsView.vue [.sidebar-item[data-v-pin]] 0020',
  'ORDER | src/views/SettingsView.vue [.action-text-btn.danger:hover] 0030 × src/views/settings/ThemeSettings.vue [.action-text-btn[data-v-pin]:hover] 0030',
  'ORDER | src/views/SettingsView.vue [.action-text-btn.danger] 0020 × src/views/settings/ThemeSettings.vue [.action-text-btn[data-v-pin]] 0020',
  'ORDER | src/views/SettingsView.vue [.action-text-btn:hover] 0020 × src/views/settings/ThemeSettings.vue [.action-text-btn[data-v-pin]] 0020',
  'ORDER | src/views/SettingsView.vue [.emo-tab.active .badge] 0030 × src/views/settings/EmotionLinkSettings.vue [.emo-tab .badge[data-v-pin]] 0030',
  'ORDER | src/views/SettingsView.vue [.emo-tab.active] 0020 × src/views/settings/EmotionLinkSettings.vue [.emo-tab[data-v-pin]] 0020',
  'ORDER | src/views/SettingsView.vue [.emo-tab:hover] 0020 × src/views/settings/EmotionLinkSettings.vue [.emo-tab[data-v-pin]] 0020',
  'ORDER | src/views/SettingsView.vue [.motion-check-item.checked] 0020 × src/views/settings/EmotionLinkSettings.vue [.motion-check-item[data-v-pin]] 0020',
  'ORDER | src/views/SettingsView.vue [.motion-check-item:hover] 0020 × src/views/settings/EmotionLinkSettings.vue [.motion-check-item[data-v-pin]] 0020',
  'ORDER | src/views/SettingsView.vue [.settings-container .page-desc] 0020 × src/views/SettingsView.vue [.page-desc[data-v-pin]] 0020',
  'ORDER | src/views/SettingsView.vue [.settings-container .setting-desc] 0020 × src/views/SettingsView.vue [.setting-desc[data-v-pin]] 0020',
  'ORDER | src/views/SettingsView.vue [.settings-container .settings-sidebar] 0020 × src/views/SettingsView.vue [.settings-sidebar[data-v-pin]] 0020',
  'ORDER | src/views/SettingsView.vue [.settings-container .sidebar-item:not(.active)] 0030 × src/views/SettingsView.vue [.sidebar-item[data-v-pin]:hover] 0030',
  'ORDER | src/views/SettingsView.vue [.theme-card.is-active] 0020 × src/views/settings/ThemeSettings.vue [.theme-card[data-v-pin]] 0020',
  'ORDER | src/views/SettingsView.vue [.theme-card:hover] 0020 × src/views/settings/ThemeSettings.vue [.theme-card[data-v-pin]] 0020',
]

test('specificity 的分量规则逐项可判（含 :not/:is/:where/伪元素/属性/标签）', () => {
  const table = [
    ['.a', [0, 1, 0]], ['.a .b', [0, 2, 0]], ['.a[data-v-pin]', [0, 2, 0]], ['#id.a', [1, 1, 0]],
    ['.a:not(.b)', [0, 2, 0]], ['.a:is(.b, .c.d)', [0, 3, 0]], ['.a:where(.b, .c)', [0, 1, 0]],
    ['.a::before', [0, 1, 1]], ['input.a:hover', [0, 2, 1]],
    ['.settings-container .sidebar-item:not(.active)', [0, 3, 0]],
  ]
  for (const [sel, want] of table) assert.deepEqual(specificity(sel), want, `${sel} ⇒ 期望 ${want} 实得 ${JSON.stringify(specificity(sel))}`)
})

test('scoped 变换只给末段加一个属性（这条前提变了就得重算整个登记表）', async () => {
  const r = await compileStyleAsync({ source: '.a .b { color: red }\n.x:hover { color: blue }', filename: 'P.vue', id: 'data-v-pin', scoped: true })
  assert.equal(r.errors.length, 0, String(r.errors[0]))
  assert.match(r.code, /\.a \.b\[data-v-pin\]/)
  assert.match(r.code, /\.x\[data-v-pin\]:hover/)
})

test('@media 里的规则不会再被当成无条件规则（这条以前被静默吃掉过）', () => {
  const got = parseRules('@media (max-width:600px){ .a .b { color: red } }')
  assert.equal(got.length, 1, `应解析出 1 条且带 conditional，实得 ${JSON.stringify(got)}`)
  assert.equal(got[0].conditional, true)
})

test('命中不同元素的不算碰撞（主段比，不是整条选择器类并集比）', () => {
  const seg = (sel) => segClasses(compounds(sel).pop())
  assert.deepEqual([...seg('.switch .slider').req], ['slider'], '主段应只取最后一段')
  assert.ok(![...seg('.emo-tab .badge').req].includes('emo-tab'), '祖先段不得混进主段')
  assert.deepEqual([...seg('.primary-btn:not(.danger)').neg], ['danger'], ':not 里的类要算成排除')
})

test('采集面非 0 —— 一面都没采到不许读成"没有碰撞"（空集合恒真是这条判据的睡眠形状）', async () => {
  const { globalRules, scopedRules } = await collectCorpus()
  assert.ok(globalRules.length > 0, '非 scoped 规则面为 0 ⇒ 采集器坏了或语料根指错了')
  assert.ok(scopedRules.length > 0, 'scoped 规则面为 0 ⇒ 采集器坏了或语料根指错了')
})

test('非 scoped × scoped 的有效碰撞集合与登记表逐字相同（新增/消失都要显式改登记）', async () => {
  const got = await collectTies()
  const want = [...REGISTRY].sort()
  assert.ok(got.length > 0 || want.length === 0, '集合为空 ⇒ 采集器坏了，不是"没有碰撞"')
  assert.deepEqual(got, want, `\n共 ${got.length} 条（登记 ${want.length}）\n新增：\n  ${got.filter((x) => !want.includes(x)).join('\n  ')}\n消失：\n  ${want.filter((x) => !got.includes(x)).join('\n  ')}`)
})
