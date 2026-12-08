// scripts/text-contrast.test.mjs
// 文本对比度静态锚：语义文本档位在各档中性容器面上必须达到 WCAG 1.4.3 AA 正文 4.5:1。
//
// 背景（2026-09-25 视觉轮，评审 §7.20）：浏览器实测（把 SettingsView 挂进真浏览器 +
// getComputedStyle）抓到一处真缺陷 —— `.exit-btn` 12px 用 `var(--text-tertiary)`，
// 亮色下解析成 `--clr-outline` 的 #707070，落在 #f0f0f0 上只有 **4.35:1**。
// 根因不是"某个颜色选错了"，而是**一档灰同时兼任两种角色**：
//   --clr-outline 是描边灰 —— 归 1.4.11 非文本对比，门槛 3:1；
//   --text-tertiary 是三级正文灰 —— 归 1.4.3，门槛 4.5:1。
// 同一档颜色不可能既是"淡淡的边框"又是"读得清的小字"。深色侧同理：
// #999999 在 --clr-surface-container-highest(#363636) 上是 4.24:1，
// 而 ConsoleView.vue:312 的抽屉正是这个底，上面压着 12–13px 的三级文字（:328、:334）。
// 修法：两个主题各加一档 --clr-on-surface-tertiary，把文本档从描边档上摘下来。
//
// ⚠️ 为什么"锚的算术自己要先被测"：这一轮里我写过两个静态对比度脚本，它们给出了
//   **不可能的数字**（亮色 `.pill-neutral` = 1.05）。根因是十六进制切片偏移写成
//   [1,3,5]（应为 [0,2,4]），于是 #f0f0f0 被解析成 [15,15,0]。解析器错位不会抛异常，
//   只会安静地产出"看着合理"的比值 —— 而一个自称通过了的对比度脚本比没有脚本更糟。
//   所以下面的夹具完全不读仓库。
//
// ⚠️ --text-disabled 不在断言范围内：WCAG 1.4.3 明确豁免 inactive/disabled 控件。
//   把它拉进来只会诱导出"为了过线去调低阈值"的改法。但**信息性文字借用它**不豁免 ——
//   那是本锚第⑤条要拦的（浏览器实测里 10–11px 说明文字 2.61:1）。
//
// ⚠️ 浏览器实测这一轮还抓到第三类：组件里直接手写深色柔和色
//   （PluginManagerView 的 #a6e3a1 / #89b4fa，白底上 1.49:1 / 2.11:1）。
//   那类"没有对应令牌的颜色"没法靠阈值扫描发现（不在令牌表里），
//   所以本锚的范围是"令牌档位不许跌破 AA"，色相缺失由 §7.20 记账、由真渲染层发现。
//
// 运行: node --test scripts/text-contrast.test.mjs （或 npm run test:db）

import { test } from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync, readdirSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { dirname, join, extname } from 'node:path'

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..')
const TOKENS = 'src/styles/yeli-tokens.css'
const AA_NORMAL = 4.5

// ── 算术：#rgb/#rrggbb -> 相对亮度 -> 对比度 ────────────────────────────────
/** 只接受十六进制。rgb()/颜色名/color-mix 一律抛错：带 alpha 或函数式的颜色需要
 *  真实合成背景才能算，那是浏览器的事，本锚只管中性灰阶。 */
function parseHexColor(value) {
  const raw = typeof value === 'string' ? value.trim() : ''
  const m = /^#([0-9a-fA-F]{3}|[0-9a-fA-F]{6})$/.exec(raw)
  if (!m) throw new Error(`无法解析颜色：${JSON.stringify(value)}`)
  const hex = m[1].length === 3 ? [...m[1]].map((d) => d + d).join('') : m[1]
  return [0, 2, 4].map((i) => parseInt(hex.slice(i, i + 2), 16))
}

function relativeLuminance(hex) {
  const channels = parseHexColor(hex)
    .map((c) => c / 255)
    .map((c) => (c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4))
  return 0.2126 * channels[0] + 0.7152 * channels[1] + 0.0722 * channels[2]
}

