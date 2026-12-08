// 锚：设置页父子门控的"单一真相源"契约（评审 §7.36 / §7.37）
//
// `src/core/settingsGates.ts` 头部写得很硬：*"设置页模板的 `:disabled` 一律绑定本模块的输出，
// 禁止在模板里手写 `!a || !b`；依赖关系只在这里定义一次"*，而它自称是 **Rust 读取点的镜像**
// （"关怀是主动观察的下级，不是感知总开关的直接下级"这类事实只能读 Rust 才知道）。
// 两条承诺目前都只有注释 + 一份只测纯函数的单测在担保：
//   · 单测看不见模板 ⇒ 模板里手写一个 `!perceptionEnabled`，单测照绿，用户看到的是另一套置灰；
//   · 接口加一行而模板忘了绑 ⇒ 那一行**永远不会被置灰**（父开关关了它还能点），也没人报错；
//   · 模板把字段名打错 ⇒ `!perceptionGate.titalMode` 求值为 `!undefined = true`
//     ⇒ 那一行**永远灰着**，看起来像"功能没做"，实际是个拼写。
// 三条判据（G1/G2/G3）都在"接口 ↔ 模板 ↔ 门控函数入参"之间对账，不吃运行时：
//   G1 接口声明的每个门控字段必须真的被某处 `:disabled` 绑上（漏绑 = 那一行永远不置灰；
//      反过来模板绑了接口没有的字段 = `!undefined` = 永远灰着，两种都是静默的）；
//   G2 `:disabled` 里只要牵到门控对象就只许是 `!<gate>.<field>` 一个形态，也不许绕过门控
//      直接拿父开关的 ref 手写（这两型就是"注释说的单一真相源已经不算数了"）；
//   G3 门控函数的每个入参 ref 必须是本页真的从配置读/写过的那个 ref，**而且必须是它该接的那个键**
//      （§7.37 补的最后一跳：光"接了某个真实键"不够，误接成隔壁那个真实键前一版照绿），
//      并且那个键在 Rust 侧要有读点——这条把"本表是 Rust 读取点的镜像"那句自述变成判据。
// G4 顺带钉住"新增门控行必须有单测断言"。Rust 侧的门控真值（关怀确实是主动观察的下级）
// 由 `config-keys` 锚与 §7.36 的人工核对背书，本锚只管前端这三条承诺。
import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { join, resolve, sep } from 'node:path'
import { parseRustConfigKeys, rustSources } from './config-contract.mjs'

const ROOT = resolve(import.meta.dirname, '..')
const norm = (p) => p.split(sep).join('/')
const GATES = 'src/core/settingsGates.ts'
const VIEW = 'src/views/settings/GeneralSettings.vue' // 2026-12-08 Step 2：常规设置页从 SettingsView.vue 抽出。门控入参、写侧、读侧都随它搬家
const CARE = 'src/views/settings/PerceptionCareSettings.vue'
const UNIT = 'tests/unit/core/settingsGates.test.ts'
const read = (f) => readFileSync(join(ROOT, f), 'utf8')

/** `export interface X { … }` → 字段名列表（说明行以星号或双斜杠开头的都不算） */
export function interfaceFields(src, name) {
  const i = src.indexOf(`export interface ${name}`)
  if (i < 0) return null
  const open = src.indexOf('{', i)
  let d = 0, end = -1
  for (let j = open; j < src.length; j++) {
    if (src[j] === '{') d++
    else if (src[j] === '}') { d--; if (d === 0) { end = j; break } }
  }
  if (end < 0) return null
  const body = src.slice(open + 1, end)
  const fields = []
  for (const line of body.split('\n')) {
    const t = line.trim()
    if (!t || t.startsWith('//') || t.startsWith('/*') || t.startsWith('*')) continue
    const m = /^([A-Za-z_$][\w$]*)\??\s*:/.exec(t)
    if (m) fields.push(m[1])
  }
  return fields
}

/** 返回体的输出字段：`return { foreground: on, … }` */
export function returnedFields(src, fnName) {
  const i = src.indexOf(`export function ${fnName}`)
  if (i < 0) return null
  const r = src.indexOf('return {', i)
  if (r < 0 || r - i > 1600) return null
  let d = 0, end = -1
  for (let j = r + 7; j < src.length; j++) {
    if (src[j] === '{') d++
    else if (src[j] === '}') { d--; if (d === 0) { end = j; break } }
  }
  if (end < 0) return null
  return [...src.slice(r + 8, end).matchAll(/([A-Za-z_$][\w$]*)\s*:/g)].map((m) => m[1])
}

