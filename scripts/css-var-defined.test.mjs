// scripts/css-var-defined.test.mjs
// CSS 变量引用完整性锚：`var(--x)` 里的 `--x` 必须真的存在（全局 token 表或本文件自定义）。
//
// 为什么值得钉住（2026-09-26，评审 §7.21）：CSS 自定义属性**解析不出来时不报错**——
// `var(--x)` 未定义且无回退 ⇒ 整条声明按 invalid-at-computed-value-time 丢掉，属性回落到
// 继承值；有回退 ⇒ **回退值永远赢，主题层被整条绕过**。本仓实测到的两种后果都不是"难看"：
//   · `--bg-hover` 从未定义，18 处引用（真站点 16）写着 `var(--bg-hover, rgba(255,255,255,.0N))` ⇒ 亮色
//     悬停背景是"白上加白"（#f0f0f0 上叠 6% 白 = #f1f1f1，与底色差 **1.13:1**）⇒ 悬停态不可见。
//   · `--bg-elevated` 从未定义，`PluginManagerView.vue` 的**插件授权卡**回落到 `#1e1e2e` ⇒
//     亮色主题下卡片是深底，而卡内文字走 `--text-primary(#202020)`：**1.01:1**，等于看不见
//     要批什么权限——与 §7.18 那条"确认门被盖住"同一族的功能断。
// 这类缺陷静态读 CSS 是发现不了的（值就在那儿，只是永远不会生效），所以把它收成一条机械规则。
//
// ⚠️ 采集器三条自曝过的坑，本锚逐条带夹具钉住（详见 §7.19–§7.21 与 theme-mount/z-index 两条锚）：
//   ① 定义不止写在 CSS 里：`ConsoleView.vue` 的 `--console-*`/`--color-*` 全由 `:style` 绑定的
//      **带引号对象键**定义。识别不了这个形态就会报 14 个假缺陷——本轮第一版真的报过。
//   ② 注释屏蔽不能整文件一刀切：`SkillSettings.vue:306` 的 `// …skills/*.md）` 里带着块注释头，
//      先按 `/*` 屏蔽会一路吞到下一条注释尾，把 `<style>` 标签整个吃掉 ⇒ 该文件**一条都不扫
//      且不报错**。⇒ 必须先按标签切区域，再按**该区域的语言**剥注释。
//   ③ CSS 区域不许按 `//` 切行：`url(http://…)` 会被从中间截断，同一行后面的 `var(--x)` 就
//      悄悄消失了。⇒ `//` 只在 JS/模板区域生效，且要过引号配对面。
//
// 运行: node --test scripts/css-var-defined.test.mjs （或 npm run test:db）

import { test } from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync, readdirSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { dirname, join, extname } from 'node:path'

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..')
const GLOBAL_TOKEN_FILES = ['src/styles/yeli-tokens.css', 'src/styles/themes/theme.css']

// ── 剥注释：三种语言各自一套，都不塌缩偏移（要报真实行号）──────────────────
function blankBlocks(src, style) {
  let out = ''
  let i = 0
  while (i < src.length) {
    if (style === 'html' && src.startsWith('<!--', i)) {
      const end = src.indexOf('-->', i + 4)
      const stop = end === -1 ? src.length : end + 3
      out += src.slice(i, stop).replace(/[^\n]/g, ' ')
      i = stop
      continue
    }
    if (src.startsWith('/*', i)) {
      const end = src.indexOf('*/', i + 2)
      const stop = end === -1 ? src.length : end + 2
      out += src.slice(i, stop).replace(/[^\n]/g, ' ')
      i = stop
      continue
    }
    out += src[i]
    i += 1
  }
  return out
}

/** JS/模板区域才允许的 `//` 行注释：行首、或前一个是空白且**行内引号配对为偶**
 *  （否则 `"http://…"` 会被从中间截断）。 */
function blankLineComments(src) {
  return src
    .split('\n')
    .map((line) => {
      let quote = 0
      for (let i = 0; i < line.length; i += 1) {
        const ch = line[i]
        if (ch === '"' || ch === "'" || ch === '`') {
          let backslashes = 0
          for (let k = i - 1; k >= 0 && line[k] === '\\'; k -= 1) backslashes += 1
          if (backslashes % 2 === 0) quote += 1
          continue
        }
        if (ch !== '/' || line[i + 1] !== '/') continue
        const atStart = i === 0 || /\s/.test(line[i - 1])
        if (atStart && quote % 2 === 0) return line.slice(0, i).padEnd(line.length, ' ')
      }
      return line
    })
    .join('\n')
}