function contrastRatio(a, b) {
  const [hi, lo] = [relativeLuminance(a), relativeLuminance(b)].sort((x, y) => y - x)
  return (hi + 0.05) / (lo + 0.05)
}

// ── 采集：从令牌文件里取两个根块的自定义属性 ───────────────────────────────
function stripBlockComments(src) {
  let out = ''
  let i = 0
  while (i < src.length) {
    if (src.startsWith('/*', i)) {
      const end = src.indexOf('*/', i + 2)
      i = end === -1 ? src.length : end + 2
      continue
    }
    out += src[i]
    i += 1
  }
  return out
}

function rootBlock(src, selector) {
  // 行首锚定：`:root.light-theme .hljs {` 这类后代选择器不是根块。
  const re = new RegExp(`^${selector.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}\\s*\\{`, 'm')
  const m = re.exec(src)
  if (!m) throw new Error(`找不到 ${selector} 块`)
  let depth = 0
  for (let i = m.index + m[0].length - 1; i < src.length; i += 1) {
    if (src[i] === '{') depth += 1
    else if (src[i] === '}') {
      depth -= 1
      if (depth === 0) return src.slice(m.index + m[0].length, i)
    }
  }
  throw new Error(`${selector} 块没有闭合`)
}

function customProperties(blockSrc) {
  const map = new Map()
  for (const line of blockSrc.split('\n')) {
    const m = /^\s*(--[A-Za-z0-9-]+)\s*:\s*([^;]+);/.exec(line)
    if (m) map.set(m[1], m[2].trim())
  }
  return map
}

/** :root.light-theme 与 :root 作用在同一个 documentElement 上，亮色是**覆盖**不是替换：
 *  亮色块里没写的令牌仍取深色值。所以生效映射 = 深色 ∪ 亮色，必须按层叠来合成。 */
function themeMaps(src) {
  const clean = stripBlockComments(src)
  const dark = customProperties(rootBlock(clean, ':root'))
  const light = new Map(dark)
  for (const [k, v] of customProperties(rootBlock(clean, ':root.light-theme'))) light.set(k, v)
  return { dark, light: new Map(light) }
}

/** 返回 { hex, path }：path 是解析经过的令牌链，用于「文本档不得再挂回描边档」这条结构断言。 */
function resolveColor(name, props, seen = []) {
  const raw = props.get(name)
  if (raw === undefined) throw new Error(`令牌未定义：${name}（链：${seen.join(' -> ') || '无'}）`)
  const path = [...seen, name]
  if (seen.includes(name)) throw new Error(`令牌循环引用：${path.join(' -> ')}`)
  const m = /^var\(\s*(--[A-Za-z0-9-]+)\s*\)$/.exec(raw)
  if (m) return resolveColor(m[1], props, path)
  parseHexColor(raw)
  return { hex: raw, path }
}

function colorPairs(props, textTokens, surfaces) {
  const out = []
  for (const t of textTokens) {
    const fg = resolveColor(t, props)
    for (const s of surfaces) out.push({ token: t, surface: s, hex: fg.hex, bg: resolveColor(s, props).hex, chain: fg.path })
  }
  return out
}

function violations(pairs, floor = AA_NORMAL) {
  return pairs
    .map((p) => ({ ...p, ratio: contrastRatio(p.hex, p.bg) }))
    .filter((p) => p.ratio < floor)
}

// ── 断言范围 ───────────────────────────────────────────────────────────────
// --clr-error / --clr-success / --clr-info 虽是调色板层令牌，但全仓把它们当**正文色**用
// （PluginManagerView.vue 的徽标与按钮、ChatStatusCard.vue:93、AgentSpaceView.vue 十余处），
// 所以按 1.4.3 正文 4.5:1 判它们。注意这里只测中性表面，徽标那种
// `color-mix(…15%, transparent)` 的淡底色需要真实合成背景，交给浏览器实测那一层。
const TEXT_TOKENS = [
  '--text-primary',
  '--text-secondary',
  '--text-tertiary',
  '--text-label',
  '--clr-error',
  '--clr-success',
  '--clr-info',
  // 品牌微光强调色的文字档（按钮文字/强调标签/图标文字走它），两主题各自过 4.5:1
  '--yeli-text-accent',
]
const NEUTRAL_SURFACES = [
  '--clr-surface',
  '--clr-surface-dim',
  '--clr-surface-bright',
  '--clr-surface-container-lowest',
  '--clr-surface-container-low',
  '--clr-surface-container',
  '--clr-surface-container-high',
  '--clr-surface-container-highest',
]