// ───────── 夹具（不吃仓库数据）─────────

test('夹具：接口/返回体/模板绑定三种解析各自有正例与负例', () => {
  const src = [
    'export interface G {',
    '  /** a — 说明 */',
    '  a: boolean',
    '  b?: string',
    '  // c: 注释里这行不算',
    '  nested: { d: number }',
    '}',
    'export function gates(s: G): G {',
    '  const on = s.a',
    '  return { a: on, b: 1 ? "x" : "y" }',
    '}',
  ].join('\n')
  assert.deepEqual(interfaceFields(src, 'G'), ['a', 'b', 'nested'], '接口字段：注释行不算，可选与对象型都算')
  assert.deepEqual(returnedFields(src, 'gates'), ['a', 'b'], '返回体字段按 `k:` 采')
  assert.equal(interfaceFields(src, 'Missing'), null, '接口不存在 ⇒ null（不是空数组）')
  assert.equal(returnedFields(src, 'missing'), null)

  const tpl = [
    '<input :disabled="!gate.a" :checked="aVal" />',
    '<input :disabled="!aVal" />',
    '<input :disabled="!gate.a || !gate.b" />',
    '<button :disabled="busy">x</button>',
    '<Child :disabled="!gate.b" />',
  ].join('\n')
  assert.deepEqual(bindings(tpl, 'gate').map((b) => b.expr), ['!gate.a', '!gate.a || !gate.b', '!gate.b'],
    '只认引用了这个 gate 对象的 :disabled 绑定')
  assert.deepEqual(badBindings(tpl, 'gate'), ['!gate.a || !gate.b (第 3 行)'],
    '手写布尔表达式 ⇒ 违规；`!gate.a` 与 `:disabled="busy"`（不引用 gate）都不算')

  // 实参解析必须按括号深度配对：模板里 `computed(() => gates(a.value, f(b)))` 这种嵌套，
  // 用"到第一个 )"会截断成只剩第一个实参（第一版就栽在这里，静默少判一个入参）。
  const nested = 'const g = computed(() => gates({ a: xEnabled.value, b: f(yEnabled.value) }))\nconst h = other(() => sp(zEnabled.value, wEnabled.value))\n'
  assert.equal(callArgs(nested, 'gates'), '{ a: xEnabled.value, b: f(yEnabled.value) }', '对象型：取到配对右括号之前的全部内容')
  assert.deepEqual([...callArgs(nested, 'gates').matchAll(/([A-Za-z_$][\w$]*)\s*:\s*([A-Za-z_$][\w$]*)\.value/g)].map((m) => m[2]), ['xEnabled'],
    '槽位只认 `k: ref.value` 形态，嵌套调用里的 ref 不算槽位')
  assert.equal(callArgs(nested, 'sp'), 'zEnabled.value, wEnabled.value')
  assert.equal(callArgs(nested, 'nope'), null, '没有这个调用点 ⇒ null（不是空串）')
})

/** `:disabled="…"` 里引用了 `gateObj.` 的绑定（含子组件 prop） */
export function bindings(src, gateObj) {
  const out = []
  for (const m of src.matchAll(/:disabled="([^"]*)"/g)) {
    if (!m[1].includes(gateObj + '.')) continue
    out.push({ expr: m[1], line: src.slice(0, m.index).split('\n').length, field: (m[1].match(new RegExp(gateObj + '\\.([A-Za-z_$][\\w$]*)')) || [])[1] })
  }
  return out
}
/** 违规绑定：引用了 gate 对象却不止 `!<obj>.<field>` 这一个形态 */
export function badBindings(src, gateObj) {
  return bindings(src, gateObj).filter((b) => !new RegExp('^!' + gateObj + '\\.[A-Za-z_$][\\w$]*$').test(b.expr)).map((b) => `${b.expr} (第 ${b.line} 行)`)
}

// ───────── 真实仓库 ─────────

const gatesSrc = read(GATES)
const view = read(VIEW)
const care = read(CARE)

const GROUPS = [
  { obj: 'perceptionGate', iface: 'PerceptionGates', fn: 'perceptionGates', argStyle: 'object' },
  { obj: 'spontaneousGate', iface: 'SpontaneousGates', fn: 'spontaneousGates', argStyle: 'positional' },
]