// ── 区域切分：SFC 按标签切开，每个区域按自己的语言剥注释 ───────────────────
const TAG_RE = /<(template|script|style)\b[^>]*>([\s\S]*?)<\/\1>/g
function regionsOf(file, src) {
  const out = []
  if (extname(file) === '.css') {
    out.push({ kind: 'css', text: blankBlocks(src, 'css'), base: 0 })
    return out
  }
  TAG_RE.lastIndex = 0
  let cursor = 0
  let m
  while ((m = TAG_RE.exec(src))) {
    if (m.index > cursor) out.push(htmlRegion(file, src.slice(cursor, m.index), src, cursor))
    const contentStart = m.index + m[0].indexOf('>') + 1
    const body = m[2]
    const base = src.slice(0, contentStart).split('\n').length - 1
    out.push({
      kind: m[1] === 'style' ? 'css' : 'js',
      text: m[1] === 'style' ? blankBlocks(body, 'css') : blankBlocks(blankLineComments(body), 'js'),
      base,
    })
    cursor = m.index + m[0].length
  }
  if (cursor < src.length) out.push(htmlRegion(file, src.slice(cursor), src, cursor))
  return out
}
function htmlRegion(file, text, src, offset) {
  return { kind: 'html', text: blankBlocks(blankLineComments(text), 'html'), base: src.slice(0, offset).split('\n').length - 1 }
}