// ① 算术夹具：不读仓库。锁住的就是那类"安静出错"的解析器 bug。
test('对比度算术与 WebAIM 已知值一致，且对切片偏移敏感', () => {
  assert.deepEqual(parseHexColor('#f0f0f0'), [240, 240, 240])
  assert.deepEqual(parseHexColor('#fff'), [255, 255, 255])
  assert.deepEqual(parseHexColor('#F0F0F0'), [240, 240, 240])
  for (const bad of ['#ff00', 'rgb(0,0,0)', 'black', '#gggggg', '', undefined]) {
    assert.throws(() => parseHexColor(bad), /无法解析颜色/)
  }

  assert.equal(relativeLuminance('#ffffff'), 1)
  assert.equal(relativeLuminance('#000000'), 0)
  // 红/绿/蓝各自的权重：切片一旦错位这三个数会同时崩
  assert.ok(Math.abs(relativeLuminance('#ff0000') - 0.2126) < 1e-4, relativeLuminance('#ff0000'))
  assert.ok(Math.abs(relativeLuminance('#00ff00') - 0.7152) < 1e-4, relativeLuminance('#00ff00'))
  assert.ok(Math.abs(relativeLuminance('#0000ff') - 0.0722) < 1e-4, relativeLuminance('#0000ff'))

  assert.ok(Math.abs(contrastRatio('#000000', '#ffffff') - 21) < 1e-6)
  assert.ok(Math.abs(contrastRatio('#767676', '#ffffff') - 4.5422) < 0.005)
  // 4.5 门槛两侧必须各留一个已知样本，否则"阈值根本没参与判断"看不出来
  assert.ok(contrastRatio('#767676', '#ffffff') >= AA_NORMAL)
  assert.ok(contrastRatio('#777777', '#ffffff') < AA_NORMAL)
  assert.equal(contrastRatio('#5f5f5f', '#f0f0f0'), contrastRatio('#f0f0f0', '#5f5f5f'))
  assert.equal(contrastRatio('#abcdef', '#abcdef'), 1)
})

// ② 采集器夹具：同样不读仓库。整块解析失败是静默的。
test('令牌采集按层叠合成、能跟 var 链、忽略注释里的声明', () => {
  const fixture = [
    ':root {',
    '  --clr-on-surface: #ededed;',
    '  --clr-surface-container: #222222;',
    '  /* --text-tertiary: #deadbe; */',
    '  --clr-outline: #999999;',
    '  --clr-on-surface-tertiary: #a3a3a3;',
    '  --text-tertiary: var(--clr-on-surface-tertiary);',
    '  --text-secondary: var(--clr-outline);',
    '}',
    ':root.light-theme {',
    '  --clr-on-surface: #202020;',
    '  --clr-on-surface-tertiary: #5f5f5f;',
    '}',
  ].join('\n')
  const { dark, light } = themeMaps(fixture)

  // 注释里那条声明没被采进来（采进来了 --text-tertiary 就会解析成 #deadbe）
  assert.equal(resolveColor('--text-tertiary', dark).hex, '#a3a3a3')
  assert.deepEqual(resolveColor('--text-secondary', dark).path, ['--text-secondary', '--clr-outline'])
  // 亮色块没写的令牌继承深色值 —— 层叠，不是替换
  assert.equal(resolveColor('--text-secondary', light).hex, '#999999')
  assert.equal(resolveColor('--text-tertiary', light).hex, '#5f5f5f')
  assert.equal(resolveColor('--clr-surface-container', light).hex, '#222222')

  assert.throws(() => resolveColor('--nope', dark), /令牌未定义/)
  const cyclic = new Map([['--a', 'var(--b)'], ['--b', 'var(--a)']])
  assert.throws(() => resolveColor('--a', cyclic), /令牌循环引用/)
  assert.throws(() => resolveColor('--c', new Map([['--c', 'red']])), /无法解析颜色/)
})