test('G1 接口声明的每个门控字段都必须真的被模板绑上去（漏绑 = 这一行永远不会置灰）', () => {
  const problems = []
  let fields = 0
  for (const g of GROUPS) {
    const declared = interfaceFields(gatesSrc, g.iface)
    assert.ok(declared && declared.length >= 2, `${g.iface} 没解析出字段 ⇒ 采集器或接口形态变了`)
    const returned = returnedFields(gatesSrc, g.fn)
    if (!returned) { problems.push(`${g.fn} 的返回体没解析出来 ⇒ 锚该升级`); continue }
    for (const f of declared) if (!returned.includes(f)) problems.push(`${g.iface}.${f} 声明了但函数没产出（TS 会红，这里记账防绕过）`)
    for (const f of returned) if (!declared.includes(f)) problems.push(`${g.fn} 产出 ${f} 不在 ${g.iface} 里`)
    const used = new Set([...bindings(view, g.obj), ...bindings(care, g.obj)].map((b) => b.field))
    for (const f of declared) {
      fields++
      if (!used.has(f)) problems.push(`${g.iface}.${f} 没有任何 :disabled 绑定 ⇒ 该项永远不会随父开关置灰（用户会看到"父开关关了它还能点"）`)
    }
    for (const f of used) if (f && !declared.includes(f)) problems.push(`模板绑了 ${g.obj}.${f}，接口里没有 ⇒ 求值成 !undefined = true，这一行永远灰着`)
  }
  assert.deepEqual(problems, [], '门控字段与模板绑定不对账')
  assert.ok(fields >= 9, `只对账了 ${fields} 个门控字段（实测 9）⇒ 采集器退化`)
})

test('G2 依赖关系只许写在 settingsGates.ts 里：模板不得手写布尔表达式', () => {
  const problems = []
  // 门控入参用到的 ref（父开关们的实时值）——这些 ref 只许喂给门控函数，不许在模板里直接参与 :disabled
  const gateRefs = new Set()
  for (const g of GROUPS) {
    const call = callArgs(view, g.fn) ?? ''
    for (const m of call.matchAll(/([A-Za-z_$][\w$]*)\.value/g)) gateRefs.add(m[1])
  }
  assert.ok(gateRefs.size >= 4, `只认出 ${gateRefs.size} 个门控入参 ref（实测 4）⇒ 采集器退化`)
  for (const g of GROUPS) {
    for (const bad of [...badBindings(view, g.obj), ...badBindings(care, g.obj)])
      problems.push(`${bad} —— 模块头部明写"禁止在模板里手写 !a || !b"，依赖只在 ${GATES} 里定义一次`)
  }
  for (const m of view.matchAll(/:disabled="([^"]*)"/g)) {
    const e = m[1]
    if (/[A-Za-z_$]Gate\./.test(e)) continue // 走门控对象的交给上面两条判据管
    const hit = [...gateRefs].find((r) => new RegExp('\\b' + r + '\\b').test(e))
    if (hit) problems.push(`${e} (第 ${view.slice(0, m.index).split('\n').length} 行) —— 直接拿父开关 ref ${hit} 手写门控，绕过了 settingsGates 的单一真相源`)
  }
  assert.deepEqual(problems, [], '模板里出现了手写门控表达式')
  assert.ok(bindings(view, 'perceptionGate').length + bindings(view, 'spontaneousGate').length >= 9,
    `门控绑定只剩 ${bindings(view, 'perceptionGate').length + bindings(view, 'spontaneousGate').length} 处（实测 11）⇒ 模板或采集形态变了`)
})

/** `FN(` 到配对 `)` 之间的实参文本（按深度配对，不能用"到第一个 )" —— 嵌套括号会截断） */
export function callArgs(src, fn) {
  const i = src.search(new RegExp('\\b' + fn + '\\s*\\('))
  if (i < 0) return null
  const open = src.indexOf('(', i)
  let d = 0
  for (let j = open; j < src.length; j++) {
    const c = src[j]
    if (c === '\'' || c === '"' || c === '`') {
      let k = j + 1
      while (k < src.length && src[k] !== c) k += src[k] === '\\' ? 2 : 1
      j = k
      continue
    }
    if (c === '(') d++
    else if (c === ')') { d--; if (d === 0) return src.slice(open + 1, j) }
  }
  return null
}

/**
 * 每个门控入参**应该**接哪个配置键（人工核对：`GeneralSettings.vue` 的 saveWithRollback 写侧与 onMounted 读侧；
 * Rust 读点 `snapshot.rs:770/772/780` 与 `spontaneous.rs::read_config`）。
 * 只判"ref 有没有接配置"不够：把 `foreground` 误接成 `perceptionScreen.value` 是另一个真实键、
 * 真实读点，那种判法照绿 ⇒ 这张表就是把最后一步堵上（§7.36 记的边界，§7.37 收口）。
 */