// ── 定义与引用 ─────────────────────────────────────────────────────────────
const DEF_RES = [
  /(-{2}[A-Za-z0-9_-]+)\s*:/g, // CSS 声明 / 无引号对象键
  /["'`](-{2}[A-Za-z0-9_-]+)["'`]\s*:/g, // :style 绑定里的带引号对象键
  /setProperty\(\s*["'`](-{2}[A-Za-z0-9_-]+)["'`]/g,
]
function definitionsIn(regions) {
  const defs = new Map()
  for (const r of regions) {
    for (const re of DEF_RES) {
      let m
      while ((m = re.exec(r.text))) {
        const shape = re === DEF_RES[1] ? 'quoted-key' : re === DEF_RES[2] ? 'setProperty' : 'css'
        if (!defs.has(m[1])) defs.set(m[1], shape)
      }
      re.lastIndex = 0
    }
  }
  return defs
}

function usagesIn(regions) {
  const uses = []
  for (const r of regions) {
    const re = /var\(\s*(--{1}[A-Za-z0-9_-]+)\s*(,)?/g
    let m
    while ((m = re.exec(r.text))) {
      uses.push({ name: m[1], fallback: !!m[2], line: r.base + r.text.slice(0, m.index).split('\n').length })
    }
  }
  return uses
}

/** 只认"基址 `:root`/`html` 选择器列表里出现过裸 `:root`/`html`"的定义 —— 这类 token 每个
 *  元素都继承得到，所以调用点的回退值**永远不参与计算**（是死值，不是保险）。
 *  带功能假名的限定（`:root:not(.x)`）与类限定（`:root.light-theme`）都不算：宁可漏报，
 *  也不去删一个可能真会生效的回退。 */
function baseRootTokens(sources) {
  const set = new Set()
  for (const rel of GLOBAL_TOKEN_FILES) {
    for (const region of regionsOf(rel, sources.get(rel))) {
      const css = region.text
      const stack = []
      let pending = ''
      for (let i = 0; i < css.length; i += 1) {
        const ch = css[i]
        if (ch === '{') { stack.push(pending.replace(/\s+/g, ' ').trim()); pending = ''; continue }
        if (ch === '}') { pending = ''; stack.pop(); continue }
        if (ch !== ';') { pending += ch; continue }
        const decl = pending.replace(/\s+/g, ' ').trim()
        pending = ''
        const owner = stack[stack.length - 1] || ''
        if (!/(^|,)\s*(:root|html)\s*(,|$)/.test(owner)) continue
        const m = /^(-{2}[A-Za-z0-9_-]+)\s*:/.exec(decl)
        if (m) set.add(m[1])
      }
    }
  }
  return set
}

/** 取带**字面量**回退的引用（嵌套 `var()`/`env()` 回退不在本判据内：它顶多是冗余，
 *  不会像字面量那样把一个主题的值藏成另一个主题的默认值）。 */
function literalFallbacksIn(regions) {
  const out = []
  for (const r of regions) {
    const re = /var\(\s*(--{1}[A-Za-z0-9_-]+)\s*,\s*([^()]*(?:\([^()]*\)[^()]*)*)\)/g
    let m
    while ((m = re.exec(r.text))) {
      const fb = m[2].trim()
      if (/^(var|env)\(/.test(fb)) continue
      out.push({ name: m[1], fb, line: r.base + r.text.slice(0, m.index).split('\n').length })
    }
  }
  return out
}

function deadFallbackAudit(sources, tokens) {
  const offenders = []
  let kept = 0
  for (const [rel, src] of sources) {
    if (GLOBAL_TOKEN_FILES.includes(rel)) continue
    const regs = regionsOf(rel, src)
    const local = definitionsIn(regs)
    for (const u of literalFallbacksIn(regs)) {
      if (!tokens.has(u.name)) { kept += 1; continue } // 全局没这个档：回退是活的（且该由上一条锚判它未定义）
      // ⚠️ 豁免是**文件级**的：同文件里任何一处重定义该 token，本文件所有调用点都免检 ——
      //    静态判不出那处定义的选择器是不是调用点的祖先，宁可漏报也不误删真会生效的回退。
      //    这个限制由夹具 probe/B.vue 显式钉住（不是无意留下的洞）。
      if (local.has(u.name)) { kept += 1; continue } // 本文件运行时定义（:style / setProperty）：回退可能真生效
      offenders.push(`${rel}:${u.line} var(${u.name}, ${u.fb.slice(0, 28)}) —— 该 token 在基址 :root 恒有值，回退是死值`)
    }
  }
  return { offenders, kept }
}

function walkSourceFiles(dir = 'src', out = []) {
  for (const e of readdirSync(join(ROOT, dir), { withFileTypes: true })) {
    if (['node_modules', 'dist', 'target', '.git'].includes(e.name) || e.name.startsWith('.')) continue
    const p = join(dir, e.name)
    if (e.isDirectory()) walkSourceFiles(p, out)
    // ⚠️ 分隔符归一：`join` 在 Windows 上给反斜杠，而下游按 'src/styles/…' 精确比对。
    //    不归一时两份 token 表会被当成"读不到的普通文件"，全局定义集直接空掉 ——
    //    这个事故在 event-contract 锚上已经发生过一次（评审 §7.14：前端 224 个文件整体没进账）。
    else if (['.vue', '.css', '.ts'].includes(extname(e.name))) out.push(p.split('\\').join('/'))
  }
  return out
}

function audit(sources) {
  const globalDefs = new Map()
  for (const rel of GLOBAL_TOKEN_FILES) {
    for (const [k, v] of definitionsIn(regionsOf(rel, sources.get(rel)))) globalDefs.set(k, v)
  }
  const offenders = []
  const stats = { uses: 0, byQuotedKey: 0, byCssLocal: 0, files: 0 }
  // 形态普查：本锚吃的每种输入形态都要有真实样本，整类归零就是采集器废了（评审 §7.14 同族）
  const shapes = { styleBlock: 0, cssFile: 0, templateOrScript: 0 }
  for (const [rel, src] of sources) {
    if (GLOBAL_TOKEN_FILES.includes(rel)) continue
    const regs = regionsOf(rel, src)
    const local = definitionsIn(regs)
    const uses = usagesIn(regs)
    stats.uses += uses.length
    stats.files += 1
    for (const r of regs) {
      const c = usagesIn([r]).length
      if (rel.endsWith('.css')) shapes.cssFile += c
      else if (r.kind === 'css') shapes.styleBlock += c
      else shapes.templateOrScript += c
    }
    for (const u of uses) {
      if (globalDefs.has(u.name)) continue
      if (local.get(u.name) === 'quoted-key') stats.byQuotedKey += 1
      else if (local.has(u.name)) stats.byCssLocal += 1
      if (local.has(u.name)) continue
      offenders.push(`${rel}:${u.line} ${u.name}${u.fallback ? '（带字面量回退，回退值恒赢）' : '（无回退，整条声明被丢弃）'}`)
    }
  }
  return { offenders, stats, shapes, globalCount: globalDefs.size }
}

// ① 算术/采集夹具：不读仓库
test('夹具：定义形态与回退形态都判对', () => {
  const vue = [
    '<script setup lang="ts">',
    "const style = computed(() => ({ '--console-font': font.value })) // 由 :style 绑定定义",
    "const url = 'http://example.com/x' // 这行的 var(--js-use) 不算 CSS 区域",
    'const viaSet = () => el.style.setProperty("--from-set-prop", "red")',
    '// </script>',
    '</script>',
    '<template><div :style="style"><span class="a">t</span></div></template>',
    '<style scoped>',
    '/* --fake-in-comment: red */',
    '.a { color: var(--console-font); background: var(--from-set-prop); }',
    '.b { border: var(--defined-here, 1px) solid var(--missing-there); }',
    '--missing-decl: var(--fake-in-comment);',
    ':root { --defined-here: url(http://example.com/i.svg) var(--after-url-still-seen); }',
    '</style>',
  ].join('\n')
  const regs = regionsOf('probe/Fixture.vue', vue)
  const defs = definitionsIn(regs)
  const uses = usagesIn(regs)

  assert.ok(defs.has('--console-font'), ':style 绑定的带引号对象键要算定义')
  assert.ok(defs.has('--from-set-prop'), 'setProperty 要算定义')
  assert.ok(!defs.has('--fake-in-comment'), '注释里的声明不许算定义（那是静默漏采）')

  const names = uses.map((u) => u.name)
  for (const want of ['--console-font', '--from-set-prop', '--defined-here', '--missing-there', '--after-url-still-seen', '--fake-in-comment']) {
    assert.ok(names.includes(want), `引用 ${want} 没被采到`)
  }
  assert.ok(!names.includes('--js-use'), '行注释里的 var() 不许算引用')

  const resolved = (n) => defs.has(n)
  assert.ok(resolved('--console-font') && resolved('--missing-there') === false)
  // url(http://…) 不许把同一行后面的引用吃掉——这一条就是"静默漏采"的形态
  assert.ok(uses.some((u) => u.name === '--after-url-still-seen'))
})

// ② 脚本注释里的块注释头不许吞掉后面的样式块（本轮真实踩过的坑）
test('夹具：`// …skills/*.md）` 这种行注释里的块注释头不吞后续区域', () => {
  const vue = [
    '<script setup lang="ts">',
    '// 文件源为只读快照，落盘在 skills/*.md）',
    '</script>',
    '<style scoped>',
    '.sk-hint { color: var(--text-tertiary); }',
    '</style>',
  ].join('\n')
  const uses = usagesIn(regionsOf('probe/Skill.vue', vue))
  assert.deepEqual(uses.map((u) => u.name), ['--text-tertiary'])
})

// ③ 仓库扫描 + 正对照
test('全仓每个 var(--x) 都能解析到定义（全局 token 或本文件自定义）', () => {
  const sources = new Map()
  for (const rel of walkSourceFiles()) sources.set(rel, readFileSync(join(ROOT, rel), 'utf8'))
  const { offenders, stats, shapes, globalCount } = audit(sources)

  // 采集器自检：这些数字掉了就是"没在看"，不是"没有问题"
  assert.deepEqual([...sources.keys()].filter((k) => k.includes('\\')), [], '路径分隔符没归一，全局 token 表会被当成普通文件')
  assert.ok(GLOBAL_TOKEN_FILES.every((f) => sources.has(f)), '两份 token 表没进输入集')
  assert.ok(globalCount > 200, `全局 token 只采到 ${globalCount} 个`)
  assert.ok(stats.uses > 1500, `var() 引用只采到 ${stats.uses} 处，大概是整类漏了`)
  assert.ok(stats.byQuotedKey > 0, '一个"靠带引号对象键解析成功"的引用都没有 ⇒ 那条识别规则废了')
  assert.deepEqual(
    Object.entries(shapes).filter(([, v]) => v === 0).map(([k]) => k),
    [],
    '这些输入形态在仓库里一个样本都没有（采集器大概是废了）',
  )
  assert.deepEqual(offenders, [])

  // 突变自证：注入一个未定义引用必须被抓到，且方向说得清
  const poisoned = new Map(sources)
  poisoned.set('src/views/MutProbe.vue', '<style scoped>\n.a { color: var(--never-defined); background: var(--nor-this, #fff); }\n</style>\n')
  const again = audit(poisoned)
  assert.equal(again.offenders.length, 2)
  assert.ok(again.offenders[0].includes('整条声明被丢弃'))
  assert.ok(again.offenders[1].includes('回退值恒赢'))
})

// ④ 死回退判据的夹具：不读仓库。三种情形都要有——该报的、必须留着的、嵌套回退。
test('夹具：基址 token 的字面量回退判得准，运行时定义的不误伤', () => {
  const sources = new Map([
    [
      GLOBAL_TOKEN_FILES[0],
      [
        ':root { --radius-sm: 6px; --glass-blur: 10px; }',
        ':root.light-theme { --only-light: 1px; }',
        '.theme-starglass { --scoped-only: 2px; }',
      ].join('\n'),
    ],
    [GLOBAL_TOKEN_FILES[1], ':root { --accent-x: red; }'],
    [
      'probe/A.vue',
      [
        '<template><i :style="{ \'--cat-clr\': color }" /></template>',
        '<style scoped>',
        '.a { border-radius: var(--radius-sm, 4px); }', // 该报：全局恒有值
        '.b { backdrop-filter: blur(var(--glass-blur, 8px)); }', // 该报：嵌在函数里也要看见
        '.c { color: var(--cat-clr, #999); }', // 不许报：本文件运行时定义，回退真的会生效
        '.d { box-shadow: var(--accent-x, var(--radius-sm)); }', // 不许报：嵌套回退另有规则
        '.e { outline: var(--only-light, 3px) solid red; }', // 不许报：只在 .light-theme 里定义
        '.f { border: var(--scoped-only, 1px) solid; }', // 不许报：类限定下定义
        '.g { padding: var(--undefined-anyway, 2px); }', // 不许报：未定义由上一条锚管（这里 kept++）
        '</style>',
      ].join('\n'),
    ],
    [
      'probe/B.vue',
      [
        '<style scoped>',
        '.wrap { --radius-sm: 3px; }', // 本文件在某个子树上重定义了全局档
        '.i { padding: var(--radius-sm, 4px); }', // 不许报：豁免是**文件级**的（静态判不出作用域，宁可漏报不误删）
        '</style>',
      ].join('\n'),
    ],
  ])
  const tokens = baseRootTokens(sources)
  assert.deepEqual([...tokens].sort(), ['--accent-x', '--glass-blur', '--radius-sm'])
  const { offenders, kept } = deadFallbackAudit(sources, tokens)
  assert.deepEqual(offenders.map((o) => o.replace(/——.*/, '').trim()), ['probe/A.vue:3 var(--radius-sm, 4px)', 'probe/A.vue:4 var(--glass-blur, 8px)'])
  assert.equal(kept, 5)
})

// ⑤ 仓库扫描 + 突变自证
test('全仓没有"已定义 token + 字面量回退"的死值', () => {
  const sources = new Map()
  for (const rel of walkSourceFiles()) sources.set(rel, readFileSync(join(ROOT, rel), 'utf8'))
  const tokens = baseRootTokens(sources)
  assert.ok(tokens.size > 200, `基址 :root 只采到 ${tokens.size} 个 token`)
  const { offenders, kept } = deadFallbackAudit(sources, tokens)
  assert.ok(kept > 0, '一个"该留的回退"都没采到 ⇒ 豁免分支大概没在跑')
  assert.deepEqual(offenders, [])

  const poisoned = new Map(sources)
  poisoned.set('src/views/MutProbe2.vue', '<style scoped>\n.a { border-radius: var(--radius-sm, 4px); color: var(--cat-clr, #999); }\n</style>\n')
  const again = deadFallbackAudit(poisoned, tokens)
  assert.equal(again.offenders.length, 1, '全局 token 的回退要报，运行时定义的不能报')
  assert.ok(again.offenders[0].includes('--radius-sm'), again.offenders[0])
})