// ③ 正对照：改回修复前的取值，锚必须报违规（否则"通过"没有意义）
test('锚能抓到修复前的取值，而不是恒真', () => {
  const props = new Map([
    ['--text-tertiary', '#707070'],
    ['--clr-surface-container', '#f0f0f0'],
    ['--clr-surface-container-highest', '#dedede'],
  ])
  const found = violations(colorPairs(props, ['--text-tertiary'], ['--clr-surface-container', '--clr-surface-container-highest']))
  assert.equal(found.length, 2)
  assert.ok(Math.abs(found[0].ratio - 4.35) < 0.02, `#707070 on #f0f0f0 应为 ~4.35，实测 ${found[0].ratio}`)

  // 空表必须判为"没在看"，不是"没问题"
  assert.deepEqual(violations([], AA_NORMAL), [])
  assert.equal(colorPairs(props, ['--text-tertiary'], []).length, 0)
})

// ④ 仓库扫描：两个主题 × 文本档位 × 八档中性面
test('语义文本档位在两主题的中性容器面上都达到 AA 正文 4.5:1', () => {
  const src = readFileSync(join(ROOT, TOKENS), 'utf8')
  const { dark, light } = themeMaps(src)
  assert.ok(dark.size > 100, `只采到 ${dark.size} 条声明，采集器大概是废了`)
  assert.ok(light.size >= dark.size)

  for (const [theme, props] of [['dark', dark], ['light', light]]) {
    const pairs = colorPairs(props, TEXT_TOKENS, NEUTRAL_SURFACES)
    assert.equal(pairs.length, TEXT_TOKENS.length * NEUTRAL_SURFACES.length)
    const found = violations(pairs)
    assert.deepEqual(
      found.map((p) => `${theme} 主题：${p.token}(${p.hex}) 落在 ${p.surface}(${p.bg}) 上只有 ${p.ratio.toFixed(2)}:1`),
      [],
    )
    // 结构护栏：文本档不得再挂回描边档（那是这一轮缺陷的机制本身，不只是某个值）
    for (const p of pairs) {
      assert.ok(!p.chain.includes('--clr-outline'), `${theme} 主题 ${p.token} 又指回了描边灰 ${p.chain.join(' -> ')}`)
    }
  }
})

// ④b 品牌微光强调色（任务 1）：实心强调色底上的前景色、强调色本身作图形件。
//   · --text-on-accent 落在 --yeli-accent 上（发送键 / 开关圆点 / 强调按钮的文字）：文字 → 4.5:1
//   · --yeli-accent 作开关轨道 / 滑块填充 / 侧栏指示条：非文本图形件 → WCAG 1.4.11 的 3:1
//   · 不得再指回中性主色 --clr-primary（那正是「全站缺少视觉锚点」的成因）
//   --yeli-accent 的“开关轨道/填充”用途和 --yeli-text-accent 的文字用途分开判，因为门槛不同。
test('品牌强调色：前景色落在强调色上 ≥4.5:1，强调色在中性表面上作图形件 ≥3:1', () => {
  const src = readFileSync(join(ROOT, TOKENS), 'utf8')
  const { dark, light } = themeMaps(src)
  for (const [theme, props] of [['dark', dark], ['light', light]]) {
    const onAccent = violations(colorPairs(props, ['--text-on-accent'], ['--yeli-accent']))
    assert.deepEqual(
      onAccent.map((p) => `${theme} 主题：${p.token}(${p.hex}) 落在 ${p.surface}(${p.bg}) 上只有 ${p.ratio.toFixed(2)}:1`),
      [],
    )
    const graphic = violations(colorPairs(props, ['--yeli-accent'], NEUTRAL_SURFACES), 3)
    assert.deepEqual(
      graphic.map((p) => `${theme} 主题：${p.token}(${p.hex}) 落在 ${p.surface}(${p.bg}) 上只有 ${p.ratio.toFixed(2)}:1`),
      [],
    )
    // 结构护栏：强调色必须是一个独立的色值，不能再代理到中性主色
    for (const t of ['--yeli-accent', '--yeli-text-accent', '--text-on-accent']) {
      assert.ok(!resolveColor(t, props).path.includes('--clr-primary'), `${theme} 主题 ${t} 又指回了中性主色`)
    }
  }
  // 深/亮两主题的强调色必须是两个值（亮色下沿用暗色那档淡紫蓝，白底上只有 ~2.7:1）
  assert.notEqual(resolveColor('--yeli-accent', dark).hex, resolveColor('--yeli-accent', light).hex)
})