const SLOT_KEYS = {
  'perceptionGates.enabled': 'perception.enabled',
  'perceptionGates.foreground': 'perception.foreground_window.enabled',
  'perceptionGates.proactive': 'perception.proactive.enabled',
  'spontaneousGates.arg0': 'spontaneous.enabled',
  'spontaneousGates.arg1': 'perception.enabled',
}

test('G3 门控入参必须接在"它该接的那个配置键"上，且那个键 Rust 真的读', () => {
  // ref ↔ 键的两个来源：写侧第三个实参（回滚用的 ref）与读侧 `x.value = (cfg['k'] …)`
  const refKeys = new Map()
  for (const m of view.matchAll(/\b(?:saveWithRollback|saveAgentTools|saveConfig)\s*\(\s*['"]([A-Za-z0-9_.]+)['"][^,]*,\s*([A-Za-z_$][\w$]*)\s*\)/g)) {
    if (!refKeys.has(m[2])) refKeys.set(m[2], new Set())
    refKeys.get(m[2]).add(m[1])
  }
  for (const m of view.matchAll(/([A-Za-z_$][\w$]*)\.value\s*=\s*\(?cfg\['([A-Za-z0-9_.]+)'\]/g)) {
    if (!refKeys.has(m[1])) refKeys.set(m[1], new Set())
    refKeys.get(m[1]).add(m[2])
  }
  assert.ok(refKeys.size >= 8, `本页只配出 ${refKeys.size} 个"键 ↔ ref"对（实测 12）⇒ 两种写法形态变了，锚该补`)

  const rustKeys = parseRustConfigKeys(rustSources())
  const problems = []
  const slots = []
  for (const g of GROUPS) {
    const call = callArgs(view, g.fn)
    if (call === null) { problems.push(`${g.fn} 的调用点没解析出来 ⇒ 锚该升级`); continue }
    const args = g.argStyle === 'object'
      ? [...call.matchAll(/([A-Za-z_$][\w$]*)\s*:\s*([A-Za-z_$][\w$]*)\.value/g)].map((m) => ({ slot: m[1], ref: m[2] }))
      : call.split(',').map((s, i) => ({ slot: 'arg' + i, ref: (s.match(/([A-Za-z_$][\w$]*)\.value/) || [])[1] }))
    if (!args.length) { problems.push(`${g.fn} 的实参没解析出来`); continue }
    for (const a of args) {
      const id = `${g.fn}.${a.slot}`
      slots.push(id)
      if (!a.ref) { problems.push(`${id} 的实参不是 "x.value" 形态 ⇒ 判不了，看看是不是换了写法`); continue }
      const want = SLOT_KEYS[id]
      if (!want) { problems.push(`${id} 没有登记"该接哪个键" ⇒ 新加的门控入参必须补进 SLOT_KEYS（或在表里明写它不接键）`); continue }
      if (!refKeys.has(a.ref)) { problems.push(`${id} 吃的是 ${a.ref}，但本页没有任何配置读写落到这个 ref ⇒ 门控拿的是一个永远不会被配置刷新的值`); continue }
      const got = [...refKeys.get(a.ref)]
      if (!got.includes(want))
        problems.push(`${id} 接的 ref ${a.ref} 对应键 ${got.join('/')}，而它该接的是 ${want} ⇒ 父开关与门控判断看的不是同一个键`)
      const rk = rustKeys.get(want)
      if (!rk || rk.reads === 0) problems.push(`${id} 该接的 ${want} 在 Rust 侧没有读点 ⇒ 这张"Rust 读取点的镜像"已经对不上后端（置灰逻辑与实际门控脱钩）`)
    }
  }
  assert.deepEqual(problems, [], '门控入参与配置键不对账')
  assert.deepEqual(slots, Object.keys(SLOT_KEYS), '门控入参集合变了（加/删父开关就要同步模板、单测与 SLOT_KEYS）')
})

test('G4 每个门控字段都要有单测断言（新增行不许裸奔）', () => {
  const unit = read(UNIT)
  const problems = []
  for (const g of GROUPS) {
    for (const f of interfaceFields(gatesSrc, g.iface) ?? []) {
      const re = new RegExp(`(\\.|\\[['"]|\\b)${f}\\b`)
      if (!re.test(unit)) problems.push(`${g.iface}.${f} 在 ${UNIT} 里没有断言`)
    }
  }
  assert.deepEqual(problems, [], '门控字段缺单测覆盖')
  assert.ok(/perceptionGates|spontaneousGates/.test(unit), '单测文件不再引用被测函数 ⇒ 它测的还是这个东西吗')
})