// ④c 正对照：把亮色主题的强调色换成暗色主题那档淡紫蓝，落到亮色表面上，锁必须报违规
test('强调色锁能抓到不达标的取值，而不是恒真', () => {
  const bad = new Map([
    ['--yeli-accent', '#949cdf'],
    ['--yeli-text-accent', '#a6aee8'],
    ['--text-on-accent', '#ffffff'],
    ['--clr-surface', '#ffffff'],
  ])
  assert.equal(violations(colorPairs(bad, ['--yeli-text-accent'], ['--clr-surface'])).length, 1)
  assert.equal(violations(colorPairs(bad, ['--text-on-accent'], ['--yeli-accent'])).length, 1)
  assert.equal(violations(colorPairs(bad, ['--yeli-accent'], ['--clr-surface']), 3).length, 1)
})

// ④d 主窗 HUD 浮层（2026-12-08 UI 优化 Step 3）：深色玻璃 + 浅色文字，两个主题同一份。
//   · 玻璃底是半透明 rgba，真实底色取决于用户壁纸；最坏情形 = 纯白壁纸，所以把 --hud-glass-bg 合成到 #ffffff 上再判
//   · --hud-text-* 三档在合成底上 ≥ 4.5:1（AA 正文）；--hud-status-* 状态点作图形件 ≥ 3:1
//   · 亮色主题块不许覆写 --hud-*（否则亮色下 HUD 变回浅玻璃 + 浅字）
function parseRgba(value) {
  const m = /^rgba\(\s*(\d+)\s*,\s*(\d+)\s*,\s*(\d+)\s*,\s*([\d.]+)\s*\)$/.exec(typeof value === 'string' ? value.trim() : '')
  if (!m) throw new Error(`无法解析 rgba：${value}`)
  return { rgb: [Number(m[1]), Number(m[2]), Number(m[3])], alpha: Number(m[4]) }
}
function compositeOver(rgba, backdropHex) {
  const { rgb, alpha } = parseRgba(rgba)
  const back = parseHexColor(backdropHex)
  const hex = rgb.map((v, i) => Math.round(v * alpha + back[i] * (1 - alpha)).toString(16).padStart(2, '0')).join('')
  return `#${hex}`
}
const HUD_TEXT = ['--hud-text-primary', '--hud-text-secondary', '--hud-text-label']
const HUD_STATUS = ['--hud-status-success', '--hud-status-warning', '--hud-status-danger', '--hud-status-info', '--hud-status-accent', '--hud-status-idle']

test('HUD 玻璃：文字在最坏壁纸（纯白）合成底上 ≥4.5:1，状态点 ≥3:1，两主题同一份', () => {
  const src = readFileSync(join(ROOT, TOKENS), 'utf8')
  const { dark, light } = themeMaps(src)
  for (const [theme, props] of [['dark', dark], ['light', light]]) {
    const glass = compositeOver(props.get('--hud-glass-bg'), '#ffffff')
    const merged = new Map([...props, ['--hud-glass-composited', glass]])
    const text = violations(colorPairs(merged, HUD_TEXT, ['--hud-glass-composited']))
    assert.deepEqual(
      text.map((p) => `${theme} 主题：${p.token}(${p.hex}) 落在纯白壁纸上的 HUD 玻璃(${p.bg}) 上只有 ${p.ratio.toFixed(2)}:1`),
      [],
    )
    const dots = violations(colorPairs(merged, HUD_STATUS, ['--hud-glass-composited']), 3)
    assert.deepEqual(
      dots.map((p) => `${theme} 主题：${p.token}(${p.hex}) 落在 HUD 玻璃(${p.bg}) 上只有 ${p.ratio.toFixed(2)}:1`),
      [],
    )
  }
  for (const k of ['--hud-glass-bg', '--hud-glass-border', ...HUD_TEXT, ...HUD_STATUS]) {
    assert.equal(light.get(k), dark.get(k), `亮色主题块覆写了 ${k} ⇒ HUD 在亮色下不再是深色玻璃，文字档位的对比度结论作废`)
  }
})

test('HUD 玻璃锁能抓到不达标的取值，而不是恒真', () => {
  // 把玻璃改回主题玻璃（亮色 0.30 白）：合成到白壁纸上几乎仍是白，浅色文字必然不达标
  const glass = compositeOver('rgba(255, 255, 255, 0.30)', '#ffffff')
  const bad = new Map([['--hud-text-secondary', '#e6e6ec'], ['--g', glass]])
  assert.equal(violations(colorPairs(bad, ['--hud-text-secondary'], ['--g'])).length, 1)
  // 夹具：合成算术（黑 0.5 压在白上 = #808080）
  assert.equal(compositeOver('rgba(0, 0, 0, 0.5)', '#ffffff'), '#808080')
  assert.throws(() => parseRgba('#fff'), /无法解析 rgba/)
})

// ── 机制护栏采集：组件样式里的 `color: var(--text-disabled)` ───────────────
/** 注释按等长空白抹掉，**不塌缩偏移** —— 这条锚要报真实行号。 */
function blankComments(src) {
  let out = ''
  let i = 0
  while (i < src.length) {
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

function walkSourceFiles(dir = 'src', out = []) {
  for (const e of readdirSync(join(ROOT, dir), { withFileTypes: true })) {
    if (e.name === 'node_modules' || e.name === 'dist' || e.name.startsWith('.')) continue
    const p = join(dir, e.name)
    if (e.isDirectory()) walkSourceFiles(p, out)
    else if (['.vue', '.css'].includes(extname(e.name))) out.push(p)
  }
  return out
}

/** 在一段 CSS 里按选择器栈走声明，取出所有 `color: var(--text-disabled)`。
 *  exempt = **最后一段**选择器带 disabled（真禁用态）或 icon（装饰字形，正文另有其位）。
 *  ⚠️ 自己先抹注释：注释里出现 `{` 会让选择器栈失配，后面的规则全被记到错误的
 *     选择器上 —— 夹具就是这么抓到这个 bug 的（不抹注释时 `/* .commented { *\/`
 *     把 `.icon-row .hint` 挤成了"豁免"）。 */
function disabledGradeUses(file, rawCss, baseLine = 0) {
  const css = blankComments(rawCss)
  const stack = []
  const found = []
  let pending = ''
  const take = (pos) => {
    const decl = pending.replace(/\s+/g, ' ').trim()
    pending = ''
    const m = /^color\s*:\s*(.+)$/i.exec(decl)
    if (!m || !/var\(\s*--text-disabled\s*\)/.test(m[1])) return
    const chain = stack.join(' ')
    // 豁免只看**最后一个复合选择器**：`.icon-row .hint` 是一整条选择器，
    // 祖先名字里带 icon 不代表 `.hint` 是装饰 —— 要读的字照样得判。
    const inner = chain.split(/[\s>+~]+/).pop() || ''
    found.push({
      file,
      selector: chain,
      line: baseLine + css.slice(0, pos).split('\n').length,
      exempt: /disabled|icon/i.test(inner),
    })
  }
  for (let i = 0; i < css.length; i += 1) {
    const ch = css[i]
    if (ch === '{') {
      stack.push(pending.replace(/\s+/g, ' ').trim() || '(匿名)')
      pending = ''
      continue
    }
    if (ch === '}') {
      take(i) // 块尾声明可以不带分号，丢掉就是静默漏采
      stack.pop()
      continue
    }
    if (ch !== ';') {
      pending += ch
      continue
    }
    take(i)
  }
  return found
}

/** 从一个文件源码里取所有 `color: var(--text-disabled)`。
 *  ⚠️ 顺序很重要：**先在原始文本上找 `<style>` 边界，再对块内做注释屏蔽**。
 *     反过来做会整块吞掉样式：SkillSettings.vue:306 的 `// ...skills/*.md）` 里
 *     开了个块注释头，从那儿直到下一个注释尾之间的 `<style scoped>` 标签就消失了
 *     —— 夹具里那条就是专门用来钉住这个 bug 的。 */
function disabledGradeUsesInSource(rel, src) {
  if (rel.endsWith('.css')) return disabledGradeUses(rel, src)
  const uses = []
  const re = /<style[^>]*>/g
  let m
  while ((m = re.exec(src))) {
    const start = m.index + m[0].length
    const end = src.indexOf('</style>', start)
    if (end === -1) break
    uses.push(...disabledGradeUses(rel, src.slice(start, end), src.slice(0, start).split('\n').length - 1))
    re.lastIndex = end
  }
  return uses
}

function allDisabledGradeUses() {
  const uses = []
  for (const rel of walkSourceFiles()) uses.push(...disabledGradeUsesInSource(rel, readFileSync(join(ROOT, rel), 'utf8')))
  return uses
}

// ⑤ 机制护栏：信息性文字不得借用「禁用档」颜色。
//   1.4.3 的豁免对象是 inactive 控件，不是"我想让它淡一点"。这一轮浏览器实测里最先
//   被发现的是 10–11px 的说明文字（`.sk-section-hint`、`.sk-dir-tag`）用
//   `var(--text-disabled)`，亮色下 #a0a0a0 on #ffffff = **2.61:1** —— 等于没印。
//   同一档还被用在 `.im-field-hint`/`.ms-hint`/`.ms-field-note`/`.a2a-*-hint`/
//   `.sk-hint`/`ConsoleView .empty-state` 上，都是要读的字。
//   只判 `color:` 这一条属性 —— StatusBar.vue:153 的 `background: var(--text-disabled)`
//   是状态点图形，走 1.4.11，不在本条管辖内。
test('信息性文字不得用禁用档颜色（只有 disabled/icon 选择器可以）', () => {
  const uses = allDisabledGradeUses()
  assert.ok(uses.length > 0, '一个 color: var(--text-disabled) 都没采到 —— 采集器大概是废了')
  const offenders = uses.filter((u) => !u.exempt)
  assert.deepEqual(offenders.map((u) => `${u.file}:${u.line} ${u.selector}`), [])
})

// ⑥ 采集器两头都测：抓得住该抓的，也认得该放的
test('禁用档采集夹具', () => {
  const css = [
    '.a-hint { color: var(--text-disabled); }',
    '.b-icon { color: var(--text-disabled); }',
    '.btn:disabled { color: var(--text-disabled); }',
    '.dot { background: var(--text-disabled); color: var(--text-primary); }',
    '.nest { .c-note { color:var(--text-disabled); } }',
    '/* .commented { color: var(--text-disabled); } */',
    '.icon-row .hint { color: var(--text-disabled); }',
    '.no-semi { color: var(--text-disabled) }',
  ].join('\n')
  const uses = disabledGradeUses('probe/Fixture.vue', css)
  assert.deepEqual(uses.map((u) => `${u.selector}@${u.line}#${u.exempt ? 'exempt' : 'offend'}`), [
    '.a-hint@1#offend',
    '.b-icon@2#exempt',
    '.btn:disabled@3#exempt',
    '.nest .c-note@5#offend',
    '.icon-row .hint@7#offend',
    '.no-semi@8#offend',
  ])
})

// ⑦ 采集器的输入形状：SFC 形态单独测（真实事故形状）
test('采集夹具：脚本注释里带 /* 也不许吞掉样式块', () => {
  const vue = [
    '<script setup lang="ts">',
    '// 文件源为只读快照，落盘在 skills/*.md）',
    '</script>',
    '<template><p class="sk-hint">不渲染</p></template>',
    '<style scoped>',
    '.sk-hint { color: var(--text-disabled); }',
    '</style>',
  ].join('\n')
  const uses = disabledGradeUsesInSource('probe/Fixture.vue', vue)
  assert.deepEqual(uses.map((u) => `${u.selector}@${u.line}#${u.exempt ? 'exempt' : 'offend'}`), ['.sk-hint@6#offend'])
  // template 里那个同名 class 不该被当样式声明采（它没有 color: 声明）
  assert.equal(uses.length, 1)
})
